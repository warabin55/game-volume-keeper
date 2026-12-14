//! Per-user sign-in for the native build. Never migrate the Python Run value.
use std::{ffi::c_void, io, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "GameVolumeKeeperRust";
const HKCU: isize = 0x80000001u32 as i32 as isize;
const REG_SZ: u32 = 1;
const RRF_RT_REG_SZ: u32 = 2;
const MAX_COMMAND: usize = 260;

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
    cmd.extend(wide("\" --armed --background"));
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

pub fn enabled() -> Result<bool, String> {
    match read()?{
 None=>Ok(false),
 Some(cmd) if cmd==current_command()?=>Ok(true),
 Some(_)=>Err("GameVolumeKeeperRust startup belongs to a different installation. Disable it there first.".into()),
 }
}

pub fn set_enabled(on: bool, armed: bool) -> Result<bool, String> {
    if !armed {
        return Err("Preview cannot change Windows startup. Launch with --armed first.".into());
    }
    if enabled()? == on {
        return Ok(on);
    }
    let key = wide(RUN);
    let name = wide(NAME);
    let rc = if on {
        let data = current_command()?;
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
}
