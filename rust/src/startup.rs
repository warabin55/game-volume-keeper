//! Per-user sign-in for the native build. Never migrate the Python Run value.
use std::{
    ffi::c_void,
    fs, io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Component, Path, Prefix},
    ptr::null_mut,
};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "GameVolumeKeeperRust";
const HKCU: isize = 0x80000001u32 as i32 as isize;
const REG_SZ: u32 = 1;
const RRF_RT_REG_SZ: u32 = 2;
const MAX_COMMAND: usize = 260;
const ACTION: &str = "\" --armed --background";
const OTHER_INSTALLATION: &str =
    "GameVolumeKeeperRust startup belongs to a different installation. Disable it there first.";

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDriveTypeW(root: *const u16) -> u32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegGetValueW(
        key: isize,
        sub: *const u16,
        name: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        bytes: *mut u32,
    ) -> i32;
    fn RegSetKeyValueW(
        key: isize,
        sub: *const u16,
        name: *const u16,
        kind: u32,
        data: *const c_void,
        bytes: u32,
    ) -> i32;
    fn RegDeleteKeyValueW(key: isize, sub: *const u16, name: *const u16) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn command(exe: &Path) -> Result<Vec<u16>, String> {
    let path: Vec<_> = exe.as_os_str().encode_wide().collect();
    if !exe.is_absolute()
        || exe.file_name().is_none()
        || path.iter().any(|&ch| matches!(ch, 0 | 34 | 10 | 13))
        || matches!(path.last(), Some(92 | 47))
    {
        return Err("Invalid GameVolumeKeeper Rust executable path".into());
    }
    let mut cmd = vec![34];
    cmd.extend(path);
    cmd.extend(wide(ACTION));
    // Keep the full command, including quotes and terminator, within Run's limit.
    if cmd.len() > MAX_COMMAND {
        return Err(
            "Windows startup command is too long. Move GameVolumeKeeper Rust to a shorter path."
                .into(),
        );
    }
    Ok(cmd)
}

fn error(code: i32) -> String {
    format!(
        "Windows startup ({NAME}): {}",
        io::Error::from_raw_os_error(code)
    )
}

fn read() -> Result<Option<Vec<u16>>, String> {
    let mut data = vec![0u16; MAX_COMMAND];
    let mut bytes = (data.len() * 2) as u32;
    // SAFETY: HKCU is predefined, both names are NUL terminated and the byte
    // count describes the whole writable buffer. REG_SZ only, no expansion.
    let rc = unsafe {
        RegGetValueW(
            HKCU,
            wide(RUN).as_ptr(),
            wide(NAME).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match rc {
        2 | 3 => Ok(None), // missing key or value
        0 => {
            data.truncate(bytes as usize / 2);
            Ok(Some(data))
        }
        _ => Err(error(rc)),
    }
}

fn current_command() -> Result<Vec<u16>, String> {
    command(&std::env::current_exe().map_err(|e| e.to_string())?)
}

fn command_path(cmd: &[u16]) -> Option<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;
    let raw = cmd
        .strip_prefix(&[34])?
        .strip_suffix(wide(ACTION).as_slice())?;
    let path = std::ffi::OsString::from_wide(raw);
    (command(Path::new(&path)).ok()?.as_slice() == cmd).then_some(path)
}

fn local_final_path(path: &Path) -> Option<std::path::PathBuf> {
    fn drive(path: &Path) -> Option<u8> {
        match path.components().next()? {
            Component::Prefix(p) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) if path.is_absolute() => Some(d),
                _ => None,
            },
            _ => None,
        }
    }
    let root = format!("{}:\\", char::from(drive(path)?));
    if unsafe { GetDriveTypeW(wide(&root).as_ptr()) } != 3 {
        return None;
    }
    let resolved = path.canonicalize().ok()?;
    let root = format!("{}:\\", char::from(drive(&resolved)?));
    (unsafe { GetDriveTypeW(wide(&root).as_ptr()) } == 3 && resolved.is_file()).then_some(resolved)
}

fn same_registration(existing: &[u16], current: &[u16]) -> bool {
    if existing == current {
        return true;
    }
    let resolve = |cmd: &[u16]| local_final_path(Path::new(&command_path(cmd)?));
    match (resolve(existing), resolve(current)) {
        // Compare the resolved spelling exactly, not a lossy/case-folded path
        // or a file ID which could also link independent installation paths.
        (Some(a), Some(b)) => a.as_os_str() == b.as_os_str(),
        _ => false,
    }
}

pub fn enabled() -> Result<bool, String> {
    match read()? {
        None => Ok(false),
        Some(cmd) if same_registration(&cmd, &current_command()?) => Ok(true),
        Some(_) => Err(OTHER_INSTALLATION.into()),
    }
}

