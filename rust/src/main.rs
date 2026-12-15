#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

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
mod app {
    use std::path::PathBuf;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::PCWSTR;

    use crate::{audio, config, engine, ui, update, update_install};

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

    pub fn launch() -> Result<(), String> {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if let Some(result) = update_install::dispatch(&args) {
            return result;
        }
        if args.len() == 1 && args[0] == "--version" {
            println!("GameVolumeKeeper Rust {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        if args.len() == 1 && args[0] == "--probe" {
            let mut backend = audio::AudioBackend::new()?;
            let sessions = backend.scan()?;
            if sessions.is_empty() {
                println!("WASAPI OK; no application sessions found");
            } else {
                println!(
                    "WASAPI OK; {} sessions, {} active, {} with stable IDs",
                    sessions.len(),
                    sessions.iter().filter(|s| s.active).count(),
                    sessions.iter().filter(|s| !s.session_id.is_empty()).count()
                );
            }
            return Ok(());
        }
        if args.len() == 2 && args[0] == "--import-python" {
            return config::import_python(&PathBuf::from(&args[1]), &config::default_path());
        }
        let watchdog = args.len() == 1 && args[0] == "--watchdog";
        if watchdog && !crate::startup::enabled()? {
            return Ok(());
        }
        if !watchdog
            && args
                .iter()
                .any(|arg| arg != "--armed" && arg != "--background")
        {
            return Err("Usage: game-volume-keeper-rust [--armed] [--background] | --probe | --version | --import-python PATH".into());
        }
        let armed = watchdog
            || args.iter().any(|arg| arg == "--armed")
            || (args.is_empty() && crate::startup::enabled().unwrap_or(false));
        let background = watchdog || args.iter().any(|arg| arg == "--background");
        let _lock = match Instance::acquire(RUST_SINGLETON)? {
            Some(lock) => lock,
            None if watchdog => return Ok(()),
            None if !background && ui::signal_existing_window() => return Ok(()),
            None => return Err("Another GameVolumeKeeper Rust instance is already running".into()),
        };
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
        let (command_tx, command_rx) = mpsc::channel();
        let (view_tx, view_rx) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("gvk-rust-wasapi".into())
            .spawn(move || engine::run(config::default_path(), armed, command_rx, view_tx))
            .map_err(|e| e.to_string())?;
        update::check_async();
        let result = ui::run(view_rx, command_tx.clone(), background);
        let _ = command_tx.send(engine::Command::Shutdown);
        let worker_result = worker
            .join()
            .map_err(|_| "Audio worker panicked".to_string())?;
        result.and(worker_result)
    }
}

fn main() {
    #[cfg(windows)]
    if let Err(err) = app::launch() {
        eprintln!("{err}");
        let path = config::default_path().with_file_name("run-error.log");
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, &err);
        std::process::exit(1);
    }

    #[cfg(not(windows))]
    {
        eprintln!("GameVolumeKeeper Rust requires Windows.");
        std::process::exit(1);
    }
}
