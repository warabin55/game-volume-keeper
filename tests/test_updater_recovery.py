"""Exercise the updater without launching or modifying a real application."""

from __future__ import annotations

import base64
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from gvk import updater


TOKEN = "f" * 32


def test_ready_marker_only_for_pending_frozen_update(tmp_path, monkeypatch):
    exe = tmp_path / "GameVolumeKeeper.exe"
    marker = exe.with_name(f"{exe.name}.ready-{TOKEN}")
    monkeypatch.setattr(sys, "executable", str(exe))
    monkeypatch.setenv("GVK_UPDATE_TOKEN", TOKEN)
    monkeypatch.setattr(updater, "can_self_update", lambda: False)
    updater.mark_update_ready()
    assert not marker.exists()

    monkeypatch.setattr(updater, "can_self_update", lambda: True)
    monkeypatch.setenv("GVK_UPDATE_TOKEN", "../invalid")
    updater.mark_update_ready()
    assert not marker.exists()

    monkeypatch.setenv("GVK_UPDATE_TOKEN", TOKEN)
    updater.mark_update_ready()
    assert marker.read_text(encoding="ascii") == TOKEN
    assert "GVK_UPDATE_TOKEN" not in os.environ
    assert not marker.with_name(f"{marker.name}.tmp").exists()


def test_launch_rejects_non_sibling_stage_and_encodes_helper(tmp_path, monkeypatch):
    exe = tmp_path / "GameVolumeKeeper.exe"
    calls = []
    monkeypatch.setattr(updater.subprocess, "Popen", lambda *args, **opts: calls.append((args, opts)))
    with pytest.raises(ValueError):
        updater.launch_self_replace_helper(exe, exe)
    with pytest.raises(ValueError):
        updater.launch_self_replace_helper(tmp_path / "other" / "stage.exe", exe)
    assert not calls

    updater.launch_self_replace_helper(exe.with_suffix(".new"), exe, parent_pid=42)
    (argv,), options = calls[0]
    assert "-EncodedCommand" in argv
    script = base64.b64decode(argv[-1]).decode("utf-16-le")
    assert "$pidToWait = 42;" in script
    assert options["stdin"] == subprocess.DEVNULL


_FAKE_START_PROCESS = r"""
function Get-Process {
    param($Id)
    if ($env:GVK_TEST_SCENARIO -eq 'original-still-running') {
        $proc = [PSCustomObject]@{}
        $proc | Add-Member ScriptMethod WaitForExit { param($timeout) return $false }
        return $proc
    }
}
function Start-Sleep { param($Milliseconds) }
function Start-Process {
    param($FilePath, $ArgumentList, $WindowStyle, [switch]$PassThru)
    $expectedArgs = if ($PassThru) { '--background' } else { 'tray' }
    if ($ArgumentList -ne $expectedArgs) { throw 'Update restart must stay in the tray' }
    $content = [IO.File]::ReadAllText($FilePath)
    $inherited = [Environment]::GetEnvironmentVariable('GVK_UPDATE_TOKEN')
    $record = ('{0}:{1}:{2}' -f $content, [IO.File]::Exists($oldFile), $inherited)
    [IO.File]::AppendAllText($env:GVK_TEST_EVENTS, $record + [Environment]::NewLine)
    if (-not $PassThru) { return }
    if ($env:GVK_TEST_SCENARIO -eq 'launch-failed') { throw 'Simulated launch failure' }
    if ($env:GVK_TEST_SCENARIO -eq 'restore-locked') {
        $script:heldFile = [IO.File]::Open($FilePath, 'Open', 'Read', 'None')
        throw 'Simulated launch failure while binary cannot be replaced'
    }
    $proc = [PSCustomObject]@{
        HasExited = ($env:GVK_TEST_SCENARIO -eq 'exited-early')
        StartTime = [DateTime]::Now
        Id = -1
    }
    $proc | Add-Member ScriptMethod WaitForExit {
        param($timeout)
        return ($env:GVK_TEST_SCENARIO -eq 'exited-after-ready')
    }
    if ($env:GVK_TEST_SCENARIO -in @('ready', 'exited-after-ready')) {
        [IO.File]::WriteAllText($readyFile, $inherited)
    }
    return $proc
}
"""


@pytest.mark.skipif(
    sys.platform != "win32" or shutil.which("powershell.exe") is None,
    reason="requires Windows PowerShell",
)
@pytest.mark.parametrize(
    ("scenario", "expected_code", "expected_file", "expected_starts"),
    [
        ("ready", 0, "new", [f"new:True:{TOKEN}"]),
        ("launch-failed", 1, "old", [f"new:True:{TOKEN}", "old:False:"]),
        ("restore-locked", 1, "new", [f"new:True:{TOKEN}"]),
        ("exited-early", 1, "old", [f"new:True:{TOKEN}", "old:False:"]),
        ("exited-after-ready", 1, "old", [f"new:True:{TOKEN}", "old:False:"]),
        ("no-readiness", 1, "old", [f"new:True:{TOKEN}", "old:False:"]),
        ("stage-missing", 1, "old", ["old:False:"]),
        ("original-still-running", 1, "old", []),
    ],
)
def test_powershell_replace_and_recovery(tmp_path, scenario, expected_code, expected_file, expected_starts):
    target = tmp_path / "app's \u65e5\u672c\u8a9e.exe"
    target.write_text("old", encoding="ascii")
    staged = target.with_suffix(".new")
    if scenario != "stage-missing":
        staged.write_text("new", encoding="ascii")
    previous_backup = target.with_suffix(".exe.old")
    previous_backup.write_text("legacy", encoding="ascii")
    event_file = tmp_path / "events.txt"
    env = {
        **os.environ,
        "GVK_TEST_SCENARIO": scenario,
        "GVK_TEST_EVENTS": str(event_file),
    }
    env.pop("GVK_UPDATE_TOKEN", None)
    script = _FAKE_START_PROCESS + updater._replace_script(
        staged, target, 12345, TOKEN,
        startup_timeout_ms=0 if scenario == "no-readiness" else 500,
        ready_grace_ms=0,
    )
    encoded = base64.b64encode(script.encode("utf-16-le")).decode("ascii")
    result = subprocess.run(
        ["powershell.exe", "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        env=env,
        timeout=15,
        check=False,
    )
    assert result.returncode == expected_code, result.stderr
    assert target.read_text(encoding="ascii") == expected_file
    events = event_file.read_text(encoding="ascii").splitlines() if event_file.exists() else []
    assert events == expected_starts
    assert previous_backup.read_text(encoding="ascii") == "legacy"
    backups = list(tmp_path.glob("*.old-*"))
    if scenario == "restore-locked":
        assert len(backups) == 1
        assert backups[0].read_text(encoding="ascii") == "old"
        assert "Automatic recovery failed" in (
            tmp_path / "logs" / "game-volume-keeper-update.log"
        ).read_text(encoding="utf-8")
    else:
        assert not backups
    assert not list(tmp_path.glob("*.ready-*"))
    if scenario == "original-still-running":
        assert staged.read_text(encoding="ascii") == "new"
