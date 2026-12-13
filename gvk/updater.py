"""GitHub Releases を使った自動アップデート確認・検証・差し替えモジュール。"""

from __future__ import annotations

import base64
import hashlib
import json
import logging
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Callable

from gvk import __version__

log = logging.getLogger(__name__)

GITHUB_REPO = "warabin55/game-volume-keeper"
LATEST_RELEASE_API = f"https://api.github.com/repos/{GITHUB_REPO}/releases/latest"
EXE_ASSET_NAME = "GameVolumeKeeper.exe"
SHA256_ASSET_NAME = "GameVolumeKeeper.exe.sha256"


@dataclass(frozen=True)
class UpdateInfo:
    """GitHub Releases から取得した最新リリース情報。"""

    current_version: str
    latest_version: str
    has_update: bool
    release_url: str
    exe_url: str | None = None
    sha256_url: str | None = None
    notes: str = ""


def parse_version(ver: str) -> tuple[int, ...]:
    """'v0.2.0' / '0.2.0' のようなバージョン文字列を比較用タプルへ変換する。"""
    cleaned = ver.strip().lstrip("vV")
    nums = [int(x) for x in re.findall(r"\d+", cleaned)]
    return tuple(nums) if nums else (0,)


def is_newer_version(latest: str, current: str) -> bool:
    """latest が current より新しければ True を返す。"""
    a = parse_version(latest)
    b = parse_version(current)
    max_len = max(len(a), len(b))
    a_pad = a + (0,) * (max_len - len(a))
    b_pad = b + (0,) * (max_len - len(b))
    return a_pad > b_pad


