"""Win32 RegisterHotKey による 0% CPU グローバルホットキー監視。"""

from __future__ import annotations

import ctypes
import logging
import threading
from ctypes import wintypes
from typing import Callable

log = logging.getLogger(__name__)

WM_HOTKEY = 0x0312
WM_QUIT = 0x0012

MOD_ALT = 0x0001
MOD_CONTROL = 0x0002
MOD_SHIFT = 0x0004
MOD_WIN = 0x0008
MOD_NOREPEAT = 0x4000

_MOD_MAP = {
    "alt": MOD_ALT,
    "ctrl": MOD_CONTROL,
    "control": MOD_CONTROL,
    "shift": MOD_SHIFT,
    "win": MOD_WIN,
    "meta": MOD_WIN,
}

_VK_SPECIAL: dict[str, int] = {
    "space": 0x20,
    "enter": 0x0D,
    "return": 0x0D,
    "tab": 0x09,
    "esc": 0x1B,
    "escape": 0x1B,
    "backspace": 0x08,
    "delete": 0x2E,
    "insert": 0x2D,
    "home": 0x24,
    "end": 0x23,
    "pageup": 0x21,
    "pagedown": 0x22,
    "up": 0x26,
    "down": 0x28,
    "left": 0x25,
    "right": 0x27,
    "pause": 0x13,
    "scrolllock": 0x91,
    "numlock": 0x90,
}
for _i in range(1, 25):
    _VK_SPECIAL[f"f{_i}"] = 0x6F + _i


def parse_hotkey(spec: str) -> tuple[int, int] | None:
    """'ctrl+alt+g' のようなホットキー表記を (modifiers, vk) へ変換する。

    空文字列や不正な表記は None を返す。
    """
    text = (spec or "").strip().lower()
    if not text:
        return None
    parts = [p.strip() for p in text.split("+") if p.strip()]
    if not parts:
        return None

    mods = MOD_NOREPEAT
    vk: int | None = None
    for part in parts:
        if part in _MOD_MAP:
            mods |= _MOD_MAP[part]
        elif part in _VK_SPECIAL:
            if vk is not None:
                return None
            vk = _VK_SPECIAL[part]
        elif len(part) == 1 and ("a" <= part <= "z" or "0" <= part <= "9"):
            if vk is not None:
                return None
            vk = ord(part.upper())
        else:
            return None

    if vk is None:
        return None
    return mods, vk


class HotkeyManager:
    """専用メッセージループスレッドで 1 つのグローバルホットキーを待機する。"""

    def __init__(self, on_trigger: Callable[[], None]) -> None:
        self._on_trigger = on_trigger
        self._lock = threading.Lock()
        self._thread: threading.Thread | None = None
        self._thread_id: int | None = None
        self._spec: str = ""
        self._registered = False
        self._ready = threading.Event()

    @property
    def is_registered(self) -> bool:
        return self._registered

    @property
    def spec(self) -> str:
        return self._spec

    def start(self, spec: str) -> bool:
        """指定ホットキーの監視を開始する（既存の監視があれば再登録）。"""
        with self._lock:
            self._stop_locked()
            self._spec = (spec or "").strip()
            parsed = parse_hotkey(self._spec)
            if parsed is None:
                self._registered = False
                return False

            mods, vk = parsed
            self._ready.clear()
            self._thread = threading.Thread(
                target=self._loop,
                args=(mods, vk),
                name="gvk-hotkey",
                daemon=True,
            )
            self._thread.start()
            self._ready.wait(timeout=2.0)
            return self._registered

    def stop(self) -> None:
        with self._lock:
            self._stop_locked()

    def _stop_locked(self) -> None:
        tid = self._thread_id
        th = self._thread
        if tid is not None:
            try:
                ctypes.windll.user32.PostThreadMessageW(tid, WM_QUIT, 0, 0)
            except Exception:
                pass
        if th is not None and th.is_alive():
            th.join(timeout=2.0)
        self._thread = None
        self._thread_id = None
        self._registered = False

    def _loop(self, mods: int, vk: int) -> None:
        user32 = ctypes.windll.user32
        kernel32 = ctypes.windll.kernel32
        self._thread_id = kernel32.GetCurrentThreadId()
        hotkey_id = 1

        # メッセージキューを確実に生成
        msg = wintypes.MSG()
        user32.PeekMessageW(ctypes.byref(msg), None, 0, 0, 0)

        ok = bool(user32.RegisterHotKey(None, hotkey_id, mods, vk))
        self._registered = ok
        self._ready.set()
        if not ok:
            log.warning("グローバルホットキー登録に失敗しました: %s", self._spec)
            return

        log.info("グローバルホットキーを登録しました: %s", self._spec)
        try:
            while True:
                res = user32.GetMessageW(ctypes.byref(msg), None, 0, 0)
                if res <= 0:
                    break
                if msg.message == WM_HOTKEY and msg.wParam == hotkey_id:
                    try:
                        self._on_trigger()
                    except Exception:
                        log.exception("ホットキーコールバックで例外が発生しました")
        finally:
            try:
                user32.UnregisterHotKey(None, hotkey_id)
            except Exception:
                pass
            self._registered = False
