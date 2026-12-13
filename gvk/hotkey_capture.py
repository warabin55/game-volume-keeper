"""Focused, read-only Tk field for recording a global hotkey chord."""

from __future__ import annotations

import ctypes
import tkinter as tk
from tkinter import ttk
from typing import Callable, Literal

from gvk.config import normalize_hotkey
from gvk.hotkey import parse_hotkey

_SHIFT_MASK = 0x0001
_CONTROL_MASK = 0x0004
# Tk's Win32 ALT_MASK is separate from Mod1Mask (which is NumLock on Win32).
_WIN_ALT_MASK = 0x20000
_X11_ALT_MASK = 0x0008
_X11_SUPER_MASK = 0x0040

_KEYSYM_NAMES = {
    "escape": "Esc",
    "backspace": "Backspace",
    "iso_left_tab": "Tab",
    "return": "Enter",
    "kp_enter": "Enter",
    "prior": "PageUp",
    "next": "PageDown",
    "scroll_lock": "ScrollLock",
    "num_lock": "NumLock",
    # Keypad navigation keys use their ordinary navigation VK when NumLock is off.
    "kp_prior": "PageUp",
    "kp_next": "PageDown",
    "kp_home": "Home",
    "kp_end": "End",
    "kp_left": "Left",
    "kp_right": "Right",
    "kp_up": "Up",
    "kp_down": "Down",
    "kp_insert": "Insert",
    "kp_delete": "Delete",
}


def _windows_key_down() -> bool:
    try:
        get_key_state = ctypes.windll.user32.GetKeyState
        return any(get_key_state(vk) & 0x8000 for vk in (0x5B, 0x5C))  # VK_LWIN / VK_RWIN
    except (AttributeError, OSError):
        return False


def _pressed_modifiers(state: int, *, windows: bool, windows_key_down: bool) -> list[str]:
    mods = []
    if state & _CONTROL_MASK:
        mods.append("Ctrl")
    if state & (_WIN_ALT_MASK if windows else _X11_ALT_MASK):
        mods.append("Alt")
    if state & _SHIFT_MASK:
        mods.append("Shift")
    win_held = windows_key_down if windows else bool(state & _X11_SUPER_MASK)
    if win_held:
        mods.append("Win")
    return mods


def _base_key(keysym: str, keycode: int, *, windows: bool) -> str:
    if windows and isinstance(keycode, int) and (0x30 <= keycode <= 0x39 or 0x41 <= keycode <= 0x5A):
        # Shift+1 produces an exclamation keysym; RegisterHotKey expects VK_1.
        return chr(keycode)
    key = keysym.lower()
    return _KEYSYM_NAMES.get(key) or normalize_hotkey(key)


class HotkeyCapture(ttk.Entry):
    """Show the stored chord and record key presses instead of editing text."""

    def __init__(
        self, parent: tk.Misc, *, value: str, on_change: Callable[[str], None],
        on_capture: Callable[[bool], None] | None = None, **entry_options: object,
    ) -> None:
        self._text = tk.StringVar(master=parent)
        entry_options.setdefault("style", "HotkeyCapture.TEntry")
        entry_options.setdefault("takefocus", True)
        super().__init__(parent, textvariable=self._text, state="readonly", **entry_options)
        self._windows = self.tk.call("tk", "windowingsystem") == "win32"
        self._capturing = False
        self._on_change = on_change
        self._on_capture = on_capture
        self._value = ""
        self.set_value(value)
        self.bind("<FocusIn>", self._focus_in, add="+")
        self.bind("<FocusOut>", self._focus_out, add="+")
        self.bind("<Destroy>", self._focus_out, add="+")
        self.bind("<KeyPress>", self._key_press)
        # Catch virtual editing before TEntry handles it, but after the actual
        # key-press binding. Otherwise Tk's <<Paste>> mapping hides Ctrl+V.
        tags = self.bindtags()
        self.bindtags((tags[0], "GvkHotkeyNoEdit", *tags[1:]))
        for sequence in ("<<Paste>>", "<<PasteSelection>>", "<<Cut>>", "<<Clear>>"):
            self.tk.call("bind", "GvkHotkeyNoEdit", sequence, "break")

    @property
    def value(self) -> str:
        return self._value

    def set_value(self, value: str) -> None:
        """Update the displayed binding without firing the change callback."""
        self._value = normalize_hotkey(value)
        text = self._value or "なし"
        if self._text.get() != text:
            self._text.set(text)

    def _set_capturing(self, active: bool) -> None:
        if self._capturing == active:
            return
        self._capturing = active
        if self._on_capture is not None:
            self._on_capture(active)

    def _focus_in(self, event: tk.Event) -> None:
        if event.widget is self:
            self._set_capturing(True)

    def _focus_out(self, event: tk.Event) -> None:
        if event.widget is self:
            self._set_capturing(False)

    def _key_press(self, event: tk.Event) -> Literal["break"] | None:
        mods = _pressed_modifiers(
            event.state if isinstance(event.state, int) else 0, windows=self._windows,
            windows_key_down=self._windows and _windows_key_down(),
        )
        key = _base_key(event.keysym, event.keycode, windows=self._windows)
        if key == "Tab" and not any(mod != "Shift" for mod in mods):
            return None  # Let Tk move focus for Tab and Shift+Tab.
        if key in {"Backspace", "Esc"} and not mods:
            candidate = ""
        else:
            candidate = "+".join([*mods, key])
            if parse_hotkey(candidate) is None:
                return "break"
        if candidate != self._value and (
            not candidate or parse_hotkey(candidate) != parse_hotkey(self._value)
        ):
            self.set_value(candidate)
            self._on_change(self._value)
        return "break"
