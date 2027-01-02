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
  <strong>日本語</strong> | <a href="README.en.md">English</a>
</p>

SoundKeeper は、ゲームごとに Windows 音量ミキサーの音量を調整し、次回の起動時にその音量を復元する常駐アプリです。Windows 10 / 11（x64）向けの Rust 版です。自動計測には Windows のプロセスループバックが必要です。

## ダウンロード

[Releases](https://github.com/warabin55/game-volume-keeper/releases) で Rust 版のリリースを選び、同じリリースの **GameVolumeKeeper.exe** と **GameVolumeKeeper.exe.sha256** を書き込み可能なフォルダに保存します。通常は「Pre-release」の付いていない Rust 版を選んでください。BOOTH 用にまとめて取得する場合は **GameVolumeKeeper.zip** を選んでください。ZIP 内の実行ファイル名は `GameVolumeKeeper.exe` です。

そのフォルダで PowerShell を開き、次の結果が `True` になることを確認してください。一致しない場合は実行しないでください。

```powershell
(Get-FileHash .\GameVolumeKeeper.exe -Algorithm SHA256).Hash -eq ((Get-Content .\GameVolumeKeeper.exe.sha256 -Raw) -split '\s+')[0]
```

## 使い方

表示言語の「自動 (Windows)」では Windows の表示言語が日本語なら日本語、それ以外は英語になります。「日本語」「English」を選ぶとすぐに切り替わり、設定を保存します。

**音量を調整するには**、PowerShell で次のように起動します。毎回手動で起動する場合は、ショートカットのリンク先でも EXE のパスの後ろに半角スペースと `--armed` を追加できます。

```powershell
.\GameVolumeKeeper.exe --armed
```

- 自動起動に未登録の EXE をダブルクリックすると、ミキサーを変更しないプレビューになります。プレビューでも設定は保存されます。モードを切り替えるときは、タスクトレイからいったん終了してください。
- 新規設定で制御モードを初めて開いた場合、×を押すと「Windows 起動時に自動起動」がオンの状態で表示されます。不要ならチェックを外して確定してください。登録後は同じ EXE をダブルクリックしても制御モードになります。
- 新規・更新後に制御モードの設定画面を初めて開くと、調整対象を選べます。既定は「ゲームのみ（このまま）」です。「すべての音声アプリにも適用」は「対象フォルダ・除外設定」でいつでも変更できます。除外したアプリは対象になりません。
- 手動音量はスライダーを動かすとすぐに反映されます。離すと「起動中の音声アプリ」では選んだ再生セッションだけに固定し、「記憶済みゲーム一覧」ではゲームごとに保存します。キー操作は毎回確定します。計測済みの音量を基準にするには「目標基準に設定」を選びます。
- ゲームで音を再生し、設定画面の一覧を確認してください。Steam などの自動検出に対応しています。見つからない場合は「対象に追加」か対象フォルダの指定を使います。除外は自動検出より優先されます。
- 音量をまだ記憶していないゲームは、有効な再生セッションを確認でき、そのうち再生中の1つから音声を取得した後、ゲーム音量を最大約71%（設定下限がこれより高い場合はその値）に抑えて計測を始めます。すでにそれ以下なら開始時の音量を変えません。設定画面で変更できる有音時間（既定30秒）の間、音量を少しずつ調整し、決まった値を保存します。無音中は増音せず、計測前の音量を超えません。最初の有音で計測を開始してから、設定時間の約3倍（既定約90秒）で結果が出なければ保存しません。同じ再生セッションでは自動で測り直さず、次回の起動時に再試行します。計測の終わりに大きな減音が必要になった場合も、数秒かけて段階的に反映します。保存した音量は次回起動時に使い、プレイ中の場面の変化では調整しません。
- 初回計測では普段の音と短時間に大きかった音を別々に見ます。音が鳴っていない時間は数えないため、完了までの実時間は長くなることがあります。未検出・未計測の爆音を防ぐ機能ではありません。一覧やホットキーからの手動の「再計測」も、初回と同じ有音時間を使い、測りながら音量を少しずつ調整します。再計測の結果、以前より音量が上がることもあります。既存の記憶音量や手動固定は、再計測が成功して結果を保存するまで変えません。
- 「初期音量設定」の試聴とゲームの計測は、どちらも0.4秒ごとの大きめの音を基準に目標音量へ合わせます。音の内容やWindowsの出力経路、音量の調整範囲により、すべての場面が同じ音量に聞こえるわけではありません。記憶済みの音量は自動で計算し直しません。新しい基準で見直すには「再計測」を使ってください。
- 「ミキサー設定を優先」（既定オフ）をオンにすると、新しく認識した再生セッションの音量が 100% 未満なら、自動の音量調整を見送ります。手動の再計測・固定と非アクティブ時の消音は別に使えます。

## 更新と開発

GitHub / BOOTH 版は起動時に GitHub Releases を確認します。MSIX 版の更新は Microsoft Store が管理します。「更新」を選ぶと Rust 版の EXE をダウンロードし、SHA-256 を照合してから差し替えます。正式版はプレリリースに更新しません。公開 Rust 版は v0.3.0 からです。[更新手順と動作の詳細](rust/README.md) も参照してください。

ソースからビルドするには Windows x64 の Rust 1.88 以上（MSVC）と Microsoft C++ Build Tools を用意し、リポジトリ直下で実行します。

```powershell
cargo test --locked --manifest-path rust/Cargo.toml
cargo build --release --locked --manifest-path rust/Cargo.toml
```

## コード署名とプライバシー

設定とログはローカルに保存します。配布ファイルのハッシュ照合は Windows のコード署名とは異なります。[コード署名方針](CODE_SIGNING.md)と[プライバシーポリシー](PRIVACY_POLICY.md) を参照してください。

**Free code signing provided by SignPath.io, certificate by SignPath Foundation**

## ライセンス

[MIT License](LICENSE)
