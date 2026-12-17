//! Background launcher inventory. Never launch a client or scan entire drives.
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

fn discover_steam_game_dirs() -> Vec<String> {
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
fn discover_epic_exes() -> std::collections::HashSet<String> {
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

const GAME_INSTALLS: [&str; 2] = [
    r"C:\Program Files\Petit Planet Launcher",
    r"C:\YostarGames\AZUPRO_JP_Gamelauncher",
];

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct LauncherInventory {
    pub(crate) exes: std::collections::HashSet<String>,
    dirs: std::collections::HashSet<String>,
}

impl LauncherInventory {
    pub(crate) fn from_dirs(dirs: impl IntoIterator<Item = String>) -> Self {
        let dirs = dirs
            .into_iter()
            .filter(|dir| local(dir, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ"))
            .map(|dir| normalize_path(&dir))
            .filter(|dir| Path::new(dir).file_name().is_some())
            .collect();
        Self {
            dirs,
            ..Default::default()
        }
    }

    // The session path is already normalized. Only test whole ancestor names.
    pub(crate) fn matches(&self, path: &str) -> bool {
        self.exes.contains(path)
            || path
                .match_indices('\\')
                .any(|(n, _)| self.dirs.contains(&path[..n]))
    }
}

fn game_installs(is_dir: impl Fn(&Path) -> bool) -> impl Iterator<Item = String> {
    GAME_INSTALLS
        .into_iter()
        .filter(move |dir| is_dir(Path::new(dir)))
        .map(String::from)
}

#[cfg(windows)]
pub(crate) fn discover_launchers() -> LauncherInventory {
    let mut roots = discover_steam_game_dirs();
    roots.extend(game_installs(Path::is_dir));
    roots.extend(discover_gog_game_dirs());
    roots.extend(discover_xbox_game_dirs());
    let mut inventory = LauncherInventory::from_dirs(roots);
    inventory.exes = discover_epic_exes();
    inventory
        .exes
        .extend(ffxiv_exe(&win::fixed_drives(), plain));
    inventory
}

// Non-Steam installation: do not include the launcher, updater or other
// Square Enix applications in the audio targets.
#[cfg(any(windows, test))]
fn ffxiv_exe(drives: &[u8], check: impl Fn(&Path, bool) -> bool) -> Option<String> {
    const ROOT: &str = r"C:\Program Files (x86)\SquareEnix\FINAL FANTASY XIV - A Realm Reborn";
    if !local(ROOT, drives) {
        return None;
    }
    let root = Path::new(ROOT);
    for dir in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !check(dir, true) {
            return None;
        }
    }
    let boot = root.join("boot");
    let game = root.join("game");
    let exe = game.join("ffxiv_dx11.exe");
    (check(&boot, true)
        && check(&boot.join("ffxivboot64.exe"), false)
        && check(&game, true)
        && check(&exe, false))
    .then(|| normalize_path(&exe.to_string_lossy()))
}

// Registry keys are installation hints, not a stable API. Require the
// matching per-title marker; never use a Galaxy or library root as a game.
#[cfg(any(windows, test))]
fn gog_install(
    id: &str,
    raw: &str,
    drives: &[u8],
    plain: impl Fn(&Path, bool) -> bool,
) -> Option<String> {
    let dir = raw.trim_end_matches(['/', '\\']).replace('/', "\\");
    if id.is_empty()
        || id.len() > 20
        || !id.bytes().all(|b| b.is_ascii_digit())
        || !local(&dir, drives)
        || dir.chars().any(char::is_control)
        || dir[3..]
            .split('\\')
            .any(|p| p.is_empty() || p.ends_with([' ', '.']))
    {
        return None;
    }
    let key = normalize_path(&dir);
    let leaf = key.rsplit('\\').next()?;
    if matches!(
        leaf,
        "galaxy"
            | "gog galaxy"
            | "gog.com"
            | "games"
            | "gog games"
            | "gog"
            | "program files"
            | "program files (x86)"
            | "windows"
            | "users"
            | "programdata"
    ) {
        return None;
    }
    let path = Path::new(&dir);
    for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !plain(ancestor, true) {
            return None;
        }
    }
    plain(&path.join(format!("goggame-{id}.info")), false).then_some(key)
}

#[cfg(windows)]
pub(crate) fn discover_gog_game_dirs() -> Vec<String> {
    use std::{
        collections::BTreeSet,
        os::windows::fs::MetadataExt,
        ptr::{null, null_mut},
    };
    use windows_sys::{Win32::System::Registry::*, core::w};

    let drives = win::fixed_drives();
    let mut dirs = BTreeSet::new();
    let plain = |path: &Path, dir: bool| {
        std::fs::symlink_metadata(path).is_ok_and(|m| {
            m.file_attributes() & 0x400 == 0 && if dir { m.is_dir() } else { m.is_file() }
        })
    };
    for (view, read_view) in [
        (KEY_WOW64_32KEY, RRF_SUBKEY_WOW6432KEY),
        (KEY_WOW64_64KEY, RRF_SUBKEY_WOW6464KEY),
    ] {
        let mut key = null_mut();
        // SAFETY: Static wide strings are NUL-terminated. Only enumerate
        // product IDs; read PATH in the same view without expanding variables.
        if unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\GOG.com\\Games"),
                0,
                KEY_ENUMERATE_SUB_KEYS | view,
                &mut key,
            )
        } != 0
        {
            continue;
        }
        let mut buf = vec![0u16; 32768];
        for index in 0..4096 {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: key is open and len is the writable capacity in UTF-16 units.
            if unsafe {
                RegEnumKeyExW(
                    key,
                    index,
                    name.as_mut_ptr(),
                    &mut len,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            } != 0
            {
                break;
            }
            if len == 0 || len > 20 || !name[..len as usize].iter().all(|c| (48..=57).contains(c)) {
                continue;
            }
            let mut bytes = (buf.len() * 2) as u32;
            // SAFETY: RegEnumKeyExW terminated name, and bytes bounds buf.
            if unsafe {
                RegGetValueW(
                    key,
                    name.as_ptr(),
                    w!("PATH"),
                    RRF_RT_REG_SZ | read_view,
                    null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut bytes,
                )
            } != 0
                || bytes < 4
                || !bytes.is_multiple_of(2)
            {
                continue;
            }
            let id = String::from_utf16_lossy(&name[..len as usize]);
            if let Ok(raw) = String::from_utf16(&buf[..bytes as usize / 2 - 1])
                && let Some(dir) = gog_install(&id, &raw, &drives, plain)
            {
                dirs.insert(dir);
            }
        }
        // SAFETY: Each successfully opened key is closed exactly once.
        unsafe {
            RegCloseKey(key);
        }
    }
    dirs.into_iter().collect()
}

// PC GDK flat-file installs default to <drive>:\XboxGames. Treat the
// Content layout as a heuristic, not as a stable API. Never register the
// library itself, WindowsApps, or paths taken from arbitrary config XML.
#[cfg(windows)]
pub(crate) fn discover_xbox_game_dirs() -> Vec<String> {
    win::fixed_drives()
        .into_iter()
        .flat_map(|drive| xbox_titles(&PathBuf::from(format!(r"{}:\XboxGames", drive as char))))
        .collect()
}

#[cfg(any(windows, test))]
fn plain(path: &Path, dir: bool) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
        if dir {
            m.is_dir()
        } else {
            m.is_file() && m.len() > 0
        }
    })
}

