"""Equivalence to the previous FFT layout, with arbitrary PCM packet cuts."""

import math
from collections import deque

import numpy as np
import pytest

from gvk.loopback import STEREO, SURROUND_7_1
from gvk.loudness import HOP, LoudnessMeter, _K_RESPONSE, integrated_lufs
from gvk.normalizer import SessionCalibrator


class ReferenceMeter:
    """Former frame-major meter retained as a numerical oracle."""

    def __init__(self, weights):
        self.weights = weights
        self.previous = np.zeros((HOP, len(weights)))
        self.partial = self.previous[:0]
        self.energies = deque(maxlen=4)

    def feed(self, pcm):
        samples = np.concatenate((self.partial, pcm))
        end = len(samples) // HOP * HOP
        levels = []
        for offset in range(0, end, HOP):
            hop = samples[offset:offset + HOP]
            window = np.concatenate((self.previous, hop))
            spectrum = np.fft.rfft(window, axis=0)
            filtered = np.fft.irfft(spectrum * _K_RESPONSE[:, None], axis=0)[HOP:]
            self.previous = hop
            self.energies.append(float(np.mean(filtered**2, axis=0) @ self.weights))
            if len(self.energies) == 4:
                mean = sum(self.energies) / 4
                levels.append(-0.691 + 10 * math.log10(mean) if mean > 0 else -math.inf)
        self.partial = samples[end:]
        return levels


@pytest.mark.parametrize(("mask", "channels"), [(STEREO, 2), (SURROUND_7_1, 8)])
@pytest.mark.parametrize("dtype", [np.float32, np.float64])
def test_fft_meter_preserves_levels_cadence_and_calibrator(mask, channels, dtype):
    rng = np.random.default_rng(607)
    # Silence, hot blocks, quiet blocks below the absolute gate, and a tail.
    pcm = np.concatenate([
        np.zeros((4 * HOP, channels)),
        rng.normal(0, 0.1, (13 * HOP, channels)),
        rng.normal(0, 1e-6, (5 * HOP, channels)),
        rng.normal(0, 0.04, (6 * HOP + 17, channels)),
    ]).astype(dtype)
    patterns = [0, 1, HOP - 1, HOP, 2 * HOP + 12, 235, 0, 786]
    meter = LoudnessMeter(mask)
    reference = ReferenceMeter(meter.weights)
    offset = 0
    actual, expected = [], []
    n = 0
    while offset < len(pcm):
        size = patterns[n % len(patterns)]
        chunk = pcm[offset:offset + size]
        got, want = meter.feed(chunk), reference.feed(chunk)
        assert got == pytest.approx(want, abs=1e-12, rel=0)
        actual.extend(got)
        expected.extend(want)
        offset += size
        n += 1

    assert len(actual) == len(pcm) // HOP - 3
    assert actual[0] == -math.inf
    assert integrated_lufs(actual) == pytest.approx(integrated_lufs(expected), abs=1e-12, rel=0)
    a_cal, e_cal = (SessionCalibrator(-30, 10) for _ in range(2))
    for a, e in zip(actual, expected):
        a_guard, a_result = a_cal.feed(a, 0.85)
        e_guard, e_result = e_cal.feed(e, 0.85)
        assert a_guard == e_guard
        assert a_cal.sample_count == e_cal.sample_count
        if e_result is None:
            assert a_result is None
        else:
            assert a_result.volume == pytest.approx(e_result.volume, abs=1e-12, rel=0)
            assert a_result.measured_lufs == pytest.approx(e_result.measured_lufs, abs=1e-12, rel=0)
