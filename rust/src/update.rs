use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::{update_download, update_install};
use windows_sys::Win32::{
    Foundation::APPMODEL_ERROR_NO_PACKAGE, Storage::Packaging::Appx::GetCurrentPackageFullName,
};

fn standalone(result: u32) -> bool {
    // 未パッケージと確認できた場合に限り自己更新を許可する。
    result == APPMODEL_ERROR_NO_PACKAGE
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_PACKAGE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn is_packaged_msix() -> bool {
    #[cfg(test)]
    if let Some(packaged) = TEST_PACKAGE.get() {
        return packaged;
    }

    static PACKAGED: OnceLock<bool> = OnceLock::new();
    *PACKAGED.get_or_init(|| {
        let mut len = 0;
        !standalone(unsafe { GetCurrentPackageFullName(&mut len, std::ptr::null_mut()) })
    })
}

pub fn store_label() -> &'static str {
    crate::i18n::tr("Microsoft Store で管理", "Managed by Microsoft Store")
}

pub fn require_standalone() -> Result<(), String> {
    if is_packaged_msix() {
        Err(store_label().into())
    } else {
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Store,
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
    if is_packaged_msix() {
        Status::Store
    } else {
        state().status.clone()
    }
}

pub fn check_async() {
    if is_packaged_msix() {
        return;
    }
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
    if is_packaged_msix() {
        return None;
    }
    let s = state();
    matches!(s.status, Status::Available(_))
        .then(|| s.offer.clone())
        .flatten()
}

// A UI action, not the startup poll, is the only caller allowed to apply an update.
pub(crate) fn install_async(offer: &Offer, armed: bool, background: bool) {
    if is_packaged_msix() {
        return;
    }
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
                    state().status = Status::Error(crate::i18n::tf!(
                        "{0}（{1} バイト）：{err}",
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
            state().status = Status::Error(crate::i18n::tf!(
                "アプリを閉じずに更新を中止しました：{err}",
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
    fn only_unpacked_processes_can_self_update() {
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS,
        };
        assert!(standalone(APPMODEL_ERROR_NO_PACKAGE));
        for code in [
            ERROR_INSUFFICIENT_BUFFER,
            ERROR_SUCCESS,
            ERROR_ACCESS_DENIED,
        ] {
            assert!(!standalone(code));
        }
    }

    #[test]
    fn packaged_process_cannot_check_or_stage_updates() {
        TEST_PACKAGE.set(Some(true));
        check_async();
        assert_eq!(status(), Status::Store);
        assert!(offer().is_none());
        assert_eq!(update_download::check().unwrap_err(), store_label());
        assert!(
            matches!(update_install::install(&[], "", false, false), Err(e) if e == store_label())
        );
        TEST_PACKAGE.set(Some(false));
        assert!(require_standalone().is_ok());
        assert_eq!(status(), Status::Idle);
    }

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
