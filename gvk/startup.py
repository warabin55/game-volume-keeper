"""Windows スタートアップ（HKCU\\...\\Run）の登録・解除ユーティリティ。"""

from __future__ import annotations

import logging
import sys
from pathlib import Path

try:
    import winreg
except ImportError:  # pragma: no cover - non-Windows fallback
    winreg = None  # type: ignore[assignment]

log = logging.getLogger(__name__)

RUN_KEY_PATH = r"Software\Microsoft\Windows\CurrentVersion\Run"
VALUE_NAME = "GameVolumeKeeper"


def build_startup_command() -> str:
    """現在の実行形態に応じたスタートアップ起動コマンドを返す。"""
    exe = Path(sys.executable).resolve()
    if getattr(sys, "frozen", False):
        return f'"{exe}"'
    pyw = exe.with_name("pythonw.exe")
    runner = pyw if pyw.exists() else exe
    return f'"{runner}" -m gvk tray'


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
