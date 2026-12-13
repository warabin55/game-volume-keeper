from contextlib import nullcontext
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from gvk import overlay


def row(**options):
    fields = dict(
        exe_path="test.exe", display_name="Test", measuring=True, remeasuring=False,
        samples=18, total_samples=60, target_lufs=-34.5, foreground=True,
    )
    return SimpleNamespace(**(fields | options))


def fake_native():
    api = Mock()
    api.dpi_context.return_value = nullcontext()
    api.matching_foreground.return_value = 42
    api.foreground.return_value = 42
    api.bounds.return_value = (100, 20, 420, 44)
    api.create.return_value = 123
    return api, overlay._NativeOverlay(api=api)


def test_window_styles_and_no_activation_reveal():
    api, window = fake_native()
    window.refresh(row())
    styles = api.create.call_args.args[0]
    style = api.create.call_args.args[3]
    assert styles == overlay.OVERLAY_STYLES
    assert styles & overlay.WS_EX_NOACTIVATE
    assert styles & overlay.WS_EX_TRANSPARENT
    assert styles & overlay.WS_EX_LAYERED
    assert not style & 0x10000000  # no WS_VISIBLE at construction
    api.alpha.assert_called_once_with(123, 0, 238, overlay.LWA_ALPHA)
    args = api.position.call_args.args
    assert args[1] == overlay.HWND_TOPMOST
    assert args[-1] & (overlay.SWP_NOACTIVATE | overlay.SWP_SHOWWINDOW) == (
        overlay.SWP_NOACTIVATE | overlay.SWP_SHOWWINDOW
    )
    window.refresh(row(samples=19, remeasuring=True))
    assert "19/60" in api.set_text.call_args.args[1]
    api.position.assert_called_once()  # No re-show/reposition for progress updates.
    window.refresh(None)
    hide_flags = api.position.call_args.args[-1]
    assert hide_flags & overlay.SWP_HIDEWINDOW
    assert hide_flags & overlay.SWP_NOACTIVATE


def test_focus_is_revalidated_immediately_before_revealing():
    api, window = fake_native()
    api.foreground.return_value = 99
    window.refresh(row())
    assert api.position.call_args.args[-1] & overlay.SWP_HIDEWINDOW
    assert not api.position.call_args.args[-1] & overlay.SWP_SHOWWINDOW
    assert window.frame is None


def test_native_setup_failure_leaves_no_window():
    api, window = fake_native()
    api.alpha.return_value = False
    with pytest.raises(OSError):
        window.refresh(row())
    api.destroy.assert_called_once_with(123)
    api.position.assert_not_called()


def test_dpi_aware_placement_with_monitors_left_of_primary():
    assert overlay._placement(-2560, 0, 0, 1400, 144) == (-654, 24, 630, 66)
    assert overlay._placement(-3, 2, 0, 7, 96) is None


def test_controller_coalesces_updates_and_uses_latest_measurement(monkeypatch):
    tk = Mock()
    native = Mock()
    monkeypatch.setattr(overlay.sys, "platform", "win32")
    monkeypatch.setattr(overlay, "_NativeOverlay", lambda: native)
    rows = [row(foreground=False)]
    controller = overlay.MeasurementOverlay(tk, lambda: rows)
    controller.request_refresh()
    tk.call.assert_not_called()

    rows.append(row(samples=1))
    controller.request_refresh()
    rows[-1] = row(samples=2)
    controller.request_refresh()
    tk.call.assert_called_once()
    refresh = tk.call.call_args.args[0]
    refresh(None)
    native.refresh.assert_called_once_with(rows[-1])

    rows.clear()
    controller.request_refresh()
    tk.call.call_args.args[0](None)
    assert native.refresh.call_args.args == (None,)


@pytest.mark.skipif(overlay.sys.platform != "win32", reason="requires Win32")
def test_native_hidden_popup_accepts_nonactivating_layered_styles():
    import ctypes
    from ctypes import wintypes as w

    api = overlay._Win32()
    before = api.foreground()
    hwnd = api.create(
        overlay.OVERLAY_STYLES, "STATIC", "", overlay.WS_POPUP,
        0, 0, 1, 1, None, None, api.instance(None), None,
    )
    assert hwnd
    try:
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        get_style = overlay._fn(user32, "GetWindowLongW", ctypes.c_long, w.HWND, ctypes.c_int)
        is_visible = overlay._fn(user32, "IsWindowVisible", w.BOOL, w.HWND)
        assert get_style(hwnd, -20) & overlay.OVERLAY_STYLES == overlay.OVERLAY_STYLES
        assert api.alpha(hwnd, 0, 238, overlay.LWA_ALPHA)
        assert not is_visible(hwnd)
        get_metric = overlay._fn(user32, "GetSystemMetrics", ctypes.c_int, ctypes.c_int)
        x, y = get_metric(76) - 64, get_metric(77) - 64  # Off-screen on all monitors.
        assert api.position(
            hwnd, overlay.HWND_TOPMOST, x, y, 1, 1,
            overlay.SWP_NOACTIVATE | overlay.SWP_SHOWWINDOW,
        )
        assert is_visible(hwnd)
        assert api.foreground() != hwnd
        hidden_flags = (overlay.SWP_NOACTIVATE | overlay.SWP_HIDEWINDOW
                        | overlay.SWP_NOMOVE | overlay.SWP_NOSIZE | overlay.SWP_NOZORDER)
        assert api.position(hwnd, None, 0, 0, 0, 0, hidden_flags)
        assert not is_visible(hwnd)
        if before and api.foreground():
            assert api.foreground() == before
    finally:
        assert api.destroy(hwnd)
