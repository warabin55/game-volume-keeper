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

Rust 側の GitHub Actions は検証用のビルドを成果物として保存しますが、正式リリースは作りません。既存の Python 用ワークフローは `v*` タグで正式リリースを作るため、このブランチで試作用タグは打ちません。自動更新連携・既存配布物の差し替えはプレビュー対象外です。

## 現時点での差分

Python 版の初回チュートリアル、設定画面でのホットキー入力・フォルダー編集、Windows ログイン時の自動起動、自動アップデートは未移植です。主要な音量制御は自動テストで検証していますが、通常のゲーム環境での動作が確認できるまでは既定の読み取りモードを推奨します。