#[cfg(any(windows, test))]
fn xbox_titles(root: &Path) -> Vec<String> {
    if !plain(root, true) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .take(4096)
        .flatten()
        .filter_map(|entry| {
            let game = entry.path();
            let name = entry.file_name();
            let name = name.to_str()?;
            if name.ends_with(['.', ' ']) || name.contains([':', '\\', '/']) || !plain(&game, true)
            {
                return None;
            }
            let content = game.join("Content");
            if !plain(&content, true) || !plain(&content.join("MicrosoftGame.config"), false) {
                return None;
            }
            Some(content.to_str()?.to_owned())
        })
        .collect()
}

#[cfg(test)]
#[test]
fn xbox_only_returns_marked_content_directories() {
    use std::fs;
    let root = std::env::temp_dir().join(format!(
        "gvk-xbox-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    assert!(xbox_titles(&root).is_empty());
    fs::create_dir(&root).unwrap();
    let valid = root.join("Example Game").join("Content");
    fs::create_dir_all(&valid).unwrap();
    fs::write(valid.join("MicrosoftGame.config"), "<Game/>").unwrap();
    for bad in ["Unmarked", "Empty", "Folder", "Nested/Title"] {
        fs::create_dir_all(root.join(bad).join("Content")).unwrap();
    }
    fs::write(root.join("Empty/Content/MicrosoftGame.config"), "").unwrap();
    fs::create_dir(root.join("Folder/Content/MicrosoftGame.config")).unwrap();
    fs::write(
        root.join("Nested/Title/Content/MicrosoftGame.config"),
        "<Game/>",
    )
    .unwrap();
    fs::write(root.join("Unmarked/MicrosoftGame.config"), "<Game/>").unwrap();
    let result = xbox_titles(&root);
    fs::remove_dir_all(root).unwrap();
    assert_eq!(result, [valid.to_str().unwrap()]);
}

pub(super) fn default_dirs() -> Vec<String> {
    [
        r"C:\SquareEnix",
        r"C:\Riot Games",
        r"C:\Program Files\Epic Games",
        r"C:\Program Files (x86)\Epic Games",
        r"C:\Program Files\Petit Planet Launcher\games",
        r"C:\Program Files\HoYoPlay\games",
    ]
    .into_iter()
    .filter(|d| Path::new(d).is_dir())
    .map(String::from)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ffxiv_requires_both_files_and_only_matches_the_game() {
        assert!(ffxiv_exe(b"D", |_, _| panic!("not a fixed drive")).is_none());
        for missing in ["boot", "ffxivboot64.exe", "game", "ffxiv_dx11.exe"] {
            assert!(ffxiv_exe(b"C", |path, _| !path.ends_with(missing)).is_none());
        }
        let mut inventory = LauncherInventory::default();
        inventory.exes.extend(ffxiv_exe(b"C", |_, _| true));
        let root = r"c:\program files (x86)\squareenix\final fantasy xiv - a realm reborn";
        assert!(inventory.matches(&format!(r"{root}\game\ffxiv_dx11.exe")));
        assert!(!inventory.matches(&format!(r"{root}\boot\ffxivboot64.exe")));
        assert!(!inventory.matches(&format!(r"{root}\game\other.exe")));
    }

    #[test]
    fn gog_requires_a_local_title_with_matching_marker() {
        let plain = |p: &Path, dir| dir || p.ends_with("goggame-123.info");
        assert_eq!(
            gog_install("123", r"D:/GOG Galaxy/Games/Foo/", b"D", plain).as_deref(),
            Some(r"d:\gog galaxy\games\foo")
        );
        for id in ["", "Galaxy", "123/4", "124"] {
            assert!(gog_install(id, r"D:\Games\Foo", b"D", plain).is_none());
        }
        for path in [
            r"D:\",
            r"D:\Games",
            r"D:\GOG Galaxy",
            r"D:\GOG Galaxy\Games",
            r"D:\Games\..\Foo",
            r"D:\Games\Foo.",
            r"\\server\Foo",
            r"X:\Games\Foo",
            r"D:Foo",
            r"D:\Foo:stream",
        ] {
            assert!(gog_install("123", path, b"D", plain).is_none());
        }
    }

    #[test]
    fn gog_stops_before_following_redirected_parents() {
        assert!(
            gog_install("123", r"D:\Link\Foo", b"D", |p, _| {
                assert!(!p.ends_with("Foo"));
                !p.ends_with("Link")
            })
            .is_none()
        );
    }
    #[test]
    fn launcher_install_roots_must_exist_and_match_complete_components() {
        assert!(game_installs(|_| false).next().is_none());
        let inventory = LauncherInventory::from_dirs(game_installs(|_| true));
        for root in [
            r"C:\Program Files\Petit Planet Launcher",
            r"C:\YostarGames\AZUPRO_JP_Gamelauncher",
        ] {
            assert!(inventory.matches(&normalize_path(&format!("{root}/Title.exe"))));
            assert!(inventory.matches(&normalize_path(&format!("{root}/bin/x64/Title.exe"))));
            assert!(!inventory.matches(&normalize_path(&format!("{root}2/Title.exe"))));
            assert!(!inventory.matches(&normalize_path(&format!("{root}/../Title.exe"))));
        }
    }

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
