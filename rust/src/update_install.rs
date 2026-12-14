//! One-shot Windows Rust updater. No path is accepted from arguments or the
//! environment: the actual parent executable and a private sibling define it.
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::{self, Child, Command},
    ptr, thread,
    time::{Duration, Instant},
};
use windows::Win32::System::Com::CoCreateGuid;
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, GetExitCodeProcess,
            GetProcessTimes, OpenEventW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, SetEvent, WaitForSingleObject,
        },
    },
};

const HELPER: &str = "--gvk-rust-update-helper";
const PLAN: &str = "GVK_RUST_INSTALL_PLAN";
const READY: &str = "GVK_RUST_INSTALL_READY";
const CLEAN_ACK: &str = "GVK_RUST_INSTALL_CLEAN_ACK";
const CLEAN: &str = "GVK_RUST_INSTALL_CLEAN";
const PAUSE: Duration = Duration::from_millis(150);

#[derive(serde::Serialize, serde::Deserialize)]
struct Plan {
    pid: u32,
    created: u64,
    token: String,
    digest: String,
    armed: bool,
    background: bool,
}

fn ensure(ok: bool, message: &'static str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

fn valid_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn nonce() -> io::Result<String> {
    let guid = unsafe { CoCreateGuid() }.map_err(|e| io::Error::other(e.to_string()))?;
    Ok(format!("{:032x}", guid.to_u128()))
}

fn rust_name(path: &Path) -> bool {
    path.file_name().and_then(OsStr::to_str).is_some_and(|s| {
        ["game-volume-keeper-rust.exe", "GameVolumeKeeper-Rust.exe"]
            .iter()
            .any(|allowed| s.eq_ignore_ascii_case(allowed))
    })
}

fn regular(path: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    ensure(
        md.is_file() && md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Refusing redirected or non-file update path",
    )
}

fn local_file(path: &Path) -> io::Result<PathBuf> {
    use std::path::{Component, Prefix};
    ensure(
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
        "Updater requires a local drive",
    )?;
    regular(path)?;
    for dir in path.ancestors().skip(1) {
        let md = fs::symlink_metadata(dir)?;
        ensure(
            md.is_dir() && md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Updater rejects reparse directories",
        )?;
    }
    path.canonicalize()
}

fn hash_file(path: &Path) -> io::Result<String> {
    regular(path)?;
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn verify(path: &Path, digest: &str) -> io::Result<()> {
    ensure(
        hash_file(path)?.eq_ignore_ascii_case(digest),
        "Installer SHA-256 mismatch",
    )
}

fn write_new(path: &Path, input: &mut impl io::Read) -> io::Result<()> {
    let mut dest = OpenOptions::new()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(path)?;
    let result = io::copy(input, &mut dest).and_then(|_| dest.sync_all());
    drop(dest);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

struct Paths {
    target: PathBuf,
    helper: PathBuf,
    next: PathBuf,
    old: PathBuf,
}

impl Paths {
    fn new(target: PathBuf, token: &str) -> io::Result<Self> {
        ensure(
            rust_name(&target) && valid_hex(token, 32),
            "Invalid Rust install identity",
        )?;
        let sibling = |ext: &str| target.with_file_name(format!(".gvk-rust-{token}.{ext}"));
        Ok(Self {
            helper: sibling("helper.exe"),
            next: sibling("new"),
            old: sibling("bak"),
            target,
        })
    }

    fn replace(&self, from: &Path, expected: &str, incoming: &str) -> io::Result<()> {
        ensure(
            (from == self.next || from == self.old) && local_file(&self.target)? == self.target,
            "Install target changed",
        )?;
        verify(&self.target, expected)?;
        verify(from, incoming)?;
        // MoveFileExW(REPLACE_EXISTING) in std: no delete/unlink interval.
        for attempt in 0..20 {
            match fs::rename(from, &self.target) {
                Ok(()) => return Ok(()),
                Err(e) if attempt == 19 || !matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                    return Err(e);
                }
                Err(_) => thread::sleep(PAUSE),
            }
        }
        unreachable!()
    }
}

fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn created(handle: HANDLE) -> io::Result<u64> {
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    if unsafe { GetProcessTimes(handle, &mut start, &mut end, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(((start.dwHighDateTime as u64) << 32) | start.dwLowDateTime as u64)
}

fn actual_parent() -> io::Result<u32> {
    unsafe {
        let snapshot = owned(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0))?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32ProcessID == process::id() {
                return Ok(entry.th32ParentProcessID);
            }
            found = Process32NextW(snapshot.as_raw_handle(), &mut entry);
        }
    }
    Err(io::Error::other("Could not identify updater parent"))
}

fn parent() -> io::Result<(OwnedHandle, PathBuf)> {
    let pid = actual_parent()?;
    unsafe {
        let handle = owned(OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        ))?;
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        if QueryFullProcessImageNameW(handle.as_raw_handle(), 0, buf.as_mut_ptr(), &mut len) == 0 {
            return Err(io::Error::last_os_error());
        }
        let path = local_file(Path::new(&OsString::from_wide(&buf[..len as usize])))?;
        Ok((handle, path))
    }
}

fn event_name(token: &str) -> io::Result<Vec<u16>> {
    ensure(valid_hex(token, 32), "Invalid handshake token")?;
    Ok(format!(r"Local\GameVolumeKeeperRust.update.{token}")
        .encode_utf16()
        .chain([0])
        .collect())
}

fn event(token: &str) -> io::Result<OwnedHandle> {
    let name = event_name(token)?;
    unsafe {
        let handle = CreateEventW(ptr::null(), 1, 0, name.as_ptr());
        let collision = GetLastError() == ERROR_ALREADY_EXISTS;
        let handle = owned(handle)?;
        ensure(!collision, "Update event already exists")?;
        Ok(handle)
    }
}

fn signal(token: &str) -> io::Result<()> {
    let name = event_name(token)?;
    unsafe {
        let ev = owned(OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()))?;
        if SetEvent(ev.as_raw_handle()) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn await_ready(child: &mut Child, ev: &OwnedHandle, timeout: Duration) -> io::Result<()> {
    let started = Instant::now();
    while started.elapsed() < timeout {
        ensure(
            child.try_wait()?.is_none(),
            "Update process exited before readiness",
        )?;
        match unsafe { WaitForSingleObject(ev.as_raw_handle(), 100) } {
            WAIT_OBJECT_0 => return Ok(()),
            WAIT_TIMEOUT => continue,
            _ => return Err(io::Error::last_os_error()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "Update readiness timed out",
    ))
}

fn command(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    #[cfg(test)]
    cmd.args(["--exact", &fixture_test_name(), "--ignored", "--nocapture"]);
    cmd.current_dir(path.parent().expect("absolute path"))
        .env_remove(PLAN)
        .env_remove(READY)
        .env_remove(CLEAN)
        .env_remove(CLEAN_ACK);
    cmd
}

pub fn install(
    bytes: &[u8],
    sha256_hex: &str,
    armed: bool,
    background: bool,
) -> Result<(), String> {
    stage(bytes, sha256_hex, armed, background).map_err(|e| e.to_string())
}

fn stage(mut bytes: &[u8], digest: &str, armed: bool, background: bool) -> io::Result<()> {
    ensure(
        !bytes.is_empty()
            && valid_hex(digest, 64)
            && format!("{:x}", Sha256::digest(bytes)).eq_ignore_ascii_case(digest),
        "Invalid update bytes or digest",
    )?;
    let plan = Plan {
        pid: process::id(),
        created: created(unsafe { GetCurrentProcess() })?,
        token: nonce()?,
        digest: digest.to_owned(),
        armed,
        background,
    };
    let paths = Paths::new(local_file(&env::current_exe()?)?, &plan.token)?;
    let ready = event(&plan.token)?;
    let mut original = File::open(&paths.target)?;
    write_new(&paths.next, &mut bytes)?;
    if let Err(e) = write_new(&paths.helper, &mut original) {
        let _ = fs::remove_file(&paths.next);
        return Err(e);
    }
    let launch = || -> io::Result<()> {
        verify(&paths.helper, &hash_file(&paths.target)?)?;
        let mut cmd = command(&paths.helper);
        #[cfg(not(test))]
        cmd.arg(HELPER);
        let mut child = cmd.env(PLAN, serde_json::to_string(&plan)?).spawn()?;
        if let Err(e) = await_ready(&mut child, &ready, Duration::from_secs(15)) {
            // The helper has not been allowed to replace us; we are still alive.
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok(())
    };
    let result = launch();
    if result.is_err() {
        let _ = fs::remove_file(&paths.next);
        let _ = fs::remove_file(&paths.helper);
    }
    result
}

fn start(paths: &Paths, plan: &Plan, digest: &str, token: Option<&str>) -> io::Result<Child> {
    verify(&paths.target, digest)?;
    let mut cmd = command(&paths.target);
    cmd.env(CLEAN, &plan.token);
    if let Some(token) = token {
        cmd.env(READY, token);
    }
    #[cfg(not(test))]
    {
        if plan.armed {
            cmd.arg("--armed");
        }
        if plan.background {
            cmd.arg("--background");
        }
    }
    if token.is_none() {
        // A rollback has no startup-ready event. Keep the helper alive until
        // its restored child has opened the exact process handle for cleanup.
        let ack = nonce()?;
        let ev = event(&ack)?;
        let mut child = cmd.env(CLEAN_ACK, ack).spawn()?;
        await_ready(&mut child, &ev, Duration::from_secs(10))?;
        return Ok(child);
    }
    cmd.spawn()
}

fn confirm(paths: &Paths, plan: &Plan) -> io::Result<()> {
    let token = nonce()?;
    let ev = event(&token)?;
    let mut child = start(paths, plan, &plan.digest, Some(&token))?;
    let result = await_ready(&mut child, &ev, Duration::from_secs(30)).and_then(|_| {
        ensure(
            unsafe { WaitForSingleObject(child.as_raw_handle(), 1500) } == WAIT_TIMEOUT,
            "Updated executable exited immediately after startup",
        )
    });
    if result.is_err() && child.try_wait()?.is_none() {
        // Child owns a process HANDLE, not a recycled PID.
        child.kill()?;
        child.wait()?;
    }
    result
}

fn helper() -> io::Result<()> {
    let plan: Plan = serde_json::from_str(&env::var(PLAN).map_err(io::Error::other)?)?;
    ensure(
        actual_parent()? == plan.pid && valid_hex(&plan.digest, 64),
        "Invalid updater parent or digest",
    )?;
    let (parent, target) = parent()?;
    let handle = parent.as_raw_handle();
    let paths = Paths::new(target, &plan.token)?;
    ensure(
        created(handle)? == plan.created
            && local_file(&env::current_exe()?)? == paths.helper
            && unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT,
        "Updater does not match original process",
    )?;
    let old_digest = hash_file(&paths.target)?;
    verify(&paths.helper, &old_digest)?;
    verify(&paths.next, &plan.digest)?;
    let mut source = File::open(&paths.target)?;
    write_new(&paths.old, &mut source)?;
    drop(source);
    let prepare = || -> io::Result<()> {
        verify(&paths.old, &old_digest)?;
        signal(&plan.token)?;
        let mut code = 1;
        ensure(
            unsafe { WaitForSingleObject(handle, 45000) } == WAIT_OBJECT_0
                && unsafe { GetExitCodeProcess(handle, &mut code) } != 0
                && code == 0,
            "Original process did not exit cleanly",
        )
    };
    if let Err(e) = prepare() {
        let _ = fs::remove_file(&paths.old);
        let _ = fs::remove_file(&paths.next);
        return Err(e);
    }
    drop(parent);
    if let Err(e) = paths.replace(&paths.next, &old_digest, &plan.digest) {
        // Relaunch only if the original, unmodified executable is still there.
        start(&paths, &plan, &old_digest, None)?;
        let _ = fs::remove_file(&paths.next);
        let _ = fs::remove_file(&paths.old);
        return Err(e);
    }
    match confirm(&paths, &plan) {
        Ok(()) => fs::remove_file(&paths.old).map_err(|e| {
            io::Error::other(format!(
                "Updated; retained backup {}: {e}",
                paths.old.display()
            ))
        }),
        Err(failure) => {
            paths
                .replace(&paths.old, &plan.digest, &old_digest)
                .map_err(|e| {
                    io::Error::other(format!(
                        "Startup: {failure}; rollback failed: {e}; backup: {}",
                        paths.old.display()
                    ))
                })?;
            start(&paths, &plan, &old_digest, None)?;
            Err(io::Error::other(format!(
                "Restored previous Rust executable: {failure}"
            )))
        }
    }
}

// A running executable cannot delete itself. The relaunched app removes only
// its own exact helper, after the original helper HANDLE is signalled.
fn cleanup_after_restart(token: &str) -> io::Result<()> {
    let paths = Paths::new(local_file(&env::current_exe()?)?, token)?;
    let (handle, image) = parent()?;
    ensure(image == paths.helper, "Unrelated updater process")?;
    let digest = hash_file(&image)?;
    thread::Builder::new()
        .name("gvk-update-cleanup".into())
        .spawn(move || {
            if unsafe { WaitForSingleObject(handle.as_raw_handle(), 60000) } == WAIT_OBJECT_0 {
                drop(handle);
                for _ in 0..10 {
                    if verify(&image, &digest).is_err() || fs::remove_file(&image).is_ok() {
                        break;
                    }
                    thread::sleep(PAUSE);
                }
            }
        })?;
    Ok(())
}

pub fn dispatch(args: &[OsString]) -> Option<Result<(), String>> {
    if args.len() == 1 && args[0] == HELPER {
        return Some(helper().map_err(|e| e.to_string()));
    }
    if let Ok(token) = env::var(CLEAN)
        && cleanup_after_restart(&token).is_ok()
        && let Ok(ack) = env::var(CLEAN_ACK)
    {
        let _ = signal(&ack);
    }
    None
}

pub fn mark_ready() {
    if let Ok(token) = env::var(READY) {
        let _ = signal(&token);
    }
}

#[cfg(test)]
fn fixture_test_name() -> String {
    let module = module_path!()
        .split_once("::")
        .map_or("", |(_, suffix)| suffix);
    if module.is_empty() {
        "tests::fixture_process".into()
    } else {
        format!("{module}::tests::fixture_process")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unrelated_images_and_untrusted_inputs() {
        let token = nonce().unwrap();
        for bad in [
            "GameVolumeKeeper.exe",
            "python.exe",
            "app.exe",
            "game-volume-keeper-rust.exe:ads",
        ] {
            assert!(Paths::new(PathBuf::from(bad), &token).is_err());
        }
        assert!(Paths::new("game-volume-keeper-rust.exe".into(), "../unsafe").is_err());
        assert!(stage(b"unverified", &"0".repeat(64), false, false).is_err());
        assert!(signal("bad").is_err());
    }

    #[test]
    fn reject_existing_or_mutated_files() {
        let dir = temp();
        let target = dir.join("GameVolumeKeeper-Rust.exe");
        fs::write(&target, b"old").unwrap();
        let paths = Paths::new(local_file(&target).unwrap(), &nonce().unwrap()).unwrap();
        let old = hash_file(&target).unwrap();
        fs::write(&paths.next, b"new").unwrap();
        let new = hash_file(&paths.next).unwrap();
        assert!(write_new(&paths.next, &mut &b"clobber"[..]).is_err());
        fs::write(&paths.next, b"tamper").unwrap();
        assert!(paths.replace(&paths.next, &old, &new).is_err());
        verify(&target, &old).unwrap();
        fs::remove_file(paths.next).unwrap();
        fs::remove_file(target).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    fn temp() -> PathBuf {
        let dir = env::temp_dir().join(format!("gvk-update-test-{}", nonce().unwrap()));
        fs::create_dir(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    // This test alone is invoked by a temporary copy of the test executable.
    #[test]
    #[ignore = "child entry point for isolated_update_and_rollback"]
    fn fixture_process() {
        let Ok(root) = env::var("GVK_RUST_TEST_ROOT") else {
            return;
        };
        let dir = PathBuf::from(root);
        assert_eq!(
            dir.parent().unwrap(),
            env::temp_dir().canonicalize().unwrap()
        );
        assert!(
            dir.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("gvk-update-test-")
        );
        let exe = local_file(&env::current_exe().unwrap()).unwrap();
        assert_eq!(exe.parent().unwrap(), dir);
        if env::var_os(PLAN).is_some() {
            let result = dispatch(&[HELPER.into()]).unwrap();
            if env::var_os("GVK_RUST_TEST_FAIL").is_some() {
                assert!(
                    result
                        .unwrap_err()
                        .starts_with("Restored previous Rust executable:")
                );
            } else {
                result.unwrap();
            }
        } else if env::var_os(CLEAN).is_some() {
            assert!(dispatch(&[]).is_none());
            let updated = env::var_os(READY).is_some();
            if updated && env::var_os("GVK_RUST_TEST_FAIL").is_some() {
                return;
            }
            mark_ready();
            let paths = Paths::new(exe, &env::var(CLEAN).unwrap()).unwrap();
            let started = Instant::now();
            while paths.helper.exists() && started.elapsed() < Duration::from_secs(15) {
                thread::sleep(PAUSE);
            }
            assert!(!paths.helper.exists() && !paths.old.exists() && !paths.next.exists());
            fs::write(dir.join("done"), if updated { "new" } else { "old" }).unwrap();
        } else {
            let mut bytes = fs::read(exe).unwrap();
            bytes.extend_from_slice(b"fixture-payload");
            install(
                &bytes,
                &format!("{:x}", Sha256::digest(&bytes)),
                false,
                false,
            )
            .unwrap();
        }
    }

    #[test]
    #[ignore = "spawns isolated test executables in fresh temporary directories"]
    fn isolated_update_and_rollback() {
        for failure in [false, true] {
            let dir = temp();
            let target = dir.join("game-volume-keeper-rust.exe");
            fs::copy(env::current_exe().unwrap(), &target).unwrap();
            let old = hash_file(&target).unwrap();
            let mut cmd = command(&target);
            cmd.env("GVK_RUST_TEST_ROOT", &dir)
                .env_remove("GVK_RUST_TEST_FAIL");
            if failure {
                cmd.env("GVK_RUST_TEST_FAIL", "1");
            }
            assert!(cmd.status().unwrap().success());
            let done = dir.join("done");
            let started = Instant::now();
            while !done.exists() && started.elapsed() < Duration::from_secs(25) {
                thread::sleep(PAUSE);
            }
            assert_eq!(
                fs::read_to_string(&done).unwrap(),
                if failure { "old" } else { "new" }
            );
            assert_eq!(hash_file(&target).unwrap() == old, failure);
            fs::remove_file(done).unwrap();
            for _ in 0..20 {
                if fs::remove_file(&target).is_ok() {
                    break;
                }
                thread::sleep(PAUSE);
            }
            fs::remove_dir(&dir).unwrap();
        }
    }
}
