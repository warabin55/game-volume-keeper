"""Windows スタートアップ（HKCU\\...\\Run）の登録・解除ユーティリティ。"""

from __future__ import annotations

import logging
import sys
import threading
from pathlib import Path
from typing import Callable

try:
    import winreg
except ImportError:  # pragma: no cover - non-Windows fallback
    winreg = None  # type: ignore[assignment]

log = logging.getLogger(__name__)

RUN_KEY_PATH = r"Software\Microsoft\Windows\CurrentVersion\Run"
VALUE_NAME = "GameVolumeKeeper"


def _legacy_startup_command() -> str:
    exe = Path(sys.executable).resolve()
    if getattr(sys, "frozen", False):
        return f'"{exe}"'
    pyw = exe.with_name("pythonw.exe")
    runner = pyw if pyw.exists() else exe
    return f'"{runner}" -m gvk tray'


def build_startup_command() -> str:
    """Build a quiet login startup command for the current installation."""
    return f"{_legacy_startup_command()} --background"


def migrate_legacy_startup_command() -> None:
    """Add the background flag only to this installation's old Run entry."""
    if winreg is None:
        return
    legacy = _legacy_startup_command()

    def is_legacy(key) -> bool:
        value, kind = winreg.QueryValueEx(key, VALUE_NAME)
        return kind == winreg.REG_SZ and isinstance(value, str) and value.casefold() == legacy.casefold()

    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY_PATH, 0, winreg.KEY_READ) as key:
            if not is_legacy(key):
                return
        with winreg.OpenKey(
            winreg.HKEY_CURRENT_USER, RUN_KEY_PATH, 0, winreg.KEY_READ | winreg.KEY_SET_VALUE
        ) as key:
            if is_legacy(key):
                winreg.SetValueEx(key, VALUE_NAME, 0, winreg.REG_SZ, f"{legacy} --background")
    except FileNotFoundError:
        return
    except OSError:
        log.warning("Could not migrate the legacy startup command", exc_info=True)


def is_startup_enabled(
    value_name: str = VALUE_NAME,
    *,
    reg_key_path: str = RUN_KEY_PATH,
) -> bool:
    """現在ユーザーの Windows スタートアップに登録されているか返す。"""
    if winreg is None:
        return False
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, reg_key_path, 0, winreg.KEY_READ) as key:
            val, _ = winreg.QueryValueEx(key, value_name)
            return bool(isinstance(val, str) and val.strip())
    except FileNotFoundError:
        return False
    except OSError as exc:
        log.warning("スタートアップ設定の読み取りに失敗しました: %s", exc)
        return False


def set_startup_enabled(
    enabled: bool,
    command: str | None = None,
    *,
    value_name: str = VALUE_NAME,
    reg_key_path: str = RUN_KEY_PATH,
) -> bool:
    """現在ユーザーの Windows スタートアップ登録を ON / OFF する。"""
    if winreg is None:
        return False
    if enabled:
        cmd = command if command is not None else build_startup_command()
        with winreg.CreateKey(winreg.HKEY_CURRENT_USER, reg_key_path) as key:
            winreg.SetValueEx(key, value_name, 0, winreg.REG_SZ, cmd)
        log.info("Windows 起動時の自動起動を登録しました: %s", cmd)
        return True
    try:
        with winreg.OpenKey(
            winreg.HKEY_CURRENT_USER, reg_key_path, 0, winreg.KEY_SET_VALUE
        ) as key:
            winreg.DeleteValue(key, value_name)
        log.info("Windows 起動時の自動起動を解除しました")
    except FileNotFoundError:
        pass
    return False


def toggle_startup() -> bool:
    """Windows 起動時の自動起動設定をトグルし、変更後の状態を返す。"""
    return set_startup_enabled(not is_startup_enabled())


def signal_existing_settings(app_id: str) -> bool:
    """Ask the existing tray instance in this Windows session to show settings."""
    from trayhost.win32 import kernel32, name

    handle = kernel32.OpenEventW(2, False, name(app_id, "open-settings"))  # EVENT_MODIFY_STATE
    if not handle:
        return False
    try:
        return bool(kernel32.SetEvent(handle))
    finally:
        kernel32.CloseHandle(handle)


class SettingsOpenListener:
    """Listen for an auto-reset event without polling while the app is idle."""

    def __init__(self, app_id: str, callback: Callable[[], None]) -> None:
        from trayhost.win32 import checked, kernel32, name

        self._kernel = kernel32
        self._handle = checked(kernel32.CreateEventW(None, False, False, name(app_id, "open-settings")))
        self._stopping = threading.Event()
        self._callback = callback
        self._thread = threading.Thread(target=self._listen, name="gvk-open-settings", daemon=True)
        try:
            self._thread.start()
        except BaseException:
            kernel32.CloseHandle(self._handle)
            raise

    def _listen(self) -> None:
        while not self._stopping.is_set():
            if self._kernel.WaitForSingleObject(self._handle, 0xFFFFFFFF) != 0:  # INFINITE
                log.warning("Could not wait for the settings request event")
                return
            if not self._stopping.is_set():
                try:
                    self._callback()
                except Exception:
                    log.exception("Could not open the settings window")

    def close(self) -> None:
        self._stopping.set()
        self._kernel.SetEvent(self._handle)
        self._thread.join(timeout=1.0)
        # Windows forbids closing a handle still being waited on.
        if not self._thread.is_alive():
            self._kernel.CloseHandle(self._handle)
