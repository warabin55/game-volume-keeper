use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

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
    offer: Option<Offer>,
}

#[derive(Clone)]
pub(crate) struct Offer {
    version: String,
    identity: Arc<()>,
}

impl Offer {
    pub(crate) fn new(version: &str) -> Self {
        Self {
            version: version.into(),
            identity: Arc::new(()),
        }
    }

    pub(crate) fn version(&self) -> &str {
        &self.version
    }
}

impl State {
    fn matches_offer(&self, offer: &Offer) -> bool {
        self.offer
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(&current.identity, &offer.identity))
    }
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static EXIT_PENDING: Mutex<Option<update_install::PendingExit>> = Mutex::new(None);
// A recovery notice is independent of the next background release check.
static RECOVERY_NOTICE: Mutex<Option<String>> = Mutex::new(None);

pub fn record_recovery_notice(notice: String) {
    *RECOVERY_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(notice);
}

pub fn take_recovery_notice() -> Option<String> {
    RECOVERY_NOTICE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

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
        s.offer = None;
    }
    if let Err(err) = std::thread::Builder::new()
        .name("gvk-rust-update-check".into())
        .spawn(|| {
            let result = update_download::check();
            let mut s = state();
            match result {
                Ok(Some(release)) => {
                    s.status = Status::Available(release.version().into());
                    s.offer = Some(Offer::new(release.version()));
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

pub(crate) fn offer() -> Option<Offer> {
    let s = state();
    matches!(s.status, Status::Available(_))
        .then(|| s.offer.clone())
        .flatten()
}

// A UI action, not the startup poll, is the only caller allowed to apply an update.
pub(crate) fn install_async(offer: &Offer, armed: bool, background: bool) {
    let release = {
        let mut s = state();
        if !matches!(s.status, Status::Available(_)) || !s.matches_offer(offer) {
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
                Ok(pending) => {
                    *EXIT_PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(pending)
                }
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
    let pending = EXIT_PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    match pending.map(update_install::PendingExit::request) {
        Some(Ok(())) => true,
        Some(Err(err)) => {
            state().status = Status::Error(format!(
                "Update cancelled without closing the application: {err}"
            ));
            false
        }
        None => false,
    }
}

#[cfg(test)]
mod offer_tests {
    use super::*;

    #[test]
    fn same_version_republication_invalidates_prompt() {
        let mut state = State {
            offer: Some(Offer::new("1.0.0")),
            ..Default::default()
        };
        let accepted = state.offer.clone().unwrap();
        assert!(state.matches_offer(&accepted));
        state.offer = Some(Offer::new("1.0.0"));
        assert!(!state.matches_offer(&accepted));
    }
}
