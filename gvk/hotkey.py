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
    """単一のメッセージキューで、登録できたホットキーを ID 別に配送する。"""

    def __init__(
        self,
        on_trigger: Callable[[], None],
        on_remeasure: Callable[[], None] | None = None,
    ) -> None:
        self._callbacks = {1: on_trigger}
        if on_remeasure is not None:
            self._callbacks[2] = on_remeasure
        self._lock = threading.Lock()
        self._thread: threading.Thread | None = None
        self._thread_id: int | None = None
        self._spec: str = ""
        self._remeasure_spec: str = ""
        self._enabled = False
        self._suspended = False
        self._resume_priority: dict[int, tuple[int, int]] = {}
        self._registered: dict[int, tuple[int, int]] = {}
        self._ready = threading.Event()

    @property
    def is_registered(self) -> bool:
        return 1 in self._registered

    @property
    def remeasure_registered(self) -> bool:
        return 2 in self._registered

    @property
    def spec(self) -> str:
        return self._spec

    def start(self, spec: str, remeasure_spec: str = "") -> bool:
        """両方の設定を反映する。空欄は無効、戻り値は登録成功の有無。"""
        with self._lock:
            self._spec = (spec or "").strip()
            self._remeasure_spec = (remeasure_spec or "").strip()
            self._enabled = True
            if self._suspended:
                return False  # 保存はするが、キーの入力が終わるまでは登録しない。
            return self._apply_locked(self._registered.copy())

    def set_suspended(self, suspended: bool) -> None:
        """キー入力欄にフォーカスがある間だけグローバル登録を解除する。"""
        with self._lock:
            if self._suspended == suspended:
                return
            self._suspended = suspended
            if suspended:
                self._resume_priority = self._registered.copy()
                self._stop_locked()
            else:
                previous = self._resume_priority
                self._resume_priority = {}
                if self._enabled:
                    self._apply_locked(previous)

    def _apply_locked(self, previous: dict[int, tuple[int, int]]) -> bool:
        if not self._stop_locked():
            return False
        bindings = []
        for key_id, value in enumerate((self._spec, self._remeasure_spec), start=1):
            if key_id not in self._callbacks or not value:
                continue
            parsed = parse_hotkey(value)
            if parsed is None:
                log.warning("ホットキーの形式が不正です: %s", value)
            else:
                bindings.append((key_id, value, parsed))
        if not bindings:
            return False
        # 競合時は、それまで同じキーを使っていた操作を優先する。
        bindings.sort(key=lambda item: previous.get(item[0]) != item[2])
        self._ready.clear()
        self._thread = threading.Thread(
            target=self._loop,
            args=(bindings,),
            name="gvk-hotkey",
            daemon=True,
        )
        self._thread.start()
        if not self._ready.wait(timeout=2.0):
            log.warning("ホットキーの登録がタイムアウトしました")
            return False
        return bool(self._registered)

    def stop(self) -> None:
        with self._lock:
            # 設定ウィンドウの終了時に遅れてフォーカス解除が届いても復帰しない。
            self._enabled = False
            self._resume_priority.clear()
            self._stop_locked()

    def _stop_locked(self) -> bool:
        tid = self._thread_id
        th = self._thread
        if th is not None and th.is_alive():
            if tid is not None:
                try:
                    ctypes.windll.user32.PostThreadMessageW(tid, WM_QUIT, 0, 0)
                except OSError:
                    log.warning("ホットキー監視の停止要求に失敗しました", exc_info=True)
            th.join(timeout=2.0)
            if th.is_alive():
                log.warning("ホットキー監視の終了待ちがタイムアウトしました")
                return False
        self._thread = None
        self._thread_id = None
        self._registered.clear()
        return True

    def _loop(self, bindings: list[tuple[int, str, tuple[int, int]]]) -> None:
        try:
            user32 = ctypes.windll.user32
            self._thread_id = ctypes.windll.kernel32.GetCurrentThreadId()
            msg = wintypes.MSG()
            user32.PeekMessageW(ctypes.byref(msg), None, 0, 0, 0)
            for key_id, spec, parsed in bindings:
                if parsed in self._registered.values():
                    log.warning("ホットキーが重複しています: %s", spec)
                    continue
                try:
                    ok = user32.RegisterHotKey(None, key_id, *parsed)
                except OSError:
                    ok = False
                if ok:
                    self._registered[key_id] = parsed
                    log.info("ホットキーを登録しました: %s", spec)
                else:
                    log.warning("ホットキーを登録できませんでした: %s", spec)
            self._ready.set()
            while self._registered:
                res = user32.GetMessageW(ctypes.byref(msg), None, 0, 0)
                if res <= 0:
                    break
                if (self._enabled and not self._suspended
                        and msg.message == WM_HOTKEY and msg.wParam in self._registered):
                    try:
                        self._callbacks[msg.wParam]()
                    except Exception:
                        log.exception("ホットキーコールバックで例外が発生しました")
        except (OSError, AttributeError):
            log.warning("ホットキー監視を開始・継続できませんでした", exc_info=True)
        finally:
            for key_id in self._registered:
                try:
                    ctypes.windll.user32.UnregisterHotKey(None, key_id)
                except OSError:
                    log.warning("ホットキー ID %d を解除できませんでした", key_id)
            self._registered.clear()
            self._ready.set()
