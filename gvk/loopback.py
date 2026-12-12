"""WASAPI のプロセスループバック。PCM は計測用にメモリ内だけで扱う。"""

from __future__ import annotations

import ctypes as ct
import threading
from _winapi import CloseHandle, WaitForSingleObject
from collections import deque
from ctypes import HRESULT, POINTER, byref
from ctypes.wintypes import BOOL, DWORD, HANDLE, WORD
from typing import Any

import comtypes
import numpy as np
from comtypes import COMMETHOD, GUID, COMObject, IUnknown
from pycaw.api.audioclient import IAudioClient
from pycaw.api.audioclient.depend import WAVEFORMATEX

from gvk.loudness import SAMPLE_RATE

_create_event = ct.WinDLL("kernel32", use_last_error=True).CreateEventW
_create_event.argtypes = [ct.c_void_p, BOOL, BOOL, ct.c_wchar_p]
_create_event.restype = HANDLE

STEREO = 0x3
SURROUND_7_1 = 0x63F  # FL, FR, FC, LFE, BL, BR, SL, SR


class _ActivationParams(ct.Structure):
    _fields_ = [("kind", DWORD), ("pid", DWORD), ("mode", DWORD)]


class _BlobVariant(ct.Structure):
    # VT_BLOB の PROPVARIANT。ポインターは OS のアラインメントに従う。
    _fields_ = [("vt", WORD), ("reserved", WORD * 3), ("size", DWORD), ("data", ct.c_void_p)]


class _WaveFormat(ct.Structure):
    # WAVEFORMATEXTENSIBLE は 1 バイト境界。WAVEFORMATEX の直後はオフセット18。
    _pack_ = 1
    _fields_ = [
        ("tag", WORD), ("channels", WORD), ("rate", DWORD), ("byte_rate", DWORD),
        ("align", WORD), ("bits", WORD), ("extra", WORD), ("valid_bits", WORD),
        ("mask", DWORD), ("subformat", GUID),
    ]


class _Activation(IUnknown):
    _iid_ = GUID("{72A22D78-CDE4-431D-B8CC-843A71199B6D}")
    _methods_ = [COMMETHOD([], HRESULT, "GetActivateResult",
                          (["out"], POINTER(ct.c_long), "status"),
                          (["out"], POINTER(POINTER(IUnknown)), "client"))]


class _Completion(IUnknown):
    _iid_ = GUID("{41D949AB-9862-444A-80F6-C261334DA5EB}")
    _methods_ = [COMMETHOD([], HRESULT, "ActivateCompleted", (["in"], POINTER(_Activation), "op"))]


class _Agile(IUnknown):
    _iid_ = GUID("{94EA2B94-E9CC-49E0-C0FF-EE64CA8F5B90}")
    _methods_ = []


class _Ready(COMObject):
    _com_interfaces_ = [_Completion, _Agile]

    def __init__(self) -> None:
        self.event = threading.Event()

    def ActivateCompleted(self, op):
        self.event.set()


class _CaptureClient(IUnknown):
    _iid_ = GUID("{C8ADBD64-E71E-48A0-A4DE-185C395CD317}")
    _methods_ = [
        COMMETHOD([], HRESULT, "GetBuffer", (["out"], POINTER(ct.c_void_p), "data"),
                  (["out"], POINTER(DWORD), "frames"), (["out"], POINTER(DWORD), "flags"),
                  (["in"], POINTER(ct.c_uint64), "position"), (["in"], POINTER(ct.c_uint64), "qpc")),
        COMMETHOD([], HRESULT, "ReleaseBuffer", (["in"], DWORD, "frames")),
        COMMETHOD([], HRESULT, "GetNextPacketSize", (["out"], POINTER(DWORD), "frames")),
    ]


