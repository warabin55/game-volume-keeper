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
  <strong>日本語</strong> | <a href="README.en.md">English</a>
</p>

GameVolumeKeeper は、ゲームごとに Windows 音量ミキサーの音量を調整し、次回の起動時にその音量を復元する常駐アプリです。Windows 10 / 11（x64）向けの Rust 版です。自動計測には Windows のプロセスループバックが必要です。

## ダウンロード

[Releases](https://github.com/warabin55/game-volume-keeper/releases) で Rust 版のリリースを選び、同じリリースの **GameVolumeKeeper.exe** と **GameVolumeKeeper.exe.sha256** を書き込み可能なフォルダに保存します。通常は「Pre-release」の付いていない Rust 版を選んでください。BOOTH 用にまとめて取得する場合は **GameVolumeKeeper.zip** を選んでください。ZIP 内の実行ファイル名は `GameVolumeKeeper.exe` です。

そのフォルダで PowerShell を開き、次の結果が `True` になることを確認してください。一致しない場合は実行しないでください。

```powershell
(Get-FileHash .\GameVolumeKeeper.exe -Algorithm SHA256).Hash -eq ((Get-Content .\GameVolumeKeeper.exe.sha256 -Raw) -split '\s+')[0]
```

## Python 版から移行する場合は初回起動の前に

旧 Python 版の「更新」は使わず、Rust 版を別のフォルダにダウンロードしてください。設定を引き継ぐ場合は、プレビューを開く前に次の手順を行ってください。

1. 旧版の自動起動をオフにし、タスクトレイから終了します。旧版の `data\config.json` をバックアップしてください。
2. Rust 版も終了した状態で、以下のパスを旧版の設定ファイルに置き換えて実行します。

```powershell
Start-Process -FilePath .\GameVolumeKeeper.exe -ArgumentList '--import-python "C:\Games\GameVolumeKeeper\data\config.json"' -Wait -PassThru | Select-Object ExitCode
```

`ExitCode` が `0` なら取り込み成功です。取り込み先は `%LOCALAPPDATA%\GameVolumeKeeper-Rust\config.json` です。旧版の設定は変更せず、既存の Rust 設定にも上書き・統合しません。旧版の雑談モード（ダッキング）は Rust 版にはありません。

## 使い方

**音量を調整するには**、PowerShell で次のように起動します。毎回手動で起動する場合は、ショートカットのリンク先でも EXE のパスの後ろに半角スペースと `--armed` を追加できます。

```powershell
.\GameVolumeKeeper.exe --armed
```

- 自動起動に未登録の EXE をダブルクリックすると、ミキサーを変更しないプレビューになります。プレビューでも設定は保存されます。モードを切り替えるときは、タスクトレイからいったん終了してください。
- 新規設定で制御モードを初めて開いた場合、×を押すと「Windows 起動時に自動起動」がオンの状態で表示されます。不要ならチェックを外して確定してください。登録後は同じ EXE をダブルクリックしても制御モードになります。
- ゲームで音を再生し、設定画面の一覧を確認してください。Steam などの自動検出に対応しています。見つからない場合は「対象に追加」か対象フォルダの指定を使います。除外は自動検出より優先されます。
- 音量をまだ記憶していないゲームは、単一の再生セッションで音声取得を確認後、音量を一時的に最大 25%（設定した下限がそれより高い場合はその下限）に抑えます。元の音量が低ければ上げません。無音中は上げず、計測後に元の音量を超えない範囲で必要な分だけ徐々に戻します。検出前の出音は抑えられません。大きい音が続くと、記憶した音量は変えずに再生中の音量だけを一時的に下げます。小さめの音が続くと、記憶した音量を超えない範囲で徐々に戻します。無音中は戻しません。バイパスをオンにする、ゲームを除外する、またはアプリを終了する場合は、一時的に下がっていた音量がすぐ元に戻ることがあります。手動の「再計測」は目標 LUFS に合わせて設定し直すため、音量が上がることもあります。ゲームごとに手動で固定したり、非アクティブ時にミュートしたりできます。
- 初回計測と「再計測」は、計測中に最も大きかった 0.4 秒間の音を基準にします。既定では、初回は音が鳴っている区間を合計約6秒、手動の「再計測」は合計約15秒分使います。無音は数えないので、実際にかかる時間は長くなることがあります。爆発音など一度だけ鳴る音も計測中に鳴れば反映されます。以前に記憶した音量は自動で計算し直さないので、新しい基準を使いたいゲームは「再計測」中に大きな音が出る場面を再生してください。
- 「ミキサー設定を優先」（既定オフ）をオンにすると、新しく認識した再生セッションの音量が 100% 未満なら、自動の音量調整を見送ります。手動の再計測・固定と非アクティブ時の消音は別に使えます。

## 更新と開発

起動時に GitHub Releases を確認します。「更新」を選ぶと Rust 版の EXE をダウンロードし、SHA-256 を照合してから差し替えます。正式版はプレリリースに更新しません。公開 Rust 版は v0.3.0 からです。[更新手順と動作の詳細](rust/README.md) も参照してください。

ソースからビルドするには Windows x64 の Rust 1.88 以上（MSVC）と Microsoft C++ Build Tools を用意し、リポジトリ直下で実行します。Python は不要です。

```powershell
cargo test --locked --manifest-path rust/Cargo.toml
cargo build --release --locked --manifest-path rust/Cargo.toml
```

## コード署名とプライバシー

設定とログはローカルに保存します。配布ファイルのハッシュ照合は Windows のコード署名とは異なります。[コード署名方針とプライバシーポリシー](CODE_SIGNING.md) を参照してください。

**Free code signing provided by SignPath.io, certificate by SignPath Foundation**

## ライセンス

[MIT License](LICENSE)
