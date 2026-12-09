"""WASAPI ピーク計測から適正ミキサー音量を算出する純粋ロジック。"""

from __future__ import annotations

from dataclasses import dataclass

from gvk.config import clamp, db_to_linear, linear_to_db


@dataclass(frozen=True)
class CalibrationResult:
    """計測完了時の確定結果。"""

    volume: float
    measured_raw_db: float
    sample_count: int


def compute_volume_for_raw_db(
    raw_db: float,
    target_db: float,
    min_volume: float = 0.005,
) -> float:
    """未減衰の推定音量(dBFS)から、目標 dBFS へ下げるためのミキサー音量(0〜1)を返す。

    元の音量(1.0)より大きくする増幅は一切行わない。
    """
    gain_db = min(0.0, target_db - raw_db)
    return clamp(db_to_linear(gain_db), min_volume, 1.0)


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


def percentile(values: list[float], pct: float) -> float:
    """ソート済みまたは未ソートの配列から指定パーセンタイル(0〜100)を返す。"""
    if not values:
        return 0.0
    ordered = sorted(values)
    if len(ordered) == 1:
        return ordered[0]
    pos = (pct / 100.0) * (len(ordered) - 1)
    lo = int(pos)
    hi = min(lo + 1, len(ordered) - 1)
    frac = pos - lo
    return ordered[lo] * (1.0 - frac) + ordered[hi] * frac


class SessionCalibrator:
    """1 つのゲームセッションに対する短時間音量計測器。

    - 無音（ロード画面など）は無視し、有音フレームだけをカウントする。
    - 計測中に目標を大きく超える爆音が続いた場合は即座に安全減衰を提案する。
    - 規定サンプル数に達したら P90（上位10%代表ピーク）から適正音量を確定して固定する。
    """

    def __init__(
        self,
        target_db: float,
        measure_samples: int = 60,
        min_volume: float = 0.02,
        silence_threshold: float = 0.01,
    ) -> None:
        self.target_db = target_db
        self.measure_samples = max(10, measure_samples)
        self.min_volume = min_volume
        self.silence_threshold = silence_threshold
        self._raw_peaks: list[float] = []
        self._loud_streak: int = 0
        self._result: CalibrationResult | None = None

    @property
    def is_done(self) -> bool:
        return self._result is not None

    @property
    def result(self) -> CalibrationResult | None:
        return self._result

    @property
    def progress(self) -> float:
        if self._result is not None:
            return 1.0
        return min(1.0, len(self._raw_peaks) / float(self.measure_samples))

    @property
    def sample_count(self) -> int:
        return len(self._raw_peaks)

    def feed(self, measured_peak: float, current_volume: float) -> tuple[float | None, CalibrationResult | None]:
        """1 サンプルを投入する。

        Windows WASAPI のセッション IAudioMeterInformation::GetPeakValue() は
        ISimpleAudioVolume 適用前（Pre-Volume）のアプリ出力ピークを返すため、
        current_volume で割らずそのまま未減衰ピークとして扱う。

        Returns:
            (interim_volume, final_result)
            - interim_volume: 計測中に爆音を検知した場合の即時安全音量（通常は None）
            - final_result: 計測が完了した場合の確定結果（未完了時は None）
        """
        if self._result is not None:
            return None, self._result

        raw_peak = clamp(measured_peak, 0.0, 1.0)
        if raw_peak < self.silence_threshold:
            self._loud_streak = 0
            return None, None

        self._raw_peaks.append(raw_peak)

        # 規定サンプルに到達したら P90 で最終音量を確定
        if len(self._raw_peaks) >= self.measure_samples:
            p90 = percentile(self._raw_peaks, 90.0)
            raw_db = linear_to_db(p90)
            final_vol = compute_volume_for_raw_db(raw_db, self.target_db, self.min_volume)
            self._result = CalibrationResult(
                volume=final_vol,
                measured_raw_db=round(raw_db, 2),
                sample_count=len(self._raw_peaks),
            )
            return None, self._result

        # 爆音保護: 実際の出力ピーク(raw_peak * current_volume)が目標の 1.35 倍超えを
        # 3 サンプル連続で検知したら先行して音量を下げる
        target_linear = db_to_linear(self.target_db)
        audible_output_peak = raw_peak * clamp(current_volume, 0.0, 1.0)
        if audible_output_peak > target_linear * 1.35:
            self._loud_streak += 1
            if self._loud_streak >= 3:
                self._loud_streak = 0
                recent_p90 = percentile(self._raw_peaks[-10:], 90.0)
                interim_vol = compute_volume_for_raw_db(
                    linear_to_db(recent_p90), self.target_db, self.min_volume
                )
                if interim_vol < current_volume - 0.02:
                    return interim_vol, None
        else:
            self._loud_streak = 0

        return None, None