fn old_exe(cmd: &[u16]) -> Option<String> {
    let action = wide(ACTION);
    let path =
        String::from_utf16(cmd.strip_prefix(&[34])?.strip_suffix(action.as_slice())?).ok()?;
    let p = Path::new(&path);
    let mut components = p.components();
    if !matches!(components.next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        || !matches!(components.next(), Some(Component::RootDir))
        || !path.get(2..)?.starts_with('\\')
        || path.get(3..)?.split('\\').any(|part| {
            part.is_empty()
                || part.ends_with(['.', ' '])
                || part
                    .chars()
                    .any(|ch| ch.is_control() || "/:\"<>|?*".contains(ch))
        })
        || !p.extension()?.to_str()?.eq_ignore_ascii_case("exe")
        || command(p).ok()?.as_slice() != cmd
    {
        return None;
    }
    Some(path)
}

fn stale(
    cmd: &[u16],
    local: impl FnOnce(&str) -> bool,
    inspect: impl Fn(&Path) -> io::Result<bool>,
) -> bool {
    let Some(path) = old_exe(cmd) else {
        return false;
    };
    if !local(&path[..3]) {
        return false;
    }
    let mut prefixes: Vec<_> = Path::new(&path)
        .ancestors()
        .filter(|p| p.has_root())
        .collect();
    prefixes.pop(); // The drive root has already been checked.
    for prefix in prefixes.into_iter().rev() {
        match inspect(prefix) {
            Ok(false) => {}
            Ok(true) => return false, // Never traverse a reparse point.
            Err(e) => return matches!(e.raw_os_error(), Some(2 | 3)),
        }
    }
    false // The previous executable still exists.
}

fn stale_registration(cmd: &[u16]) -> bool {
    stale(
        cmd,
        |root| unsafe { GetDriveTypeW(wide(root).as_ptr()) == 3 },
        |path| fs::symlink_metadata(path).map(|meta| meta.file_attributes() & 0x400 != 0),
    )
}

pub fn no_registration() -> bool {
    matches!(read(), Ok(None))
}

pub fn set_enabled(on: bool, armed: bool) -> Result<bool, String> {
    if !armed {
        return Err("Preview cannot change Windows startup. Launch with --armed first.".into());
    }
    let previous = read()?;
    let data = current_command()?;
    let current = previous
        .as_deref()
        .is_some_and(|cmd| same_registration(cmd, &data));
    if !current
        && let Some(cmd) = previous.as_deref()
        && (!on || !stale_registration(cmd))
    {
        return Err(OTHER_INSTALLATION.into());
    }
    if (on && current) || (!on && previous.is_none()) {
        return Ok(on);
    }
    if read()? != previous {
        return Err("Windows startup changed while checking it. Try again.".into());
    }
    let key = wide(RUN);
    let name = wide(NAME);
    let rc = if on {
        // SAFETY: Names and command are terminated UTF-16 strings, and the
        // command length is bounded above before converting it to a byte count.
        unsafe {
            RegSetKeyValueW(
                HKCU,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        }
    } else {
        // SAFETY: Deletes only the Rust value, never the containing key.
        unsafe { RegDeleteKeyValueW(HKCU, key.as_ptr(), name.as_ptr()) }
    };
    if rc != 0 && (on || !matches!(rc, 2 | 3)) {
        return Err(error(rc));
    }
    let actual = enabled()?;
    if actual != on {
        return Err("Could not verify Windows startup change".into());
    }
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_quoted_command() {
        let cmd = command(Path::new(r"C:\Games & 音量\My App.exe")).unwrap();
        assert_eq!(
            cmd,
            wide("\"C:\\Games & 音量\\My App.exe\" --armed --background")
        );
        assert_ne!(NAME, "GameVolumeKeeper");
    }
    #[test]
    fn recognizes_local_canonical_spelling_without_conflating_installations() {
        let dir = std::env::temp_dir().join(format!("gvk-startup-path-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let original = dir.join("Example.exe");
        let alias = dir.join("Independent.exe");
        fs::write(&original, b"test").unwrap();
        fs::hard_link(&original, &alias).unwrap();
        let current = command(&original).unwrap();
        let canonical = original.canonicalize().unwrap();
        let variant = command(&canonical).unwrap();
        assert!(same_registration(&current, &variant));
        let upper = dir.join("EXAMPLE.EXE");
        if upper.is_file() {
            assert!(same_registration(&current, &command(&upper).unwrap()));
        } else {
            fs::write(&upper, b"different").unwrap();
            assert!(!same_registration(&current, &command(&upper).unwrap()));
            fs::remove_file(upper).unwrap();
        }
        assert!(!same_registration(&current, &command(&alias).unwrap()));
        let mut wrong_flags = variant;
        wrong_flags.pop();
        wrong_flags.extend(wide(" --preview"));
        assert!(!same_registration(&current, &wrong_flags));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn invalid_commands_rejected() {
        for p in [
            "app.exe",
            "C:\\bad\"name.exe",
            "C:\\nul\0name.exe",
            "C:\\foo\\",
        ] {
            assert!(command(Path::new(p)).is_err());
        }
        assert!(command(Path::new(&format!("C:\\{}.exe", "a".repeat(250)))).is_err());
    }
    #[test]
    fn preview_cannot_modify_registration() {
        for on in [false, true] {
            assert!(set_enabled(on, false).unwrap_err().contains("Preview"));
        }
    }

    #[test]
    fn only_confirmed_missing_fixed_drive_startup_is_replaceable() {
        let value = command(Path::new(r"C:\Old\GameVolumeKeeper.exe")).unwrap();
        assert!(stale(
            &value,
            |root| root == "C:\\",
            |path| {
                if path.file_name().unwrap() == "GameVolumeKeeper.exe" {
                    Err(io::Error::from_raw_os_error(2))
                } else {
                    Ok(false)
                }
            }
        ));
        assert!(!stale(&value, |_| true, |_| Ok(false)));
        assert!(!stale(
            &value,
            |_| true,
            |_| Err(io::Error::from_raw_os_error(5))
        ));
        assert!(!stale(
            &value,
            |_| true,
            |path| {
                assert_eq!(path, Path::new(r"C:\Old"));
                Ok(true)
            }
        ));
        assert!(!stale(
            &value,
            |_| false,
            |_| panic!("remote drive inspected")
        ));
        for malformed in [
            wide(r#""\\host\share\app.exe" --armed --background"#),
            wide(r#""C:\Old\..\app.exe" --armed --background"#),
            wide(r#""C:\Old\app.exe" --preview"#),
        ] {
            assert!(!stale(
                &malformed,
                |_| panic!("invalid path inspected"),
                |_| unreachable!()
            ));
        }
    }
}
