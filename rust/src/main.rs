#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod accessibility;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod branding;
#[cfg(windows)]
mod capture;
mod config;
#[cfg(windows)]
mod dialogs;
mod dsp;
#[cfg(windows)]
mod engine;
#[cfg(windows)]
mod preview;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod update;
#[cfg(windows)]
mod update_download;
#[cfg(windows)]
mod update_install;
#[cfg(windows)]
mod view_mailbox;

#[cfg(windows)]
mod app {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::ptr::null_mut;
    use std::sync::mpsc;
    use std::time::Duration;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::PCWSTR;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};

    use crate::{audio, config, engine, ui, update_install};

    const RUST_SINGLETON: &str = r"Local\GameVolumeKeeperRust.singleton";
    const MIXER_SINGLETON: &str = r"Local\trayhost.game-volume-keeper.singleton";

    struct Instance(HANDLE);

    impl Instance {
        fn acquire(name: &str) -> Result<Option<Self>, String> {
            let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let raw = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }
                .map_err(|e| format!("Could not create instance lock ({name}): {e}"))?;
            let lock = Self(raw);
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                return Ok(None);
            }
            Ok(Some(lock))
        }
    }

    impl Drop for Instance {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct LaunchFlags {
        mode: Option<bool>,
        background: bool,
        watchdog: bool,
        provisional: bool,
    }

    fn first_run_startup_offer(
        interactive_control: bool,
        restart: bool,
        config_missing: bool,
        registration_missing: impl FnOnce() -> bool,
    ) -> bool {
        interactive_control && !restart && config_missing && registration_missing()
    }

    fn launch_flags(args: &[OsString]) -> Result<LaunchFlags, String> {
        let watchdog = args.len() == 1 && args[0] == "--watchdog";
        let mut flags = LaunchFlags {
            mode: None,
            background: watchdog,
            watchdog,
            provisional: false,
        };
        for arg in args {
            match arg.to_str() {
                Some("--armed") if flags.mode.is_none() => flags.mode = Some(true),
                Some("--preview") if flags.mode.is_none() => flags.mode = Some(false),
                Some("--background") if !flags.background => flags.background = true,
                Some("--watchdog") if watchdog => {}
                Some(update_install::PROVISIONAL_ARG) if !flags.provisional => flags.provisional = true,
                _ => return Err("Usage: game-volume-keeper-rust [--armed | --preview] [--background] | --probe | --version | --import-python PATH".into()),
            }
        }
        if flags.provisional && (flags.mode.is_none() || flags.watchdog) {
            return Err("Provisional update requires an explicit restart mode".into());
        }
        Ok(flags)
    }

    #[cfg(test)]
    pub(super) fn assert_restart_flags(
        args: &[OsString],
        armed: bool,
        background: bool,
        provisional: bool,
    ) {
        let expected = LaunchFlags {
            mode: Some(armed),
            background,
            watchdog: false,
            provisional,
        };
        assert_eq!(launch_flags(args).unwrap(), expected);
    }

    pub(super) fn warning(message: &str) {
        let body: Vec<u16> = message.encode_utf16().chain([0]).collect();
        let title: Vec<u16> = "GameVolumeKeeper Rust".encode_utf16().chain([0]).collect();
        unsafe {
            MessageBoxW(
                null_mut(),
                body.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONWARNING,
            )
        };
    }

    fn existing_instance(armed: bool, flags: &LaunchFlags) -> Result<(), String> {
        // The mutex is created before the main window. Give a starting instance
        // time to publish its mode rather than reporting a successful handoff early.
        let mode = (0..=20).find_map(|attempt| {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(50));
            }
            ui::existing_window_armed()
        });
        if mode == Some(armed) && (flags.background || ui::signal_existing_window()) {
            return Ok(());
        }
        let reason = match mode {
            Some(false) if armed => {
                "GameVolumeKeeper Rust はプレビューで起動中です。終了してから、ミキサー操作を有効にして起動してください。"
            }
            Some(true) if !armed => {
                "GameVolumeKeeper Rust はミキサーを制御中です。プレビューで開くには、現在のアプリを先に終了してください。"
            }
            _ => {
                "起動中の GameVolumeKeeper Rust を確認できませんでした。少し待ってから、もう一度起動してください。"
            }
        };
        Err(reason.into())
    }

    fn check_import_reservation(reserved: std::io::Result<bool>) -> Result<(), String> {
        if reserved.map_err(|e| e.to_string())? {
            return Err("GameVolumeKeeper Rust is updating. Try importing Python settings again after the update finishes.".into());
        }
        Ok(())
    }

    fn probe_report(
        sessions: &[audio::AudioSession],
        catalog: Option<&std::collections::HashSet<String>>,
        covered: &std::collections::HashSet<String>,
    ) -> Result<String, String> {
        let active = sessions.iter().filter(|s| s.active).count();
        let exact = sessions.iter().filter(|s| s.can_control()).count();
        let counts = format!(
            "{} sessions, {active} active, {exact} with exact control IDs",
            sessions.len()
        );
        let Some(catalog) = catalog else {
            return Err(format!(
                "WASAPI scan unverifiable; active endpoint catalog incomplete; observed {counts}"
            ));
        };
        let missing = catalog.difference(covered).count();
        if missing != 0 {
            return Err(format!(
                "WASAPI scan incomplete; {missing} of {} active endpoints not fully scanned; observed {counts}",
                catalog.len()
            ));
        }
        if sessions.is_empty() {
            Ok("WASAPI OK; no application sessions found".into())
        } else {
            Ok(format!("WASAPI OK; {counts}"))
        }
    }

    pub fn launch(args: &[OsString]) -> Result<(), String> {
        if let Some(result) = update_install::dispatch(args) {
            return result;
        }
        if args.len() == 1 && args[0] == "--version" {
            println!("GameVolumeKeeper Rust {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        if super::is_probe(args) {
            let mut backend = audio::AudioBackend::new()?;
            let (sessions, covered) = backend.scan_with_coverage()?;
            let catalog = backend.authoritative_active_endpoint_ids();
            println!("{}", probe_report(&sessions, catalog.as_ref(), &covered)?);
            return Ok(());
        }
        if args.len() == 2 && args[0] == "--import-python" {
            check_import_reservation(update_install::competing_launch())?;
            // Do not let a running preview or controller keep stale settings in
            // memory and then replace the just-imported file on its next save.
            let _lock = Instance::acquire(RUST_SINGLETON)?
                .ok_or("Close GameVolumeKeeper Rust before importing Python settings")?;
            check_import_reservation(update_install::competing_launch())?;
            let path = config::default_path();
            let _settings_lock = config::lock_directory(&path)?;
            return config::import_python(&PathBuf::from(&args[1]), &path);
        }
        if update_install::competing_launch().map_err(|e| e.to_string())? {
            return Ok(());
        }
        let flags = launch_flags(args)?;
        if flags.provisional != update_install::is_provisional() {
            return Err("Invalid provisional update restart".into());
        }
        let mut interactive_exit = false;
        let mut suppress_exit_warning = false;
        let result = launch_ui(
            args,
            &flags,
            &mut interactive_exit,
            &mut suppress_exit_warning,
        );
        if let Err(reason) = &result
            && should_warn(
                flags.background,
                interactive_exit,
                suppress_exit_warning,
                update_install::is_validated_restart(),
            )
        {
            warning(&format!("GameVolumeKeeper Rust: {reason}"));
        }
        result
    }

    fn should_warn(
        background: bool,
        interactive_exit: bool,
        suppressed: bool,
        updater_restart: bool,
    ) -> bool {
        !suppressed && (interactive_exit || (!background && !updater_restart))
    }

    fn launch_ui(
        args: &[OsString],
        flags: &LaunchFlags,
        interactive_exit: &mut bool,
        suppress_exit_warning: &mut bool,
    ) -> Result<(), String> {
        if flags.watchdog && !crate::startup::enabled()? {
            return Ok(());
        }
        let armed = flags.watchdog
            || flags
                .mode
                .unwrap_or_else(|| args.is_empty() && crate::startup::enabled().unwrap_or(false));
        let background = flags.background;
        let _lock = match Instance::acquire(RUST_SINGLETON)? {
            Some(lock) => lock,
            None if flags.provisional => return Err("Another Rust instance already exists".into()),
            None => return existing_instance(armed, flags),
        };
        if update_install::competing_launch().map_err(|e| e.to_string())? {
            return Ok(());
        }
        // The Python tray uses this same mutex. Neither binary can take over or
        // auto-restore a mixer session while its counterpart owns the mutex.
        let _mix_lock = if armed {
            Some(
                Instance::acquire(MIXER_SINGLETON)?
                    .ok_or("Another GameVolumeKeeper instance already controls the mixer")?,
            )
        } else {
            None
        };
        let path = config::default_path();
        let _settings_lock = config::lock_directory(&path)?;
        let offer_startup_default = first_run_startup_offer(
            armed && !background,
            flags.provisional || update_install::is_validated_restart(),
            matches!(path.try_exists(), Ok(false)),
            crate::startup::no_registration,
        );
        let (command_tx, command_rx) = mpsc::channel();
        let (view_tx, view_rx) = crate::view_mailbox::mailbox();
        let (finished_tx, finished_rx) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("gvk-rust-wasapi".into())
            .spawn(move || {
                let result = engine::run(path, armed, command_rx, view_tx);
                let _ = finished_tx.send(());
                result
            })
            .map_err(|e| e.to_string())?;
        let result = ui::run(
            view_rx,
            command_tx.clone(),
            finished_rx,
            ui::LaunchUi {
                background,
                armed,
                offer_startup_default,
            },
            interactive_exit,
            suppress_exit_warning,
        );
        let _ = command_tx.send(engine::Command::Shutdown);
        let worker_result = worker
            .join()
            .map_err(|_| "Audio worker panicked".to_string())?;
        combine_exit_results(result, worker_result)
    }

    fn combine_exit_results(
        ui: Result<(), String>,
        worker: Result<(), String>,
    ) -> Result<(), String> {
        match (ui, worker) {
            (Err(ui), Err(worker)) => Err(format!("{worker}\nUI: {ui}")),
            (ui, worker) => ui.and(worker),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn probe_distinguishes_complete_partial_and_unverifiable_scans() {
            use std::collections::HashSet;
            let empty = HashSet::new();
            let first = HashSet::from(["one".into()]);
            let both = HashSet::from(["one".into(), "two".into()]);
            assert_eq!(
                probe_report(&[], Some(&both), &both).unwrap(),
                "WASAPI OK; no application sessions found"
            );
            assert!(
                probe_report(&[], Some(&both), &first)
                    .unwrap_err()
                    .contains("1 of 2")
            );
            assert!(
                probe_report(&[], Some(&both), &empty)
                    .unwrap_err()
                    .contains("2 of 2")
            );
            assert!(
                probe_report(&[], None, &empty)
                    .unwrap_err()
                    .contains("unverifiable")
            );
        }

        #[test]
        fn probe_counts_exact_control_ids_not_only_session_ids() {
            let endpoint = std::collections::HashSet::from(["one".into()]);
            let row = |instance_id: &str| audio::AudioSession {
                key: instance_id.into(),
                pid: 42,
                exe_path: "game.exe".into(),
                display_name: "game".into(),
                device_id: "one".into(),
                device_name: "one".into(),
                session_id: "session".into(),
                instance_id: instance_id.into(),
                volume: 1.,
                muted: false,
                active: true,
            };
            assert_eq!(
                probe_report(&[row("instance"), row("")], Some(&endpoint), &endpoint).unwrap(),
                "WASAPI OK; 2 sessions, 2 active, 1 with exact control IDs"
            );
        }

        #[test]
        fn warning_respects_interactive_exit_and_noninteractive_handoffs() {
            assert!(should_warn(true, true, false, false));
            assert!(!should_warn(true, false, false, false));
            assert!(should_warn(false, false, false, false));
            assert!(!should_warn(false, true, true, false));
            assert!(should_warn(true, true, false, true));
            assert!(!should_warn(false, false, false, true));
            assert!(!should_warn(true, false, false, true));
        }

        #[test]
        fn worker_failure_retains_cause_before_ui_context() {
            let ui = || Err("Audio worker disconnected".to_string());
            let worker = || Err("Unable to read settings".to_string());
            assert_eq!(
                combine_exit_results(ui(), worker()).unwrap_err(),
                "Unable to read settings\nUI: Audio worker disconnected"
            );
            assert_eq!(combine_exit_results(ui(), Ok(())), ui());
            assert_eq!(combine_exit_results(Ok(()), worker()), worker());
            assert_eq!(combine_exit_results(Ok(()), Ok(())), Ok(()));
        }

        #[test]
        fn import_during_update_reports_failure() {
            assert!(
                check_import_reservation(Ok(true))
                    .unwrap_err()
                    .contains("is updating")
            );
            assert_eq!(check_import_reservation(Ok(false)), Ok(()));
            assert_eq!(
                check_import_reservation(Err(std::io::Error::other("event check failed"))),
                Err("event check failed".into())
            );
        }

        #[test]
        fn startup_offer_requires_a_new_interactive_controller_without_registration() {
            assert!(first_run_startup_offer(true, false, true, || true));
            assert!(!first_run_startup_offer(true, false, true, || false));
            for (interactive, restart, missing) in [
                (false, false, true),
                (true, true, true),
                (true, false, false),
            ] {
                assert!(!first_run_startup_offer(
                    interactive,
                    restart,
                    missing,
                    || { panic!("ineligible launch must not check registration") }
                ));
            }
        }

        fn parse(args: &[&str]) -> Result<LaunchFlags, String> {
            launch_flags(&args.iter().map(OsString::from).collect::<Vec<_>>())
        }

        #[test]
        fn supported_launch_modes_and_background() {
            assert_eq!(parse(&[]).unwrap().mode, None);
            assert_eq!(
                parse(&["--armed", "--background"]).unwrap().mode,
                Some(true)
            );
            let preview = parse(&["--preview", "--background"]).unwrap();
            assert_eq!(preview.mode, Some(false));
            assert!(preview.background);
            let watchdog = parse(&["--watchdog"]).unwrap();
            assert!(watchdog.watchdog && watchdog.background);
        }

        #[test]
        fn conflicting_or_unknown_switches_are_rejected() {
            assert!(parse(&["--armed", "--preview"]).is_err());
            assert!(parse(&["--preview", "--preview"]).is_err());
            assert!(parse(&["--watchdog", "--background"]).is_err());
            assert!(parse(&["--unknown"]).is_err());
        }
    }
}

#[cfg(windows)]
fn is_probe(args: &[std::ffi::OsString]) -> bool {
    args.len() == 1 && args[0] == "--probe"
}

#[cfg(windows)]
fn write_launch_error(
    config_path: &std::path::Path,
    args: &[std::ffi::OsString],
    error: &str,
) -> std::io::Result<()> {
    let path = config_path.with_file_name(if is_probe(args) {
        "probe-error.log"
    } else {
        "run-error.log"
    });
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, error)
}

#[cfg(all(windows, test))]
#[test]
fn failed_probe_preserves_launch_diagnostics() {
    let dir = std::env::temp_dir().join(format!(
        "gvk-probe-log-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    let config = dir.join("config.json");
    write_launch_error(&config, &[], "original startup error").unwrap();
    write_launch_error(&config, &["--probe".into()], "probe error").unwrap();
    let launch = std::fs::read_to_string(dir.join("run-error.log"));
    let probe = std::fs::read_to_string(dir.join("probe-error.log"));
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(launch.unwrap(), "original startup error");
    assert_eq!(probe.unwrap(), "probe error");
}

fn main() {
    #[cfg(windows)]
    {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if let Err(err) = app::launch(&args) {
            eprintln!("{err}");
            if let Err(log_error) = write_launch_error(&config::default_path(), &args, &err) {
                eprintln!("Could not write the diagnostic log: {log_error}");
            }
            std::process::exit(1);
        }
    }

    #[cfg(not(windows))]
    {
        eprintln!("GameVolumeKeeper Rust requires Windows.");
        std::process::exit(1);
    }
}
