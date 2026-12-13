from types import SimpleNamespace
import tkinter as tk

import pytest

from gvk import hotkey_capture
from gvk.hotkey_capture import HotkeyCapture


@pytest.fixture(scope="module")
def capture_root():
    root = tk.Tk()
    root.withdraw()
    try:
        yield root
    finally:
        root.destroy()


@pytest.fixture
def capture(capture_root):
    root = tk.Toplevel(capture_root)
    root.withdraw()
    try:
        def build(*, value="", on_change=None, on_capture=None):
            return HotkeyCapture(
                root, value=value, on_change=on_change or (lambda _value: None),
                on_capture=on_capture, width=19, font=("Segoe UI", 10),
            )
        yield build
    finally:
        root.destroy()


def key(keysym, state=0, keycode=0):
    return SimpleNamespace(keysym=keysym, state=state, keycode=keycode)


def test_capture_is_readonly_and_programmatic_values_do_not_fire(capture):
    changes = []
    field = capture(value="ctrl + alt + f10", on_change=changes.append)
    assert field.value == "Ctrl+Alt+F10" and field.get() == field.value
    assert field.instate(("readonly",)) and field.cget("takefocus")
    assert field.tk.call("bind", field.bindtags()[1], "<<Paste>>") == "break"
    field.set_value("shift+g")
    field.insert("end", "unwanted")
    assert field.value == "Shift+G" and field.get() == "Shift+G"
    field.set_value("")
    assert field.value == "" and field.get() == "なし"
    assert changes == []


@pytest.mark.parametrize(
    ("keysym", "state", "keycode", "win_down", "expected"),
    [
        ("F10", 0x20004, 0x79, False, "Ctrl+Alt+F10"),
        ("A", 0x0009, 0x41, False, "Shift+A"),  # NumLock is not Alt on Windows.
        ("exclam", 0x0001, 0x31, False, "Shift+1"),
        ("F9", 0, 0x78, True, "Win+F9"),
        ("Prior", 0x0004, 0x21, True, "Ctrl+Win+Pageup"),
        ("Tab", 0x0004, 0x09, False, "Ctrl+Tab"),
        ("Escape", 0x0004, 0x1B, False, "Ctrl+Esc"),
        ("Return", 0, 0x0D, False, "Enter"),
    ],
)
def test_supported_keys_record_modifier_chords(
    capture, monkeypatch, keysym, state, keycode, win_down, expected,
):
    changes = []
    field = capture(on_change=changes.append)
    monkeypatch.setattr(field, "_windows", True)
    monkeypatch.setattr(hotkey_capture, "_windows_key_down", lambda: win_down)
    assert field._key_press(key(keysym, state, keycode)) == "break"
    assert field.value == expected and changes == [expected]
    assert field._key_press(key(keysym, state, keycode)) == "break"
    assert changes == [expected]  # Autorepeat of the same chord does not save again.


@pytest.mark.parametrize("clear_key", ["BackSpace", "Escape"])
def test_clear_and_leave_navigation_keys_alone(capture, monkeypatch, clear_key):
    changes = []
    field = capture(value="Ctrl+F9", on_change=changes.append)
    monkeypatch.setattr(hotkey_capture, "_windows_key_down", lambda: False)
    assert field._key_press(key("Tab")) is None
    assert field._key_press(key("ISO_Left_Tab", 1)) is None
    assert field._key_press(key("Control_L", 4, 0x11)) == "break"
    assert field._key_press(key("KP_9", 0, 0x69)) == "break"
    assert field.value == "Ctrl+F9" and not changes
    assert field._key_press(key(clear_key)) == "break"
    assert field.value == "" and field.get() == "なし" and changes == [""]


def test_focus_callbacks_are_paired_and_destroy_ends_capture(capture):
    capture_states = []
    field = capture(on_capture=capture_states.append)
    event = SimpleNamespace(widget=field)
    field._focus_in(event)
    field._focus_in(event)
    field._focus_out(event)
    field._focus_out(event)
    field._focus_in(event)
    field.destroy()
    assert capture_states == [True, False, True, False]


def test_native_key_event_records_chord_and_tab_moves_focus(capture):
    changes = []
    field = capture(value="F11", on_change=changes.append)
    root = field.master
    field.pack()
    other = tk.Button(root, text="Other", takefocus=True)
    other.pack()
    root.deiconify()
    root.update()
    field.focus_force()
    root.update()
    assert root.focus_get() is field

    field.event_generate("<KeyPress>", keysym="F10", state=0x20004 if field._windows else 0x000C)
    field.event_generate("<KeyPress>", keysym="v", state=0x0004)
    field.event_generate("<<Paste>>")
    assert changes == ["Ctrl+Alt+F10", "Ctrl+V"]
    assert field.value == "Ctrl+V"
    field.event_generate("<KeyPress>", keysym="Tab")
    root.update()
    assert root.focus_get() is other
