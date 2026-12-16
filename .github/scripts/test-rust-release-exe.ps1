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
$primaryFailure = $false
try {
    $child = Start-Process -FilePath $exePath -ArgumentList '--version' -RedirectStandardOutput $output -WindowStyle Hidden -PassThru
    try {
        if (!$child.WaitForExit(10000)) {
            if (!$child.HasExited) {
                try {
                    $child.Kill()
                    if (!$child.WaitForExit(5000)) {
                        Write-Warning 'Could not confirm that the timed-out executable exited' -WarningAction Continue
                    }
                } catch {
                    Write-Warning "Could not stop or wait for the timed-out executable: $_" -WarningAction Continue
                }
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
} catch {
    $primaryFailure = $true
    throw
} finally {
    try {
        Remove-Item -LiteralPath $output -ErrorAction Stop
    } catch {
        if (!$primaryFailure) { throw }
        Write-Warning "Could not remove temporary output file ${output}: $_" -WarningAction Continue
    }
}
