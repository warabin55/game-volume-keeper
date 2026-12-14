"""WASAPI hot-path regression tests with no live audio or registry access."""

from __future__ import annotations

import math
import os
import threading
import time
from types import SimpleNamespace
from unittest.mock import Mock

import numpy as np
import pytest

from gvk import audio, loopback


class _Session:
    def __init__(self, pid: int, *, active: bool, volume: float) -> None:
        self.pid = pid
        self.active = active
        self.volume = volume
        self.volume_queries = 0
        self.display_queries = 0

    def QueryInterface(self, kind):
        if kind is audio.ISimpleAudioVolume:
            self.volume_queries += 1
        return self

    def GetProcessId(self):
        return self.pid

    def GetState(self):
        return int(self.active)

    def GetMasterVolume(self):
        return self.volume

    def GetMute(self):
        return False

    def GetDisplayName(self):
        self.display_queries += 1
        return "@localized-resource"


def _device(device_id: str, *sessions: _Session) -> audio._CachedDevice:
    enum = SimpleNamespace(GetCount=lambda: len(sessions), GetSession=sessions.__getitem__)
    return audio._CachedDevice(device_id, device_id, SimpleNamespace(GetSessionEnumerator=lambda: enum))


def test_scan_checks_each_pid_once_and_keeps_last_active_session(monkeypatch):
    backend = audio.WasapiBackend()
    inactive = _Session(987, active=False, volume=0.2)
    active = _Session(987, active=True, volume=0.4)
    redundant = _Session(987, active=False, volume=0.6)
    last_active = _Session(987, active=True, volume=0.7)
    other_device = _Session(987, active=True, volume=0.8)
    unavailable_a = _Session(988, active=True, volume=0.9)
    unavailable_b = _Session(988, active=True, volume=0.9)
    own_preview = _Session(os.getpid(), active=True, volume=0.9)
    backend._devices = [
        _device("a", inactive, active, redundant, last_active, unavailable_a),
        _device("b", other_device, unavailable_b, own_preview),
    ]
    monkeypatch.setattr(backend, "_refresh_devices_if_needed", lambda: None)
    resolver = Mock(side_effect=lambda pid: (r"C:\games\Game.exe", "Game.exe") if pid == 987 else None)
    monkeypatch.setattr(backend, "_resolve_pid", resolver)

    for _ in range(2):
        snapshots = backend.scan_sessions()
        assert [(s.session_key, s.volume, s.display_name) for s in snapshots] == [
            ("a|987", 0.7, "Game"), ("b|987", 0.8, "Game"),
        ]
    assert [call.args[0] for call in resolver.call_args_list] == [987, 988, 987, 988]
    assert redundant.volume_queries == redundant.display_queries == 0
    assert own_preview.volume_queries == unavailable_a.volume_queries == unavailable_b.volume_queries == 0


def test_scan_reads_stable_and_instance_ids_without_requiring_them(monkeypatch):
    backend = audio.WasapiBackend()
    session = _Session(987, active=True, volume=0.4)
    session.GetSessionIdentifier = Mock(side_effect=["stable", OSError("gone")])
    session.GetSessionInstanceIdentifier = Mock(return_value="instance")
    backend._devices = [_device("a", session)]
    monkeypatch.setattr(backend, "_refresh_devices_if_needed", lambda: None)
    monkeypatch.setattr(backend, "_resolve_pid", lambda _: (r"C:\Games\Game.exe", "Game.exe"))
    snap, = backend.scan_sessions()
    assert snap.mute_identity == ("a", audio.normalize_path(r"C:\Games\Game.exe"), "stable")
    assert snap.instance_id == "instance"
    snap, = backend.scan_sessions()
    assert snap.mute_identity is None and snap.volume == 0.4


def test_scan_falls_back_to_process_creation_time_for_missing_instance_id(monkeypatch):
    backend = audio.WasapiBackend()
    session = _Session(987, active=True, volume=0.4)
    session.GetSessionIdentifier = Mock(return_value="stable")
    session.GetSessionInstanceIdentifier = Mock(side_effect=OSError("unavailable"))
    backend._devices = [_device("a", session)]
    monkeypatch.setattr(backend, "_refresh_devices_if_needed", lambda: None)
    process = SimpleNamespace(create_time=Mock(side_effect=[10.0, 10.0, 10.5]), exe=lambda: "game.exe")
    monkeypatch.setattr(audio.psutil, "Process", lambda _: process)
    first, same, reused = [backend.scan_sessions()[0] for _ in range(3)]
    assert first.instance_id and first.instance_id == same.instance_id
    assert first.instance_id != reused.instance_id


