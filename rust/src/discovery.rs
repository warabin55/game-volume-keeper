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
                .map(|s| PathBuf::from(s.trim()))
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
                    let path = word.trim().replace("\\\\", "\\");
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
    fn old_and_new_vdf() {
        let text = r#""libraryfolders" {
 // "1" "C:\\Bad"
 "0" {"path" "C:\\Program Files (x86)\\Steam" "apps" {"123" "2048"}}
 "1" "D:\\SteamLibrary" // "path" "D:\\not a library"
 "2" { "PATH"
 "D:/Other Games" }
 "TimeNextStatsReport" "123"
 }"#;
        assert_eq!(
            libraries(text, b"CD"),
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"D:\SteamLibrary"),
                PathBuf::from("D:/Other Games")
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
