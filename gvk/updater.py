"""GitHub Releases を使った自動アップデート確認・検証・差し替えモジュール。"""

from __future__ import annotations

import hashlib
import json
import logging
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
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


def cleanup_old_binary(exe_path: Path | None = None) -> None:
    """前回アップデート時の退避ファイル（.old）が残っていれば削除する。"""
    if exe_path is None:
        if not can_self_update():
            return
        exe_path = Path(sys.executable).resolve()
    old_path = exe_path.with_suffix(exe_path.suffix + ".old")
    if old_path.exists():
        try:
            old_path.unlink()
            log.info("旧バイナリを削除しました: %s", old_path)
        except OSError:
            pass


def launch_self_replace_helper(
    new_exe: Path,
    target_exe: Path | None = None,
    parent_pid: int | None = None,
) -> None:
    """親プロセス終了後に exe を差し替えて再起動する非表示ヘルパーを起動する。"""
    target = (target_exe or Path(sys.executable)).resolve()
    new_file = new_exe.resolve()
    old_file = target.with_suffix(target.suffix + ".old")
    pid = os.getpid() if parent_pid is None else parent_pid

    def _ps_quote(p: Path) -> str:
        return "'" + str(p).replace("'", "''") + "'"

    ps_script = (
        f"$pidToWait = {int(pid)}; "
        f"$target = {_ps_quote(target)}; "
        f"$newFile = {_ps_quote(new_file)}; "
        f"$oldFile = {_ps_quote(old_file)}; "
        "for ($i = 0; $i -lt 75; $i++) { "
        "  if (-not (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue)) { break } "
        "  Start-Sleep -Milliseconds 200 "
        "} "
        "Start-Sleep -Milliseconds 300; "
        "for ($r = 0; $r -lt 20; $r++) { "
        "  try { "
        "    if (Test-Path -LiteralPath $oldFile) { Remove-Item -LiteralPath $oldFile -Force -ErrorAction SilentlyContinue } "
        "    if (Test-Path -LiteralPath $target) { Move-Item -LiteralPath $target -Destination $oldFile -Force } "
        "    Move-Item -LiteralPath $newFile -Destination $target -Force; "
        "    Start-Process -FilePath $target; "
        "    break "
        "  } catch { "
        "    if ((-not (Test-Path -LiteralPath $target)) -and (Test-Path -LiteralPath $oldFile)) { "
        "      Move-Item -LiteralPath $oldFile -Destination $target -Force -ErrorAction SilentlyContinue "
        "    } "
        "    Start-Sleep -Milliseconds 300 "
        "  } "
        "}"
    )

    flags = (
        getattr(subprocess, "CREATE_NO_WINDOW", 0)
        | getattr(subprocess, "DETACHED_PROCESS", 0)
        | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
    )
    subprocess.Popen(
        [
            "powershell.exe",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-Command",
            ps_script,
        ],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=flags,
        close_fds=True,
    )
    log.info("自動アップデート差し替えヘルパーを起動しました (target=%s)", target)
