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

- **自動音量計測＆固定**: ゲームのラウドネスを ITU-R BS.1770 に基づいて計測し、目標（既定 `-34.5 LUFS`）を超えた分だけ Windows 音量ミキサーで下げます。目標は設定画面で −60 LUFS まで下げられます。自動補正は最大 −40 dB（Windows ミキサー 1%）で、増幅はしません。再生経路への DSP の挿入やゲームへのフックもありません。
- **ゲームごとの記憶**: 計測・手動調整した音量を `data/config.json` に保存し、次回起動時に即復元します。
- **雑談モード（ダッキング）**: トレイメニュー・設定画面・グローバルホットキー（既定 `Ctrl+Alt+F10`）で、稼働中ゲームの音量を一時的にさらに下げ（既定 `-12 dB`）、解除時に元へ戻します。
- **マルチオーディオデバイス対応**: VoiceMeeter / VB-Cable を含むアクティブな再生デバイスのセッションを列挙します。計測中は対象プロセスの音声をメモリ上で解析し、待機中は 2 秒間隔でセッションを確認します。
- **非アクティブ時自動ミュート**: ゲームごとに「非アクティブ消音」を ON にすると、そのゲームがバックグラウンド（または最小化）にある間だけ自動でミュートし、アクティブ復帰時に約 0.2 秒以内で自動解除します（バイパス・終了時は自動解除）。
- **設定 GUI**: トレイアイコンのダブルクリックまたは「設定を開く」から、ダーク基調のモダン UI で目標音量・減衰量・ホットキー・起動中アプリの即時追加/除外/再計測/非アクティブ消音切替・記憶済みゲームの手動音量調整が行えます。
- **一覧の複数選択**: 「起動中の音声アプリ」「記憶済みゲーム一覧」で Shift / Ctrl + クリック（Ctrl+A で全選択、Esc で解除）により複数選択し、再計測・追加・除外・有効/無効・消音切替・手動音量・削除を一括適用できます。右クリックメニューにも対応します。
- **除外アプリの非表示**: 「起動中の音声アプリ」の「除外を非表示」で、除外中のアプリを一覧から隠せます。
- **ヒント表示**: ボタンなどにマウスを重ねると説明を表示します（画面上部の「ヒント表示」で ON/OFF）。
- **ホットキーの設定**: 枠を選び、設定したいキーの組み合わせを押すと自動保存されます。Backspace または Esc で「なし」、各欄の ↺ で初期値に戻せます。目標音量と雑談モードの減衰量も変更時に自動保存します。
- **再計測ホットキー**: 既定 `Ctrl+Alt+F11` で、稼働中ゲームの音量を即座に再計測します（設定画面で変更・無効化可能）。
- **計測状況と調整理由**: 設定画面のゲーム一覧で計測の進み具合や音量が変わった理由を確認できます。アプリ起動後の最後の自動調整前に戻したり、実際のプレイ中に再計測したりできます。
- **計測オーバーレイ**: アクティブなゲームの計測・再計測中に、ゲームがある画面の上寄り中央へ半透明で進み具合を表示します。オーバーレイはフォーカスを取らず、クリックは下のウィンドウに届きます。排他フルスクリーンでは表示されない場合があります。
- **Steam フォルダ自動検出**: Steam ライブラリを自動検出し、対象ゲームフォルダ・除外する実行ファイル（exe 名）を設定画面の「対象フォルダ・除外設定」から編集できます。
- **初回チュートリアル**: 初回起動時に使い方を案内します（設定画面の「チュートリアル」ボタンからいつでも再表示できます）。

## 音量の決まり方

WASAPI でゲームのプロセスツリーの PCM を 48 kHz・最大 7.1ch で取り込みます（7.1ch を開けない場合はステレオ）。計測用の PCM に K 特性フィルタを適用し、LFE を除外、サラウンドを約 +1.5 dB で加重します。400 ms のモメンタリ値を 100 ms ごとに求め、−70 LUFS の絶対ゲートと平均から −10 LU の相対ゲートを使って積算します。

