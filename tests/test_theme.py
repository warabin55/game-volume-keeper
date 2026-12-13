"""Check rounded button states without replacing the native title bar."""

import ctypes
import tkinter as tk
from tkinter import ttk
from types import SimpleNamespace
from unittest.mock import Mock

import pytest
from PIL import ImageTk

from gvk import theme


@pytest.fixture(scope="module")
def themed_root():
    root = tk.Tk()
    root.withdraw()
    style = ttk.Style(root)
    style.theme_use("clam")
    yield root, style.layout("TButton")
    root.destroy()


def test_rounded_buttons_keep_alpha_corners_and_disabled_invocation(themed_root):
    root, _ = themed_root
    try:
        win = tk.Toplevel(root)
        win.withdraw()
        theme.apply_theme(win)
        style = ttk.Style(win)
        for name in ("TButton", "Primary.TButton", "Chat.TButton", "Danger.TButton"):
            element = style.layout(name)[0][0]
            assert element == f"Gvk.{name}.rounded"
            normal, disabled, *_ = root._gvk_button_images[element]
            for image in (normal, disabled):
                pixels = ImageTk.getimage(image)
                assert pixels.getpixel((0, 0))[3] <= 2
                assert pixels.getpixel((pixels.width // 2, pixels.height // 2))[3] == 255
        surfaces = {
            "TButton": theme.CARD, "Primary.TButton": theme.CARD,
            "Chat.TButton": theme.CARD, "Danger.TButton": theme.CARD,
            "Page.TButton": theme.BG, "Page.Chat.TButton": theme.BG,
        }
        for name, surface in surfaces.items():
            for state in ((), ("active",), ("pressed",), ("focus",), ("disabled",)):
                assert style.lookup(name, "background", state) == surface
        assert style.layout("Page.TButton") == style.layout("TButton")
        assert style.layout("Page.Chat.TButton") == style.layout("Chat.TButton")
        click = Mock()
        button = ttk.Button(win, style="Primary.TButton", text="Test", command=click)
        button.state(("disabled",))
        button.invoke()
        click.assert_not_called()
        button.state(("!disabled",))
        button.invoke()
        click.assert_called_once()
        win.destroy()
        # The same interpreter can reopen a window without recreating elements or leaking images.
        another = tk.Toplevel(root)
        another.withdraw()
        theme.apply_theme(another)
        assert len(root._gvk_button_images) == 4
        another.destroy()
    finally:
        if win.winfo_exists():
            win.destroy()


def test_corner_request_leaves_native_titlebar_unchanged_when_unsupported(monkeypatch):
    set_attribute = Mock(side_effect=[0, -1])
    user32 = SimpleNamespace(GetAncestor=Mock(return_value=100), SetWindowRgn=Mock())
    monkeypatch.setattr(
        ctypes, "windll",
        SimpleNamespace(user32=user32, dwmapi=SimpleNamespace(DwmSetWindowAttribute=set_attribute)),
        raising=False,
    )
    win = SimpleNamespace(update_idletasks=Mock(), winfo_id=Mock(return_value=33))
    theme.dark_titlebar(win)
    assert [call.args[1] for call in set_attribute.call_args_list] == [20, 33]
    assert set_attribute.call_args.args[2]._obj.value == 3
    user32.SetWindowRgn.assert_not_called()


def test_rounding_does_not_add_button_padding(monkeypatch, themed_root):
    root, native_layout = themed_root
    win = tk.Toplevel(root)
    win.withdraw()
    try:
        ttk.Style(win).layout("TButton", native_layout)
        with monkeypatch.context() as m:
            m.setattr(theme, "_round_button", lambda *_args: None)
            theme.apply_theme(win)
        button = ttk.Button(win, text="Remeasure")
        win.update_idletasks()
        previous = (button.winfo_reqwidth(), button.winfo_reqheight())

        theme.apply_theme(win)
        win.update_idletasks()
        rounded = (button.winfo_reqwidth(), button.winfo_reqheight())
        assert all(old - 8 <= new <= old + 1 for old, new in zip(previous, rounded))
    finally:
        win.destroy()
