"""Small WinMM PCM output queue dedicated to the level preview."""

from __future__ import annotations

import ctypes as ct
import logging
import time
from collections.abc import Callable
from threading import Event

_WAVE_MAPPER = 0xFFFFFFFF
_WHDR_DONE = 0x00000001
_CHANNELS = 2
_FRAME_BYTES = 4
_BUFFERS = 3
_LOG = logging.getLogger(__name__)


class _WaveFormat(ct.Structure):
    _pack_ = 1
    _fields_ = [("tag", ct.c_uint16), ("channels", ct.c_uint16),
                ("rate", ct.c_uint32), ("bytes_per_sec", ct.c_uint32),
                ("align", ct.c_uint16), ("bits", ct.c_uint16), ("extra", ct.c_uint16)]


class _WaveHeader(ct.Structure):
    _fields_ = [("data", ct.c_void_p), ("length", ct.c_uint32),
                ("recorded", ct.c_uint32), ("user", ct.c_size_t),
                ("flags", ct.c_uint32), ("loops", ct.c_uint32),
                ("next", ct.c_void_p), ("reserved", ct.c_size_t)]


def play_pcm(rate: int, frames: int, render: Callable[[], bytes], stop: Event) -> None:
    """Keep three short stereo PCM buffers queued until the preview is stopped."""
    if stop.is_set():
        return
    winmm = ct.WinDLL("winmm")
    handle = ct.c_void_p()
    fmt = _WaveFormat(1, _CHANNELS, rate, rate * _FRAME_BYTES, _FRAME_BYTES, 16, 0)

    def bind(name: str, *argtypes: type) -> Callable:
        fn = getattr(winmm, name)
        fn.argtypes = argtypes
        fn.restype = ct.c_uint
        return fn

    def check(code: int, action: str) -> None:
        if code:
            raise OSError(f"{action} failed (WinMM {code})")

    open_output = bind("waveOutOpen", ct.POINTER(ct.c_void_p), ct.c_uint,
                       ct.POINTER(_WaveFormat), ct.c_size_t, ct.c_size_t, ct.c_uint)
    args = (ct.c_void_p, ct.POINTER(_WaveHeader), ct.c_uint)
    prepare = bind("waveOutPrepareHeader", *args)
    write = bind("waveOutWrite", *args)
    unprepare = bind("waveOutUnprepareHeader", *args)
    reset = bind("waveOutReset", ct.c_void_p)
    close = bind("waveOutClose", ct.c_void_p)

    buffers = []
    size = frames * _FRAME_BYTES
    header_size = ct.sizeof(_WaveHeader)

    def submit(header: _WaveHeader) -> None:
        block = render()
        if len(block) != size:
            raise ValueError("Unexpected preview PCM block size")
        ct.memmove(header.data, block, size)
        check(write(handle, ct.byref(header), header_size), "waveOutWrite")

    check(open_output(ct.byref(handle), _WAVE_MAPPER, ct.byref(fmt), 0, 0, 0), "waveOutOpen")
    try:
        for _ in range(_BUFFERS):
            if stop.is_set():
                return
            data = ct.create_string_buffer(size)
            header = _WaveHeader(data=ct.addressof(data), length=size)
            check(prepare(handle, ct.byref(header), header_size), "waveOutPrepareHeader")
            buffers.append((data, header))  # Keep the PCM and header alive until unprepared.
            if not stop.is_set():
                submit(header)
        index = 0
        last_write = time.monotonic()
        while not stop.is_set():
            _, header = buffers[index]
            if header.flags & _WHDR_DONE:
                submit(header)
                last_write = time.monotonic()
                index = (index + 1) % len(buffers)
            elif time.monotonic() - last_write > 2.0:
                raise OSError("Windows audio output stopped consuming preview PCM")
            else:
                stop.wait(0.005)
    finally:
        codes = [reset(handle)]
        codes.extend(unprepare(handle, ct.byref(header), header_size) for _, header in buffers)
        codes.append(close(handle))
        if any(codes):
            _LOG.warning("Windows preview output cleanup returned %s", codes)
