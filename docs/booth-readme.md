# GameVolumeKeeper

Windows 10 / 11（64bit）向けのゲーム音量調整ツールです。このZIPには現行のRust版が入っています。

1. ZIPを、書き込み可能なフォルダに展開します。
2. `GameVolumeKeeper.exe` をダブルクリックすると、初回は音量を変更しないプレビューで開きます。
3. ゲームの音量を自動調整するには、トレイから終了し、展開先のPowerShellで次のように起動します。

```powershell
.\GameVolumeKeeper.exe --armed
```

同梱の `GameVolumeKeeper.exe.sha256` で実行ファイルを確認できます。旧Python版を置き換える場合は先に旧版の自動起動をオフにして終了し、設定を引き継ぐ場合は[移行手順](https://github.com/warabin55/game-volume-keeper#python-版から移行する場合は初回起動の前に)を参照してください。移行手順の実行ファイル名は `GameVolumeKeeper.exe` に読み替えてください。
