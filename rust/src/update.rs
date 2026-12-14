use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::{update_download, update_install};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    Current,
    Available(String),
    Installing,
    Error(String),
}

#[derive(Default)]
struct State {
    status: Status,
    candidate: Option<update_download::Release>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static EXIT_PENDING: AtomicBool = AtomicBool::new(false);

fn state() -> MutexGuard<'static, State> {
    STATE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|err| err.into_inner())
}

pub fn status() -> Status {
    state().status.clone()
}

pub fn check_async() {
    {
        let mut s = state();
        if matches!(s.status, Status::Checking | Status::Installing) {
            return;
        }
        s.status = Status::Checking;
        s.candidate = None;
    }
    if let Err(err) = std::thread::Builder::new()
        .name("gvk-rust-update-check".into())
        .spawn(|| {
            let result = update_download::check();
            let mut s = state();
            match result {
                Ok(Some(release)) => {
                    s.status = Status::Available(release.version().into());
                    s.candidate = Some(release);
                }
                Ok(None) => s.status = Status::Current,
                Err(err) => s.status = Status::Error(err),
            }
        })
    {
        state().status = Status::Error(err.to_string());
    }
}

// A UI action, not the startup poll, is the only caller allowed to apply an update.
pub fn install_async(armed: bool, background: bool) {
    let release = {
        let mut s = state();
        if !matches!(s.status, Status::Available(_)) {
            return;
        }
        let Some(release) = s.candidate.clone() else {
            return;
        };
        s.status = Status::Installing;
        release
    };
    if let Err(err) = std::thread::Builder::new()
        .name("gvk-rust-update-install".into())
        .spawn(move || {
            let result = update_download::download(&release).and_then(|(exe, digest)| {
                update_install::install(&exe, &digest, armed, background)
            });
            match result {
                Ok(()) => EXIT_PENDING.store(true, Ordering::Release),
                Err(err) => {
                    state().status = Status::Error(format!(
                        "{} ({} bytes): {err}",
                        release.tag(),
                        release.size()
                    ))
                }
            }
        })
    {
        state().status = Status::Error(err.to_string());
    }
}

pub fn take_exit_request() -> bool {
    EXIT_PENDING.swap(false, Ordering::AcqRel)
}
