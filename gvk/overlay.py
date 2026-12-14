"""A Windows-only, non-activating overlay for foreground game measurements."""

from __future__ import annotations

import ctypes
import logging
import os
import sys
import threading
from contextlib import contextmanager
from ctypes import wintypes as w

from gvk import theme

log = logging.getLogger(__name__)

WS_EX_TOPMOST = 0x00000008
WS_EX_TRANSPARENT = 0x00000020
WS_EX_TOOLWINDOW = 0x00000080
WS_EX_LAYERED = 0x00080000
WS_EX_NOACTIVATE = 0x08000000
OVERLAY_STYLES = (
    WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE
)
WS_POPUP = 0x80000000
SWP_NOSIZE = 0x0001
SWP_NOMOVE = 0x0002
SWP_NOZORDER = 0x0004
SWP_NOACTIVATE = 0x0010
SWP_SHOWWINDOW = 0x0040
SWP_HIDEWINDOW = 0x0080
SWP_NOOWNERZORDER = 0x0200
HWND_TOPMOST = -1
LWA_ALPHA = 2
OVERLAY_ALPHA = 204  # 80% opaque.
MONITOR_DEFAULTTONEAREST = 2
WM_PAINT = 0x000F
WM_ERASEBKGND = 0x0014
WM_SETFONT = 0x0030
WM_NCHITTEST = 0x0084
WM_NCDESTROY = 0x0082
HTTRANSPARENT = -1
DEFAULT_GUI_FONT = 17
DT_CENTER_VCENTER_SINGLELINE = 0x0001 | 0x0004 | 0x0020
DT_NOPREFIX = 0x0800
DT_END_ELLIPSIS = 0x8000
TRANSPARENT_BACKGROUND = 1
CORNER_DIAMETER_DIP = 24
SYNCHRONIZE = 0x00100000
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
WAIT_TIMEOUT = 258

_WndProc = getattr(ctypes, "WINFUNCTYPE", ctypes.CFUNCTYPE)(
    w.LPARAM, w.HWND, w.UINT, w.WPARAM, w.LPARAM,
)
# Keep the native callback alive until Windows accepts class unregistration.
_registered_panels = {}


class _WindowClass(ctypes.Structure):
    _fields_ = [
        ("style", w.UINT), ("lpfnWndProc", _WndProc), ("cbClsExtra", ctypes.c_int),
        ("cbWndExtra", ctypes.c_int), ("hInstance", w.HINSTANCE), ("hIcon", w.HANDLE),
        ("hCursor", w.HANDLE), ("hbrBackground", w.HANDLE), ("lpszMenuName", w.LPCWSTR),
        ("lpszClassName", w.LPCWSTR),
    ]


class _PaintStruct(ctypes.Structure):
    _fields_ = [
        ("hdc", w.HDC), ("fErase", w.BOOL), ("rcPaint", w.RECT), ("fRestore", w.BOOL),
        ("fIncUpdate", w.BOOL), ("rgbReserved", w.BYTE * 32),
    ]


def _colorref(color):
    r, g, b = bytes.fromhex(color.removeprefix("#"))
    return r | (g << 8) | (b << 16)


class _MonitorInfo(ctypes.Structure):
    _fields_ = [
        ("cbSize", w.DWORD),
        ("rcMonitor", w.RECT),
        ("rcWork", w.RECT),
        ("dwFlags", w.DWORD),
    ]


def _fn(dll, name, result, *args):
    function = getattr(dll, name)
    function.argtypes = args
    function.restype = result
    return function


