import ctypes
import os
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
    api.still_foreground.return_value = True
    api.bounds.return_value = (100, 20, 520, 56)
    api.dpi.return_value = 96
    api.create_font.return_value = 125
    api.create_panel.return_value = 123
    return api, overlay._NativeOverlay(api=api)


@pytest.mark.parametrize("remeasuring,phase", [(False, "計測中"), (True, "再計測中")])
def test_overlay_identifies_game_volume_measurement_before_long_game_name(remeasuring, phase):
    api, window = fake_native()
    name = "Very Long Game Name & More " * 20
    window.refresh(row(remeasuring=remeasuring, display_name=name))
    heading, details = api.set_text.call_args.args[1].split("\n")
    assert heading == f"GameVolumeKeeper  |  ゲーム音量を{phase}"
    assert details == f"18/60  /  目標 -34.5 LUFS    {name}"


def test_window_styles_and_no_activation_reveal():
    api, window = fake_native()
    window.refresh(row())
    api.create_panel.assert_called_once_with()
    api.round_panel.assert_called_once_with(123, 520, 56, 24)
    api.alpha.assert_called_once_with(123, 0, 204, overlay.LWA_ALPHA)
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
    api.still_foreground.return_value = False
    window.refresh(row())
    api.position.assert_not_called()
    assert window.frame is None


def test_native_setup_failure_leaves_no_window():
    api, window = fake_native()
    api.alpha.return_value = False
    with pytest.raises(OSError):
        window.refresh(row())
    api.destroy_panel.assert_called_once_with(123)
    api.position.assert_not_called()


@pytest.mark.parametrize(
    "work_area,dpi,expected",
    [
        ((0, 0, 1920, 1040), 96, (700, 232, 520, 56)),
        ((-2560, 0, 0, 1400), 144, (-1670, 308, 780, 84)),
        ((-200, 50, 100, 150), 96, (-184, 66, 268, 56)),
    ],
)
def test_dpi_aware_placement_centered_in_upper_quarter(work_area, dpi, expected):
    assert overlay._placement(*work_area, dpi) == expected
    x, y, width, height = expected
    left, top, right, bottom = work_area
    assert x >= left and y >= top and x + width <= right and y + height <= bottom
    assert x + width / 2 == (left + right) / 2


def test_placement_fails_closed_on_unusable_work_area():
    assert overlay._placement(-3, 2, 0, 7, 96) is None


def test_custom_font_reused_and_released_on_dpi_change_and_close():
    api, window = fake_native()
    api.create_font.side_effect = [125, 126]
    window.refresh(row())
    assert api.create_font.call_args.args[0] == -17
    window.refresh(row(samples=19))
    api.create_font.assert_called_once()

    api.dpi.return_value = 144
    api.bounds.return_value = (100, 20, 780, 84)
    window.refresh(row())
    assert api.create_font.call_args.args[0] == -26
    api.round_panel.assert_called_with(123, 780, 84, 36)
    api.delete_object.assert_called_once_with(125)
    window.close()
    api.delete_object.assert_called_with(126)
    api.destroy_panel.assert_called_once_with(123)


def test_rounding_failure_hides_instead_of_showing_the_panel():
    api, window = fake_native()
    api.round_panel.return_value = False
    window.refresh(row())
    api.position.assert_not_called()


def test_panel_paint_reuses_brush_and_label_and_releases_brush_on_close():
    api = Mock()
    api._fonts = {123: 125}
    api._labels = {123: "Heading\nTest"}
    api._panel_brush = None
    api._begin_paint.return_value = 124

    def rect(_hwnd, pointer):
        target = ctypes.cast(pointer, ctypes.POINTER(overlay.w.RECT)).contents
        target.right, target.bottom = 520, 56
        return True

    api._get_rect.side_effect = rect
    api._brush.return_value = 126
    api._select.return_value = 127
    for _ in range(20):
        overlay._Win32._paint(api, 123)
    api._brush.assert_called_once_with(overlay._colorref(overlay.theme.CARD))
    api._set_fg.assert_called_with(124, overlay._colorref(overlay.theme.TEXT))
    assert api._draw_text.call_count == 40
    first, second = api._draw_text.call_args_list[:2]
    assert first.args[1] == "Heading"
    upper, lower = (ctypes.cast(call.args[3], ctypes.POINTER(overlay.w.RECT)).contents
                    for call in (first, second))
    assert (upper.top, upper.bottom, lower.top, lower.bottom) == (0, 28, 28, 56)
    assert api._draw_text.call_args.args[1] == "Test"
    api.delete_object.assert_not_called()
    api._select.assert_called_with(124, 127)
    assert api._end_paint.call_count == 20
    api._panel_class = "test.unregistered.panel"
    overlay._Win32._unregister_panel(api)
    api.delete_object.assert_called_once_with(126)
    assert api._panel_brush is None


def _foreground_api():
    api = overlay._Win32.__new__(overlay._Win32)
    api._foreground_process = None
    api.foreground = Mock(return_value=42)
    api.iconic = Mock(return_value=False)
    api._open_process = Mock(return_value=200)
    api._close_handle = Mock()
    api._wait = Mock(return_value=overlay.WAIT_TIMEOUT)
    state = {"pid": 20, "path": r"C:\\Games\\Game.exe"}

    def owner(_hwnd, pid_pointer):
        ctypes.cast(pid_pointer, ctypes.POINTER(overlay.w.DWORD)).contents.value = state["pid"]
        return 1

    def path(_handle, _flags, buffer, _size):
        buffer.value = state["path"]
        return True

    api.window_pid = Mock(side_effect=owner)
    api._query_path = Mock(side_effect=path)
    return api, state


