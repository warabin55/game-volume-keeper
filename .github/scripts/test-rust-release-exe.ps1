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
$expected = "SoundKeeper $($versions[0])"
$expectedPrivate = "SoundKeeper Private $($versions[0])"
$before = (Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash

$startInfo = New-Object System.Diagnostics.ProcessStartInfo
$startInfo.FileName = $exePath
$startInfo.Arguments = '--version'
$startInfo.UseShellExecute = $false
$startInfo.CreateNoWindow = $true
$startInfo.RedirectStandardOutput = $true
$child = [System.Diagnostics.Process]::Start($startInfo)
try {
    $output = $child.StandardOutput.ReadToEndAsync()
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
    if (!$output.Wait(1000)) { throw 'Timed out reading --version output' }
    $actual = $output.Result.TrimEnd([char[]] "`r`n")
    if ($actual -cne $expected -and $actual -cne $expectedPrivate) {
        throw "Expected '$expected' or '$expectedPrivate' from --version. Got '$actual'."
    }
    if ((Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash -cne $before) {
        throw 'Packaged executable changed during smoke check'
    }
} finally {
    $child.Dispose()
}