class _Win32:
    def __init__(self):
        u = ctypes.WinDLL("user32", use_last_error=True)
        g = ctypes.WinDLL("gdi32", use_last_error=True)
        k = ctypes.WinDLL("kernel32", use_last_error=True)
        self.foreground = _fn(u, "GetForegroundWindow", w.HWND)
        self.iconic = _fn(u, "IsIconic", w.BOOL, w.HWND)
        self.window_pid = _fn(u, "GetWindowThreadProcessId", w.DWORD, w.HWND, ctypes.POINTER(w.DWORD))
        self.monitor = _fn(u, "MonitorFromWindow", w.HANDLE, w.HWND, w.DWORD)
        self.monitor_info = _fn(u, "GetMonitorInfoW", w.BOOL, w.HANDLE, ctypes.POINTER(_MonitorInfo))
        self.dpi = _fn(u, "GetDpiForWindow", w.UINT, w.HWND) if hasattr(u, "GetDpiForWindow") else lambda _: 96
        self._set_dpi_context = (
            _fn(u, "SetThreadDpiAwarenessContext", w.HANDLE, w.HANDLE)
            if hasattr(u, "SetThreadDpiAwarenessContext") else None
        )
        self.instance = _fn(k, "GetModuleHandleW", w.HMODULE, w.LPCWSTR)
        self._open_process = _fn(k, "OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
        self._wait = _fn(k, "WaitForSingleObject", w.DWORD, w.HANDLE, w.DWORD)
        self._close_handle = _fn(k, "CloseHandle", w.BOOL, w.HANDLE)
        self._query_path = _fn(
            k, "QueryFullProcessImageNameW", w.BOOL, w.HANDLE, w.DWORD,
            w.LPWSTR, ctypes.POINTER(w.DWORD),
        )
        self.create = _fn(
            u, "CreateWindowExW", w.HWND, w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD,
            ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
            w.HWND, w.HMENU, w.HINSTANCE, w.LPVOID,
        )
        self.alpha = _fn(u, "SetLayeredWindowAttributes", w.BOOL, w.HWND, w.DWORD, w.BYTE, w.DWORD)
        self.position = _fn(
            u, "SetWindowPos", w.BOOL, w.HWND, w.HWND, ctypes.c_int, ctypes.c_int,
            ctypes.c_int, ctypes.c_int, w.UINT,
        )
        self.destroy = _fn(u, "DestroyWindow", w.BOOL, w.HWND)
        self.stock = _fn(g, "GetStockObject", w.HANDLE, ctypes.c_int)
        self.create_font = _fn(
            g, "CreateFontW", w.HANDLE, *([ctypes.c_int] * 5), *([w.DWORD] * 8), w.LPCWSTR,
        )
        self.delete_object = _fn(g, "DeleteObject", w.BOOL, w.HANDLE)
        self.send = _fn(u, "SendMessageW", w.LPARAM, w.HWND, w.UINT, w.WPARAM, w.LPARAM)
        self._register = _fn(u, "RegisterClassW", ctypes.c_ushort, ctypes.POINTER(_WindowClass))
        self._unregister = _fn(u, "UnregisterClassW", w.BOOL, w.LPCWSTR, w.HINSTANCE)
        self._default_proc = _fn(u, "DefWindowProcW", w.LPARAM, w.HWND, w.UINT, w.WPARAM, w.LPARAM)
        self.invalidate = _fn(u, "InvalidateRect", w.BOOL, w.HWND, ctypes.POINTER(w.RECT), w.BOOL)
        self._get_rect = _fn(u, "GetClientRect", w.BOOL, w.HWND, ctypes.POINTER(w.RECT))
        self._begin_paint = _fn(u, "BeginPaint", w.HDC, w.HWND, ctypes.POINTER(_PaintStruct))
        self._end_paint = _fn(u, "EndPaint", w.BOOL, w.HWND, ctypes.POINTER(_PaintStruct))
        self._fill_rect = _fn(u, "FillRect", ctypes.c_int, w.HDC, ctypes.POINTER(w.RECT), w.HANDLE)
        self._draw_text = _fn(u, "DrawTextW", ctypes.c_int, w.HDC, w.LPCWSTR, ctypes.c_int, ctypes.POINTER(w.RECT), w.UINT)
        self._set_region = _fn(u, "SetWindowRgn", ctypes.c_int, w.HWND, w.HANDLE, w.BOOL)
        self._make_region = _fn(g, "CreateRoundRectRgn", w.HANDLE, *([ctypes.c_int] * 6))
        self._brush = _fn(g, "CreateSolidBrush", w.HANDLE, w.DWORD)
        self._set_fg = _fn(g, "SetTextColor", w.DWORD, w.HDC, w.DWORD)
        self._set_bg_mode = _fn(g, "SetBkMode", ctypes.c_int, w.HDC, ctypes.c_int)
        self._select = _fn(g, "SelectObject", w.HANDLE, w.HDC, w.HANDLE)
        self._fonts = {}
        self._labels = {}
        self._panel_brush = None
        self._foreground_process = None
        self._panel_class = f"GVK.MeasurementOverlay.{id(self):x}"
        self._wndproc = _WndProc(self._window_proc)

    def create_panel(self):
        instance = self.instance(None)
        window_class = _WindowClass(
            lpfnWndProc=self._wndproc, hInstance=instance, lpszClassName=self._panel_class,
        )
        if not self._register(ctypes.byref(window_class)):
            return None
        _registered_panels[self._panel_class] = self
        hwnd = self.create(
            OVERLAY_STYLES, self._panel_class, "GameVolumeKeeper measurement", WS_POPUP,
            0, 0, 0, 0, None, None, instance, None,
        )
        if not hwnd:
            self._unregister_panel()
        return hwnd

    def _unregister_panel(self):
        if self._unregister(self._panel_class, self.instance(None)):
            _registered_panels.pop(self._panel_class, None)
            if self._panel_brush:
                self.delete_object(self._panel_brush)
                self._panel_brush = None

    def destroy_panel(self, hwnd):
        destroyed = self.destroy(hwnd)
        if destroyed:
            self._unregister_panel()
        return destroyed

    def set_text(self, hwnd, label):
        self._labels[hwnd] = label

    def round_panel(self, hwnd, width, height, diameter):
        region = self._make_region(0, 0, width, height, diameter, diameter)
        if not region:
            return False
        if self._set_region(hwnd, region, False):
            # The system owns the HRGN after SetWindowRgn succeeds.
            return True
        self.delete_object(region)
        return False

    def _window_proc(self, hwnd, message, wparam, lparam):
        try:
            if message == WM_PAINT:
                self._paint(hwnd)
                return 0
            if message == WM_ERASEBKGND:
                return 1  # _paint fills the background, avoiding a flash of white.
            if message == WM_NCHITTEST:
                return HTTRANSPARENT
            if message == WM_SETFONT:
                self._fonts[hwnd] = wparam
                if lparam:
                    self.invalidate(hwnd, None, False)
                return 0
            if message == WM_NCDESTROY:
                self._fonts.pop(hwnd, None)
                self._labels.pop(hwnd, None)
        except Exception:
            log.exception("Could not paint the measurement overlay")
        return self._default_proc(hwnd, message, wparam, lparam)

    def _paint(self, hwnd):
        paint = _PaintStruct()
        dc = self._begin_paint(hwnd, ctypes.byref(paint))
        if not dc:
            return
        try:
            rect = w.RECT()
            if not self._get_rect(hwnd, ctypes.byref(rect)):
                return
            if not self._panel_brush:
                self._panel_brush = self._brush(_colorref(theme.CARD))
            if self._panel_brush:
                self._fill_rect(dc, ctypes.byref(rect), self._panel_brush)
            text = self._labels.get(hwnd)
            if not text:
                return
            padding = min(max(0, (rect.right - rect.left - 1) // 2), max(6, (rect.bottom - rect.top) // 5))
            rect.left += padding
            rect.right -= padding
            font = self._fonts.get(hwnd)
            previous_font = self._select(dc, font) if font else None
            try:
                self._set_bg_mode(dc, TRANSPARENT_BACKGROUND)
                self._set_fg(dc, _colorref(theme.TEXT))
                flags = DT_CENTER_VCENTER_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS
                # Ellipsize each row separately, so a long game name cannot hide the heading.
                heading, separator, details = text.partition("\n")
                if separator:
                    middle = (rect.top + rect.bottom) // 2
                    upper = w.RECT(rect.left, rect.top, rect.right, middle)
                    self._draw_text(dc, heading, -1, ctypes.byref(upper), flags)
                    rect.top = middle
                    text = details
                self._draw_text(dc, text, -1, ctypes.byref(rect), flags)
            finally:
                if previous_font:
                    self._select(dc, previous_font)
        finally:
            self._end_paint(hwnd, ctypes.byref(paint))

    @contextmanager
    def dpi_context(self):
        # Keep monitor coordinates and the popup's geometry in the same pixel space.
        change = self._set_dpi_context
        previous = change(-4) if change is not None else None  # PER_MONITOR_AWARE_V2
        try:
            yield
        finally:
            if previous:
                change(previous)

    def _pid_for_window(self, hwnd):
        pid = w.DWORD()
        return pid.value if self.window_pid(hwnd, ctypes.byref(pid)) else 0

    def release_foreground(self):
        cached = self._foreground_process
        self._foreground_process = None
        if cached is not None:
            self._close_handle(cached[1])

    def _foreground_path(self, pid):
        cached = self._foreground_process
        if cached is not None and cached[0] == pid and self._wait(cached[1], 0) == WAIT_TIMEOUT:
            return cached[2]

        self.release_foreground()
        access = PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE
        handle = self._open_process(access, False, pid)
        if not handle:
            return None
        try:
            buffer = ctypes.create_unicode_buffer(32768)
            size = w.DWORD(len(buffer))
            if not self._query_path(handle, 0, buffer, ctypes.byref(size)):
                return None
            if self._wait(handle, 0) != WAIT_TIMEOUT:
                return None
            path = os.path.normcase(os.path.normpath(buffer.value)) if buffer.value else None
            if path is not None:
                # Retain the process object: a recycled PID must never validate
                # a cached executable path from an exited process.
                self._foreground_process = (pid, handle, path)
            return path
        finally:
            if self._foreground_process is None:
                self._close_handle(handle)

    def matching_foreground(self, exe_path):
        hwnd = self.foreground()
        if not hwnd or self.iconic(hwnd):
            return None
        pid = self._pid_for_window(hwnd)
        actual = self._foreground_path(pid) if pid else None
        expected = os.path.normcase(os.path.normpath(exe_path))
        return hwnd if actual is not None and actual == expected else None

    def still_foreground(self, hwnd):
        cached = self._foreground_process
        # Revalidate both the foreground HWND and its owner at reveal time.
        return bool(cached is not None and self.foreground() == hwnd
                    and self._pid_for_window(hwnd) == cached[0])

    def bounds(self, hwnd, dpi):
        info = _MonitorInfo()
        info.cbSize = ctypes.sizeof(info)
        monitor = self.monitor(hwnd, MONITOR_DEFAULTTONEAREST)
        if not monitor or not self.monitor_info(monitor, ctypes.byref(info)):
            return None
        rect = info.rcWork
        return _placement(rect.left, rect.top, rect.right, rect.bottom, dpi)


def _placement(left, top, right, bottom, dpi):
    scale = dpi / 96
    margin = max(8, round(16 * scale))
    work_width, work_height = right - left, bottom - top
    width = min(work_width - 2 * margin, round(520 * scale))
    height = min(work_height - 2 * margin, round(56 * scale))
    if width < 1 or height < 1:
        return None
    x = left + (work_width - width) // 2
    y = top + work_height // 4 - height // 2
    y = min(max(y, top + margin), bottom - margin - height)
    return x, y, width, height


def _overlay_text(item):
    phase = "再計測中" if item.remeasuring else "計測中"
    target = f"{item.target_lufs:g} LUFS"
    # Keep counters visible even if a very long game name is ellipsized.
    return (
        f"GameVolumeKeeper  |  ゲーム音量を{phase}\n"
        f"{item.samples}/{item.total_samples}  /  目標 {target}    {item.display_name}"
    )


class _NativeOverlay:
    """A native, mouse-transparent popup. All HWND operations run on the Tk thread."""

    def __init__(self, api=None):
        self.api = _Win32() if api is None else api
        self.hwnd = None
        self.frame = None
        self._font = None
        self._font_height = None
        self._shape = None
        self._visible = False

    def refresh(self, item):
        with self.api.dpi_context():
            self._refresh(item)

    def _refresh(self, item):
        if item is None:
            self.hide()
            self.api.release_foreground()
            return
        foreground = self.api.matching_foreground(item.exe_path)
        dpi = (self.api.dpi(foreground) or 96) if foreground else 96
        bounds = self.api.bounds(foreground, dpi) if foreground else None
        if not bounds:
            self.hide()
            return
        if self.hwnd is None:
            self.hwnd = self.api.create_panel()
            if not self.hwnd or not self.api.alpha(self.hwnd, 0, OVERLAY_ALPHA, LWA_ALPHA):
                self.close()
                raise OSError("Could not create the non-activating measurement overlay")
        width, height = bounds[2:]
        diameter = min(width, height, max(1, round(CORNER_DIAMETER_DIP * dpi / 96)))
        shape = (width, height, diameter)
        if self._shape != shape:
            if not self.api.round_panel(self.hwnd, *shape):
                self.hide()
                return
            self._shape = shape
        font_height = min(max(1, height - 4), max(1, round(17 * dpi / 96)))
        self._set_font(font_height)
        label = _overlay_text(item)
        if self.frame is None or self.frame[0] != label:
            self.api.set_text(self.hwnd, label)
            self.api.invalidate(self.hwnd, None, False)
        # The snapshot and monitor data can be stale after Alt+Tab or sleep.
        if not self.api.still_foreground(foreground):
            self.hide()
            return
        if self.frame is None or self.frame[1] != bounds:
            # If positioning reports an error, hide defensively in case Win32
            # applied any portion of the request.
            self._visible = True
            if not self.api.position(
                self.hwnd, HWND_TOPMOST, *bounds, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER
            ):
                self.hide()
                return
        self.frame = (label, bounds)

    def _set_font(self, font_height):
        if self._font_height == font_height:
            return
        font = self.api.create_font(-font_height, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 4, 0, "Segoe UI")
        selected_font = font or self.api.stock(DEFAULT_GUI_FONT)
        if selected_font:
            self.api.send(self.hwnd, WM_SETFONT, selected_font, 1)
            if self._font:
                self.api.delete_object(self._font)
            self._font = font
        self._font_height = font_height

    def hide(self):
        if self.hwnd and self._visible:
            flags = SWP_NOACTIVATE | SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER
            if not self.api.position(self.hwnd, None, 0, 0, 0, 0, flags):
                self.close()
                return
        self._visible = False
        self.frame = None

    def close(self):
        self.api.release_foreground()
        if self.hwnd:
            if not self.api.destroy_panel(self.hwnd):
                # Do not release a font or its callback while the HWND can still use them.
                return
            self.hwnd = None
        if self._font:
            self.api.delete_object(self._font)
        self._font = None
        self._font_height = None
        self._shape = None
        self._visible = False
        self.frame = None


class MeasurementOverlay:
    """Coalesce worker notifications into one callback; keep Tk/HWND work on its own thread."""

    def __init__(self, tk_thread, get_measurements):
        self._tk = tk_thread
        self._get_measurements = get_measurements
        self._native = None
        self._active = False
        self._pending = False
        self._closed = sys.platform != "win32"
        self._lock = threading.Lock()

    def request_refresh(self):
        with self._lock:
            if self._closed or self._pending:
                return
            needed = any(row.foreground for row in self._get_measurements())
            if not needed and not self._active:
                return
            self._pending = True
        self._tk.call(self._refresh)

    def _refresh(self, _root):
        with self._lock:
            self._pending = False
            if self._closed:
                return
            item = next((row for row in self._get_measurements() if row.measuring and row.foreground), None)
            self._active = item is not None
            try:
                if item is not None and self._native is None:
                    self._native = _NativeOverlay()
                if self._native is not None:
                    self._native.refresh(item)
            except Exception:
                log.warning("Measurement overlay unavailable; leaving it hidden", exc_info=True)
                self._closed = True
                if self._native is not None:
                    self._native.close()

    def close(self):
        with self._lock:
            self._closed = True
            native = self._native
            self._native = None
        if native is not None:
            self._tk.call(lambda _root: native.close()).result(timeout=2.0)
