"""Windows WASAPI マルチデバイス対応・低負荷オーディオセッション操作層。

30個以上の仮想オーディオデバイス（VoiceMeeter / VB-Cable 等）がある環境でも
Audiosrv に負荷をかけないよう、以下の設計を採用する：
- デバイス列挙（IMMDeviceEnumerator）と IAudioSessionManager2 の取得は 30 秒キャッシュ。
- PID -> 実行ファイルパス解決は (pid, create_time) 単位でキャッシュ。
- 計測・監視には対象 PID のプロセスループバックだけを使う。
"""

from __future__ import annotations

import ctypes
import logging
import os
import math
import time
from ctypes import wintypes
from dataclasses import dataclass
from typing import Any

import comtypes
import psutil
import numpy as np
from comtypes import CLSCTX_ALL, COMError
from pycaw.pycaw import (
    DEVICE_STATE,
    AudioUtilities,
    EDataFlow,
    IAudioSessionControl2,
    IAudioSessionManager2,
    ISimpleAudioVolume,
)

from gvk.config import VOLUME_WRITE_EPSILON, clamp, normalize_path

from gvk.loopback import ProcessLoopback
from gvk.loudness import LoudnessMeter

log = logging.getLogger(__name__)

# AudioSessionState: 0 = Inactive, 1 = Active, 2 = Expired
SESSION_STATE_INACTIVE = 0
SESSION_STATE_ACTIVE = 1


@dataclass
class AudioSessionSnapshot:
    """1 つのオーディオセッションのスナップショット。"""

    session_key: str  # "{device_id}|{pid}"
    pid: int
    exe_path: str
    exe_name: str
    display_name: str
    device_id: str
    device_name: str
    volume: float
    muted: bool
    active: bool
    session_id: str = ""  # Stable across launches, unlike the PID.
    instance_id: str = ""  # Distinguishes concurrent instances of the same session.

    @property
    def mute_identity(self) -> tuple[str, str, str] | None:
        if not self.session_id or not self.device_id or not self.exe_path:
            return None
        return self.device_id, normalize_path(self.exe_path), self.session_id


@dataclass
class _CachedDevice:
    device_id: str
    friendly_name: str
    manager: Any  # IAudioSessionManager2


@dataclass
class _SessionHandle:
    snapshot: AudioSessionSnapshot
    simple_volume: Any  # ISimpleAudioVolume


@dataclass
class _Measurement:
    stream: ProcessLoopback
    meter: LoudnessMeter | None = None
    last_volume: float | None = None
    last_pcm_time: float = 0.0