def _activate(pid: int):
    params = _ActivationParams(1, pid, 0)  # INCLUDE_TARGET_PROCESS_TREE
    variant = _BlobVariant(vt=65, size=ct.sizeof(params), data=ct.addressof(params))
    ready = _Ready()
    operation: Any = POINTER(_Activation)()  # comtypes が COM メソッドを動的に追加
    activate = ct.OleDLL("Mmdevapi").ActivateAudioInterfaceAsync
    activate.argtypes = [
        ct.c_wchar_p, POINTER(GUID), POINTER(_BlobVariant), POINTER(_Completion),
        POINTER(POINTER(_Activation)),
    ]
    activate(r"VAD\Process_Loopback", byref(IAudioClient._iid_), byref(variant),
             ready.QueryInterface(_Completion), byref(operation))
    if not ready.event.wait(2):
        raise TimeoutError("プロセスループバックの初期化がタイムアウトしました")
    status, unknown = operation.GetActivateResult()
    if status < 0:
        raise OSError(f"プロセスループバックを開始できません (HRESULT {status & 0xffffffff:#x})")
    return unknown.QueryInterface(IAudioClient)


class _Stream:
    """48 kHz float PCM を取り込み、スピーカーマスク順に返す。"""

    def __init__(self, pid: int, mask: int, event: int) -> None:
        self._client = _activate(pid)
        channels = mask.bit_count()
        align = channels * 4
        fmt = _WaveFormat(0xFFFE, channels, SAMPLE_RATE, SAMPLE_RATE * align, align, 32,
                          22, 32, mask, GUID("{00000003-0000-0010-8000-00AA00389B71}"))
        self._client.Initialize(0, 0x20000 | 0x40000, 0, 0,
                                ct.cast(byref(fmt), POINTER(WAVEFORMATEX)), None)
        self._capture = self._client.GetService(byref(_CaptureClient._iid_)).QueryInterface(_CaptureClient)
        self.channels = channels
        self._client.SetEventHandle(event)
        self._client.Start()

    def read(self) -> tuple[np.ndarray, bool]:
        packets: list[bytes] = []
        gap = False
        while self._capture.GetNextPacketSize():
            data, frames, flags = self._capture.GetBuffer(None, None)
            try:
                if flags & 1:  # AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY
                    packets.clear()
                    gap = True
                size = frames * self.channels * 4
                packets.append(bytes(size) if flags & 2 else ct.string_at(data, size))
            finally:
                self._capture.ReleaseBuffer(frames)
        pcm = np.frombuffer(b"".join(packets), dtype="<f4").reshape(-1, self.channels)
        return pcm, gap

    def close(self) -> None:
        self._client.Stop()


class ProcessLoopback:
    """WASAPI のイベント周期で取り出し、エンジンには直近2秒までを渡す。"""

    def __init__(self, pid: int) -> None:
        self.mask = SURROUND_7_1
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._packets: deque[np.ndarray] = deque()
        self._frames = 0
        self._gap = True
        self.error: Exception | None = None
        self._thread = threading.Thread(target=self._run, args=(pid,), daemon=True)
        self._thread.start()

    def _run(self, pid: int) -> None:
        comtypes.CoInitializeEx(comtypes.COINIT_MULTITHREADED)
        event = _create_event(None, False, False, None)
        stream = None
        try:
            if not event:
                raise ct.WinError(ct.get_last_error())
            try:
                stream = _Stream(pid, self.mask, event)
            except (OSError, comtypes.COMError):
                self.mask = STEREO
                stream = _Stream(pid, self.mask, event)
            while not self._stop.is_set():
                if WaitForSingleObject(event, 100) != 0:
                    continue
                pcm, gap = stream.read()
                if len(pcm):
                    with self._lock:
                        if gap or self._frames + len(pcm) > 2 * SAMPLE_RATE:
                            self._packets.clear()
                            self._frames = 0
                            self._gap = True
                        self._packets.append(pcm)
                        self._frames += len(pcm)
        except Exception as exc:
            self.error = exc.with_traceback(None)
        finally:
            try:
                if stream is not None:
                    stream.close()
            finally:
                del stream
                if event:
                    CloseHandle(event)
                comtypes.CoUninitialize()

    def read(self) -> tuple[list[np.ndarray], bool]:
        with self._lock:
            packets = list(self._packets)
            self._packets.clear()
            gap = self._gap
            self._gap = False
            self._frames = 0
        return packets, gap

    def close(self) -> None:
        self._stop.set()
        self._thread.join()
