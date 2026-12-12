<p align="center">
  <img src="assets/icon.png" alt="GameVolumeKeeper Icon" width="96" />
</p>

<h1 align="center">GameVolumeKeeper</h1>

<p align="center">
  <a href="https://github.com/warabin55/game-volume-keeper/actions/workflows/ci.yml"><img src="https://github.com/warabin55/game-volume-keeper/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/warabin55/game-volume-keeper/releases/latest"><img src="https://img.shields.io/github/v/release/warabin55/game-volume-keeper" alt="Latest Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/warabin55/game-volume-keeper" alt="License" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-0078D6" alt="Platform: Windows" />
</p>

<p align="center">
  <a href="README.md">日本語</a> | <strong>English</strong>
</p>

A lightweight Windows system-tray application that automatically normalizes per-game mixer volume via Windows WASAPI, remembers volumes per game, provides a global hotkey for chat-mode ducking, and can auto-mute games while they are in the background (powered by [`trayhost`](https://github.com/warabin55/trayhost)).

<p align="center">
  <img src="docs/screenshot-settings.png" alt="GameVolumeKeeper Settings UI" width="760" />
</p>

<p align="center">
  <a href="docs/screenshot-games.png">Saved games</a> ·
  <a href="docs/screenshot-rules.png">Game folders and exclusions</a> ·
  <a href="docs/screenshot-update.png">Example update notification</a>
</p>

## Key Features

- **Automatic Volume Measurement & Normalization**: Samples active audio frames right after a game launches (default: 6 seconds, P90 representative peak) and attenuates only games exceeding the target level (default: `-38 dBFS`, roughly 5% mixer volume for typical games) via `ISimpleAudioVolume` — no amplification, preserving in-game dynamics, with loud-spike protection.
- **Per-Game Volume Memory**: Saves calibrated and manually adjusted volumes in `data/config.json` and restores them immediately on subsequent launches.
- **Chat Mode (Ducking)**: Temporarily lowers active game volume (default: `-12 dB`) via tray menu, settings GUI, or global hotkey (default: `Ctrl+Alt+F10`), and restores it when toggled off.
- **Multi-Device WASAPI Support**: Works across all active playback devices (including VoiceMeeter / VB-Cable) with minimal CPU overhead using a 30-second device cache, 2-second idle polling, and 10Hz sampling only for sessions currently being measured.
- **Auto-Mute When Inactive**: Optionally mute specific games whenever they lose focus or are minimized, and unmute within ~0.2 seconds upon returning to the game (automatically unmuted on bypass or exit).
- **Settings GUI**: Double-click the tray icon or open from the tray menu to configure target dBFS, ducking level, global hotkeys, active app inclusion/exclusion, re-measurement, inactive auto-mute, and per-game volume overrides in a modern dark UI.
- **Re-measure Hotkey**: Press `Ctrl+Alt+F11` (default) to instantly re-measure the running game's volume (configurable or disable-able in settings).
- **Steam Folder Auto-Detection**: Automatically detects Steam libraries; game folders and excluded executable names can be edited from the Folders / Exclusions tab.
- **First-Run Tutorial**: Guides you through the app on first launch (re-open any time via the Tutorial button in settings).

## Requirements

- Windows 10 / 11
- For running or building from source: Python 3.11+

## Usage

### 1. Prebuilt Single `.exe` (Recommended)

1. Download `GameVolumeKeeper.exe` from [Releases](https://github.com/warabin55/game-volume-keeper/releases/latest) and place it in any folder.
2. Run `GameVolumeKeeper.exe` to start it in the system tray.
   - Settings are stored in `data/config.json` and logs in `logs/game-volume-keeper.log` next to the executable.
   - To launch automatically at Windows sign-in, simply toggle **Start with Windows** (`Windows 起動時に自動起動`) in the tray menu or settings window (turn it off and delete the folder to uninstall cleanly).
   - **Auto-Update**: Automatically checks GitHub Releases on startup and supports one-click SHA256-verified self-update & restart from the tray menu or settings window.

> **About Windows SmartScreen**
> Because the prebuilt `.exe` is an unsigned indie binary (built cleanly via PyInstaller on GitHub Actions with build provenance attestation), Windows SmartScreen may show a warning on first launch. Click **More info → Run anyway** to run it, or run directly from source below.

### 2. Run from Source / Register with Windows Task Scheduler

```console
git clone https://github.com/warabin55/game-volume-keeper.git
cd game-volume-keeper
py -3.12 -m venv .venv
.venv\Scripts\python.exe -m pip install -r requirements.txt
```

Run once:

```console
.venv\Scripts\pythonw.exe -m gvk tray
```

Register and manage via Windows Task Scheduler (`trayhost` CLI):

```console
.venv\Scripts\python.exe -m trayhost check
.venv\Scripts\python.exe -m trayhost install --start
.venv\Scripts\python.exe -m trayhost status
.venv\Scripts\python.exe -m trayhost restart
.venv\Scripts\python.exe -m trayhost stop
```

## Building the Single `.exe`

```console
.venv\Scripts\python.exe -m pip install pyinstaller
.venv\Scripts\python.exe -m PyInstaller --noconfirm --clean --onefile --noconsole --name GameVolumeKeeper --icon assets/icon.ico --add-data "assets/icon.ico;assets" --hidden-import pystray._win32 --hidden-import comtypes.stream gvk/__main__.py
```

Pushing a `v*` tag automatically triggers `.github/workflows/release.yml` to test, build, attest, and publish a GitHub Release.

## Tests

```console
.venv\Scripts\python.exe -m pytest -q
```

## License

[MIT License](LICENSE)