初回は絶対ゲートを通った 60 区間（既定、連続音で約 6 秒）で基準音量を決定します。決定前に目標を 6 LU 超える状態が 3 区間続くと、一度だけ最大 3 dB 下げます。決定後は音量を固定し、基準音量で目標を 3 LU 超える状態が 30 区間（約 3 秒）続いた場合だけ下方向に再推定します。手動固定したゲームは自動再推定の対象外です。雑談モードの追加減衰は別に適用します。

設定ファイルの目標は `target_lufs` です。旧版の dBFS 目標は既定の −34.5 LUFS に移行し、旧ピークの自動計測値は次回の有音時に測り直します。記憶音量・手動固定・個別設定は引き継ぎます。

## 動作環境

- Windows 10 / 11。自動計測にはプロセスループバック対応ビルドが必要です（Windows 10 22H2 で動作確認）。取り込みに失敗した場合は記憶音量を保持して再試行します。
- ソースから実行・ビルドする場合: Python 3.11 以上

## 使い方

### 1. リリース版（単一 `.exe`）を使う（推奨）

1. [Releases](https://github.com/warabin55/game-volume-keeper/releases/latest) から `GameVolumeKeeper.exe` をダウンロードし、任意のフォルダに配置します。
2. `GameVolumeKeeper.exe` を手動で開くと設定画面が表示され、タスクトレイにも常駐します。Windows ログイン時の自動起動ではトレイにのみ常駐します。
   - 初回は「初期音量設定」でサンプルを再生し、聞きやすい目標 LUFS を選べます。あとからでも「ヒント表示」の左のボタンで調整できます。 サンプルはループ再生し、再生中もスライダーで調整できます。
   - 設定ファイルは同じフォルダの `data/config.json`、ログは `logs/game-volume-keeper.log` に保存されます。
   - Windows 起動時に自動起動したい場合は、トレイメニューまたは設定画面の **「Windows 起動時に自動起動」** を ON にするだけで登録できます（不要時は OFF にしてフォルダごと削除すればアンインストール完了です）。
   - **自動アップデート**: 起動時に GitHub Releases の最新版を自動チェックし、新しいバージョンがある場合はトレイメニューまたは設定画面から SHA256 検証付きで自動更新・再起動できます。
     新版の起動が確認できない場合は旧版への復元を試み、結果を `logs/game-volume-keeper-update.log` に記録します。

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
.venv\Scripts\pythonw.exe -m gvk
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

## Code signing policy

GameVolumeKeeper の公式リリースバイナリは、無料の OSS コードサイニング提供を受けて署名されます。

**Free code signing provided by SignPath.io, certificate by SignPath Foundation**

- **署名対象**: 公式リポジトリ [warabin55/game-volume-keeper](https://github.com/warabin55/game-volume-keeper) の GitHub Actions リリースワークフロー（[`.github/workflows/release.yml`](https://github.com/warabin55/game-volume-keeper/blob/main/.github/workflows/release.yml)）でビルドされた `GameVolumeKeeper.exe` のみ。他のビルド・フォーク・外部で作成されたバイナリは署名対象外です。
- **チーム**: Authors（コミッター）/ Reviewers / Approvers はいずれも [@warabin55](https://github.com/warabin55)。
- **プライバシーポリシー**: 本プログラムは、ユーザーまたはインストール・操作する人が明示的に要求した場合を除き、他のネットワーク上のシステムへ情報を送信しません（起動時または手動操作時に GitHub Releases（github.com / api.github.com）へアプリのアップデートを確認する場合を除く）。設定とログはローカルにのみ保存され、テレメトリ・解析・個人情報の収集や送信は行いません。詳細は [CODE_SIGNING.md](CODE_SIGNING.md#privacy-policy) を参照してください。

> **現在は SignPath Foundation へ申請中です。** 承認されるまでのリリース版 `.exe` は未署名です（GitHub Actions のクリーン環境でビルドし、ビルド来歴署名付き）。承認され次第、リリース版に署名が付与されます。

## ライセンス

[MIT License](LICENSE)
