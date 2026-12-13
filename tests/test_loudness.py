"""既知の正弦波、ゲート、セッション補正と旧版設定の回帰検証。"""

import json
import math
from unittest.mock import Mock

import numpy as np
import pytest

from gvk.audio import WasapiBackend, _Measurement
from gvk.config import db_to_linear, load_settings, save_settings
from gvk.loopback import STEREO, SURROUND_7_1
from gvk.loudness import HOP, SAMPLE_RATE, LoudnessMeter, integrated_lufs
from gvk.normalizer import SessionCalibrator, compute_volume_for_lufs


def tone(hz, frames, channels, active):
    pcm = np.zeros((frames, channels))
    pcm[:, active] = (0.1 * np.sin(2*np.pi*hz*np.arange(frames)/SAMPLE_RATE))[:, None]
    return pcm


@pytest.mark.parametrize(("hz", "active", "expected"), [
    (1000, [0], -23.004), (1000, [0, 1], -19.994), (1000, [4], -21.51),
    (1000, [7], -21.51), (1000, [3], -math.inf), (100, [0], -24.84),
    (4000, [0], -19.76),
])
def test_reference_tones_and_channel_weights(hz, active, expected):
    pcm = tone(hz, SAMPLE_RATE, 8, active)
    meter = LoudnessMeter(SURROUND_7_1)
    levels = []
    for offset in range(0, len(pcm), 1379):
        levels.extend(meter.feed(pcm[offset:offset+1379]))
    assert len(levels) == 7  # 最初の400 msと、それ以降の100 ms刻み
    assert integrated_lufs(levels) == pytest.approx(expected, abs=0.06)


def test_gates_and_momentary_window():
    meter = LoudnessMeter(STEREO)
    assert not meter.feed(np.zeros((4*HOP-1, 2)))
    assert meter.feed(np.zeros((1, 2))) == [-math.inf]
    assert integrated_lufs([-75, -70, -math.inf]) == -math.inf
    assert integrated_lufs([-18, -38, -80]) == pytest.approx(-18)
    assert integrated_lufs([-20, -26]) == pytest.approx(-22.04, abs=0.01)


def test_guard_limits_and_downward_reestimation():
    assert compute_volume_for_lufs(5, -60) == pytest.approx(0.01)
    assert compute_volume_for_lufs(-21, -60) == pytest.approx(db_to_linear(-39))
    assert compute_volume_for_lufs(5, -60, min_volume=0.03) == pytest.approx(0.03)
    assert compute_volume_for_lufs(-50, -34.5) == 1
    cal = SessionCalibrator(-30, 10)
    for _ in range(2):
        assert cal.feed(-12, 1) == (None, None)
    guard, _ = cal.feed(-12, 1)
    assert guard == pytest.approx(db_to_linear(-3))
    for _ in range(6):
        assert cal.feed(-12, guard) == (None, None)
    _, result = cal.feed(-12, guard)
    base = result.volume
    for level in [-6] * 29 + [-12] + [-6] * 29:
        assert cal.feed(level, base, monitoring=True) == (None, None)
    _, lower = cal.feed(-6, base, monitoring=True)
    assert lower.volume == pytest.approx(db_to_linear(-24))
    for _ in range(60):
        assert cal.feed(-40, lower.volume, monitoring=True) == (None, None)


def test_mixer_compensation_drops_transition_packets():
    backend = WasapiBackend()
    stream, handle = Mock(), Mock()
    backend._captures["s"] = _Measurement(stream)
    backend._handles["s"] = handle
    handle.simple_volume.GetMute.return_value = False
    stream.error = None
    stream.mask = STEREO
    pcm = tone(1000, SAMPLE_RATE, 2, [0, 1])
    for vol in (1.0, 0.05, 0.25):
        handle.simple_volume.GetMasterVolume.return_value = vol
        stream.read.return_value = ([pcm * vol], False)
        assert backend.read_loudness("s") == ([-math.inf], vol)
        levels, current = backend.read_loudness("s")
        assert current == vol
        assert integrated_lufs(levels) == pytest.approx(-20, abs=0.02)
    backend.retain_captures(set())
    stream.close.assert_called_once()


def test_legacy_peaks_are_remeasured_and_manual_volume_is_kept(tmp_path):
    path = tmp_path / "config.json"
    games = {name: {"volume": 0.04, "measured_raw_db": -9, "locked": locked}
             for name, locked in [("auto.exe", False), ("manual.exe", True)]}
    path.write_text(json.dumps({"target_db": -45, "game_dirs": [], "games": games}))
    settings = load_settings(path)
    assert settings.target_lufs == -34.5
    assert all(g.measured_lufs is None and g.volume == 0.04 for g in settings.games.values())
    assert settings.games["manual.exe"].locked
    assert not settings.games["auto.exe"].locked
    save_settings(path, settings)
    assert load_settings(path) == settings
    assert "target_db" not in json.loads(path.read_text(encoding="utf-8"))


def test_automatic_guard_and_calibration_can_reach_one_percent():
    cal = SessionCalibrator(-60, 10)
    for _ in range(2):
        assert cal.feed(0, 0.012) == (None, None)
    assert cal.feed(0, 0.012) == (pytest.approx(0.01), None)
    for _ in range(6):
        assert cal.feed(0, 0.01) == (None, None)
    _, result = cal.feed(0, 0.01)
    assert result.volume == pytest.approx(0.01)


def test_wasapi_writes_one_percent_even_when_volume_is_already_close():
    backend = WasapiBackend()
    handle = Mock()
    backend._handles["s"] = handle
    handle.simple_volume.GetMasterVolume.return_value = 0.0115
    assert backend.set_volume("s", 0.01)
    handle.simple_volume.SetMasterVolume.assert_called_once_with(0.01, None)
