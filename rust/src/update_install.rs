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
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::System::Com::CoCreateGuid;
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, FILETIME, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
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
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, SetEvent, WaitForMultipleObjects,
            WaitForSingleObject,
        },
    },
};

pub(crate) const HELPER: &str = "--gvk-rust-update-helper";
const PLAN: &str = "GVK_RUST_INSTALL_PLAN";
const READY: &str = "GVK_RUST_INSTALL_READY";
const COMMIT: &str = "GVK_RUST_INSTALL_COMMIT";
pub const PROVISIONAL_ARG: &str = "--provisional-update";
const CLEAN_ACK: &str = "GVK_RUST_INSTALL_CLEAN_ACK";
const CLEAN: &str = "GVK_RUST_INSTALL_CLEAN";
const RECOVERY_NOTICE: &str = "GVK_RUST_INSTALL_RECOVERY";
const PAUSE: Duration = Duration::from_millis(150);
static VALIDATED_RESTART: AtomicBool = AtomicBool::new(false);
static ACTIVATION: Mutex<Option<Activation>> = Mutex::new(None);
struct Activation {
    event: OwnedHandle,
    helper: OwnedHandle,
    deadline: Instant,
    outcome: Option<Result<(), String>>,
}

pub fn is_provisional() -> bool {
    ACTIVATION.lock().unwrap().is_some()
}

pub fn activation_status() -> Result<bool, String> {
    let mut lock = ACTIVATION.lock().unwrap();
    let Some(gate) = lock.as_mut() else {
        return Ok(true);
    };
    gate.poll()
}

impl Activation {
    fn poll(&mut self) -> Result<bool, String> {
        if let Some(result) = &self.outcome {
            return result.clone().map(|()| true);
        }
        // COMMIT wins if the helper has already exited after signalling it.
        let handles = [self.event.as_raw_handle(), self.helper.as_raw_handle()];
        let result = match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 0) } {
            WAIT_OBJECT_0 => Ok(()),
            x if x == WAIT_OBJECT_0 + 1 => Err(crate::i18n::tr(
                "更新確定前に補助プロセスが終了しました",
                "Update helper exited without committing",
            )
            .into()),
            WAIT_TIMEOUT if Instant::now() < self.deadline => return Ok(false),
            WAIT_TIMEOUT => Err(crate::i18n::tr(
                "更新の有効化がタイムアウトしました",
                "Update activation timed out",
            )
            .into()),
            _ => Err(io::Error::last_os_error().to_string()),
        };
        self.outcome = Some(result.clone());
        result.map(|()| true)
    }
}

static PENDING_RECOVERY_NOTICE: Mutex<Option<String>> = Mutex::new(None);

#[derive(serde::Serialize, serde::Deserialize)]
struct Plan {
    pid: u32,
    created: u64,
    token: String,
    digest: String,
    quit: String,
    quit_ack: String,
    quit_authorize: String,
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
        // BOOTH ships the same Rust binary under the original product name.
        // This allowlist is local only; GitHub asset names remain Rust-specific.
        [
            "game-volume-keeper-rust.exe",
            "GameVolumeKeeper-Rust.exe",
            "GameVolumeKeeper.exe",
        ]
        .iter()
        .any(|allowed| s.eq_ignore_ascii_case(allowed))
    })
}

fn regular(path: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    ensure(
        md.is_file() && md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        crate::i18n::tr(
            "転送先や通常ファイル以外のパスは更新できません",
            "Refusing redirected or non-file update path",
        ),
    )
}

