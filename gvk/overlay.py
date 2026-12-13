"""A Windows-only, non-activating overlay for foreground game measurements."""

from __future__ import annotations

import ctypes
import logging
import os
import sys
import threading
from contextlib import contextmanager
from ctypes import wintypes as w

import psutil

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
WS_BORDER = 0x00800000
SS_CENTER = 0x1
SS_NOPREFIX = 0x80
SS_CENTERIMAGE = 0x200
SS_ENDELLIPSIS = 0x4000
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
WM_SETFONT = 0x0030
DEFAULT_GUI_FONT = 17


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
        self.set_text = _fn(u, "SetWindowTextW", w.BOOL, w.HWND, w.LPCWSTR)
        self.stock = _fn(g, "GetStockObject", w.HANDLE, ctypes.c_int)
        self.create_font = _fn(
            g, "CreateFontW", w.HANDLE, *([ctypes.c_int] * 5), *([w.DWORD] * 8), w.LPCWSTR,
        )
        self.delete_object = _fn(g, "DeleteObject", w.BOOL, w.HANDLE)
        self.send = _fn(u, "SendMessageW", w.LPARAM, w.HWND, w.UINT, w.WPARAM, w.LPARAM)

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

    def matching_foreground(self, exe_path):
        hwnd = self.foreground()
        if not hwnd or self.iconic(hwnd):
            return None
        pid = w.DWORD()
        if not self.window_pid(hwnd, ctypes.byref(pid)) or not pid.value:
            return None
        try:
            actual = psutil.Process(pid.value).exe()
        except (psutil.Error, OSError):
            return None
        if not actual or os.path.normcase(os.path.normpath(actual)) != os.path.normcase(os.path.normpath(exe_path)):
            return None
        return hwnd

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
    return f"{phase}  {item.samples}/{item.total_samples}  /  目標 {target}    {item.display_name}"


class _NativeOverlay:
    """A native, mouse-transparent popup. All HWND operations run on the Tk thread."""

    def __init__(self, api=None):
        self.api = _Win32() if api is None else api
        self.hwnd = None
        self.frame = None
        self._font = None
        self._font_height = None

    def refresh(self, item):
        with self.api.dpi_context():
            self._refresh(item)

    def _refresh(self, item):
        if item is None:
            self.hide()
            return
        foreground = self.api.matching_foreground(item.exe_path)
        dpi = (self.api.dpi(foreground) or 96) if foreground else 96
        bounds = self.api.bounds(foreground, dpi) if foreground else None
        if not bounds:
            self.hide()
            return
        if self.hwnd is None:
            self.hwnd = self.api.create(
                OVERLAY_STYLES, "STATIC", "",
                WS_POPUP | WS_BORDER | SS_CENTER | SS_NOPREFIX | SS_CENTERIMAGE | SS_ENDELLIPSIS,
                0, 0, 0, 0, None, None, self.api.instance(None), None,
            )
            if not self.hwnd or not self.api.alpha(self.hwnd, 0, OVERLAY_ALPHA, LWA_ALPHA):
                self.close()
                raise OSError("Could not create the non-activating measurement overlay")
        font_height = min(max(1, bounds[3] - 4), max(1, round(17 * dpi / 96)))
        self._set_font(font_height)
        label = _overlay_text(item)
        if self.frame is None or self.frame[0] != label:
            if not self.api.set_text(self.hwnd, label):
                self.hide()
                return
        # The snapshot and monitor data can be stale after Alt+Tab or sleep.
        if self.api.foreground() != foreground:
            self.hide()
            return
        if self.frame is None or self.frame[1] != bounds:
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
        if self.hwnd:
            flags = SWP_NOACTIVATE | SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER
            if not self.api.position(self.hwnd, None, 0, 0, 0, 0, flags):
                self.close()
        self.frame = None

    def close(self):
        if self.hwnd:
            self.api.destroy(self.hwnd)
            self.hwnd = None
        if self._font:
            self.api.delete_object(self._font)
        self._font = None
        self._font_height = None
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