def test_reused_pid_gets_a_new_path_even_within_one_second(monkeypatch):
    backend = audio.WasapiBackend()
    process = SimpleNamespace(create_time=Mock(return_value=10.125), exe=Mock(return_value=r"C:\old.exe"))
    factory = Mock(return_value=process)
    monkeypatch.setattr(audio.psutil, "Process", factory)
    assert backend._resolve_pid(99) == (audio.normalize_path(r"C:\old.exe"), "old.exe")
    assert backend._resolve_pid(99) == (audio.normalize_path(r"C:\old.exe"), "old.exe")
    process.exe.assert_called_once()
    process.create_time.return_value = 10.250
    process.exe.return_value = r"C:\new.exe"
    assert backend._resolve_pid(99) == (audio.normalize_path(r"C:\new.exe"), "new.exe")
    assert factory.call_count == 3


@pytest.mark.parametrize("volume", [1.0, 0.311])
@pytest.mark.parametrize("packet_count", [1, 9])
def test_fused_pcm_gain_matches_reference_without_editing_packets(monkeypatch, volume, packet_count):
    backend = audio.WasapiBackend()
    base = np.random.default_rng(91).normal(size=(packet_count, 480, 8)).astype("<f4")
    packets = [np.frombuffer(packet.tobytes(), dtype="<f4").reshape(-1, 8) for packet in base]
    stream = SimpleNamespace(error=None, read=lambda: (packets, True), mask=loopback.SURROUND_7_1)
    backend._captures["key"] = audio._Measurement(stream, last_volume=volume)
    backend._handles["key"] = audio._SessionHandle(
        SimpleNamespace(pid=99),
        SimpleNamespace(GetMasterVolume=lambda: volume, GetMute=lambda: False),
    )
    meter = Mock()
    meter.feed.return_value = [-34.0]
    monkeypatch.setattr(audio, "LoudnessMeter", lambda _: meter)
    assert backend.read_loudness("key") == ([-math.inf, -34.0], volume)
    actual = meter.feed.call_args.args[0]
    np.testing.assert_array_equal(actual, np.concatenate(packets) / volume)
    np.testing.assert_array_equal(packets, base)
    if volume == 1 and packet_count == 1:
        assert actual is packets[0]


def test_capture_event_creation_failure_retries_without_leaking(monkeypatch):
    backend = audio.WasapiBackend()
    backend._handles["key"] = audio._SessionHandle(SimpleNamespace(pid=99), None)
    create = Mock(side_effect=OSError("simulated event allocation failure"))
    monkeypatch.setattr(audio, "ProcessLoopback", create)
    assert backend.read_loudness("key") is None
    assert backend.read_loudness("key") is None
    keep = backend._retry_after["key"]
    assert keep > time.monotonic()
    assert not backend._captures
    create.assert_called_once_with(99)


def test_stop_event_wakes_capture_and_preserves_stereo_fallback(monkeypatch):
    started = threading.Event()
    wait_entered = threading.Event()
    stream_close = Mock()
    handles_closed: list[int] = []
    attempts: list[tuple[int, int]] = []
    wait_inputs = []
    real_wait = loopback.WaitForMultipleObjects
    real_close = loopback.CloseHandle

    def make_stream(pid, mask, event):
        attempts.append((mask, event))
        if mask == loopback.SURROUND_7_1:
            raise OSError("simulated missing 7.1 support")
        started.set()
        return SimpleNamespace(
            close=stream_close,
            read=lambda: (np.ones((30, 2), dtype="<f4"), True),
        )

    def wait(handles, all_events, timeout):
        wait_inputs.append((handles, all_events, timeout))
        wait_entered.set()
        return real_wait(handles, all_events, timeout)

    def close(handle):
        handles_closed.append(handle)
        return real_close(handle)

    monkeypatch.setattr(loopback, "_Stream", make_stream)
    monkeypatch.setattr(loopback, "WaitForMultipleObjects", wait)
    monkeypatch.setattr(loopback, "CloseHandle", close)
    monkeypatch.setattr(loopback.comtypes, "CoInitializeEx", Mock())
    monkeypatch.setattr(loopback.comtypes, "CoUninitialize", Mock())
    stream = loopback.ProcessLoopback(987)
    try:
        assert started.wait(2)
        assert wait_entered.wait(2)
        assert attempts[0][0] == loopback.SURROUND_7_1
        assert attempts[1] == (loopback.STEREO, attempts[0][1])
        assert wait_inputs[0] == ((stream._stop_event, attempts[0][1]), False, loopback.INFINITE)
        assert loopback._set_event(attempts[0][1])
        deadline = time.monotonic() + 2
        while True:
            packets, gap = stream.read()
            if packets or time.monotonic() >= deadline:
                break
            time.sleep(.005)
        assert gap and len(packets) == 1
        np.testing.assert_array_equal(packets[0], np.ones((30, 2)))
        assert stream.read() == ([], False)
        stop_handle = stream._stop_event
    finally:
        stream.close()
        stream.close()
    assert not stream._thread.is_alive()
    assert stream.error is None
    assert handles_closed == [attempts[0][1], stop_handle]
    stream_close.assert_called_once()
    loopback.comtypes.CoUninitialize.assert_called_once_with()
