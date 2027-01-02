# SoundKeeper の Microsoft Store 提出準備

対象は Windows デスクトップ x64 のフルトラスト MSIX。ビルドはローカルで完結します。Partner Center での登録・提出・公開は担当者が手動で行います。

## ビルド

Rust MSVC、C++ Build Tools、Windows SDK（x64 の MakePri.exe と MakeAppx.exe）を用意します。リポジトリ直下から Windows PowerShell 5.1 で実行します。

```powershell
cargo build --release --locked --manifest-path rust/Cargo.toml
powershell -NoProfile -ExecutionPolicy Bypass -File .\packaging\msix\build-msix.ps1
```

既定の出力は `rust\target\msix\SoundKeeper_0.4.1.0_x64.msix`。これはプレースホルダーを使った未署名の組み立て確認用です。ビルド済みの `game-volume-keeper-rust.exe`、マニフェスト、PNG、倍率別リソースの索引だけをパッケージに入れます。中間ファイルも同じ出力フォルダーに置くため、ビルドは一つずつ実行します。

**提出時はバージョンを上書きしてください。** [Store のバージョン規則](https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/package-version-numbering?pivots=store-installer-msix)では先頭は 1 以上、末尾は 0、各要素は最大 65535 です。例としてアプリ 0.4.1 にパッケージ 1.4.1.0 を割り当てます。以降も既提出版から単調に上げてください。EXE の `--version` は引き続き `SoundKeeper 0.4.1` です。

Partner Center で予約した製品の ID 情報から 3 項目を正確に転記します。下の例を実値に置き換え、作成された MSIX 内の AppxManifest.xml を再確認してください。

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\packaging\msix\build-msix.ps1 `
    -Identity 'REPLACE-WITH-STORE-IDENTITY' `
    -Publisher 'CN=REPLACE-WITH-STORE-PUBLISHER' `
    -PublisherDisplayName 'REPLACE-WITH-PUBLISHER-DISPLAY-NAME' `
    -Version 1.4.1.0
```

[Store 提出時の署名](https://learn.microsoft.com/en-us/windows/msix/package/sign-msix-package-guide)は Microsoft が行います。Partner Center の製品で新しい申請を作成し、パッケージ欄に提出用の未署名 MSIX をアップロードします。検証結果、公開範囲、価格、ストア掲載情報、認定メモを確認してから手動で提出します。既存の EXE 配布用の署名手順とは独立しています。

## サイドロード検証

隔離したテスト環境で、マニフェストの Publisher と Subject が一致するコード署名証明書を使用します。テスト機が証明書を信頼していることを確認します。自己署名なら公開証明書だけをテスト機のローカルコンピューターの「信頼されたユーザー」に登録します。秘密鍵は共有しません。以下は Windows SDK の SignTool が PATH にあり、現在のユーザーの個人証明書ストアに秘密鍵がある場合の例です。

```powershell
$test = '.\rust\target\msix\SoundKeeper-test.msix'
Copy-Item -LiteralPath '.\rust\target\msix\SoundKeeper_1.4.1.0_x64.msix' -Destination $test
signtool.exe sign /fd SHA256 /sha1 '<テスト用証明書の拇印>' $test
signtool.exe verify /pa /v $test
Add-AppxPackage -Path $test
```

テスト用の署名済みコピーは提出に使いません。クリーン環境で起動・停止、音量調整、日英切替と再起動後の保持、更新表示、GitHub 更新通信が発生しないこと、アンインストールを確認します。自動計測にはプロセスループバック対応の Windows が必要です。Windows App Certification Kit でも検査します。

## 更新と既存版の互換性

[Microsoft Store Policies v7.20](https://learn.microsoft.com/en-us/windows/apps/publish/store-policies) の 10.2.9 は非ゲーム製品の EXE / MSI インストーラーを HTTPS の直接 URL で提出する場合の規定です。今回の提出経路は MSIX です。

- `GetCurrentPackageFullName` が未パッケージを示す場合だけ GitHub 更新を許可します。MSIX では起動時・手動の確認、ダウンロード、更新補助プロセス、自己置換を止め、設定画面とトレイで Store 管理と表示します。判定エラー時も自己更新を許可しません。
- MSIX はスタートメニューからの通常起動で制御モードになります。パッケージのバージョン依存パスを Run に書き込まず、この版でのログオン時の自動起動登録は無効です。
- GitHub / BOOTH 版は既存のプレビュー、`--armed`、Run 値 `GameVolumeKeeperRust`、起動時と手動の更新確認、承認後の SHA-256 検証・置換を維持します。ウィンドウ識別子と多重起動防止も共通です。
- 設定の論理パスは `%LOCALAPPDATA%\GameVolumeKeeper-Rust\config.json`。言語未指定の設定は `auto` として読めます。MSIX では [Windows の AppData リダイレクト](https://learn.microsoft.com/en-us/windows/msix/desktop/desktop-to-uwp-behind-the-scenes)により実際の保存先が分かれる場合があります。移行時は両方を終了し、既存設定をバックアップしてください。

## Partner Center 申請前チェックリスト

- [ ] **公開名** は `SoundKeeper`。製品名の予約、Identity Name、Publisher、PublisherDisplayName と提出用バージョンを照合した。
- [ ] **Ko-fi外部寄付リンク申告（10.8.2）** を行った。設定画面から利用者の操作でのみ [Ko-fi](https://ko-fi.com/warabin) に移動する。任意・特典なしで Microsoft は募集主体でもスポンサーでもない。外部決済の利用を申告し、リンク先に特典がないこと、事業者表示、利用者の認証と確認、該当する PCI DSS 要件を決済事業者側でも確認した。リンクの設置だけで審査適合は保証されない。
- [ ] **プライバシーポリシーURL** に [日英ポリシー](https://github.com/warabin55/game-volume-keeper/blob/main/PRIVACY_POLICY.md) を指定した。提出前に main へ反映し、未ログインで閲覧できることを確認した。
- [ ] **runFullTrust 審査メモ** に、Win32 の常駐アプリが WASAPI で再生セッションを列挙し、プロセスループバックで音量を端末内だけで測定し、ミキサー操作、ホットキー、トレイ、HUD を利用することを記載した。録音・音声送信・自己更新は行わない。初期設定とテスト方法も記載した。
- [ ] **対応言語** は ja-JP / en-US。両言語の掲載文、画像、端末要件、サポート先 [warabin の GitHub Issues](https://github.com/warabin55/game-volume-keeper/issues) を確認した。
- [ ] サイドロードと認定テストの結果を確認し、担当者が手動で提出する。

描画確認は PowerShell で `$env:SOUNDKEEPER_STORE_PREVIEW='1'` を設定し、`cargo test --locked --manifest-path rust/Cargo.toml store_previews` を実行します。PNG は `rust/target/store-i18n-preview/` に生成されます。
