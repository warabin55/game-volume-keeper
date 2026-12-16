<p align="center">
  <img src="assets/icon.png" alt="GameVolumeKeeper Icon" width="96" />
</p>

<h1 align="center">GameVolumeKeeper</h1>

<p align="center">
  <a href="https://github.com/warabin55/game-volume-keeper/actions/workflows/ci.yml"><img src="https://github.com/warabin55/game-volume-keeper/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/warabin55/game-volume-keeper" alt="License" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-0078D6" alt="Platform: Windows" />
</p>

<p align="center">
  <a href="README.md">日本語</a> | <strong>English</strong>
</p>

GameVolumeKeeper is a Windows tray app that adjusts each game's volume in the Windows volume mixer and restores the saved level the next time you play. This is the Rust version for Windows 10 / 11 (x64). Automatic measurement requires Windows process loopback support.

## Download

On the [Releases page](https://github.com/warabin55/game-volume-keeper/releases), choose a tag starting with `rust-v`. Unless you want a test build, choose a Rust release without the “Pre-release” label. Save **GameVolumeKeeper-Rust.exe** and **GameVolumeKeeper-Rust.exe.sha256** from the same release to a writable folder. The older `GameVolumeKeeper.exe` is the Python version.

Open PowerShell in that folder. Check that the following command returns `True`. If it doesn't, do not run the executable.

```powershell
(Get-FileHash .\GameVolumeKeeper-Rust.exe -Algorithm SHA256).Hash -eq ((Get-Content .\GameVolumeKeeper-Rust.exe.sha256 -Raw) -split '\s+')[0]
```

## Migrating from Python? Import before first launch

The Python updater won't switch you to Rust. To bring your settings over, follow these steps before opening even a preview.

1. Turn off Windows startup in the old app, exit it from the tray, and back up its `data\config.json`.
2. With the Rust app also closed, replace the example path below with the path to your old settings file and run:

```powershell
Start-Process -FilePath .\GameVolumeKeeper-Rust.exe -ArgumentList '--import-python "C:\Games\GameVolumeKeeper\data\config.json"' -Wait -PassThru | Select-Object ExitCode
```

An `ExitCode` of `0` indicates success. The import writes to `%LOCALAPPDATA%\GameVolumeKeeper-Rust\config.json`. It leaves the Python file untouched and won't overwrite or merge existing Rust settings. The Rust app doesn't include the old chat mode (ducking).

## Using the app

**To control mixer volume**, launch the app from PowerShell as shown below. For repeated manual launches, you can also append a space and `--armed` after the executable path in a Windows shortcut's Target field.

```powershell
.\GameVolumeKeeper-Rust.exe --armed
```

- Double-clicking an executable not registered for Windows startup opens a preview. It saves settings but doesn't change the mixer. Exit from the tray before switching modes.
- With fresh settings, the first time you close the control window with ×, “Start with Windows” is selected by default. Clear it before confirming if you don't want it. Once registered, double-clicking that same executable also enables mixer control.
- Play audio in a game and check the list in Settings. The app detects games from Steam and other launchers. If a game isn't listed, add the running app or specify its folder. Exclusions take precedence over detection.
- By default, automatic adjustment only lowers volume. Manual remeasurement can also raise it to match your LUFS target. You can pin a game's level or have the app mute it while it's in the background.

## Updates and development

The app checks GitHub Releases at startup. Choosing Update downloads the Rust executable and verifies its SHA-256 before replacement. Stable builds skip prereleases. Some early Rust builds, including older alpha.2 builds, need a one-time manual upgrade. Exit from the tray, back up the executable and settings, verify the new download, and replace the old executable under the same name in the same folder. Restart in the same mode. See the [technical notes in Japanese](rust/README.md) for details.

To build from source, use Rust 1.88 or later (Windows x64 MSVC) and Microsoft C++ Build Tools. Run these commands at the repository root. No Python installation is needed.

```powershell
cargo test --locked --manifest-path rust/Cargo.toml
cargo build --release --locked --manifest-path rust/Cargo.toml
```

## Code signing and privacy

Settings and logs stay local. Checking a checksum is different from verifying a Windows code signature. See the [code signing and privacy policy](CODE_SIGNING.md).

**Free code signing provided by SignPath.io, certificate by SignPath Foundation**

## License

[MIT License](LICENSE)
