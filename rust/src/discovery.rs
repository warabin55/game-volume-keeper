//! Startup-only Steam library discovery. Never launch Steam or follow VDF paths
//! onto remote/removable drives. An explicitly configured directory list wins.
use super::normalize_path;
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[cfg(windows)]
mod win {
    use super::*;
    use std::ptr::null_mut;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            hkey: isize,
            subkey: *const u16,
            name: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut std::ffi::c_void,
            bytes: *mut u32,
        ) -> i32;
    }

    pub(super) fn fixed_drives() -> Vec<u8> {
        // SAFETY: No parameters; each drive string below is NUL-terminated.
        let mask = unsafe { GetLogicalDrives() };
        (b'A'..=b'Z')
            .filter(|&letter| {
                let root = [letter as u16, 58, 92, 0];
                mask & (1 << (letter - b'A')) != 0 && unsafe { GetDriveTypeW(root.as_ptr()) } == 3 // DRIVE_FIXED
            })
            .collect()
    }

    pub(super) fn steam_roots() -> Vec<PathBuf> {
        // Predefined HKEY handles are sign-extended Windows LONG constants.
        const HKCU: isize = 0x80000001u32 as i32 as isize;
        const HKLM: isize = 0x80000002u32 as i32 as isize;
        [
            (HKCU, r"Software\Valve\Steam", "SteamPath"),
            (HKLM, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"),
            (HKLM, r"SOFTWARE\Valve\Steam", "InstallPath"),
        ]
        .into_iter()
        .filter_map(|(key, sub, name)| {
            let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
            let sub = wide(sub);
            let name = wide(name);
            let mut buf = vec![0u16; 32768];
            let mut bytes = (buf.len() * 2) as u32;
            // SAFETY: Inputs are NUL-terminated; the buffer is writable for bytes bytes.
            // RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ allows expanded string values only.
            let rc = unsafe {
                RegGetValueW(
                    key,
                    sub.as_ptr(),
                    name.as_ptr(),
                    6,
                    null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            if rc != 0 {
                return None;
            }
            let end = buf.iter().position(|&c| c == 0)?;
            String::from_utf16(&buf[..end])
                .ok()
                .map(|s| PathBuf::from(s.trim_ascii()))
        })
        .collect()
    }
}

// Only conventional, fully qualified DOS paths on a known local drive.
fn local(path: &str, drives: &[u8]) -> bool {
    let b = path.as_bytes();
    b.len() >= 3
        && drives.contains(&b[0].to_ascii_uppercase())
        && b[1] == b':'
        && matches!(b[2], b'\\' | b'/')
        && !path[2..].contains([':', '\0', '"', '*', '?', '<', '>', '|'])
        && !path.split(['\\', '/']).any(|s| s == ".." || s == ".")
}

// Accept old numeric key/path pairs and new "path" fields. Comments, braces,
// and nested app id/size pairs must never be interpreted as directories.
fn libraries(text: &str, drives: &[u8]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut key: Option<&str> = None;
    for line in text.lines() {
        let mut rest = line.trim_start_matches('\u{feff}').trim_start();
        while !rest.is_empty() && !rest.starts_with("//") {
            if rest.starts_with(['{', '}']) {
                key = None;
                rest = rest[1..].trim_start();
                continue;
            }
            let Some(value) = rest.strip_prefix('"') else {
                key = None;
                break;
            };
            let Some(end) = value.find('"') else {
                key = None;
                break;
            };
            let word = &value[..end];
            rest = value[end + 1..].trim_start();
            if let Some(k) = key.take() {
                if k.eq_ignore_ascii_case("path")
                    || (!k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
                {
                    let path = word.trim_ascii().replace("\\\\", "\\");
                    if local(&path, drives) {
                        out.push(PathBuf::from(path));
                    }
                }
            } else {
                key = Some(word);
            }
        }
    }
    out
}

fn read_libraries(path: &Path, drives: &[u8]) -> Vec<PathBuf> {
    const MAX: u64 = 4 * 1024 * 1024;
    let mut data = Vec::new();
    let Ok(f) = File::open(path) else {
        return Vec::new();
    };
    if f.take(MAX + 1).read_to_end(&mut data).is_err() || data.len() as u64 > MAX {
        return Vec::new();
    }
    libraries(&String::from_utf8_lossy(&data), drives)
}

fn scan(drives: &[u8], mut roots: Vec<PathBuf>) -> Vec<String> {
    let mut candidates = Vec::new();
    for &drive in drives {
        let base = PathBuf::from(format!("{}:\\", drive as char));
        for folder in [
            r"Program Files (x86)\Steam",
            r"Program Files\Steam",
            "Steam",
            r"Games\Steam",
        ] {
            roots.push(base.join(folder));
        }
        candidates.extend([base.join("SteamLibrary"), base.join(r"Games\SteamLibrary")]);
    }
    let mut seen = std::collections::BTreeSet::new();
    for root in roots {
        let name = root.to_string_lossy();
        if !local(&name, drives) || !seen.insert(normalize_path(&name)) || !root.is_dir() {
            continue;
        }
        for sub in ["steamapps", "config"] {
            candidates.extend(read_libraries(
                &root.join(sub).join("libraryfolders.vdf"),
                drives,
            ));
        }
        candidates.push(root);
    }
    let mut found = BTreeMap::new();
    for library in candidates {
        let common = library.join("steamapps").join("common");
        if common.is_dir() {
            let path = common.to_string_lossy().into_owned();
            found.entry(normalize_path(&path)).or_insert(path);
        }
    }
    found.into_values().collect()
}

pub fn discover_steam_game_dirs() -> Vec<String> {
    #[cfg(windows)]
    {
        scan(&win::fixed_drives(), win::steam_roots())
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

// Epic documents the default directory and .item files; the JSON fields are
// launcher metadata, not a versioned API. Unsupported records fail closed.
#[cfg(any(windows, test))]
fn epic_exe(data: &[u8], drives: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Item {
        install_location: String,
        launch_executable: String,
        #[serde(default, rename = "bIsIncompleteInstall")]
        b_is_incomplete_install: bool,
    }
    let item: Item =
        serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data)).ok()?;
    let install = item.install_location.trim_end_matches(['\\', '/']);
    let launch = &item.launch_executable;
    let first = launch.as_bytes().first().copied()?;
    if item.b_is_incomplete_install
        || !local(install, drives)
        || matches!(first, b'\\' | b'/')
        || launch.contains([':', '\0', '"', '*', '?', '<', '>', '|'])
        || launch
            .split(['\\', '/'])
            .any(|part| part.is_empty() || part.ends_with(['.', ' ']))
    {
        return None;
    }
    let path = normalize_path(&format!("{install}\\{launch}"));
    path.ends_with(".exe").then_some(path)
}

#[cfg(windows)]
pub(crate) fn discover_epic_exes() -> std::collections::HashSet<String> {
    use std::os::windows::fs::MetadataExt;
    let mut found = std::collections::HashSet::new();
    let drives = win::fixed_drives();
    let Some(program_data) = std::env::var_os("ProgramData").map(PathBuf::from) else {
        return found;
    };
    if !local(&program_data.to_string_lossy(), &drives) {
        return found;
    }
    let plain = |path: &Path, dir: bool| {
        std::fs::symlink_metadata(path).is_ok_and(|m| {
            m.file_attributes() & 0x400 == 0 && if dir { m.is_dir() } else { m.is_file() }
        })
    };
    let manifest_dir = program_data.join(r"Epic\EpicGamesLauncher\Data\Manifests");
    // No traversal through junctions or symbolic links to redirected stores.
    for parent in manifest_dir
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        if !plain(parent, true) {
            return found;
        }
    }
    let Ok(entries) = std::fs::read_dir(manifest_dir) else {
        return found;
    };
    const MAX: u64 = 1024 * 1024;
    for entry in entries.take(4096).flatten() {
        let path = entry.path();
        if !path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("item"))
            || !plain(&path, false)
        {
            continue;
        }
        let Ok(file) = File::open(path) else { continue };
        let mut data = Vec::new();
        if file.take(MAX + 1).read_to_end(&mut data).is_ok()
            && data.len() as u64 <= MAX
            && let Some(exe) = epic_exe(&data, &drives)
        {
            found.insert(exe);
        }
    }
    found
}

pub(super) fn default_dirs() -> Vec<String> {
    let mut dirs = discover_steam_game_dirs();
    dirs.extend(
        [
            r"C:\SquareEnix",
            r"C:\Riot Games",
            r"C:\Program Files\Epic Games",
            r"C:\Program Files (x86)\Epic Games",
            r"C:\XboxGames",
            r"C:\Program Files\Petit Planet Launcher\games",
            r"C:\Program Files\HoYoPlay\games",
        ]
        .into_iter()
        .filter(|d| Path::new(d).is_dir())
        .map(String::from),
    );
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn epic_matches_exact_local_launch_executable() {
        let item = |install: &str, launch: &str, incomplete| {
            serde_json::to_vec(&serde_json::json!({
                "InstallLocation": install, "LaunchExecutable": launch,
                "bIsIncompleteInstall": incomplete
            }))
            .unwrap()
        };
        assert_eq!(
            epic_exe(&item(r"D:\My Games\Foo", r"Bin/Foo.EXE", false), b"CD").as_deref(),
            Some(r"d:\my games\foo\bin\foo.exe")
        );
        for (install, launch, incomplete) in [
            (r"D:\", "Foo.exe", false),
            (r"D:\Games", "../Foo.exe", false),
            (r"D:\Games", r"\Foo.exe", false),
            (r"D:\Games", r"C:\Foo.exe", false),
            (r"\\server\share\Foo", "Foo.exe", false),
            (r"Z:\Games", "Foo.exe", false),
            (r"D:\Games", "Foo.exe", true),
            (r"D:\Games", "Foo.dll", false),
        ] {
            assert!(epic_exe(&item(install, launch, incomplete), b"CD").is_none());
        }
    }

    #[test]
    fn old_and_new_vdf() {
        let text = r#""libraryfolders" {
 // "1" "C:\\Bad"
 "0" {"path" "C:\\Program Files (x86)\\Steam" "apps" {"123" "2048"}}
 "1" "D:\\SteamLibrary" // "path" "D:\\not a library"
 "2" { "PATH"
 "D:/Other Games　" }
 "TimeNextStatsReport" "123"
 }"#;
        assert_eq!(
            libraries(text, b"CD"),
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"D:\SteamLibrary"),
                PathBuf::from("D:/Other Games　")
            ]
        );
    }
    #[test]
    fn rejects_network_relative_and_nonlocal() {
        let text = r#""path" "\\\\server\\share"
 "path" "D:relative"
 "path" "..\\bad"
 "path" "D:\\..\\bad"
 "path" "Z:\\Network"
 "path" "D:\\path:ads"
 "label" "D:\\NotALibrary"
 "path" "D:\\unfinished"#;
        assert!(libraries(text, b"D").is_empty());
    }
}
