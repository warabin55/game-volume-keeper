[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $Executable,
    [string[]] $CargoArgs = @()
)

$ErrorActionPreference = 'Stop'
$exePath = (Get-Item -LiteralPath $Executable).FullName
$metadata = & cargo @CargoArgs metadata --locked --no-deps --format-version 1
if ($LASTEXITCODE -ne 0) { throw 'Cannot read crate version' }
$versions = @(($metadata | ConvertFrom-Json).packages | Where-Object name -CEQ 'game-volume-keeper-rust' | ForEach-Object version)
if ($versions.Count -ne 1 -or !$versions[0]) { throw 'Expected one crate version' }
$expected = "GameVolumeKeeper Rust $($versions[0])"
$before = (Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash
$output = [IO.Path]::GetTempFileName()
try {
    $child = Start-Process -FilePath $exePath -ArgumentList '--version' -RedirectStandardOutput $output -WindowStyle Hidden -PassThru
    try {
        if (!$child.WaitForExit(10000)) {
            if (!$child.HasExited) {
                try { $child.Kill() } catch { if (!$child.HasExited) { throw } }
            }
            throw 'Packaged executable timed out in --version'
        }
        if ($child.ExitCode -ne 0) { throw "Packaged executable returned exit code $($child.ExitCode)" }
        $actual = [IO.File]::ReadAllText($output).TrimEnd([char[]] "`r`n")
        if ($actual -cne $expected) { throw "Packaged executable did not print the expected version: $expected" }
        if ((Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash -cne $before) {
            throw 'Packaged executable changed during smoke check'
        }
    } finally {
        $child.Dispose()
    }
} finally {
    Remove-Item -LiteralPath $output
}