fn local_file(path: &Path) -> io::Result<PathBuf> {
    use std::path::{Component, Prefix};
    ensure(
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
        crate::i18n::tr(
            "更新にはローカルドライブが必要です",
            "Updater requires a local drive",
        ),
    )?;
    regular(path)?;
    for dir in path.ancestors().skip(1) {
        let md = fs::symlink_metadata(dir)?;
        ensure(
            md.is_dir() && md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            crate::i18n::tr(
                "再解析ポイントを含むフォルダーでは更新できません",
                "Updater rejects reparse directories",
            ),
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
        crate::i18n::tr(
            "更新ファイルの SHA-256 が一致しません",
            "Installer SHA-256 mismatch",
        ),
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
            crate::i18n::tr(
                "SoundKeeper の配置を確認できません",
                "Invalid SoundKeeper installation identity",
            ),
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
        self.replace_with(from, expected, incoming, |source, target| {
            fs::rename(source, target)
        })
    }

    fn replace_with(
        &self,
        from: &Path,
        expected: &str,
        incoming: &str,
        mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        // The helper holds the same-app reservation across update and rollback.
        // Revalidate both inputs after a sharing violation; Windows' rename is
        // not a compare-and-swap against arbitrary external writers.
        for attempt in 0..20 {
            let inputs = || {
                ensure(
                    (from == self.next || from == self.old)
                        && local_file(&self.target)? == self.target,
                    crate::i18n::tr("更新対象が変更されました", "Install target changed"),
                )?;
                verify(&self.target, expected)?;
                verify(from, incoming)
            };
            inputs().map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            match rename(from, &self.target) {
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
    Err(io::Error::other(crate::i18n::tr(
        "更新元プロセスを識別できません",
        "Could not identify updater parent",
    )))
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
    ensure(
        valid_hex(token, 32),
        crate::i18n::tr("確認トークンが無効です", "Invalid handshake token"),
    )?;
    Ok(format!(r"Local\GameVolumeKeeperRust.update.{token}")
        .encode_utf16()
        .chain([0])
        .collect())
}

// The reservation follows the canonical installed path, not the staged helper
// name or the per-process acknowledgement nonce.
fn reservation_name(path: &Path) -> io::Result<Vec<u16>> {
    let path = local_file(path)?;
    ensure(
        rust_name(&path),
        crate::i18n::tr(
            "更新予約のパスが無効です",
            "Invalid update reservation path",
        ),
    )?;
    let digest = Sha256::digest(path.to_string_lossy().to_uppercase().as_bytes());
    Ok(
        format!(r"Local\GameVolumeKeeperRust.update.install.{digest:x}")
            .encode_utf16()
            .chain([0])
            .collect(),
    )
}

fn reserve(path: &Path) -> io::Result<OwnedHandle> {
    create_named_event(&reservation_name(path)?)
}

fn named_event_exists(name: &[u16]) -> io::Result<bool> {
    let raw = unsafe { OpenEventW(0x0010_0000, 0, name.as_ptr()) }; // SYNCHRONIZE
    if raw.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            return Ok(false);
        }
        return Err(error);
    }
    drop(owned(raw)?);
    Ok(true)
}

pub fn is_validated_restart() -> bool {
    VALIDATED_RESTART.load(Ordering::Relaxed)
}

pub fn competing_launch() -> io::Result<bool> {
    if crate::update::is_packaged_msix() || is_validated_restart() {
        return Ok(false);
    }
    let exe = env::current_exe()?;
    if !rust_name(&exe) {
        return Ok(false);
    }
    // A normal launch outside an eligible install path cannot be updated.
    let Ok(name) = reservation_name(&exe) else {
        return Ok(false);
    };
    named_event_exists(&name)
}

fn event(token: &str) -> io::Result<OwnedHandle> {
    create_named_event(&event_name(token)?)
}

fn create_named_event(name: &[u16]) -> io::Result<OwnedHandle> {
    unsafe {
        let handle = CreateEventW(ptr::null(), 1, 0, name.as_ptr());
        let collision = GetLastError() == ERROR_ALREADY_EXISTS;
        let handle = owned(handle)?;
        ensure(
            !collision,
            crate::i18n::tr(
                "更新イベントがすでに存在します",
                "Update event already exists",
            ),
        )?;
        Ok(handle)
    }
}

fn signal(token: &str) -> io::Result<()> {
    let name = event_name(token)?;
    unsafe {
        let ev = owned(OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()))?;
        #[cfg(test)]
        if let Ok(plan) = env::var(PLAN)
            && let Ok(plan) = serde_json::from_str::<Plan>(&plan)
            && token == plan.quit_ack
            && let Ok(root) = env::var("GVK_RUST_TEST_LATE_ACK")
        {
            let path = PathBuf::from(root).join("ack-release");
            let start = Instant::now();
            while !path.exists() {
                assert!(start.elapsed() < Duration::from_secs(8));
                thread::sleep(Duration::from_millis(10));
            }
        }
        if SetEvent(ev.as_raw_handle()) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn await_ready(child: &Child, ev: &OwnedHandle, timeout: Duration) -> io::Result<()> {
    // If both are signalled, the first handle wins. A child that sent its
    // cleanup ACK and then exited still sent that ACK; startup is checked separately.
    let handles = [ev.as_raw_handle(), child.as_raw_handle()];
    let wait_ms = timeout.as_millis().min((u32::MAX - 1).into()) as u32;
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) } {
        WAIT_OBJECT_0 => Ok(()),
        x if x == WAIT_OBJECT_0 + 1 => Err(io::Error::other(crate::i18n::tr(
            "応答前にプロセスが終了しました",
            "Process exited before acknowledgement",
        ))),
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            crate::i18n::tr("応答がタイムアウトしました", "Acknowledgement timed out"),
        )),
        _ => Err(io::Error::last_os_error()),
    }
}

fn command(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    #[cfg(test)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .args(["--exact", &fixture_test_name(), "--ignored", "--nocapture"]);
    }
    cmd.current_dir(path.parent().expect("absolute path"))
        .env_remove(PLAN)
        .env_remove(READY)
        .env_remove(COMMIT)
        .env_remove(CLEAN)
        .env_remove(CLEAN_ACK)
        .env_remove(RECOVERY_NOTICE);
    #[cfg(test)]
    cmd.env_remove("GVK_RUST_TEST_RESTART_ARGS");
    cmd
}

pub fn install(
    bytes: &[u8],
    sha256_hex: &str,
    armed: bool,
    background: bool,
) -> Result<PendingExit, String> {
    crate::update::require_standalone()?;
    stage(bytes, sha256_hex, armed, background).map_err(|e| e.to_string())
}

pub struct PendingExit {
    child: Child,
    quit: String,
    _request: OwnedHandle,
    ack: OwnedHandle,
    authorize: OwnedHandle,
    helper: PathBuf,
}

