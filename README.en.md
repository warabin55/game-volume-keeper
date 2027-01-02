<p align="center">
  <img src="assets/icon.png" alt="SoundKeeper Icon" width="96" />
</p>

<h1 align="center">SoundKeeper</h1>

<p align="center">
  <a href="https://github.com/warabin55/game-volume-keeper/actions/workflows/ci.yml"><img src="https://github.com/warabin55/game-volume-keeper/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/warabin55/game-volume-keeper" alt="License" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-0078D6" alt="Platform: Windows" />
</p>

<p align="center">
  <a href="README.md">日本語</a> | <strong>English</strong>
</p>

SoundKeeper is a Windows tray app that adjusts each game's volume in the Windows volume mixer and restores the saved level the next time you play. This is the Rust version for Windows 10 / 11 (x64). Automatic measurement requires Windows process loopback support.

## Download

On the [Releases page](https://github.com/warabin55/game-volume-keeper/releases), choose a Rust release. Unless you want a test build, choose a Rust release without the “Pre-release” label. Save **GameVolumeKeeper.exe** and **GameVolumeKeeper.exe.sha256** from the same release to a writable folder. For the BOOTH package, download **GameVolumeKeeper.zip**. The executable inside the ZIP is named `GameVolumeKeeper.exe`.

Open PowerShell in that folder. Check that the following command returns `True`. If it doesn't, do not run the executable.

```powershell
(Get-FileHash .\GameVolumeKeeper.exe -Algorithm SHA256).Hash -eq ((Get-Content .\GameVolumeKeeper.exe.sha256 -Raw) -split '\s+')[0]
```

## Using the app

Language defaults to Auto (Windows). A Japanese Windows display language selects Japanese. All other display languages select English. Choose 日本語 or English to switch immediately and save your preference.

**To control mixer volume**, launch the app from PowerShell as shown below. For repeated manual launches, you can also append a space and `--armed` after the executable path in a Windows shortcut's Target field.

```powershell
.\GameVolumeKeeper.exe --armed
```

- Double-clicking an executable not registered for Windows startup opens a preview. It saves settings but doesn't change the mixer. Exit from the tray before switching modes.
- With fresh settings, the first time you close the control window with ×, “Start with Windows” is selected by default. Clear it before confirming if you don't want it. Once registered, double-clicking that same executable also enables mixer control.
- The first time you open Settings in control mode after installing or updating, choose games only (the default) or all audio apps. You can change this under 「対象フォルダ・除外設定」. Exclusions always take priority.
- Drag the manual volume slider to hear changes immediately. Releasing it pins only the selected playback sessions in the running apps tab or saves the per-game level in the remembered games tab. Keyboard changes commit on each step. Use 「目標基準に設定」 to set the reference from a measured level.
- Play audio in a game and check the list in Settings. The app detects games from Steam and other launchers. If a game isn't listed, add the running app or specify its folder. Exclusions take precedence over detection.
- For a game with no saved level, the app starts at up to about 71% volume once it can capture a single playback session (or the configured minimum if higher). An already lower volume is not changed at the start. It gradually adjusts the actual session volume during the audible measurement period (30 seconds by default, configurable in Settings). It does not turn up the volume during silence or above the original level. If calibration cannot finish within about three times the configured duration (90 seconds by default) from the first audible input, no level is saved. It retries on a new session, not while the timed-out session is still running. A large reduction identified at the end may take a few extra seconds to apply gradually. Once a level is saved, it is reused on future launches and does not track changes between scenes.
- The setup preview and game measurement both match the target using louder 0.4-second segments. Differences in audio content, Windows output routing, and volume adjustment limits mean not every scene will sound equally loud. Existing saved levels are not recalculated automatically. Use manual remeasurement to apply the new reference.
- Initial measurement considers typical game audio and brief loud sounds separately. Silence does not count toward the measurement period. This feature cannot limit loud sounds before detection or protect against sounds it has never measured. Manual remeasurement, started from the list or with the hotkey, uses the same audible duration as initial measurement and adjusts the volume gradually while measuring. The result may be louder than before. Existing saved levels and manual locks stay unchanged until remeasurement succeeds and its result is saved.

## Updates and development

The Microsoft Store manages updates for MSIX packages. Standalone copies from GitHub and BOOTH check GitHub Releases at startup. Choosing Update downloads the Rust executable and verifies its SHA-256 before replacement. Stable builds skip prereleases. v0.3.0 is the first public Rust release. See the [technical notes in Japanese](rust/README.md) for details.

To build from source, use Rust 1.88 or later (Windows x64 MSVC) and Microsoft C++ Build Tools. Run these commands at the repository root.

```powershell
cargo test --locked --manifest-path rust/Cargo.toml
cargo build --release --locked --manifest-path rust/Cargo.toml
```

## Code signing and privacy

Settings and logs stay local. Checking a checksum is different from verifying a Windows code signature. See the [code signing policy](CODE_SIGNING.md) and [Privacy Policy](PRIVACY_POLICY.md).

**Free code signing provided by SignPath.io, certificate by SignPath Foundation**

## License

[MIT License](LICENSE)
