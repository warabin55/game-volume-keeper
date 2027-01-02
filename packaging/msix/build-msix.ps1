[CmdletBinding()]
param(
    [Alias('IdentityName')][ValidateNotNullOrEmpty()][string]$Identity,
    [ValidateNotNullOrEmpty()][string]$Publisher,
    [ValidateNotNullOrEmpty()][string]$PublisherDisplayName,
    [ValidatePattern('^\d{1,5}\.\d{1,5}\.\d{1,5}\.0$')][string]$Version
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
$targetDir = Join-Path $root 'rust\target'
$exe = Get-Item -LiteralPath (Join-Path $targetDir 'release\game-volume-keeper-rust.exe')
$kits = (Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue).KitsRoot10
if (!$kits) { $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10' }
$sdk = Get-ChildItem -LiteralPath (Join-Path $kits 'bin') -Directory |
    Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' -and
        (Test-Path -LiteralPath (Join-Path $_.FullName 'x64\makeappx.exe')) -and
        (Test-Path -LiteralPath (Join-Path $_.FullName 'x64\makepri.exe')) } |
    Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
if (!$sdk) { throw 'Windows SDK の x64 MakeAppx.exe と MakePri.exe が見つかりません。' }
$makeAppx = Join-Path $sdk.FullName 'x64\makeappx.exe'
$makePri = Join-Path $sdk.FullName 'x64\makepri.exe'
[xml]$manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'AppxManifest.xml') -Raw -Encoding UTF8
$id = $manifest.Package.Identity
if ($Identity) { $id.Name = $Identity }
if ($Publisher) { $id.Publisher = $Publisher }
if ($PublisherDisplayName) { $manifest.Package.Properties.PublisherDisplayName = $PublisherDisplayName }
if ($Version) { $id.Version = $Version }
if ($manifest.Package.Applications.Application.Executable -cne $exe.Name) { throw 'EXE 名が一致しません。' }
$outDir = [IO.Directory]::CreateDirectory((Join-Path $targetDir 'msix')).FullName
$output = Join-Path $outDir "SoundKeeper_$($id.Version)_x64.msix"
$xmlPath = Join-Path $outDir 'AppxManifest.xml'
$manifest.Save($xmlPath)
# 高 DPI とタスクバー用アイコンをリソース索引にまとめる。
$config = Join-Path $outDir 'priconfig.xml'
$pri = Join-Path $outDir 'resources.pri'
& $makePri createconfig /cf $config /dq ja-JP /o
if ($LASTEXITCODE -ne 0) { throw 'リソース設定を作成できません。' }
[xml]$index = Get-Content -LiteralPath $config -Raw -Encoding UTF8
# 単一 MSIX ですべての倍率を解決する。ビルド用スクリプトは索引に含めない。
$null = $index.resources.RemoveChild($index.resources.packaging)
$index.Save($config)
$resources = Join-Path $outDir 'resources'
$assetDir = [IO.Directory]::CreateDirectory((Join-Path $resources 'Assets')).FullName
$icons = Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'Assets') -File -Filter '*.png'
$icons | Copy-Item -Destination $assetDir -Force
& $makePri new /pr $resources /cf $config /mn $xmlPath /of $pri /o
if ($LASTEXITCODE -ne 0) { throw 'リソース索引を作成できません。' }
# 出力フォルダーの別ビルドや証明書などを混入させない。
$map = Join-Path $outDir 'files.txt'
$files = @('[Files]', ('"{0}" "AppxManifest.xml"' -f $xmlPath),
    ('"{0}" "{1}"' -f $exe.FullName, $exe.Name), ('"{0}" "resources.pri"' -f $pri))
$files += $icons |
    ForEach-Object { '"{0}" "Assets\{1}"' -f $_.FullName, $_.Name }
Set-Content -LiteralPath $map -Value $files -Encoding UTF8
Write-Output "Windows SDK $($sdk.Name)"
& $makeAppx pack /f $map /p $output /o
if ($LASTEXITCODE -ne 0) { throw 'MSIX の作成に失敗しました。' }
Write-Output "未署名パッケージを作成しました $output"
