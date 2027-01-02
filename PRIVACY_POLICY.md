# SoundKeeper プライバシーポリシー / Privacy Policy

## 日本語

SoundKeeper は Windows の音量ミキサーを調整するアプリです。開発者の warabin は、このアプリを通じて個人情報を収集しません。テレメトリ、利用状況の解析、広告、自動エラー報告はありません。

### 音声とアプリ情報

再生セッション、実行ファイルの名前・パス、出力先、音量、前面のプロセスを端末内で確認します。自動検出ではゲームのインストール情報も端末内で参照します。計測時には WASAPI プロセスループバックで対象プロセスと子プロセスの再生音を取得し、端末のメモリ（RAM）上だけでリアルタイムに解析します。音声の録音、ファイル保存、外部送信は一切行いません。試聴音はボタン操作で端末内で合成・再生します。

### 端末に残るデータ

通常の保存先は `%LOCALAPPDATA%\GameVolumeKeeper-Rust\` です。MSIX 版では Windows によりパッケージ専用領域にリダイレクトされる場合があります。

- `config.json` には言語、音量設定、ショートカット、対象フォルダー、除外ルール、ゲーム名・パス、最終検出日時、計測結果の数値などを保存します。バックアップは `config.json.bak`、破損時の退避先は `config.json.corrupt` と連番付きの同名ファイルです。保存時の一時ファイルと排他用の `.settings.lock` も使用します。
- `overlay.log` とローテーション先の `overlay.log.1` には日時、プロセス ID、実行ファイル名、表示状態、計測種別、理由を記録します。通常起動、診断、更新補助処理のエラーはそれぞれ `run-error.log`、`probe-error.log`、`update-helper-error.log` に記録します。エラーにはパスなどの端末情報が含まれる場合があります。
- スタンドアロン版は、ユーザーが自動起動を有効にして確定した場合のみ、現在のユーザーの Windows スタートアップ（Run の `GameVolumeKeeperRust`）に起動コマンドを登録します。設定画面で解除できます。

### 通信と外部サイト

- GitHub / BOOTH のスタンドアロン版は起動時と手動確認時に GitHub Releases（`api.github.com`）を照会します。更新を承認すると `github.com` から EXE とチェックサムを取得します。配布先として `release-assets.githubusercontent.com` または `objects.githubusercontent.com` に転送される場合があります。更新用の一時ファイル、補助 EXE、バックアップは EXE と同じフォルダーに作られ、失敗時などに残る場合があります。
- Microsoft Store（MSIX）版は更新を Store に委ねます。アプリによる GitHub への更新確認、更新ファイルのダウンロード、自己置換は行いません。
- 設定画面から [Ko-fi](https://ko-fi.com/warabin) または [プライバシーポリシー](https://github.com/warabin55/game-volume-keeper/blob/main/PRIVACY_POLICY.md) を明示的に選んだときだけ、既定のブラウザーで開きます。寄付は任意で、特典はありません。決済は外部サービスで行い、アプリは決済情報を受け取りません。

これらの接続先には通信に必要な IP アドレスなどが伝わります。外部サイトでは各事業者の方針が適用されます。アプリが設定、ゲーム一覧、音声、ログを送信することはありません。

### 削除と連絡先

スタンドアロン版は自動起動を解除し、トレイから終了後に EXE を削除してください。MSIX 版は Windows の設定からアンインストールできます。保存データが不要な場合は終了後に保存先を確認し、必要なものをバックアップしてから削除してください。

連絡先は warabin の [GitHub Issues](https://github.com/warabin55/game-volume-keeper/issues) です。公開投稿には個人情報や未確認のログを含めないでください。

## English

SoundKeeper adjusts app volumes in the Windows volume mixer. The developer, warabin, collects no personal information through SoundKeeper. The app has no telemetry, usage analytics, advertising or automatic error reporting.

### Audio and app information

SoundKeeper checks playback sessions, executable names and paths, output devices, volume levels and the foreground process locally. Automatic detection also reads local game installation information. During measurement, WASAPI process loopback captures playback from the target process and its children for real-time analysis in device memory (RAM) only. SoundKeeper never records audio, saves it to files or transmits it. The sample sound is synthesized and played locally when you press Play sample.

### Data on your device

The usual location is `%LOCALAPPDATA%\GameVolumeKeeper-Rust\`. Windows may redirect MSIX app data to private package storage.

- `config.json` stores the language, volume settings, shortcut, folders, exclusions, game names and paths, last detection times and numeric measurements. SoundKeeper uses `config.json.bak` for backups, `config.json.corrupt` and numbered copies for damaged settings, temporary files during saves and `.settings.lock` for exclusive access.
- `overlay.log` and its rotated copy `overlay.log.1` contain timestamps, process IDs, executable names, overlay events, measurement modes and reasons. Errors during normal operation, diagnostics and update assistance go to `run-error.log`, `probe-error.log` and `update-helper-error.log`, respectively. Errors may include local paths and other device details.
- The standalone app registers a command in the current user's Windows startup settings (Run value `GameVolumeKeeperRust`) only when you confirm that option. You can turn it off in Settings.

### Network connections and external sites

- Standalone copies from GitHub or BOOTH check GitHub Releases at startup and on request through `api.github.com`. If you approve an update, the app downloads the executable and checksum from `github.com`. Downloads may redirect to `release-assets.githubusercontent.com` or `objects.githubusercontent.com`. Update files, a helper executable and a backup are created beside the executable and may remain after a failed update.
- Microsoft Store (MSIX) updates are managed by the Store. The app does not check GitHub, download updates or replace itself in this mode.
- Only an explicit selection in Settings opens [Ko-fi](https://ko-fi.com/warabin) or the [Privacy Policy](https://github.com/warabin55/game-volume-keeper/blob/main/PRIVACY_POLICY.md) in your default browser. Donations are voluntary and provide no benefits. Payments take place externally. SoundKeeper receives no payment details.

Services receive connection information such as your IP address. Their privacy policies apply when you visit them. SoundKeeper never uploads your settings, game list, audio or logs.

### Removal and contact

For the standalone app, disable startup, exit from the tray and remove the executable. Uninstall the MSIX app through Windows Settings. Once the app has exited, you can back up any data you want to keep and delete unwanted files from the storage location.

Contact warabin through [GitHub Issues](https://github.com/warabin55/game-volume-keeper/issues). Please remove personal details and review logs before posting publicly.