impl PendingExit {
    pub fn request(mut self) -> io::Result<()> {
        let result = (|| {
            ensure(
                self.child.try_wait()?.is_none(),
                crate::i18n::tr(
                    "更新補助プロセスは停止済みです",
                    "Update helper already stopped",
                ),
            )?;
            signal(&self.quit)?;
            await_ready(&self.child, &self.ack, Duration::from_secs(1))?;
            ensure(
                self.child.try_wait()?.is_none(),
                crate::i18n::tr(
                    "更新補助プロセスは停止済みです",
                    "Update helper already stopped",
                ),
            )?;
            if unsafe { SetEvent(self.authorize.as_raw_handle()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if result.is_err() && self.child.try_wait().ok().flatten().is_some() {
            let _ = fs::remove_file(&self.helper);
        }
        result
    }
}

fn stage(mut bytes: &[u8], digest: &str, armed: bool, background: bool) -> io::Result<PendingExit> {
    ensure(
        !bytes.is_empty()
            && valid_hex(digest, 64)
            && format!("{:x}", Sha256::digest(bytes)).eq_ignore_ascii_case(digest),
        crate::i18n::tr(
            "更新データまたはハッシュ値が無効です",
            "Invalid update bytes or digest",
        ),
    )?;
    let plan = Plan {
        pid: process::id(),
        created: created(unsafe { GetCurrentProcess() })?,
        token: nonce()?,
        quit: nonce()?,
        quit_ack: nonce()?,
        quit_authorize: nonce()?,
        digest: digest.to_owned(),
        armed,
        background,
    };
    let paths = Paths::new(local_file(&env::current_exe()?)?, &plan.token)?;
    let ready = event(&plan.token)?;
    let request = event(&plan.quit)?;
    let ack = event(&plan.quit_ack)?;
    let authorize = event(&plan.quit_authorize)?;
    let mut original = File::open(&paths.target)?;
    write_new(&paths.next, &mut bytes)?;
    if let Err(e) = write_new(&paths.helper, &mut original) {
        let _ = fs::remove_file(&paths.next);
        return Err(e);
    }
    let launch = || -> io::Result<PendingExit> {
        verify(&paths.helper, &hash_file(&paths.target)?)?;
        let mut cmd = command(&paths.helper);
        #[cfg(not(test))]
        cmd.arg(HELPER);
        let mut child = cmd.env(PLAN, serde_json::to_string(&plan)?).spawn()?;
        if let Err(e) = await_ready(&child, &ready, Duration::from_secs(15)) {
            // The helper has not been allowed to replace us; we are still alive.
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok(PendingExit {
            child,
            quit: plan.quit,
            _request: request,
            ack,
            authorize,
            helper: paths.helper.clone(),
        })
    };
    let result = launch();
    if result.is_err() {
        let _ = fs::remove_file(&paths.next);
        let _ = fs::remove_file(&paths.helper);
    }
    result
}

fn restart_command(
    paths: &Paths,
    plan: &Plan,
    digest: &str,
    ready: &str,
    recovery: Option<(&str, &str)>,
) -> io::Result<Command> {
    verify(&paths.target, digest)?;
    let mut cmd = command(&paths.target);
    cmd.env(CLEAN, &plan.token).env(READY, ready);
    if let Some((cleanup_ack, notice)) = recovery {
        cmd.env(CLEAN_ACK, cleanup_ack).env(RECOVERY_NOTICE, notice);
    }
    let mut args = vec![if plan.armed { "--armed" } else { "--preview" }];
    if plan.background {
        args.push("--background");
    }
    if recovery.is_none() {
        args.push(PROVISIONAL_ARG);
    }
    #[cfg(not(test))]
    cmd.args(args);
    // libtest owns argv; carry the exact flags through the isolated child instead.
    #[cfg(test)]
    cmd.env("GVK_RUST_TEST_RESTART_ARGS", args.join(" "));
    Ok(cmd)
}

fn await_startup(child: &Child, ready: &OwnedHandle) -> io::Result<()> {
    await_ready(child, ready, Duration::from_secs(30)).map_err(|e| {
        io::Error::new(
            e.kind(),
            crate::i18n::tf!("起動確認：{e}", "Startup readiness: {e}"),
        )
    })?;
    match unsafe { WaitForSingleObject(child.as_raw_handle(), 1500) } {
        WAIT_TIMEOUT => Ok(()),
        WAIT_OBJECT_0 => match wait_for_exit(child.as_raw_handle(), 0)? {
            0 => Ok(()),
            code => Err(io::Error::other(crate::i18n::tf!(
                "起動直後にプロセスが終了しました（終了コード: {code}）",
                "Process exited immediately after startup (exit code: {code})"
            ))),
        },
        _ => Err(io::Error::last_os_error()),
    }
}

fn confirm(paths: &Paths, plan: &Plan) -> io::Result<()> {
    let token = nonce()?;
    let ev = event(&token)?;
    let commit_token = nonce()?;
    let commit = event(&commit_token)?;
    let mut cmd = restart_command(paths, plan, &plan.digest, &token, None)?;
    cmd.env(COMMIT, &commit_token);
    let mut child = cmd.spawn()?;
    let result = await_startup(&child, &ev).and_then(|()| {
        ensure(
            child.try_wait()?.is_none(),
            crate::i18n::tr(
                "更新確定前に新版が終了しました",
                "Candidate stopped before commit",
            ),
        )?;
        if unsafe { SetEvent(commit.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // No check capable of triggering rollback may follow successful COMMIT.
        Ok(())
    });
    if result.is_err() && child.try_wait()?.is_none() {
        // Child owns a process HANDLE, not a recycled PID.
        child.kill()?;
        child.wait()?;
    }
    result
}

fn wait_for_exit(handle: HANDLE, timeout_ms: u32) -> io::Result<u32> {
    match unsafe { WaitForSingleObject(handle, timeout_ms) } {
        WAIT_OBJECT_0 => {}
        WAIT_TIMEOUT => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                crate::i18n::tr("旧版はまだ起動中です", "Original process is still running"),
            ));
        }
        _ => return Err(io::Error::last_os_error()),
    }
    let mut code = 0;
    if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(code)
}

fn resume_old(
    paths: &Paths,
    plan: &Plan,
    old_digest: &str,
    notice: &str,
    relayed: &mut bool,
) -> io::Result<()> {
    let restart = || -> io::Result<()> {
        let cleanup_token = nonce()?;
        let cleanup_ack = event(&cleanup_token)?;
        let startup_token = nonce()?;
        let startup_ack = event(&startup_token)?;
        let child = restart_command(
            paths,
            plan,
            old_digest,
            &startup_token,
            Some((&cleanup_token, notice)),
        )?
        .spawn()?;
        await_ready(&child, &cleanup_ack, Duration::from_secs(10)).map_err(|e| {
            io::Error::new(
                e.kind(),
                crate::i18n::tf!(
                    "更新後の処理の確認：{e}",
                    "Updater cleanup acknowledgement: {e}"
                ),
            )
        })?;
        // The recovered child is the only copy of the old app. Do not kill it
        // if slow; leave the restored executable on disk and report uncertainty.
        await_startup(&child, &startup_ack)
    };
    restart().map_err(|e| {
        io::Error::other(crate::i18n::tf!(
            "{notice}\n旧版の起動を確認できませんでした: {e}",
            "{notice}\nCould not confirm that the previous version started: {e}"
        ))
    })?;
    *relayed = true;
    Ok(())
}

fn approval_timeout() -> u32 {
    #[cfg(test)]
    if env::var_os("GVK_RUST_TEST_DELAY_EXIT").is_some() {
        return 100;
    }
    45000
}

fn helper(handoff: &mut bool, relayed: &mut bool) -> io::Result<()> {
    let plan: Plan = serde_json::from_str(&env::var(PLAN).map_err(io::Error::other)?)?;
    ensure(
        actual_parent()? == plan.pid && valid_hex(&plan.digest, 64),
        crate::i18n::tr(
            "更新元プロセスまたはハッシュ値が無効です",
            "Invalid updater parent or digest",
        ),
    )?;
    let (parent, target) = parent()?;
    let handle = parent.as_raw_handle();
    let paths = Paths::new(target, &plan.token)?;
    ensure(
        created(handle)? == plan.created
            && local_file(&env::current_exe()?)? == paths.helper
            && unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT,
        crate::i18n::tr(
            "更新補助プロセスが元のアプリと一致しません",
            "Updater does not match original process",
        ),
    )?;
    let _reservation = reserve(&paths.target)?;
    let old_digest = hash_file(&paths.target)?;
    verify(&paths.helper, &old_digest)?;
    verify(&paths.next, &plan.digest)?;
    let mut source = File::open(&paths.target)?;
    write_new(&paths.old, &mut source)?;
    drop(source);
    if let Err(e) = verify(&paths.old, &old_digest).and_then(|()| signal(&plan.token)) {
        let _ = fs::remove_file(&paths.old);
        let _ = fs::remove_file(&paths.next);
        return Err(e);
    }
    // Once the UI returns from a modal it must obtain a fresh acknowledgement,
    // rather than shutting down on a stale request.
    let approval = (|| {
        let request =
            owned(unsafe { OpenEventW(PROCESS_SYNCHRONIZE, 0, event_name(&plan.quit)?.as_ptr()) })?;
        let handles = [handle, request.as_raw_handle()];
        ensure(
            unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, approval_timeout()) }
                == WAIT_OBJECT_0 + 1,
            crate::i18n::tr(
                "旧版からの更新終了要求がタイムアウトしました",
                "Original app did not request update shutdown in time",
            ),
        )?;
        let authorize = owned(unsafe {
            OpenEventW(
                PROCESS_SYNCHRONIZE,
                0,
                event_name(&plan.quit_authorize)?.as_ptr(),
            )
        })?;
        signal(&plan.quit_ack)?;
        Ok(authorize)
    })();
    let authorize = match approval {
        Ok(handle) => handle,
        Err(e) => {
            let _ = fs::remove_file(&paths.old);
            let _ = fs::remove_file(&paths.next);
            return Err(e);
        }
    };
    let exit = wait_for_exit(handle, 45000);
    if unsafe { WaitForSingleObject(authorize.as_raw_handle(), 0) } != WAIT_OBJECT_0 {
        let _ = fs::remove_file(&paths.old);
        let _ = fs::remove_file(&paths.next);
        return Err(io::Error::other(crate::i18n::tr(
            "旧版が更新のための終了を許可しませんでした",
            "Original app did not authorize update shutdown",
        )));
    }
    *handoff = true;
    drop(parent);
    match exit {
        Ok(0) => {}
        Ok(code) => {
            // The exact original process has exited. Its EXE was never replaced.
            let notice = crate::i18n::tf!(
                "更新を中止しました。旧版の終了処理が正常に完了しませんでした（終了コード: {code}）。EXE は変更していません。",
                "Update canceled. The previous version did not exit cleanly (exit code: {code}). The EXE is unchanged."
            );
            let _ = fs::remove_file(&paths.next);
            resume_old(&paths, &plan, &old_digest, &notice, relayed)?;
            let _ = fs::remove_file(&paths.old);
            return Err(io::Error::other(notice));
        }
        Err(e) => {
            // On timeout or a failed wait, never start a competing instance.
            let _ = fs::remove_file(&paths.old);
            let _ = fs::remove_file(&paths.next);
            return Err(e);
        }
    }
    if let Err(e) = paths.replace(&paths.next, &old_digest, &plan.digest) {
        // Relaunch only if the original, unmodified executable is still there.
        let notice = crate::i18n::tf!(
            "更新できませんでした。置換候補とバックアップを残しました: {e}\nバックアップ: {}",
            "Update failed. The replacement and backup were kept: {e}\nBackup: {}",
            paths.old.display()
        );
        // Changed or unverifiable inputs are not a safe basis for relaunch.
        if e.kind() != io::ErrorKind::InvalidData {
            resume_old(&paths, &plan, &old_digest, &notice, relayed)?;
        }
        return Err(e);
    }
    match confirm(&paths, &plan) {
        Ok(()) => {
            // The update succeeded even if Windows temporarily locks the backup.
            *relayed = true;
            fs::remove_file(&paths.old).map_err(|e| {
                io::Error::other(crate::i18n::tf!(
                    "更新済み。バックアップを保持しました {}：{e}",
                    "Updated; retained backup {}: {e}",
                    paths.old.display()
                ))
            })
        }
        Err(failure) => {
            paths
                .replace(&paths.old, &plan.digest, &old_digest)
                .map_err(|e| {
                    io::Error::other(crate::i18n::tf!(
                        "起動失敗：{failure}。復元失敗：{e}。バックアップ：{}",
                        "Startup: {failure}; rollback failed: {e}; backup: {}",
                        paths.old.display()
                    ))
                })?;
            let notice = crate::i18n::tf!(
                "新版を起動できなかったため、旧版に戻しました: {failure}",
                "The new version could not start. Restored the previous version: {failure}"
            );
            resume_old(&paths, &plan, &old_digest, &notice, relayed)?;
            Err(io::Error::other(crate::i18n::tf!(
                "以前の SoundKeeper に戻しました：{failure}",
                "Restored previous SoundKeeper executable: {failure}"
            )))
        }
    }
}

// A running executable cannot delete itself. The relaunched app removes only
// its own exact helper, after the original helper HANDLE is signalled.
fn cleanup_after_restart(token: &str) -> io::Result<()> {
    let paths = Paths::new(local_file(&env::current_exe()?)?, token)?;
    let (handle, image) = parent()?;
    ensure(
        image == paths.helper,
        crate::i18n::tr("別の更新補助プロセスです", "Unrelated updater process"),
    )?;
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

#[derive(Debug, PartialEq, Eq)]
enum StartContext {
    Normal,
    Helper,
    Candidate,
    Recovery,
}

const CONTEXT_VARS: [&str; 6] = [PLAN, CLEAN, READY, COMMIT, CLEAN_ACK, RECOVERY_NOTICE];

fn start_context(args: &[OsString], vars: u8) -> Result<StartContext, String> {
    let helper = args.iter().any(|a| a == HELPER);
    let provisional = args.iter().any(|a| a == PROVISIONAL_ARG);
    if vars == 0 && !helper && !provisional {
        return Ok(StartContext::Normal);
    }
    if vars == 1 && args.len() == 1 && helper {
        return Ok(StartContext::Helper);
    }
    if vars == 0b000110 && !helper && !provisional {
        return Err(crate::i18n::tr(
            "仮起動に対応していません。手動で更新してください",
            "Updater does not support provisional activation; install manually",
        )
        .into());
    }
    let count = |flag: &str| {
        args.iter()
            .filter(|arg| arg.as_os_str() == OsStr::new(flag))
            .count()
    };
    let mode = count("--armed") + count("--preview");
    let background = count("--background");
    let candidate_arg = count(PROVISIONAL_ARG);
    if mode == 1 && background <= 1 && args.len() == mode + background + candidate_arg {
        match (vars, candidate_arg) {
            (0b001110, 1) => return Ok(StartContext::Candidate),
            (0b110110, 0) => return Ok(StartContext::Recovery),
            _ => {}
        }
    }
    Err(crate::i18n::tr(
        "更新時の起動条件が無効です",
        "Invalid updater startup context",
    )
    .into())
}

static VALIDATED_READY: Mutex<Option<OwnedHandle>> = Mutex::new(None);

fn prepare_restart(context: StartContext) -> io::Result<()> {
    let token = env::var(CLEAN).map_err(io::Error::other)?;
    let ready = event_name(&env::var(READY).map_err(io::Error::other)?)?;
    let ready = unsafe { owned(OpenEventW(EVENT_MODIFY_STATE, 0, ready.as_ptr()))? };
    let (helper, image) = parent()?;
    let paths = Paths::new(local_file(&env::current_exe()?)?, &token)?;
    ensure(
        image == paths.helper,
        crate::i18n::tr("別の更新補助プロセスです", "Unrelated updater process"),
    )?;
    ensure(
        unsafe { WaitForSingleObject(helper.as_raw_handle(), 0) } == WAIT_TIMEOUT,
        crate::i18n::tr(
            "更新元プロセスが起動していません",
            "Updater parent is not running",
        ),
    )?;

    match context {
        StartContext::Candidate => {
            let name = event_name(&env::var(COMMIT).map_err(io::Error::other)?)?;
            let event = unsafe { owned(OpenEventW(PROCESS_SYNCHRONIZE, 0, name.as_ptr()))? };
            cleanup_after_restart(&token)?;
            *ACTIVATION.lock().unwrap() = Some(Activation {
                event,
                helper,
                deadline: Instant::now() + Duration::from_secs(40),
                outcome: None,
            });
        }
        StartContext::Recovery => {
            let ack = env::var(CLEAN_ACK).map_err(io::Error::other)?;
            let notice = env::var(RECOVERY_NOTICE).map_err(io::Error::other)?;
            ensure(
                !notice.is_empty(),
                crate::i18n::tr(
                    "更新の復旧通知がありません",
                    "Missing updater recovery notice",
                ),
            )?;
            // Open before scheduling cleanup, then signal only once preparation succeeded.
            let name = event_name(&ack)?;
            let ack = unsafe { owned(OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()))? };
            cleanup_after_restart(&token)?;
            if unsafe { SetEvent(ack.as_raw_handle()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            *PENDING_RECOVERY_NOTICE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(notice);
        }
        _ => unreachable!("not an update restart"),
    }
    *VALIDATED_READY.lock().unwrap() = Some(ready);
    VALIDATED_RESTART.store(true, Ordering::Relaxed);
    Ok(())
}

pub fn dispatch(args: &[OsString]) -> Option<Result<(), String>> {
    let vars = CONTEXT_VARS
        .iter()
        .enumerate()
        .fold(0, |mask, (index, name)| {
            mask | (u8::from(env::var_os(name).is_some()) << index)
        });
    let context = match start_context(args, vars) {
        Ok(StartContext::Normal) => return None,
        Ok(context) => context,
        Err(e) => return Some(Err(e)),
    };
    if let Err(e) = crate::update::require_standalone() {
        return Some(Err(e));
    }
    if context == StartContext::Helper {
        let mut handoff = false;
        let mut relayed = false;
        let result = helper(&mut handoff, &mut relayed);
        #[cfg(not(test))]
        if let Err(e) = &result
            && handoff
            && !relayed
        {
            crate::app::warning(&crate::i18n::tf!(
                "SoundKeeper の更新を完了できませんでした。\n{e}",
                "Could not complete the SoundKeeper update.\n{e}"
            ));
        }
        return Some(result.map_err(|e| e.to_string()));
    }
    match prepare_restart(context) {
        Ok(()) => None,
        Err(e) => Some(Err(e.to_string())),
    }
}

pub fn mark_ready() {
    let ready = VALIDATED_READY.lock().unwrap().take();
    if let Some(ready) = ready
        && unsafe { SetEvent(ready.as_raw_handle()) } != 0
        && let Some(notice) = PENDING_RECOVERY_NOTICE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    {
        crate::update::record_recovery_notice(notice);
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
    use std::time::Instant;

    #[test]
    fn restart_context_accepts_only_exact_environment_and_argv() {
        use StartContext::*;
        type ExpectedCases = &'static [(&'static [&'static str], &'static [(u8, StartContext)])];
        let modes: ExpectedCases = &[
            (&[], &[(0, Normal)]),
            (&["--version"], &[(0, Normal)]),
            (&[HELPER], &[(1, Helper)]),
            (&["--armed"], &[(0, Normal), (0b110110, Recovery)]),
            (
                &["--preview", "--background"],
                &[(0, Normal), (0b110110, Recovery)],
            ),
            (
                &["--armed", "--background", PROVISIONAL_ARG],
                &[(0b001110, Candidate)],
            ),
            (&["--armed", "--preview", PROVISIONAL_ARG], &[]),
            (&[PROVISIONAL_ARG], &[]),
        ];
        for (args, accepted) in modes {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            for vars in 0..64 {
                let expected = accepted.iter().find(|(mask, _)| *mask == vars);
                let actual = start_context(&args, vars);
                assert_eq!(
                    actual.ok().as_ref(),
                    expected.map(|(_, value)| value),
                    "{args:?} vars={vars:06b}"
                );
            }
        }
    }

    #[test]
    fn booth_install_keeps_its_own_name() {
        let token = nonce().unwrap();
        for name in ["GameVolumeKeeper.exe", "GAMEVOLUMEKEEPER.EXE"] {
            let target = PathBuf::from(name);
            let paths = Paths::new(target.clone(), &token).unwrap();
            assert_eq!(paths.target, target);
        }
    }

    #[test]
    fn reject_unrelated_images_and_untrusted_inputs() {
        let token = nonce().unwrap();
        for bad in [
            "GameVolumeKeeper.exe:ads",
            "GameVolumeKeeper.exe.bak",
            "GameVolumeKeeper-Private.exe",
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

    #[test]
    fn blocked_replacement_rechecks_target_and_source() {
        for (rollback, change_source) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let dir = temp();
            let target = dir.join("GameVolumeKeeper-Rust.exe");
            fs::write(&target, b"current").unwrap();
            let paths = Paths::new(local_file(&target).unwrap(), &nonce().unwrap()).unwrap();
            let from = if rollback { &paths.old } else { &paths.next };
            fs::write(from, b"incoming").unwrap();
            let current = hash_file(&target).unwrap();
            let incoming = hash_file(from).unwrap();
            let mut attempts = 0;
            let result = paths.replace_with(from, &current, &incoming, |source, target| {
                attempts += 1;
                if attempts == 1 {
                    fs::write(if change_source { source } else { target }, b"third party")?;
                    return Err(io::Error::from_raw_os_error(32));
                }
                fs::rename(source, target)
            });
            let actual = (
                result.is_err(),
                attempts,
                fs::read(&target).unwrap(),
                fs::read(from).ok(),
            );
            fs::remove_file(&target).unwrap();
            if from.exists() {
                fs::remove_file(from).unwrap();
            }
            fs::remove_dir(dir).unwrap();
            assert_eq!(
                actual,
                (
                    true,
                    1,
                    if change_source {
                        b"current".to_vec()
                    } else {
                        b"third party".to_vec()
                    },
                    Some(if change_source {
                        b"third party".to_vec()
                    } else {
                        b"incoming".to_vec()
                    })
                )
            );
        }
    }

    fn temp() -> PathBuf {
        let dir = env::temp_dir().join(format!("gvk-update-test-{}", nonce().unwrap()));
        fs::create_dir(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn rejects_restart_from_legacy_helper_before_ready() {
        let dir = temp();
        let target = dir.join("GameVolumeKeeper-Rust.exe");
        let token = nonce().unwrap();
        let paths = Paths::new(target.clone(), &token).unwrap();
        let source = env::current_exe().unwrap();
        fs::copy(&source, &target).unwrap();
        fs::copy(&source, &paths.helper).unwrap();
        let mut helper = command(&paths.helper);
        helper
            .env("GVK_RUST_TEST_ROOT", &dir)
            .env("GVK_RUST_TEST_LEGACY_HELPER", &token);
        assert!(helper.status().unwrap().success());

        // The actual test parent is not the nonce-bound helper image.
        // A real READY event alone must not allow a failed legacy handoff
        // to continue as a normal armed launch.
        let ready = nonce().unwrap();
        let ready_event = event(&ready).unwrap();
        assert!(
            command(&target)
                .env("GVK_RUST_TEST_ROOT", &dir)
                .env("GVK_RUST_TEST_LEGACY_RESTART", "1")
                .env(CLEAN, &token)
                .env(READY, &ready)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            unsafe { WaitForSingleObject(ready_event.as_raw_handle(), 0) },
            WAIT_TIMEOUT
        );
        fs::remove_dir_all(dir).unwrap();
    }

    // Fixture entry point; this is invoked only from the temporary test copy.
    fn publish_fixture_done(dir: &Path, result: &str) {
        let staged = dir.join("done.pending");
        write_new(&staged, &mut result.as_bytes()).unwrap();
        fs::rename(staged, dir.join("done")).unwrap();
    }

    #[test]
    #[ignore = "child entry point for isolated updater tests"]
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
        if let Ok(token) = env::var("GVK_RUST_TEST_LEGACY_HELPER") {
            let ready = nonce().unwrap();
            let event = event(&ready).unwrap();
            let mut cmd = command(&dir.join("GameVolumeKeeper-Rust.exe"));
            cmd.env_remove("GVK_RUST_TEST_LEGACY_HELPER")
                .env("GVK_RUST_TEST_LEGACY_RESTART", "1")
                .env(CLEAN, token)
                .env(READY, ready);
            assert!(cmd.status().unwrap().success());
            assert_eq!(
                unsafe { WaitForSingleObject(event.as_raw_handle(), 0) },
                WAIT_TIMEOUT
            );
            return;
        }
        if env::var_os("GVK_RUST_TEST_LEGACY_RESTART").is_some() {
            assert!(
                dispatch(&["--armed".into()])
                    .unwrap()
                    .unwrap_err()
                    .contains("仮起動に対応していません")
            );
            assert!(!is_validated_restart());
            assert!(!is_provisional());
            mark_ready(); // Even an accidental call cannot acknowledge a rejected launch.
            return;
        }
        if let Ok(code) = env::var("GVK_RUST_TEST_STARTUP_EXIT") {
            if env::var_os("GVK_RUST_TEST_STARTUP_SIGNALS").is_some() {
                signal(&env::var(READY).unwrap()).unwrap();
            }
            process::exit(code.parse().unwrap());
        }
        if env::var_os(PLAN).is_some() {
            if env::var_os("GVK_RUST_TEST_RECOVERY_EXIT").is_some() {
                // Invoke helper directly so we can verify the production
                // fallback warning remains enabled after the recovery dies.
                let mut handoff = false;
                let mut relayed = false;
                let err = helper(&mut handoff, &mut relayed).unwrap_err().to_string();
                assert!(handoff && !relayed, "{err}");
                assert!(
                    err.contains("起動確認：応答前にプロセスが終了しました"),
                    "{err}"
                );
                fs::write(dir.join("helper-verified"), []).unwrap();
                publish_fixture_done(&dir, "recovery exited before ready");
                return;
            }
            let result = dispatch(&[HELPER.into()]).unwrap();
            if env::var_os("GVK_RUST_TEST_DELAY_EXIT").is_some() {
                assert!(result.unwrap_err().contains("更新終了要求がタイムアウト"));
                process::exit(1);
            }
            if env::var_os("GVK_RUST_TEST_LATE_ACK").is_some() {
                if let Err(e) = result {
                    assert!(e.contains("終了を許可しませんでした"), "{e}");
                    publish_fixture_done(&dir, "unchanged");
                }
                return;
            }
            if env::var_os("GVK_RUST_TEST_DIRTY_EXIT").is_some() {
                assert!(result.unwrap_err().contains("終了コード: 17"));
            } else if env::var_os("GVK_RUST_TEST_FAIL").is_some() {
                assert!(
                    result
                        .unwrap_err()
                        .starts_with("以前の SoundKeeper に戻しました：")
                );
            } else {
                result.unwrap();
            }
            fs::write(dir.join("helper-verified"), []).unwrap();
        } else if env::var_os("GVK_RUST_TEST_COMPETITOR").is_some() {
            // Even a nonce matching the active reservation's parent does not
            // authenticate a restart from the wrong parent process.
            assert!(dispatch(&[]).is_none());
            assert!(competing_launch().unwrap());
        } else if env::var_os(CLEAN).is_some() {
            let restart_args: Vec<OsString> = env::var("GVK_RUST_TEST_RESTART_ARGS")
                .unwrap()
                .split_ascii_whitespace()
                .map(OsString::from)
                .collect();
            let candidate = env::var_os(CLEAN_ACK).is_none();
            let armed_background = env::var_os("GVK_RUST_TEST_DIRTY_EXIT").is_some();
            crate::app::assert_restart_flags(
                &restart_args,
                armed_background,
                armed_background,
                candidate,
            );
            assert!(dispatch(&restart_args).is_none());
            assert!(!competing_launch().unwrap());
            assert!(env::var_os(READY).is_some());
            let updated = env::var_os(CLEAN_ACK).is_none();
            assert!(crate::update::take_recovery_notice().is_none());
            if updated && env::var_os("GVK_RUST_TEST_FAIL").is_some() {
                return;
            }
            if !updated && env::var_os("GVK_RUST_TEST_RECOVERY_EXIT").is_some() {
                // Dispatch already sent CLEAN_ACK, but the UI has not signalled READY.
                assert!(PENDING_RECOVERY_NOTICE.lock().unwrap().is_some());
                process::exit(23);
            }
            mark_ready();
            if updated {
                assert!(is_provisional());
                let started = Instant::now();
                while !activation_status().unwrap() {
                    assert!(started.elapsed() < Duration::from_secs(10));
                    thread::sleep(PAUSE);
                }
            }
            let notice = crate::update::take_recovery_notice();
            if updated {
                assert!(notice.is_none());
            } else if env::var_os("GVK_RUST_TEST_DIRTY_EXIT").is_some() {
                assert!(notice.unwrap().contains("終了コード: 17"));
            } else {
                assert!(notice.unwrap().contains("旧版に戻しました"));
            }
            let paths = Paths::new(exe, &env::var(CLEAN).unwrap()).unwrap();
            let started = Instant::now();
            while paths.helper.exists() && started.elapsed() < Duration::from_secs(15) {
                thread::sleep(PAUSE);
            }
            assert!(!paths.helper.exists() && !paths.old.exists() && !paths.next.exists());
            publish_fixture_done(&dir, if updated { "new" } else { "old" });
        } else {
            let mut bytes = fs::read(&exe).unwrap();
            bytes.extend_from_slice(b"fixture-payload");
            let mut pending = install(
                &bytes,
                &format!("{:x}", Sha256::digest(&bytes)),
                env::var_os("GVK_RUST_TEST_DIRTY_EXIT").is_some(),
                env::var_os("GVK_RUST_TEST_DIRTY_EXIT").is_some(),
            )
            .unwrap();
            if env::var_os("GVK_RUST_TEST_DELAY_EXIT").is_some() {
                assert_eq!(pending.child.wait().unwrap().code(), Some(1));
                assert!(pending.request().is_err());
                assert!(!competing_launch().unwrap());
                publish_fixture_done(&dir, "remained running");
                return;
            }
            assert!(competing_launch().unwrap());
            let mut competing = command(&exe);
            competing.env("GVK_RUST_TEST_COMPETITOR", "1");
            assert!(competing.status().unwrap().success());
            if env::var_os("GVK_RUST_TEST_LATE_ACK").is_some() {
                // The outer test must acquire a handle to this exact helper
                // before releasing the deliberately delayed acknowledgement.
                fs::write(
                    dir.join("helper-identity"),
                    format!(
                        "{} {}",
                        pending.child.id(),
                        created(pending.child.as_raw_handle()).unwrap()
                    ),
                )
                .unwrap();
                assert_eq!(
                    pending.request().unwrap_err().kind(),
                    io::ErrorKind::TimedOut
                );
                return; // Clean normal exit, without authorizing the update.
            }
            pending.request().unwrap();
            if env::var_os("GVK_RUST_TEST_DIRTY_EXIT").is_some() {
                process::exit(17);
            }
        }
    }

    #[test]
    #[ignore = "spawns isolated test executables in fresh temporary directories"]
    fn late_ack_does_not_replace_on_normal_exit() {
        let dir = temp();
        let target = dir.join("game-volume-keeper-rust.exe");
        fs::copy(env::current_exe().unwrap(), &target).unwrap();
        let old = hash_file(&target).unwrap();
        assert!(
            command(&target)
                .env("GVK_RUST_TEST_ROOT", &dir)
                .env("GVK_RUST_TEST_LATE_ACK", &dir)
                .status()
                .unwrap()
                .success()
        );
        let identity = fs::read_to_string(dir.join("helper-identity")).unwrap();
        let (pid, birth) = identity.split_once(' ').unwrap();
        let helper = owned(unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid.parse().unwrap(),
            )
        })
        .unwrap();
        assert_eq!(
            created(helper.as_raw_handle()).unwrap(),
            birth.parse::<u64>().unwrap()
        );
        fs::write(dir.join("ack-release"), []).unwrap();
        assert_eq!(wait_for_exit(helper.as_raw_handle(), 15000).unwrap(), 0);
        assert_eq!(fs::read_to_string(dir.join("done")).unwrap(), "unchanged");
        assert_eq!(hash_file(&target).unwrap(), old);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "spawns isolated test executables in fresh temporary directories"]
    fn expired_ui_update_does_not_quit_or_replace_executable() {
        let dir = temp();
        let target = dir.join("game-volume-keeper-rust.exe");
        fs::copy(env::current_exe().unwrap(), &target).unwrap();
        let old = hash_file(&target).unwrap();
        let mut cmd = command(&target);
        assert!(
            cmd.env("GVK_RUST_TEST_ROOT", &dir)
                .env("GVK_RUST_TEST_DELAY_EXIT", "1")
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            fs::read_to_string(dir.join("done")).unwrap(),
            "remained running"
        );
        assert_eq!(hash_file(&target).unwrap(), old);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn provisional_activation_is_terminal_and_commit_wins_helper_exit() {
        for (timed_out, commit_first) in [(true, false), (false, false), (false, true)] {
            let token = nonce().unwrap();
            let helper_token = nonce().unwrap();
            let mut gate = Activation {
                event: event(&token).unwrap(),
                helper: event(&helper_token).unwrap(),
                deadline: Instant::now() + Duration::from_secs(10),
                outcome: None,
            };
            assert!(!gate.poll().unwrap()); // READY alone never grants control.
            if timed_out {
                gate.deadline = Instant::now();
            } else {
                if commit_first {
                    signal(&token).unwrap();
                }
                signal(&helper_token).unwrap();
            }
            assert_eq!(gate.poll().ok(), commit_first.then_some(true));
            signal(&token).unwrap(); // A late COMMIT cannot reverse an observed failure.
            assert_eq!(gate.poll().ok(), commit_first.then_some(true));
        }
    }

    #[test]
    fn startup_accepts_only_clean_exit_after_ready() {
        let dir = temp();
        let target = dir.join("game-volume-keeper-rust.exe");
        fs::copy(env::current_exe().unwrap(), &target).unwrap();
        for (signals, code, expected_error) in [
            (true, 0, None),
            (true, 23, Some("終了コード: 23")),
            (false, 0, Some("応答前にプロセスが終了")),
        ] {
            let token = nonce().unwrap();
            let ready = event(&token).unwrap();
            let mut cmd = command(&target);
            cmd.env("GVK_RUST_TEST_ROOT", &dir)
                .env("GVK_RUST_TEST_STARTUP_EXIT", code.to_string())
                .env(READY, token);
            if signals {
                cmd.env("GVK_RUST_TEST_STARTUP_SIGNALS", "1");
            } else {
                cmd.env_remove("GVK_RUST_TEST_STARTUP_SIGNALS");
            }
            let mut child = cmd.spawn().unwrap();
            let result = await_startup(&child, &ready);
            assert_eq!(child.wait().unwrap().code(), Some(code));
            if let Some(message) = expected_error {
                assert!(result.unwrap_err().to_string().contains(message));
            } else {
                result.unwrap();
            }
        }
        fs::remove_file(target).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn waiting_on_live_original_does_not_report_an_exit_code() {
        let live = unsafe { GetCurrentProcess() };
        assert_eq!(
            wait_for_exit(live, 0).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    #[ignore = "spawns isolated test executables in fresh temporary directories"]
    fn isolated_update_and_rollback() {
        for image in ["game-volume-keeper-rust.exe", "GameVolumeKeeper.exe"] {
            isolated_update_and_rollback_for(image);
        }
    }

    fn isolated_update_and_rollback_for(image: &str) {
        for (failure, dirty_exit, recovery_exit) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (true, false, true),
        ] {
            let dir = temp();
            let target = dir.join(image);
            fs::copy(env::current_exe().unwrap(), &target).unwrap();
            let old = hash_file(&target).unwrap();
            let mut cmd = command(&target);
            cmd.env("GVK_RUST_TEST_ROOT", &dir)
                .env_remove("GVK_RUST_TEST_FAIL")
                .env_remove("GVK_RUST_TEST_DIRTY_EXIT")
                .env_remove("GVK_RUST_TEST_RECOVERY_EXIT");
            if failure {
                cmd.env("GVK_RUST_TEST_FAIL", "1");
            }
            if dirty_exit {
                cmd.env("GVK_RUST_TEST_DIRTY_EXIT", "1");
            }
            if recovery_exit {
                cmd.env("GVK_RUST_TEST_RECOVERY_EXIT", "1");
            }
            assert_eq!(
                cmd.status().unwrap().code(),
                Some(if dirty_exit { 17 } else { 0 })
            );
            let done = dir.join("done");
            let started = Instant::now();
            while !done.exists() && started.elapsed() < Duration::from_secs(25) {
                thread::sleep(PAUSE);
            }
            assert_eq!(
                fs::read_to_string(&done).unwrap(),
                if recovery_exit {
                    "recovery exited before ready"
                } else if failure || dirty_exit {
                    "old"
                } else {
                    "new"
                }
            );
            assert_eq!(hash_file(&target).unwrap() == old, failure || dirty_exit);
            fs::remove_file(dir.join("helper-verified"))
                .expect("updater helper must complete its fixture assertions");
            fs::remove_file(done).unwrap();
            if recovery_exit {
                // The child deliberately died before it could remove the exact
                // helper file. The fixture may remove it once the helper exits.
                for entry in fs::read_dir(&dir).unwrap() {
                    let p = entry.unwrap().path();
                    if p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .ends_with(".helper.exe")
                    {
                        for _ in 0..20 {
                            if fs::remove_file(&p).is_ok() {
                                break;
                            }
                            thread::sleep(PAUSE);
                        }
                    }
                }
            }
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