class WasapiBackend:
    """単一ワーカースレッド上で使用する WASAPI バックエンド。"""

    def __init__(self, device_refresh_sec: float = 30.0) -> None:
        self._device_refresh_sec = device_refresh_sec
        self._own_pid = os.getpid()
        self._devices: list[_CachedDevice] = []
        self._last_device_refresh: float = 0.0
        self._pid_cache: dict[int, tuple[float, str, str]] = {}
        self._handles: dict[str, _SessionHandle] = {}
        self._com_initialized = False
        self._captures: dict[str, _Measurement] = {}
        self._retry_after: dict[str, float] = {}

    def initialize(self) -> None:
        if not self._com_initialized:
            comtypes.CoInitialize()
            self._com_initialized = True

    def close(self) -> None:
        self.retain_captures(set())
        self._handles.clear()
        self._devices.clear()
        if self._com_initialized:
            try:
                comtypes.CoUninitialize()
            except Exception:
                pass
            self._com_initialized = False

    def invalidate_devices(self) -> None:
        self._last_device_refresh = 0.0

    def _refresh_devices_if_needed(self, force: bool = False) -> None:
        now = time.monotonic()
        if not force and self._devices and (now - self._last_device_refresh) < self._device_refresh_sec:
            return

        new_devices: list[_CachedDevice] = []
        try:
            enumerator = AudioUtilities.GetDeviceEnumerator()
            collection = enumerator.EnumAudioEndpoints(
                EDataFlow.eRender.value,
                DEVICE_STATE.ACTIVE.value,
            )
            count = collection.GetCount()
            for i in range(count):
                try:
                    dev = collection.Item(i)
                    dev_id = dev.GetId()
                    friendly = self._get_device_friendly_name(dev, dev_id)
                    iface = dev.Activate(IAudioSessionManager2._iid_, CLSCTX_ALL, None)
                    mgr = iface.QueryInterface(IAudioSessionManager2)
                    new_devices.append(
                        _CachedDevice(
                            device_id=dev_id,
                            friendly_name=friendly,
                            manager=mgr,
                        )
                    )
                except (COMError, OSError):
                    continue
        except Exception:
            log.exception("アクティブな再生デバイスの列挙に失敗しました")
            return

        self._devices = new_devices
        self._last_device_refresh = now

    @staticmethod
    def _get_device_friendly_name(dev: Any, fallback: str) -> str:
        try:
            wrapped = AudioUtilities.CreateDevice(dev)
            if wrapped and wrapped.FriendlyName:
                return str(wrapped.FriendlyName)
        except Exception:
            pass
        return fallback

    def _resolve_pid(self, pid: int) -> tuple[str, str] | None:
        """PID から (正規化 exe パス, exe 名) を返す。キャッシュ活用で軽量化。"""
        if pid <= 0:
            return None
        cached = self._pid_cache.get(pid)
        try:
            proc = psutil.Process(pid)
            ctime = proc.create_time()
            if cached is not None and ctime == cached[0]:
                return cached[1], cached[2]
            norm = normalize_path(proc.exe())
            if norm:
                name = os.path.basename(norm)
                self._pid_cache[pid] = (ctime, norm, name)
                return norm, name
        except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
            pass
        self._pid_cache.pop(pid, None)
        return None

    def scan_sessions(self) -> list[AudioSessionSnapshot]:
        """全アクティブ再生デバイス上の音声セッションを列挙しハンドルを更新する。"""
        self._refresh_devices_if_needed()
        new_handles: dict[str, _SessionHandle] = {}
        resolved_pids: dict[int, tuple[str, str] | None] = {}
        own_pid = self._own_pid
        com_error_count = 0

        for dev in self._devices:
            try:
                enum = dev.manager.GetSessionEnumerator()
                count = enum.GetCount()
            except (COMError, OSError):
                com_error_count += 1
                continue

            for i in range(count):
                try:
                    ctl = enum.GetSession(i)
                    ctl2 = ctl.QueryInterface(IAudioSessionControl2)
                    pid = int(ctl2.GetProcessId())
                    if pid <= 0 or pid == own_pid:  # Never normalize our own level preview.
                        continue
                    if pid not in resolved_pids:
                        # The same PID commonly has sessions on several devices.
                        resolved_pids[pid] = self._resolve_pid(pid)
                    resolved = resolved_pids[pid]
                    if resolved is None:
                        continue
                    exe_path, exe_name = resolved
                    active = int(ctl2.GetState()) == SESSION_STATE_ACTIVE
                    key = f"{dev.device_id}|{pid}"
                    if not active and key in new_handles:
                        continue
                    vol_iface = ctl.QueryInterface(ISimpleAudioVolume)
                    vol = float(vol_iface.GetMasterVolume())
                    muted = bool(vol_iface.GetMute())
                    disp = ""
                    try:
                        disp = str(ctl2.GetDisplayName() or "").strip()
                    except Exception:
                        pass
                    if not disp or disp.startswith("@"):
                        disp = os.path.splitext(exe_name)[0]

                    session_id = instance_id = ""
                    try:
                        session_id = ctl2.GetSessionIdentifier() or ""
                        instance_id = ctl2.GetSessionInstanceIdentifier() or ""
                    except (AttributeError, COMError, OSError):
                        pass  # A missing ID must not prevent volume measurement.
                    if session_id and not instance_id and pid in self._pid_cache:
                        # _resolve_pid verified the process creation time this scan.
                        instance_id = f"process:{pid}:{self._pid_cache[pid][0]}"

                    snap = AudioSessionSnapshot(
                        session_key=key,
                        pid=pid,
                        exe_path=exe_path,
                        exe_name=exe_name,
                        display_name=disp,
                        device_id=dev.device_id,
                        device_name=dev.friendly_name,
                        volume=vol,
                        muted=muted,
                        active=active,
                        session_id=session_id,
                        instance_id=instance_id,
                    )
                    new_handles[key] = _SessionHandle(snap, vol_iface)
                except (COMError, OSError):
                    continue

        # 終了した PID のキャッシュを掃除
        if len(self._pid_cache) > 256:
            for stale_pid in list(self._pid_cache.keys()):
                if stale_pid not in resolved_pids:
                    self._pid_cache.pop(stale_pid, None)

        # デバイスエラーが多かった場合は次回強制リフレッシュ
        if com_error_count >= 3:
            self.invalidate_devices()

        self._handles = new_handles
        return [h.snapshot for h in new_handles.values()]

    def retain_captures(self, keys: set[str]) -> None:
        for key in self._captures.keys() - keys:
            self._captures.pop(key).stream.close()
        for key in self._retry_after.keys() - keys:
            del self._retry_after[key]

    def read_loudness(self, session_key: str) -> tuple[list[float], float] | None:
        """ミキサー適用後の PCM を、安定したセッション音量で未減衰に戻す。"""
        now = time.monotonic()
        handle = self._handles.get(session_key)
        if handle is None or now < self._retry_after.get(session_key, 0):
            return None
        capture = self._captures.get(session_key)
        try:
            if capture is None:
                capture = _Measurement(ProcessLoopback(handle.snapshot.pid))
                self._captures[session_key] = capture
            if capture.stream.error is not None:
                raise capture.stream.error
            vol = float(handle.simple_volume.GetMasterVolume())
            muted = handle.simple_volume.GetMute()
            packets, gap = capture.stream.read()
            # 音量切替をまたぐバッファには異なるゲインが混在するため捨てる。
            if vol != capture.last_volume or muted or vol <= 0:
                capture.last_volume = vol
                capture.meter = None
                return [-math.inf], vol
            if not packets:
                if now - capture.last_pcm_time > 0.4:
                    capture.meter = None
                    return [-math.inf], vol
                return [], vol
            capture.last_pcm_time = now
            if capture.meter is None or gap:
                capture.meter = LoudnessMeter(capture.stream.mask)
                levels = [-math.inf]
            else:
                levels = []
            if len(packets) == 1:
                # The producer's packet can be read-only; never mutate it.
                pcm = packets[0] if vol == 1.0 else np.divide(packets[0], vol)
            else:
                pcm = np.concatenate(packets)
                if vol != 1.0:
                    # Concatenation already owns its buffer. Do not allocate a second one.
                    np.divide(pcm, vol, out=pcm)
            levels.extend(capture.meter.feed(pcm))
            return levels, vol
        except (COMError, OSError, ValueError) as exc:
            log.warning("ラウドネス計測を30秒後に再試行します: %s", exc)
            failed_capture = self._captures.pop(session_key, None)
            if failed_capture is not None:
                failed_capture.stream.close()
            self._retry_after[session_key] = now + 30
            return None

    def set_volume(self, session_key: str, volume: float) -> bool:
        """指定セッションの Windows 音量ミキサー値を設定する。"""
        handle = self._handles.get(session_key)
        if handle is None:
            return False
        clamped = clamp(float(volume), 0.005, 1.0)
        try:
            current = float(handle.simple_volume.GetMasterVolume())
            if abs(current - clamped) < VOLUME_WRITE_EPSILON:
                handle.snapshot.volume = current
                return True
            handle.simple_volume.SetMasterVolume(clamped, None)
            handle.snapshot.volume = clamped
            return True
        except (COMError, OSError):
            return False

    def set_mute(self, session_key: str, muted: bool) -> bool | None:
        """指定セッションの Windows 音量ミキサーのミュート状態を設定する。"""
        handle = self._handles.get(session_key)
        if handle is None:
            return None
        # True: changed; False: already in the requested state; None: unavailable.
        want = bool(muted)
        try:
            current = bool(handle.simple_volume.GetMute())
            if current == want:
                handle.snapshot.muted = current
                return False
            handle.simple_volume.SetMute(1 if want else 0, None)
            handle.snapshot.muted = want
            return True
        except (COMError, OSError):
            return None

    def get_foreground_info(self) -> tuple[int, str, bool]:
        """現在のフォアグラウンドウィンドウの (pid, 正規化exeパス, 最小化中か) を返す。"""
        try:
            user32 = ctypes.windll.user32
            hwnd = user32.GetForegroundWindow()
            if not hwnd:
                return 0, "", False
            is_minimized = bool(user32.IsIconic(hwnd))
            pid = wintypes.DWORD(0)
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            fg_pid = int(pid.value)
            if fg_pid <= 0:
                return 0, "", is_minimized
            resolved = self._resolve_pid(fg_pid)
            fg_exe = resolved[0] if resolved is not None else ""
            return fg_pid, fg_exe, is_minimized
        except Exception:
            return 0, "", False
