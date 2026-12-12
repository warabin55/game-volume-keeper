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
  <strong>日本語</strong> | <a href="README.en.md">English</a>
</p>

Windows 専用の軽量なゲーム音量自動調整・記憶・雑談モード・非アクティブ自動ミュート常駐アプリです（[`trayhost`](https://github.com/warabin55/trayhost) 基盤）。

> Lightweight Windows system-tray resident app that automatically measures and normalizes per-game mixer volume via WASAPI, remembers per-game levels, supports chat-mode ducking via global hotkey, and optionally auto-mutes games when inactive. See [README.en.md](README.en.md) for English documentation.

<p align="center">
  <img src="docs/screenshot-settings.png" alt="GameVolumeKeeper 設定画面" width="760" />
</p>

<p align="center">
  <a href="docs/screenshot-games.png">記憶済みゲーム一覧</a> ·
  <a href="docs/screenshot-rules.png">対象フォルダ・除外設定</a> ·
  <a href="docs/screenshot-update.png">アップデート通知の表示例</a>
</p>

## 主な機能

- **自動音量計測＆固定**: ゲーム起動直後の有音フレーム（既定 6 秒・P90 代表ピーク）を計測し、目標音量（既定 `-38 dBFS` / 標準ゲームでミキサー約 5%）を超える場合のみ Windows 音量ミキサー（`ISimpleAudioVolume`）で下げて固定します（増幅なし・ダイナミクス維持・爆音保護付き）。
- **ゲームごとの記憶**: 計測・手動調整した音量を `data/config.json` に保存し、次回起動時に即復元します。
- **雑談モード（ダッキング）**: トレイメニュー・設定画面・グローバルホットキー（既定 `Ctrl+Alt+F10`）で、稼働中ゲームの音量を一時的にさらに下げ（既定 `-12 dB`）、解除時に元へ戻します。
- **マルチオーディオデバイス対応**: VoiceMeeter / VB-Cable 等を含む全アクティブ再生デバイスに対応しつつ、デバイスキャッシュ（30 秒）＋アイドル時 2 秒間隔・計測時のみ対象セッション単体 10Hz 取得により CPU 負荷を最小化しています。
- **非アクティブ時自動ミュート**: ゲームごとに「非アクティブ消音」を ON にすると、そのゲームがバックグラウンド（または最小化）にある間だけ自動でミュートし、アクティブ復帰時に約 0.2 秒以内で自動解除します（バイパス・終了時は自動解除）。
- **設定 GUI**: トレイアイコンのダブルクリックまたは「設定を開く」から、ダーク基調のモダン UI で目標音量・減衰量・ホットキー・起動中アプリの即時追加/除外/再計測/非アクティブ消音切替・記憶済みゲームの手動音量調整が行えます。
- **再計測ホットキー**: 既定 `Ctrl+Alt+F11` で、稼働中ゲームの音量を即座に再計測します（設定画面で変更・無効化可能）。
- **Steam フォルダ自動検出**: Steam ライブラリを自動検出し、対象ゲームフォルダ・除外する実行ファイル（exe 名）を設定画面の「対象フォルダ・除外設定」から編集できます。
- **初回チュートリアル**: 初回起動時に使い方を案内します（設定画面の「チュートリアル」ボタンからいつでも再表示できます）。

## 動作環境

- Windows 10 / 11
- ソースから実行・ビルドする場合: Python 3.11 以上

## 使い方

### 1. リリース版（単一 `.exe`）を使う（推奨）

1. [Releases](https://github.com/warabin55/game-volume-keeper/releases/latest) から `GameVolumeKeeper.exe` をダウンロードし、任意のフォルダに配置します。
2. `GameVolumeKeeper.exe` を起動するとタスクトレイに常駐します。
   - 設定ファイルは同じフォルダの `data/config.json`、ログは `logs/game-volume-keeper.log` に保存されます。
   - Windows 起動時に自動起動したい場合は、トレイメニューまたは設定画面の **「Windows 起動時に自動起動」** を ON にするだけで登録できます（不要時は OFF にしてフォルダごと削除すればアンインストール完了です）。
   - **自動アップデート**: 起動時に GitHub Releases の最新版を自動チェックし、新しいバージョンがある場合はトレイメニューまたは設定画面から SHA256 検証付きで自動更新・再起動できます。

> **Windows SmartScreen / セキュリティ警告について**
> 配布している `.exe` は個人開発の未署名バイナリ（GitHub Actions のクリーン環境上で PyInstaller ビルド＋ビルド来歴署名付き）のため、初回起動時に「Windows によって PC が保護されました」と表示される場合があります。警告が出た場合は「詳細情報」→「実行」で起動できます。気になる場合は下の「ソースから実行」手順でご利用ください。

### 2. ソースから実行・タスクスケジューラ常駐する

```console
git clone https://github.com/warabin55/game-volume-keeper.git
cd game-volume-keeper
py -3.12 -m venv .venv
.venv\Scripts\python.exe -m pip install -r requirements.txt
```

単発起動:

```console
.venv\Scripts\pythonw.exe -m gvk tray
```

Windows タスクスケジューラへの常駐登録・運用（`trayhost` CLI）:

```console
.venv\Scripts\python.exe -m trayhost check
.venv\Scripts\python.exe -m trayhost install --start
.venv\Scripts\python.exe -m trayhost status
.venv\Scripts\python.exe -m trayhost restart
.venv\Scripts\python.exe -m trayhost stop
```

## 単一 `.exe` のビルド（開発者向け）

```console
.venv\Scripts\python.exe -m pip install pyinstaller
.venv\Scripts\python.exe -m PyInstaller --noconfirm --clean --onefile --noconsole --name GameVolumeKeeper --icon assets/icon.ico --add-data "assets/icon.ico;assets" --hidden-import pystray._win32 --hidden-import comtypes.stream gvk/__main__.py
```

ビルド成果物は `dist/GameVolumeKeeper.exe` に出力されます。GitHub Actions（`.github/workflows/release.yml`）により、`v*` タグのプッシュ時にも自動でビルド・リリースされます。

## テスト

```console
.venv\Scripts\python.exe -m pytest -q
```

## ライセンス

[MIT License](LICENSE)
