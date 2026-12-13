"""48 kHz PCM の BS.1770 K 特性と 400 ms モメンタリラウドネス。"""

from __future__ import annotations

import math
from collections import deque

import numpy as np

SAMPLE_RATE = 48_000
HOP = SAMPLE_RATE // 10
ABSOLUTE_GATE = -70.0

# BS.1770-5 Annex 1 表1・2の伝達関数。直前の100 msを重ねて周波数領域で適用する。
# 最も長い RLB フィルターの時定数は約4 msで、折り返しの残差は計測精度を十分下回る。
def _k_response() -> np.ndarray:
    z = np.exp(-2j * np.pi * np.fft.rfftfreq(2 * HOP))
    shelf = (1.53512485958697 - 2.69169618940638*z + 1.19839281085285*z*z) / (
        1 - 1.69065929318241*z + 0.73248077421585*z*z
    )
    rlb = (1 - z)**2 / (1 - 1.99004745483398*z + 0.99007225036621*z*z)
    return shelf * rlb


_K_RESPONSE = _k_response()


class LoudnessMeter:
    def __init__(self, speaker_mask: int) -> None:
        # WAVEFORMATEXTENSIBLE はマスクの下位ビットから順に格納する。
        self.weights = np.array([
            0.0 if bit == 3 else 1.41 if bit in (4, 5, 9, 10) else 1.0
            for bit in range(speaker_mask.bit_length()) if speaker_mask & (1 << bit)
        ])
        # Channels are contiguous along the FFT axis. The front half keeps the
        # previous hop; the back half collects the next, even across packets.
        self._window = np.zeros((len(self.weights), 2 * HOP))
        self._pending_frames = 0
        self._energies: deque[float] = deque(maxlen=4)

    def feed(self, pcm: np.ndarray) -> list[float]:
        """任意のパケット境界をまたぎ、100 ms ごとに直近400 msの LUFS を返す。"""
        if pcm.ndim != 2 or pcm.shape[1] != len(self.weights):
            raise ValueError("PCM channel count does not match the speaker mask")
        levels: list[float] = []
        window = self._window
        offset = 0
        frames = len(pcm)
        while offset < frames:
            pending = self._pending_frames
            count = min(HOP - pending, frames - offset)
            window[:, HOP + pending:HOP + pending + count] = pcm[offset:offset + count].T
            self._pending_frames += count
            offset += count
            if self._pending_frames < HOP:
                break

            spectrum = np.fft.rfft(window, axis=-1)
            spectrum *= _K_RESPONSE
            filtered = np.fft.irfft(spectrum, axis=-1)[:, HOP:]
            window[:, :HOP] = window[:, HOP:]
            self._pending_frames = 0
            # Sum per channel without allocating a second array of squared PCM.
            channel_energy = np.einsum("cf,cf->c", filtered, filtered) / HOP
            self._energies.append(float(channel_energy @ self.weights))
            if len(self._energies) == 4:
                mean = sum(self._energies) / 4
                levels.append(-0.691 + 10 * math.log10(mean) if mean > 0 else -math.inf)
        return levels


def integrated_lufs(levels: list[float]) -> float:
    """絶対ゲートと、通過ブロックの平均より10 LU低い相対ゲートを適用する。"""
    powers = [10 ** (level / 10) for level in levels if level > ABSOLUTE_GATE]
    if not powers:
        return -math.inf
    relative_gate = sum(powers) / len(powers) / 10
    kept = [p for p in powers if p > relative_gate]
    return 10 * math.log10(sum(kept) / len(kept))
