[CmdletBinding()]
param([string[]] $CargoArgs = @())

$names = @(
    'update_install::tests::isolated_update_and_rollback'
    'update_install::tests::expired_ui_update_does_not_quit_or_replace_executable'
    'update_install::tests::late_ack_does_not_replace_on_normal_exit'
)

foreach ($name in $names) {
    $listed = & cargo @CargoArgs test --locked $name -- --ignored --exact --list
    if ($LASTEXITCODE -ne 0) { throw "Could not list ignored test: $name" }
    if (@($listed | Where-Object { $_ -ceq "${name}: test" }).Count -ne 1) {
        throw "Expected exactly one ignored test named $name"
    }
    & cargo @CargoArgs test --locked $name -- --ignored --exact
    if ($LASTEXITCODE -ne 0) { throw "Ignored test failed: $name" }
}
