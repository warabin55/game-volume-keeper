# GameVolumeKeeper Rust プレビュー

公開版 v0.2.5 の Python 実装を基にした Windows 向けの移植です。開発は `rust-rewrite` ブランチで行い、Python 版の main、配布タグ、BOOTH、private 版は変更しません。

## ビルドと確認

Windows x64 の Rust MSVC ツールチェーンと Microsoft C++ Build Tools を使用します。リポジトリ直下から実行してください。

```powershell
cargo test --locked --manifest-path rust/Cargo.toml
cargo build --release --locked --manifest-path rust/Cargo.toml
cargo run --locked --manifest-path rust/Cargo.toml -- --probe
```

`--probe` は音量やミュートを変更せず、WASAPI のセッション列挙だけを確認します。通常起動はミキサーを変更しない読み取りプレビューです。

```powershell
.\rust\target\release\game-volume-keeper-rust.exe
```

## ミキサー操作を伴う開発テスト

Python 版を完全終了してから、消えても困らないテスト用ゲーム・設定で開始してください。Rust 版は制御時に Python 版と同じロックを取得するため、両方が同時にミキサーを書き換えることはありません。通常起動ではロックを共有せず、Python 版を動かしたまま画面を確認できます。

```powershell
.\rust\target\release\game-volume-keeper-rust.exe --armed
```

設定ファイルは `%LOCALAPPDATA%\GameVolumeKeeper-Rust\config.json` に分けています。Python 設定の取り込みは明示操作のみで、既存の Rust 設定を上書きしません。Python 版のファイルは読み取りのみです。

```powershell
cargo run --locked --manifest-path rust/Cargo.toml -- --import-python 'C:\PJ\game-volume-keeper\data\config.json'
```

## 配布の境界

Rust 側の GitHub Actions は検証用のビルドを成果物として保存しますが、正式リリースは作りません。既存の Python 用ワークフローは `v*` タグで正式リリースを作るため、このブランチで試作用タグは打ちません。Rustの更新対象は専用のプレリリースのみで、既存配布物は差し替えません。

## 現時点での差分

初回チュートリアル、初期音量設定、ホットキー入力、記憶済みゲーム、対象フォルダー・除外、Windows ログイン時の自動起動、Rust専用の自動更新を移植しています。TkinterではなくWin32で描画するため、画面の見た目や細部の挙動には差があります。通常のゲーム環境でのミキサー操作が確認できるまでは既定の読み取りモードを推奨します。

## Rust版の自動起動・自動更新

- 自動起動はRust版の実行ファイル自身を、Rust専用のWindowsユーザー設定に登録します。ミキサー操作を許可して起動した場合のみ有効にできます。Python版の自動起動設定は変更されません。運用を切り替えるときは、先に旧版側の自動起動をオフにしてください。
- 起動時はRust版の更新確認だけを行い、「更新」の操作まではファイルを差し替えません。GitHubの通常のPython版リリースとは分離し、Rust用のタグと専用資産だけを受け付けます。ダウンロードとSHA-256照合に成功するまで、現在のEXEは変更しません。
- 更新補助プロセスは古いEXEを保管し、新版が起動して応答を返すまで確認します。起動できない場合に旧版への復元を試みます。
- CIのプレビュー成果物だけでは更新通知は出ません。更新チャネルには、対応するRustプレリリースと配布ファイルが必要です。Python版のタグや最新版は変わりません。
