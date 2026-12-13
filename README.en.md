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

- **Automatic loudness measurement**: Measures each game's loudness using ITU-R BS.1770 and lowers the Windows session mixer when the game exceeds the target (default `−34.5 LUFS`). The target can be set as low as −60 LUFS. Automatic correction reaches −40 dB (1% on the Windows mixer), with no amplification, playback DSP, or game hooks.
- **Per-Game Volume Memory**: Saves calibrated and manually adjusted volumes in `data/config.json` and restores them immediately on subsequent launches.
- **Chat Mode (Ducking)**: Temporarily lowers active game volume (default: `-12 dB`) via tray menu, settings GUI, or global hotkey (default: `Ctrl+Alt+F10`), and restores it when toggled off.
- **Multi-device WASAPI support**: Enumerates sessions across active playback devices, including VoiceMeeter and VB-Cable. Analyzes the target process in memory during measurement and polls for sessions every two seconds when idle.
- **Auto-Mute When Inactive**: Optionally mute specific games whenever they lose focus or are minimized, and unmute within ~0.2 seconds upon returning to the game (automatically unmuted on bypass or exit).
- **Settings GUI**: Double-click the tray icon or open from the tray menu to configure target LUFS, ducking level, global hotkeys, active app inclusion/exclusion, re-measurement, inactive auto-mute, and per-game volume overrides in a modern dark UI.
- **Hotkey setup**: Select a field and press the shortcut to save it immediately. Backspace or Esc clears it, and ↺ restores that field’s default. Target loudness and chat ducking changes are saved automatically.
- **Re-measure Hotkey**: Press `Ctrl+Alt+F11` (default) to instantly re-measure the running game's volume (configurable or disable-able in settings).
- **Measurement feedback and undo**: The game list shows measurement progress and why a volume changed. You can restore the volume before the last automatic adjustment in the current run or re-measure during gameplay.
- **Measurement overlay**: Shows progress in a translucent panel near the upper center of the game’s monitor while the foreground game is being measured or re-measured, without taking focus or intercepting clicks. It may not appear in exclusive fullscreen.
- **Steam Folder Auto-Detection**: Automatically detects Steam libraries; game folders and excluded executable names can be edited from the Folders / Exclusions tab.
- **First-Run Tutorial**: Guides you through the app on first launch (re-open any time via the Tutorial button in settings).

## How the mixer level is chosen

WASAPI captures the game's process tree at 48 kHz in up to 7.1 channels, with stereo fallback. The meter applies K-weighting to the captured PCM, excludes LFE, and weights surround energy by about +1.5 dB. It calculates 400 ms momentary loudness every 100 ms and integrates blocks using a −70 LUFS absolute gate and a relative gate 10 LU below the absolute-gated mean.

By default, the meter collects 60 blocks above the absolute gate (about six seconds of continuous audio). During this initial measurement, three consecutive blocks more than 6 LU above target can trigger a one-time reduction of up to 3 dB. The mixer then holds its level. Only 30 consecutive blocks (about three seconds) more than 3 LU above target at the saved base volume trigger a downward recalculation. Manual locks take precedence. Chat mode applies its own additional attenuation.

The target is stored as `target_lufs`. Older dBFS targets migrate to the default −34.5 LUFS. Previously measured games are measured again when they produce audio. Saved mixer levels, manual locks, and per-game preferences are retained.

## Requirements

- Windows 10 / 11. Automatic measurement requires process loopback support (tested on Windows 10 22H2). If capture is unavailable, the app retains the saved mixer level and retries.
- For running or building from source: Python 3.11+

## Usage

### 1. Prebuilt Single `.exe` (Recommended)

1. Download `GameVolumeKeeper.exe` from [Releases](https://github.com/warabin55/game-volume-keeper/releases/latest) and place it in any folder.
2. Open `GameVolumeKeeper.exe` manually to show Settings and start the tray app. Windows sign-in starts the app quietly in the tray.
   - On your first launch, choose a target LUFS by playing a short preview and selecting a comfortable level. You can reopen this from **Initial volume setup** (`初期音量設定`) to the left of the hints toggle. The preview loops, and the slider adjusts its level during playback.
   - Settings are stored in `data/config.json` and logs in `logs/game-volume-keeper.log` next to the executable.
   - To launch automatically at Windows sign-in, simply toggle **Start with Windows** (`Windows 起動時に自動起動`) in the tray menu or settings window (turn it off and delete the folder to uninstall cleanly).
   - **Auto-Update**: Automatically checks GitHub Releases on startup and supports one-click SHA256-verified self-update & restart from the tray menu or settings window.
     If the new version fails to start, the updater attempts to restore the previous executable and records the result in `logs/game-volume-keeper-update.log`.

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
.venv\Scripts\pythonw.exe -m gvk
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

## Code signing policy

Official GameVolumeKeeper release binaries will be code-signed under the free OSS code signing program (application in progress; see the status note below).

**Free code signing provided by SignPath.io, certificate by SignPath Foundation**

- **What is signed**: only `GameVolumeKeeper.exe`, built by the GitHub Actions release workflow ([`.github/workflows/release.yml`](https://github.com/warabin55/game-volume-keeper/blob/main/.github/workflows/release.yml)) of the official repository [warabin55/game-volume-keeper](https://github.com/warabin55/game-volume-keeper). No other builds, forks, or externally produced binaries are signed.
- **Team**: Authors (committers), Reviewers and Approvers are all [@warabin55](https://github.com/warabin55).
- **Privacy policy**: This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it, except for checking GitHub Releases (github.com / api.github.com) for application updates at startup or when manually triggered by the user. Settings and logs are stored locally only; no telemetry, analytics, or personal data is collected or transmitted. See [CODE_SIGNING.md](CODE_SIGNING.md#privacy-policy) for details.

> **Status: application in progress.** Released `.exe` files are unsigned until the SignPath Foundation application is approved (they are built in a clean GitHub Actions environment with build provenance attestation). Once approved, release binaries will carry the signature.

## License

[MIT License](LICENSE)
