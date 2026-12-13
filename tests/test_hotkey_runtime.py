"""Runtime lifecycle tests for focused shortcut capture, without RegisterHotKey."""

from __future__ import annotations

import queue
import threading
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from gvk import hotkey


class _FakeUser32:
    def __init__(self) -> None:
        self.messages: queue.Queue[tuple[int, int]] = queue.Queue()
        self.registered: dict[int, tuple[int, int]] = {}
        self.registration_log: list[tuple[int, int, int]] = []
        self.unregister_log: list[int] = []
        self.send_a_stale_shortcut_on_stop = False

    def PeekMessageW(self, *args):
        return 0

    def RegisterHotKey(self, _hwnd, key_id, mods, vk):
        self.registered[key_id] = (mods, vk)
        self.registration_log.append((key_id, mods, vk))
        return 1

    def GetMessageW(self, msg, *args):
        event, key_id = self.messages.get(timeout=2)
        msg._obj.message, msg._obj.wParam = event, key_id
        return int(event != hotkey.WM_QUIT)

    def PostThreadMessageW(self, _tid, message, key_id, _param):
        if self.send_a_stale_shortcut_on_stop:
            self.messages.put((hotkey.WM_HOTKEY, 1))
        self.messages.put((message, key_id))
        return 1

    def UnregisterHotKey(self, _hwnd, key_id):
        self.unregister_log.append(key_id)
        del self.registered[key_id]
        return 1


@pytest.fixture
def user32(monkeypatch):
    user = _FakeUser32()
    kernel32 = SimpleNamespace(GetCurrentThreadId=threading.get_ident)
    monkeypatch.setattr(hotkey, "ctypes", SimpleNamespace(
        windll=SimpleNamespace(user32=user, kernel32=kernel32),
        byref=hotkey.ctypes.byref,
    ))
    return user


def test_focused_capture_unregisters_both_and_ignores_a_queued_shortcut(user32):
    chat, remeasure = Mock(), Mock()
    manager = hotkey.HotkeyManager(chat, remeasure)
    try:
        assert manager.start("Ctrl+Alt+F10", "Ctrl+Alt+F11")
        user32.send_a_stale_shortcut_on_stop = True
        manager.set_suspended(True)
        manager.set_suspended(True)  # Focus transfers between input fields.
        assert not manager.is_registered and not manager.remeasure_registered
        assert not user32.registered
        assert sorted(user32.unregister_log) == [1, 2]
        chat.assert_not_called()
        remeasure.assert_not_called()
    finally:
        manager.stop()


def test_blur_applies_only_latest_saved_pair_and_dispatches_again(user32):
    events: queue.Queue[str] = queue.Queue()
    manager = hotkey.HotkeyManager(lambda: events.put("chat"), lambda: events.put("measure"))
    try:
        assert manager.start("Ctrl+A", "Ctrl+B")
        manager.set_suspended(True)
        assert not manager.start("Shift+F3", "Shift+F4")
        assert not manager.start(" Alt+F5 ", "Ctrl+F6")
        assert manager.spec == "Alt+F5"
        assert len(user32.registration_log) == 2

        manager.set_suspended(False)
        manager.set_suspended(False)
        assert user32.registered == {
            1: hotkey.parse_hotkey("Alt+F5"),
            2: hotkey.parse_hotkey("Ctrl+F6"),
        }
        assert len(user32.registration_log) == 4
        for key_id in (1, 2):
            user32.messages.put((hotkey.WM_HOTKEY, key_id))
        assert events.get(timeout=1) == "chat"
        assert events.get(timeout=1) == "measure"
    finally:
        manager.stop()


def test_resume_retains_previous_owner_of_a_duplicate_shortcut(user32):
    manager = hotkey.HotkeyManager(Mock(), Mock())
    try:
        assert manager.start("Ctrl+A", "Ctrl+B")
        manager.set_suspended(True)
        assert not manager.start("Ctrl+B", "Ctrl+B")
        manager.set_suspended(False)
        assert not manager.is_registered
        assert manager.remeasure_registered
        assert user32.registered == {2: hotkey.parse_hotkey("Ctrl+B")}
    finally:
        manager.stop()


def test_shutdown_during_capture_does_not_restore_on_late_blur(user32):
    manager = hotkey.HotkeyManager(Mock(), Mock())
    try:
        assert manager.start("Ctrl+A", "Ctrl+B")
        manager.set_suspended(True)
        assert not manager.start("Ctrl+F3", "")
        manager.stop()
        manager.set_suspended(False)  # Settings is destroyed after manager shutdown.
        assert user32.registered == {}
        assert len(user32.registration_log) == 2

        # An explicit later start is still allowed (compatibility with normal stop/start).
        assert manager.start("", "Ctrl+F7")
        assert user32.registered == {2: hotkey.parse_hotkey("Ctrl+F7")}
    finally:
        manager.stop()