def test_stable_foreground_needs_one_image_lookup_for_sixty_updates():
    api, state = _foreground_api()
    for _ in range(60):
        hwnd = api.matching_foreground(state["path"])
        assert hwnd == 42
        assert api.still_foreground(hwnd)
    api._query_path.assert_called_once()
    api._open_process.assert_called_once_with(
        overlay.PROCESS_QUERY_LIMITED_INFORMATION | overlay.SYNCHRONIZE, False, 20,
    )
    assert api.window_pid.call_count == 120  # Revalidate HWND ownership on every poll.
    assert api._wait.call_count == 60
    api.release_foreground()
    api._close_handle.assert_called_once_with(200)


def test_foreground_revalidation_rejects_pid_change_and_exited_cached_process():
    api, state = _foreground_api()
    expected = state["path"]
    hwnd = api.matching_foreground(expected)
    assert hwnd == 42
    state["pid"] = 21  # Same window number, different owner.
    assert not api.still_foreground(hwnd)
    state["pid"] = 20
    state["path"] = r"C:\\Other.exe"
    api._wait.side_effect = lambda handle, _duration: (0 if handle == 200 else overlay.WAIT_TIMEOUT)
    api._open_process.return_value = 201
    assert api.matching_foreground(expected) is None
    api._close_handle.assert_called_once_with(200)
    assert api._query_path.call_count == 2
    api.release_foreground()
    api._close_handle.assert_called_with(201)


def test_steady_frame_only_positions_once_and_hide_is_idempotent():
    api, window = fake_native()
    for _ in range(20):
        window.refresh(row())
    api.position.assert_called_once()
    api.invalidate.assert_called_once()
    assert api.bounds.call_count == 20  # Monitor/DPI changes remain visible on each poll.
    api.bounds.return_value = (400, 20, 520, 56)
    window.refresh(row())
    assert api.position.call_count == 2
    api.round_panel.assert_called_once()
    window.refresh(None)
    window.refresh(None)
    assert api.position.call_count == 3
    assert api.position.call_args.args[-1] & overlay.SWP_HIDEWINDOW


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
def test_native_popup_rounding_and_display_do_not_activate_it():
    from ctypes import wintypes as w

    api = overlay._Win32()
    before = api.foreground()
    hwnd = api.create_panel()
    assert hwnd
    try:
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        get_style = overlay._fn(user32, "GetWindowLongW", ctypes.c_long, w.HWND, ctypes.c_int)
        is_visible = overlay._fn(user32, "IsWindowVisible", w.BOOL, w.HWND)
        assert get_style(hwnd, -20) & overlay.OVERLAY_STYLES == overlay.OVERLAY_STYLES
        assert api.alpha(hwnd, 0, overlay.OVERLAY_ALPHA, overlay.LWA_ALPHA)
        api.set_text(hwnd, overlay._overlay_text(row(remeasuring=True)))
        assert api.round_panel(hwnd, 520, 56, 24)
        gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
        make_region = overlay._fn(gdi32, "CreateRectRgn", w.HANDLE, *([ctypes.c_int] * 4))
        get_region = overlay._fn(user32, "GetWindowRgn", ctypes.c_int, w.HWND, w.HANDLE)
        in_region = overlay._fn(gdi32, "PtInRegion", w.BOOL, w.HANDLE, ctypes.c_int, ctypes.c_int)
        region = make_region(0, 0, 0, 0)
        try:
            assert get_region(hwnd, region) != 0
            assert not in_region(region, 0, 0)
            assert not in_region(region, 519, 55)
            assert in_region(region, 260, 28)
        finally:
            assert api.delete_object(region)
        font = api.create_font(-17, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 4, 0, "Segoe UI")
        assert font
        try:
            api.send(hwnd, overlay.WM_SETFONT, font, 0)
            api.send(hwnd, overlay.WM_SETFONT, api.stock(overlay.DEFAULT_GUI_FONT), 0)
        finally:
            assert api.delete_object(font)
        assert not is_visible(hwnd)
        get_metric = overlay._fn(user32, "GetSystemMetrics", ctypes.c_int, ctypes.c_int)
        x, y = get_metric(76) - 600, get_metric(77) - 100  # Off-screen on all monitors.
        assert api.position(
            hwnd, overlay.HWND_TOPMOST, x, y, 520, 56,
            overlay.SWP_NOACTIVATE | overlay.SWP_SHOWWINDOW,
        )
        assert is_visible(hwnd)
        assert api.send(hwnd, overlay.WM_NCHITTEST, 0, 0) == overlay.HTTRANSPARENT
        update_window = overlay._fn(user32, "UpdateWindow", w.BOOL, w.HWND)
        assert api.invalidate(hwnd, None, False)
        assert update_window(hwnd)
        assert api.foreground() != hwnd
        hidden_flags = (overlay.SWP_NOACTIVATE | overlay.SWP_HIDEWINDOW
                        | overlay.SWP_NOMOVE | overlay.SWP_NOSIZE | overlay.SWP_NOZORDER)
        assert api.position(hwnd, None, 0, 0, 0, 0, hidden_flags)
        assert not is_visible(hwnd)
        if before and api.foreground():
            assert api.foreground() == before
    finally:
        assert api.destroy_panel(hwnd)
        assert api._panel_class not in overlay._registered_panels
        assert api._panel_brush is None


@pytest.mark.skipif(overlay.sys.platform != "win32", reason="requires Win32")
def test_native_identity_keeps_and_releases_current_process_handle():
    api = overlay._Win32()
    try:
        path = api._foreground_path(os.getpid())
        assert path.endswith(".exe")
        cached = api._foreground_process
        assert cached[0] == os.getpid()
        assert api._foreground_path(os.getpid()) == path
        assert api._foreground_process is cached
    finally:
        api.release_foreground()
        assert api._foreground_process is None
