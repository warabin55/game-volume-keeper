"""モメンタリ LUFS からゲームの基準ミキサー音量を決定する。"""

from __future__ import annotations

from dataclasses import dataclass

from gvk.config import MIN_AUTO_VOLUME, clamp, db_to_linear, linear_to_db
from gvk.loudness import ABSOLUTE_GATE, integrated_lufs


@dataclass(frozen=True)
class CalibrationResult:
    volume: float
    measured_lufs: float


def compute_volume_for_lufs(lufs: float, target_lufs: float, min_volume: float = 0.005) -> float:
    gain = min(target_lufs - lufs, 0.0)
    return max(MIN_AUTO_VOLUME, min_volume, db_to_linear(gain))


def compute_effective_volume(
    base_volume: float,
    chat_mode: bool,
    chat_duck_db: float,
    min_volume: float = 0.005,
) -> float:
    """通常時の基準音量と雑談モードから、実際に適用するミキサー音量を算出する。"""
    vol = clamp(base_volume, min_volume, 1.0)
    if chat_mode:
        vol = clamp(vol * db_to_linear(chat_duck_db), min_volume, 1.0)
    return vol


class SessionCalibrator:
    """初回はゲート通過ブロックで決定し、固定後は連続した超過だけを再評価する。"""

    def __init__(self, target_lufs: float, measure_samples: int = 60, min_volume: float = 0.005):
        self.target_lufs = target_lufs
        self.measure_samples = max(10, measure_samples)
        self.min_volume = min_volume
        self._levels: list[float] = []
        self._loud_run: list[float] = []
        self._guard_used = False

    @property
    def progress(self) -> float:
        return min(1.0, self.sample_count / self.measure_samples)

    @property
    def sample_count(self) -> int:
        return len(self._levels)

    def feed(self, lufs: float, volume: float, *, monitoring: bool = False
             ) -> tuple[float | None, CalibrationResult | None]:
        audible = lufs + linear_to_db(volume)
        margin = 3 if monitoring else 6
        if audible > self.target_lufs + margin:
            self._loud_run.append(lufs)
        else:
            self._loud_run.clear()

        if monitoring:
            if len(self._loud_run) < 30:
                return None, None
            measured = integrated_lufs(self._loud_run)
            self._loud_run.clear()
            proposed = compute_volume_for_lufs(measured, self.target_lufs, self.min_volume)
            if proposed < volume:
                return None, CalibrationResult(proposed, measured)
        elif lufs > ABSOLUTE_GATE:
            self._levels.append(lufs)
            if len(self._levels) >= self.measure_samples:
                self._loud_run.clear()
                measured = integrated_lufs(self._levels)
                return None, CalibrationResult(
                    compute_volume_for_lufs(measured, self.target_lufs, self.min_volume), measured
                )
            if len(self._loud_run) >= 3 and not self._guard_used:
                self._guard_used = True
                guarded = max(volume * db_to_linear(-3), MIN_AUTO_VOLUME, self.min_volume)
                if guarded < volume:
                    return guarded, None
        return None, None