def _http_get_bytes(url: str, timeout: float = 15.0) -> bytes:
    req = urllib.request.Request(
        url,
        headers={
            "User-Agent": f"GameVolumeKeeper/{__version__}",
            "Accept": "application/vnd.github+json",
        },
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read()


def check_for_update(
    current_version: str = __version__,
    *,
    api_url: str = LATEST_RELEASE_API,
    timeout: float = 10.0,
    fetcher: Callable[[str, float], bytes] = _http_get_bytes,
) -> UpdateInfo:
    """GitHub Releases の最新バージョンを確認する。"""
    raw = fetcher(api_url, timeout)
    data = json.loads(raw.decode("utf-8"))
    tag = str(data.get("tag_name") or "").strip()
    latest = tag.lstrip("vV") or current_version
    release_url = str(data.get("html_url") or f"https://github.com/{GITHUB_REPO}/releases/latest")
    notes = str(data.get("body") or "").strip()

    exe_url: str | None = None
    sha256_url: str | None = None
    for asset in data.get("assets") or []:
        name = str(asset.get("name") or "")
        url = str(asset.get("browser_download_url") or "")
        if name == EXE_ASSET_NAME and url:
            exe_url = url
        elif name == SHA256_ASSET_NAME and url:
            sha256_url = url

    return UpdateInfo(
        current_version=current_version,
        latest_version=latest,
        has_update=is_newer_version(latest, current_version),
        release_url=release_url,
        exe_url=exe_url,
        sha256_url=sha256_url,
        notes=notes,
    )


def _extract_sha256(text: str) -> str | None:
    match = re.search(r"\b([0-9a-fA-F]{64})\b", text)
    return match.group(1).lower() if match else None


def download_and_verify_update(
    info: UpdateInfo,
    dest_path: Path,
    *,
    timeout: float = 120.0,
    fetcher: Callable[[str, float], bytes] = _http_get_bytes,
) -> Path:
    """新しい exe をダウンロードし、PE ヘッダおよび SHA256 を検証して dest_path へ保存する。"""
    if not info.exe_url:
        raise ValueError("リリースに GameVolumeKeeper.exe が見つかりません")

    expected_sha: str | None = None
    if info.sha256_url:
        sha_raw = fetcher(info.sha256_url, 15.0).decode("ascii", errors="replace")
        expected_sha = _extract_sha256(sha_raw)
        if not expected_sha:
            raise ValueError("SHA256 チェックサムの形式が不正です")

    exe_bytes = fetcher(info.exe_url, timeout)
    if len(exe_bytes) < 1024 or not exe_bytes.startswith(b"MZ"):
        raise ValueError("ダウンロードしたファイルが有効な Windows 実行ファイルではありません")

    actual_sha = hashlib.sha256(exe_bytes).hexdigest().lower()
    if expected_sha is not None and actual_sha != expected_sha:
        raise ValueError(
            f"SHA256 検証に失敗しました (expected={expected_sha[:12]}..., actual={actual_sha[:12]}...)"
        )

    dest_path.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest_path.with_suffix(dest_path.suffix + ".tmp")
    try:
        tmp.write_bytes(exe_bytes)
        os.replace(tmp, dest_path)
    except Exception:
        try:
            tmp.unlink(missing_ok=True)
        except OSError:
            pass
        raise
    log.info("アップデートファイルを検証・保存しました: %s (sha256=%s)", dest_path, actual_sha)
    return dest_path


def can_self_update() -> bool:
    """単一 .exe（PyInstaller frozen）として実行中なら True。"""
    return bool(getattr(sys, "frozen", False))


_UPDATE_TOKEN_ENV = "GVK_UPDATE_TOKEN"


def _pending_update_token() -> str | None:
    token = os.environ.get(_UPDATE_TOKEN_ENV)
    if can_self_update() and token is not None and re.fullmatch(r"[0-9a-f]{32}", token):
        return token
    return None


def is_update_restart() -> bool:
    """Detect restarts from an older updater that does not pass a CLI flag."""
    return _pending_update_token() is not None


def mark_update_ready() -> None:
    """音声ワーカー起動後、更新ヘルパーへ今回の起動成功を通知する。"""
    token = _pending_update_token()
    if token is None:
        return
    target = Path(sys.executable).resolve()
    ready = target.with_name(f"{target.name}.ready-{token}")
    temporary = ready.with_name(f"{ready.name}.tmp")
    try:
        temporary.write_text(token, encoding="ascii")
        temporary.replace(ready)
    except OSError:
        log.warning("アップデート起動確認を記録できませんでした", exc_info=True)
        return
    finally:
        try:
            temporary.unlink(missing_ok=True)
        except OSError:
            pass
    os.environ.pop(_UPDATE_TOKEN_ENV, None)


_REPLACE_SCRIPT = r"""
$ErrorActionPreference = 'Stop'
function Write-UpdateLog([string]$message) {
    try {
        $logDir = Join-Path ([IO.Path]::GetDirectoryName($target)) 'logs'
        [IO.Directory]::CreateDirectory($logDir) | Out-Null
        $line = ('{0:o} {1}' -f [DateTime]::Now, $message) + [Environment]::NewLine
        [IO.File]::AppendAllText((Join-Path $logDir 'game-volume-keeper-update.log'), $line)
    } catch { }
}
function Restore-Previous {
    for ($i = 0; $i -lt 20; $i++) {
        try {
            if ([IO.File]::Exists($target)) {
                [IO.File]::Replace($oldFile, $target, [NullString]::Value, $true)
            } else {
                [IO.File]::Move($oldFile, $target)
            }
            return
        } catch {
            if ($i -eq 19) { throw }
            Start-Sleep -Milliseconds 300
        }
    }
}
# The old app must be gone before touching the binary. If the bootloader
# still holds it briefly, retry the atomic swap without discarding backups.
$parent = Get-Process -Id $pidToWait -ErrorAction SilentlyContinue
if ($null -ne $parent -and -not $parent.WaitForExit($parentTimeoutMs)) {
    Write-UpdateLog 'Update cancelled: original process did not exit.'
    exit 1
}
$started = $null
$startedAt = $null
try {
    for ($i = 0; $i -lt 20; $i++) {
        try {
            [IO.File]::Replace($newFile, $target, $oldFile, $true)
            break
        } catch {
            if ($i -eq 19 -or [IO.File]::Exists($oldFile) -or -not [IO.File]::Exists($target)) {
                throw
            }
            Start-Sleep -Milliseconds 300
        }
    }
    $env:GVK_UPDATE_TOKEN = $token
    $env:PYINSTALLER_RESET_ENVIRONMENT = '1'
    try {
        $started = Start-Process -FilePath $target -ArgumentList '--background' -WindowStyle Hidden -PassThru
        $startedAt = $started.StartTime
    } finally {
        Remove-Item Env:GVK_UPDATE_TOKEN -ErrorAction SilentlyContinue
    }
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while ($timer.ElapsedMilliseconds -lt $startupTimeoutMs) {
        if ($started.HasExited) { throw 'The updated process exited before startup completed.' }
        if ([IO.File]::Exists($readyFile) -and [IO.File]::ReadAllText($readyFile) -eq $token) {
            if ($started.WaitForExit($readyGraceMs)) {
                throw 'The updated process exited immediately after startup.'
            }
            try {
                [IO.File]::Delete($oldFile)
            } catch {
                Write-UpdateLog ("Updated process is ready; backup retained: " + $oldFile)
            }
            exit 0
        }
        Start-Sleep -Milliseconds 200
    }
    throw 'Timed out waiting for startup confirmation.'
} catch {
    Write-UpdateLog ("Update failed: " + $_.Exception.Message)
    if ([IO.File]::Exists($oldFile)) {
        try {
            if ($null -ne $started -and -not $started.HasExited) {
                # Stop only the same launched app; the one-file bootloader owns
                # a child process that must release the executable as well.
                $current = Get-Process -Id $started.Id -ErrorAction SilentlyContinue
                if ($null -ne $current -and $null -ne $startedAt -and
                    $current.StartTime -eq $startedAt -and $current.Path -eq $target) {
                    $taskkill = Join-Path $env:SystemRoot 'System32\taskkill.exe'
                    try {
                        $ErrorActionPreference = 'Continue'
                        & $taskkill /PID $started.Id /T /F 2>$null | Out-Null
                    } finally {
                        $ErrorActionPreference = 'Stop'
                    }
                }
            }
            Restore-Previous
            Write-UpdateLog 'Previous executable restored.'
            Start-Process -FilePath $target -ArgumentList 'tray' -WindowStyle Hidden
        } catch {
            Write-UpdateLog ("Automatic recovery failed. Check for the backup at " + $oldFile + ": " +
                $_.Exception.Message)
        }
    } elseif ([IO.File]::Exists($target)) {
        # Swap never took place; reopen the unchanged original.
        try { Start-Process -FilePath $target -ArgumentList 'tray' -WindowStyle Hidden } catch {
            Write-UpdateLog ("Could not reopen the original executable: " + $_.Exception.Message)
        }
    }
    exit 1
} finally {
    try { [IO.File]::Delete($readyFile) } catch { }
}
"""


def _replace_script(
    new_file: Path,
    target: Path,
    parent_pid: int,
    token: str,
    *,
    parent_timeout_ms: int = 30_000,
    startup_timeout_ms: int = 45_000,
    ready_grace_ms: int = 2_000,
) -> str:
    def ps_quote(value: str | Path) -> str:
        return "'" + str(value).replace("'", "''") + "'"

    old_file = target.with_name(f"{target.name}.old-{token}")
    ready_file = target.with_name(f"{target.name}.ready-{token}")
    return (
        f"$pidToWait = {int(parent_pid)}; $parentTimeoutMs = {int(parent_timeout_ms)}; "
        f"$startupTimeoutMs = {int(startup_timeout_ms)}; $readyGraceMs = {int(ready_grace_ms)}; "
        f"$target = {ps_quote(target)}; $newFile = {ps_quote(new_file)}; "
        f"$oldFile = {ps_quote(old_file)}; $readyFile = {ps_quote(ready_file)}; "
        f"$token = {ps_quote(token)};\n" + _REPLACE_SCRIPT
    )


def launch_self_replace_helper(
    new_exe: Path,
    target_exe: Path | None = None,
    parent_pid: int | None = None,
) -> None:
    """通常終了を待ち、差し替え後の起動確認まで旧版を保持する。"""
    target = (target_exe or Path(sys.executable)).resolve()
    new_file = new_exe.resolve()
    if new_file == target or new_file.parent != target.parent:
        raise ValueError("更新ファイルは実行中の exe と同じフォルダーの別ファイルにしてください")
    pid = os.getpid() if parent_pid is None else parent_pid
    ps_script = _replace_script(new_file, target, pid, uuid.uuid4().hex)
    encoded = base64.b64encode(ps_script.encode("utf-16-le")).decode("ascii")

    flags = (
        getattr(subprocess, "CREATE_NO_WINDOW", 0)
        | getattr(subprocess, "DETACHED_PROCESS", 0)
        | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
    )
    subprocess.Popen(
        [
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
            encoded,
        ],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=flags,
        close_fds=True,
    )
    log.info("自動アップデート差し替えヘルパーを起動しました (target=%s)", target)
