# GameVolumeKeeper

Windows 10 / 11（64bit）向けのゲーム音量調整ツールです。このZIPには現行のRust版が入っています。自動計測には Windows のプロセスループバックが必要です。

1. ZIPを、書き込み可能なフォルダに展開します。
2. ミキサーの音量やミュートを変更しないプレビューで開くには、展開先のPowerShellで `./GameVolumeKeeper.exe --preview` を実行します。プレビューでも設定は保存されます。
3. ゲームの音量を自動調整するには、トレイから終了し、展開先のPowerShellで次のように起動します。

```powershell
.\GameVolumeKeeper.exe --armed
```

同梱の `GameVolumeKeeper.exe.sha256` で実行ファイルを確認できます。
