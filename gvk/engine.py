"""ゲーム音量自動調整・記憶・雑談モードを統合する常駐エンジン。"""

from __future__ import annotations

import logging
import os
import threading
import time
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Protocol

from gvk.audio import AudioSessionSnapshot, WasapiBackend
from gvk.config import (
    MIN_TARGET_LUFS,
    VOLUME_WRITE_EPSILON,
    AppSettings,
    GameEntry,
    clamp,
    db_to_linear,
    is_game_exe,
    linear_to_db,
    load_settings,
    normalize_path,
    save_settings,
)
from gvk.normalizer import (
    SessionCalibrator,
    compute_effective_volume,
    compute_volume_for_lufs,
)

log = logging.getLogger(__name__)


class AudioBackendProtocol(Protocol):
    def initialize(self) -> None: ...
    def close(self) -> None: ...
    def scan_sessions(self) -> list[AudioSessionSnapshot]: ...
    def read_loudness(self, session_key: str) -> tuple[list[float], float] | None: ...
    def retain_captures(self, keys: set[str]) -> None: ...
    def set_volume(self, session_key: str, volume: float) -> bool: ...
    def set_mute(self, session_key: str, muted: bool) -> bool | None: ...
    def get_foreground_info(self) -> tuple[int, str, bool]: ...


@dataclass(frozen=True)
class LiveSessionView:
    """GUI・トレイ表示用の現在セッション情報（イミュータブル）。"""

    session_key: str
    pid: int
    exe_path: str
    exe_name: str
    display_name: str
    device_name: str
    current_volume: float
    saved_volume: float | None
    measured_lufs: float | None
    active: bool
    muted: bool
    auto_muted: bool
    mute_when_inactive: bool
    status: str  # "measuring" | "locked" | "disabled" | "ignored" | "unmanaged"
    measure_progress: float  # 0.0〜1.0


@dataclass(frozen=True)
class GameFeedback:
    """One game's current measurement status or most recent adjustment."""

    exe_path: str
    display_name: str
    reason: str
    measuring: bool
    remeasuring: bool
    samples: int
    total_samples: int
    target_lufs: float
    can_undo: bool
    foreground: bool


@dataclass(frozen=True)
class _VolumeCheckpoint:
    volume: float
    measured_lufs: float | None


@dataclass(frozen=True)
class _MeasurementContext:
    baseline: _VolumeCheckpoint | None
    remeasuring: bool


@dataclass(frozen=True)
class EngineSnapshot:
    """GUI 更新用の全体スナップショット。"""

    chat_mode: bool
    bypass: bool
    measuring_count: int
    managed_active_count: int
    target_lufs: float
    chat_mode_duck_db: float
    chat_mode_hotkey: str
    remeasure_hotkey: str
    auto_detect_dirs: bool
    game_dirs: list[str]
    ignore_exes: list[str]
    sessions: list[LiveSessionView]
    games: list[GameEntry]
    show_tooltips: bool = True
    hide_ignored_sessions: bool = False
    game_feedback: dict[str, GameFeedback] = field(default_factory=dict)
    measurements: tuple[GameFeedback, ...] = ()


class VolumeKeeperEngine:
    """WASAPI セッション監視・自動計測・音量固定・雑談モードの中核エンジン。"""

    IDLE_INTERVAL_SEC = 2.0
    FOCUS_INTERVAL_SEC = 0.20
    MEASURE_INTERVAL_SEC = 0.10
    SCAN_DURING_MEASURE_SEC = 2.0

    def __init__(
        self,
        config_path: Path,
        backend: AudioBackendProtocol | None = None,
        on_state_change: Callable[[str, str], None] | None = None,
        on_hotkey_change: Callable[[str], None] | None = None,
    ) -> None:
        self._config_path = config_path
        self._backend: AudioBackendProtocol = backend or WasapiBackend()
        self._on_state_change = on_state_change
        self._on_hotkey_change = on_hotkey_change

        self._lock = threading.RLock()
        self._settings: AppSettings = load_settings(config_path)
        self._chat_mode: bool = False
        self._bypass: bool = False

        self._calibrators: dict[str, SessionCalibrator] = {}  # exe_path -> calibrator
        self._measurement_context: dict[str, _MeasurementContext] = {}
        self._volume_undo: dict[str, _VolumeCheckpoint] = {}
        self._volume_reasons: dict[str, str] = {}
        self._foreground_info = (0, "", False)
        self._monitors: dict[str, SessionCalibrator] = {}
        self._last_sessions: list[AudioSessionSnapshot] = []
        self._missing_auto_mutes: set[tuple[str, str, str]] = set()
        self._applied_volumes: dict[str, float] = {}  # session_key -> 最後にアプリが適用した音量
        self._pending_volumes: dict[str, float] = {}  # session_key -> target vol (ワーカースレッドで適用)
        self._auto_muted_keys: set[str] = set()  # このアプリが非アクティブ消音でミュート中の session_key
        self._wake = threading.Event()
        self._last_scan_time: float = 0.0

    @property
    def settings(self) -> AppSettings:
        with self._lock:
            return self._settings

    @property
    def chat_mode(self) -> bool:
        with self._lock:
            return self._chat_mode

    @property
    def bypass(self) -> bool:
        with self._lock:
            return self._bypass

    def _new_calibrator(self) -> SessionCalibrator:
        return SessionCalibrator(self._settings.target_lufs, self._settings.measure_samples,
                                 self._settings.min_volume)

    @staticmethod
    def _checkpoint(entry: GameEntry) -> _VolumeCheckpoint:
        return _VolumeCheckpoint(entry.volume, entry.measured_lufs)

    def _start_calibration_locked(
        self, path: str, entry: GameEntry | None, *, remeasuring: bool = False
    ) -> None:
        # A repeated request during measurement must not replace the pre-adjustment checkpoint.
        prior = self._measurement_context.get(path)
        baseline = prior.baseline if prior else self._checkpoint(entry) if entry else None
        self._measurement_context[path] = _MeasurementContext(baseline, remeasuring)
        self._calibrators[path] = self._new_calibrator()
        if self._volume_reasons.get(path, "").startswith("計測中の大きな音"):
            self._volume_reasons.pop(path, None)

    def _cancel_calibration_locked(self, path: str) -> None:
        self._calibrators.pop(path, None)
        self._measurement_context.pop(path, None)

    def _clear_calibrations_locked(self) -> None:
        self._calibrators.clear()
        self._measurement_context.clear()

    def _record_adjustment_locked(
        self,
        path: str,
        previous: _VolumeCheckpoint,
        volume: float,
        reason: str,
        *,
        unchanged_reason: str | None = None,
    ) -> None:
        delta = linear_to_db(volume) - linear_to_db(previous.volume)
        if abs(delta) < 0.1:
            if unchanged_reason:
                self._volume_reasons[path] = unchanged_reason
            return
        self._volume_undo[path] = previous
        self._volume_reasons[path] = f"{reason}（{delta:+.1f} dB）"

    def _save_locked(self) -> None:
        try:
            save_settings(self._config_path, self._settings)
        except OSError:
            log.exception("設定の保存に失敗しました: %s", self._config_path)

    def _emit_state(self) -> None:
        if self._on_state_change is None:
            return
        with self._lock:
            if self._bypass:
                state = "bypass"
                detail = "バイパス中（自動調整停止）"
            elif self._chat_mode:
                state = "chat"
                detail = f"雑談モード ({self._settings.chat_mode_duck_db:+.0f} dB)"
            elif self._calibrators:
                state = "measuring"
                detail = f"音量計測中 ({len(self._calibrators)}件)"
            else:
                state = "running"
                active_games = sum(
                    1
                    for s in self._last_sessions
                    if s.active and is_game_exe(s.exe_path, self._settings)[0]
                )
                detail = (
                    f"監視中（対象 {active_games}件 / 目標 {self._settings.target_lufs:.1f} LUFS）"
                    if active_games > 0
                    else f"待機中（目標 {self._settings.target_lufs:.1f} LUFS）"
                )
        try:
            self._on_state_change(state, detail)
        except Exception:
            log.exception("状態通知コールバックで例外が発生しました")

    # --- 外部操作 API（トレイ・GUI・ホットキーからスレッドセーフに呼ばれる） ---

    def toggle_chat_mode(self) -> bool:
        with self._lock:
            self._chat_mode = not self._chat_mode
            new_val = self._chat_mode
            self._queue_reapply_all_locked()
        log.info("雑談モードを %s に切り替えました", "ON" if new_val else "OFF")
        self._wake.set()
        self._emit_state()
        return new_val

    def set_chat_mode(self, enabled: bool) -> None:
        with self._lock:
            if self._chat_mode == enabled:
                return
            self._chat_mode = enabled
            self._queue_reapply_all_locked()
        log.info("雑談モードを %s に設定しました", "ON" if enabled else "OFF")
        self._wake.set()
        self._emit_state()

    def toggle_bypass(self) -> bool:
        with self._lock:
            self._bypass = not self._bypass
            new_val = self._bypass
            if new_val:
                self._clear_calibrations_locked()
                self._pending_volumes.clear()
            else:
                self._queue_reapply_all_locked()
        log.info("バイパスを %s に切り替えました", "ON" if new_val else "OFF")
        self._wake.set()
        self._emit_state()
        return new_val

    def set_bypass(self, enabled: bool) -> None:
        with self._lock:
            if self._bypass == enabled:
                return
            self._bypass = enabled
            if enabled:
                self._clear_calibrations_locked()
                self._pending_volumes.clear()
            else:
                self._queue_reapply_all_locked()
        self._wake.set()
        self._emit_state()

    def remeasure_game(self, exe_path: str) -> None:
        norm = normalize_path(exe_path)
        if not norm:
            return
        with self._lock:
            entry = self._settings.get_game(norm)
            self._start_calibration_locked(norm, entry, remeasuring=True)
            if entry is not None:
                entry.measured_lufs = None
                entry.locked = False
                entry.enabled = True
            self._save_locked()
        log.info("再計測を開始します: %s", norm)
        self._wake.set()
        self._emit_state()

    def remeasure_active_games(self) -> int:
        with self._lock:
            targets: list[str] = []
            for s in self._last_sessions:
                if s.active and is_game_exe(s.exe_path, self._settings)[0]:
                    entry = self._settings.get_game(s.exe_path)
                    if entry is None or entry.enabled:
                        if s.exe_path not in targets:
                            targets.append(s.exe_path)
            for path in targets:
                entry = self._settings.get_game(path)
                self._start_calibration_locked(path, entry, remeasuring=True)
                if entry is not None:
                    entry.measured_lufs = None
                    entry.locked = False
            if targets:
                self._save_locked()
        if targets:
            log.info("アクティブゲーム %d 件の再計測を開始します", len(targets))
            self._wake.set()
            self._emit_state()
        return len(targets)

    def set_game_volume(
        self,
        exe_path: str,
        volume: float,
        display_name: str = "",
        locked: bool = True,
    ) -> None:
        norm = normalize_path(exe_path)
        if not norm:
            return
        vol = clamp(volume, self._settings.min_volume, 1.0)
        with self._lock:
            entry = self._settings.get_game(norm)
            if entry is None:
                entry = GameEntry(
                    exe_path=norm,
                    display_name=display_name or os.path.splitext(os.path.basename(norm))[0],
                    volume=vol,
                    enabled=True,
                    locked=locked,
                )
                self._settings.upsert_game(entry)
            else:
                entry.volume = vol
                entry.locked = locked
                entry.enabled = True
            entry.touch()
            self._cancel_calibration_locked(norm)
            self._volume_undo.pop(norm, None)
            self._volume_reasons[norm] = "手動で設定"
            self._save_locked()
            self._queue_reapply_for_exe_locked(norm, vol)
        self._wake.set()
        self._emit_state()

    def undo_game_volume(self, exe_path: str) -> bool:
        """Undo the latest in-memory automatic adjustment, saving the restored volume as pinned."""
        norm = normalize_path(exe_path)
        with self._lock:
            entry = self._settings.get_game(norm)
            checkpoint = self._volume_undo.get(norm)
            if self._bypass or entry is None or not entry.enabled or checkpoint is None:
                return False
            self._cancel_calibration_locked(norm)
            self._volume_undo.pop(norm)
            entry.volume = clamp(checkpoint.volume, self._settings.min_volume, 1.0)
            entry.measured_lufs = checkpoint.measured_lufs
            entry.locked = True
            entry.touch()
            self._volume_reasons[norm] = "調整前に戻して固定"
            self._save_locked()
            self._queue_reapply_for_exe_locked(norm, entry.volume)
        self._wake.set()
        self._emit_state()
        return True

    def add_game(self, exe_path: str, display_name: str = "") -> None:
        norm = normalize_path(exe_path)
        if not norm:
            return
        exe_name = os.path.basename(norm).lower()
        with self._lock:
            # 除外リストに入っていれば外す
            self._settings.ignore_exes = [
                x for x in self._settings.ignore_exes if x.strip().lower() != exe_name
            ]
            entry = self._settings.get_game(norm)
            if entry is None:
                entry = GameEntry(
                    exe_path=norm,
                    display_name=display_name or os.path.splitext(exe_name)[0],
                    volume=1.0,
                    measured_lufs=None,
                    enabled=True,
                    locked=False,
                )
                entry.touch()
                self._settings.upsert_game(entry)
            else:
                entry.enabled = True
            if not entry.locked:
                self._start_calibration_locked(norm, entry)
            self._save_locked()
        log.info("管理対象ゲームを追加しました: %s", norm)
        self._wake.set()
        self._emit_state()

    def ignore_exe(self, exe_path: str) -> None:
        norm = normalize_path(exe_path)
        if not norm:
            return
        exe_name = os.path.basename(norm).lower()
        with self._lock:
            self._settings.remove_game(norm)
            self._cancel_calibration_locked(norm)
            self._volume_undo.pop(norm, None)
            self._volume_reasons.pop(norm, None)
            if exe_name not in self._settings.normalized_ignore_set():
                self._settings.ignore_exes.append(exe_name)
                self._settings.ignore_exes.sort()
            self._save_locked()
        log.info("除外リストに追加しました: %s", exe_name)
        self._wake.set()
        self._emit_state()

    def set_game_enabled(self, exe_path: str, enabled: bool) -> None:
        norm = normalize_path(exe_path)
        with self._lock:
            entry = self._settings.get_game(norm)
            if entry is None:
                return
            entry.enabled = enabled
            if not enabled:
                self._cancel_calibration_locked(norm)
            else:
                self._queue_reapply_for_exe_locked(norm, entry.volume)
            self._save_locked()
        self._wake.set()
        self._emit_state()

    def set_game_mute_when_inactive(
        self, exe_path: str, mute_when_inactive: bool, display_name: str = ""
    ) -> None:
        """ゲームごとの非アクティブ時自動ミュートを設定する。"""
        norm = normalize_path(exe_path)
        if not norm:
            return
        with self._lock:
            entry = self._settings.get_game(norm)
            if entry is None:
                entry = GameEntry(
                    exe_path=norm,
                    display_name=display_name or os.path.splitext(os.path.basename(norm))[0],
                    volume=1.0,
                    measured_lufs=None,
                    enabled=True,
                    locked=False,
                    mute_when_inactive=bool(mute_when_inactive),
                )
                entry.touch()
                self._settings.upsert_game(entry)
            else:
                entry.mute_when_inactive = bool(mute_when_inactive)
            self._save_locked()
        log.info(
            "非アクティブ時ミュートを %s に設定しました: %s",
            "ON" if mute_when_inactive else "OFF",
            os.path.basename(norm),
        )
        self._wake.set()
        self._emit_state()

    def remove_game(self, exe_path: str) -> None:
        norm = normalize_path(exe_path)
        with self._lock:
            self._settings.remove_game(norm)
            self._cancel_calibration_locked(norm)
            self._volume_undo.pop(norm, None)
            self._volume_reasons.pop(norm, None)
            self._save_locked()
        self._wake.set()
        self._emit_state()

    def update_global_settings(
        self,
        *,
        target_lufs: float | None = None,
        chat_mode_duck_db: float | None = None,
        chat_mode_hotkey: str | None = None,
        remeasure_hotkey: str | None = None,
        auto_detect_dirs: bool | None = None,
        game_dirs: list[str] | None = None,
        ignore_exes: list[str] | None = None,
        unlock_all_games: bool = False,
        level_setup_completed: bool | None = None,
    ) -> None:
        recalc_count = 0
        locked_skipped = 0
        with self._lock:
            if target_lufs is not None:
                self._settings.target_lufs = clamp(float(target_lufs), MIN_TARGET_LUFS, -1.0)
                for cal in self._calibrators.values():
                    cal.target_lufs = self._settings.target_lufs
            if target_lufs is not None or unlock_all_games:
                for entry in self._settings.games.values():
                    if unlock_all_games and entry.locked:
                        entry.locked = False
                        self._volume_reasons.pop(entry.exe_path, None)
                    if not entry.locked and entry.measured_lufs is not None:
                        previous = self._checkpoint(entry)
                        entry.volume = compute_volume_for_lufs(
                            entry.measured_lufs,
                            self._settings.target_lufs,
                            self._settings.min_volume,
                        )
                        self._record_adjustment_locked(
                            entry.exe_path, previous, entry.volume, "目標音量に合わせて調整",
                        )
                        recalc_count += 1
                    elif entry.locked:
                        locked_skipped += 1
            if chat_mode_duck_db is not None:
                self._settings.chat_mode_duck_db = clamp(
                    float(chat_mode_duck_db), -36.0, -1.0
                )
            if chat_mode_hotkey is not None:
                self._settings.chat_mode_hotkey = chat_mode_hotkey.strip()
            if remeasure_hotkey is not None:
                self._settings.remeasure_hotkey = remeasure_hotkey.strip()
            if auto_detect_dirs is not None:
                self._settings.auto_detect_dirs = bool(auto_detect_dirs)
            if level_setup_completed is not None:
                self._settings.level_setup_completed = level_setup_completed
            if game_dirs is not None:
                self._settings.game_dirs = [d.strip() for d in game_dirs if d.strip()]
            if ignore_exes is not None:
                self._settings.ignore_exes = sorted(
                    {x.strip().lower() for x in ignore_exes if x.strip()}
                )
            self._save_locked()
            self._queue_reapply_all_locked()

        if target_lufs is not None or unlock_all_games:
            log.info(
                "目標音量を %.1f LUFS に更新（再計算: %d件 / 手動固定スキップ: %d件）",
                self._settings.target_lufs,
                recalc_count,
                locked_skipped,
            )

        if (chat_mode_hotkey is not None or remeasure_hotkey is not None) and self._on_hotkey_change:
            try:
                self._on_hotkey_change(self._settings.chat_mode_hotkey)
            except Exception:
                log.exception("ホットキー更新コールバックで例外が発生しました")
        self._wake.set()
        self._emit_state()

    def skip_level_setup(self) -> None:
        """Dismiss first-run setup without applying any mixer changes."""
        with self._lock:
            self._settings.level_setup_completed = True
            self._save_locked()

    def set_ui_preferences(
        self,
        *,
        show_tooltips: bool | None = None,
        hide_ignored_sessions: bool | None = None,
    ) -> None:
        """設定画面の表示設定（音量制御には影響しない）を保存する。"""
        with self._lock:
            if show_tooltips is not None:
                self._settings.show_tooltips = bool(show_tooltips)
            if hide_ignored_sessions is not None:
                self._settings.hide_ignored_sessions = bool(hide_ignored_sessions)
            self._save_locked()

    def complete_tutorial(self) -> None:
        with self._lock:
            self._settings.tutorial_completed = True
            self._save_locked()

    def unlock_game(self, exe_path: str) -> None:
        """手動固定を解除し、計測済みデータがあれば現在の目標音量で再計算する。"""
        norm = normalize_path(exe_path)
        with self._lock:
            entry = self._settings.get_game(norm)
            if entry is None:
                return
            entry.locked = False
            self._volume_reasons.pop(norm, None)
            if entry.measured_lufs is not None:
                previous = self._checkpoint(entry)
                entry.volume = compute_volume_for_lufs(
                    entry.measured_lufs,
                    self._settings.target_lufs,
                    self._settings.min_volume,
                )
                self._record_adjustment_locked(norm, previous, entry.volume, "手動固定を解除して調整")
                self._queue_reapply_for_exe_locked(norm, entry.volume)
            else:
                self._start_calibration_locked(norm, entry, remeasuring=True)
            self._save_locked()
        self._wake.set()
        self._emit_state()

    def set_target_from_game(self, exe_path: str, unlock_all: bool = True) -> float | None:
        """選択ゲームの『計測ラウドネス + 現在音量』を新しい目標音量(LUFS)として採用する。"""
        norm = normalize_path(exe_path)
        with self._lock:
            entry = self._settings.get_game(norm)
            if entry is None or entry.measured_lufs is None:
                return None
            # 稼働中セッションがあればその現在音量（雑談モード時は基準へ戻す）、なければ記憶音量を使用
            base_vol = entry.volume
            for s in self._last_sessions:
                if s.exe_path == norm:
                    base_vol = s.volume
                    if self._chat_mode:
                        duck = max(db_to_linear(self._settings.chat_mode_duck_db), 0.01)
                        base_vol = clamp(base_vol / duck, self._settings.min_volume, 1.0)
                    break
            new_target = clamp(
                round(entry.measured_lufs + linear_to_db(base_vol), 1),
                MIN_TARGET_LUFS,
                -1.0,
            )
        self.update_global_settings(target_lufs=new_target, unlock_all_games=unlock_all)
        return new_target

    def _game_feedback_locked(
        self, *, only_live: bool = False
    ) -> tuple[dict[str, GameFeedback], tuple[GameFeedback, ...]]:
        if only_live and (self._bypass or not self._calibrators):
            return {}, ()
        by_path: dict[str, list[AudioSessionSnapshot]] = {}
        for session in self._last_sessions:
            if not only_live or session.exe_path in self._calibrators:
                by_path.setdefault(session.exe_path, []).append(session)
        names = {path: sessions[0].display_name for path, sessions in by_path.items()}
        if not only_live:
            names.update({path: game.display_name for path, game in self._settings.games.items()})
        fg_pid, fg_exe, minimized = self._foreground_info
        feedback: dict[str, GameFeedback] = {}
        measurements: list[GameFeedback] = []
        for path, name in names.items():
            recognized, classification = is_game_exe(path, self._settings)
            entry = self._settings.get_game(path)
            cal = self._calibrators.get(path)
            context = self._measurement_context.get(path)
            sessions = by_path.get(path, [])
            if entry is not None:
                name = entry.display_name
            has_audio_session = any(s.active and not s.muted for s in sessions)
            measuring = (cal is not None and recognized and not self._bypass
                         and (entry is None or (entry.enabled and not entry.locked)))
            foreground = not minimized and (
                (bool(fg_exe) and fg_exe == path)
                or (fg_pid > 0 and any(s.pid == fg_pid for s in sessions))
            )
            if not recognized:
                reason = "除外設定" if classification == "ignored" else "管理対象外"
            elif entry is not None and not entry.enabled:
                reason = "ゲームごとに無効"
            elif self._bypass:
                reason = "バイパス中"
            elif measuring:
                recent = self._volume_reasons.get(path, "")
                if recent.startswith("計測中の大きな音"):
                    reason = recent
                else:
                    reason = "音声を解析中" if cal.sample_count and has_audio_session else "有音待ち"
            elif entry is not None and entry.locked:
                reason = self._volume_reasons.get(path, "手動固定なので変更なし")
            elif path in self._volume_reasons:
                reason = self._volume_reasons[path]
            elif entry is not None and entry.measured_lufs is not None:
                reason = "記憶した音量を使用"
            else:
                reason = "音が鳴ると計測を開始"
            item = GameFeedback(
                exe_path=path,
                display_name=name,
                reason=reason,
                measuring=measuring,
                remeasuring=bool(measuring and context and context.remeasuring),
                samples=min(cal.measure_samples, cal.sample_count) if measuring else 0,
                total_samples=cal.measure_samples if measuring else self._settings.measure_samples,
                target_lufs=self._settings.target_lufs,
                can_undo=bool(entry and entry.enabled and path in self._volume_undo and not self._bypass),
                foreground=foreground,
            )
            feedback[path] = item
            if measuring and has_audio_session:
                measurements.append(item)
        measurements.sort(key=lambda x: (not x.foreground, x.display_name.casefold(), x.exe_path))
        return feedback, tuple(measurements)

    def get_measurements(self) -> tuple[GameFeedback, ...]:
        """Return only live measurement rows, without copying the whole settings snapshot."""
        with self._lock:
            return self._game_feedback_locked(only_live=True)[1]

    def get_snapshot(self) -> EngineSnapshot:
        with self._lock:
            views: list[LiveSessionView] = []
            managed_active = 0
            for s in self._last_sessions:
                is_game, reason = is_game_exe(s.exe_path, self._settings)
                entry = self._settings.get_game(s.exe_path)
                cal = self._calibrators.get(s.exe_path)
                if not is_game:
                    status = "ignored" if reason == "ignored" else "unmanaged"
                elif entry is not None and not entry.enabled:
                    status = "disabled"
                elif cal is not None:
                    status = "measuring"
                    if s.active:
                        managed_active += 1
                else:
                    status = "locked"
                    if s.active:
                        managed_active += 1

                views.append(
                    LiveSessionView(
                        session_key=s.session_key,
                        pid=s.pid,
                        exe_path=s.exe_path,
                        exe_name=s.exe_name,
                        display_name=(entry.display_name if entry else s.display_name),
                        device_name=s.device_name,
                        current_volume=s.volume,
                        saved_volume=(entry.volume if entry else None),
                        measured_lufs=(entry.measured_lufs if entry else None),
                        active=s.active,
                        muted=s.muted,
                        auto_muted=(s.session_key in self._auto_muted_keys),
                        mute_when_inactive=(entry.mute_when_inactive if entry else False),
                        status=status,
                        measure_progress=(cal.progress if cal else 1.0),
                    )
                )

            views.sort(key=lambda v: (not v.active, v.status == "ignored", v.display_name.lower()))
            saved_games = sorted(
                (
                    GameEntry(
                        exe_path=g.exe_path,
                        display_name=g.display_name,
                        volume=g.volume,
                        measured_lufs=g.measured_lufs,
                        enabled=g.enabled,
                        locked=g.locked,
                        mute_when_inactive=g.mute_when_inactive,
                        last_seen=g.last_seen,
                    )
                    for g in self._settings.games.values()
                ),
                key=lambda g: (not g.enabled, g.display_name.lower()),
            )
            feedback, measurements = self._game_feedback_locked()
            return EngineSnapshot(
                chat_mode=self._chat_mode,
                bypass=self._bypass,
                measuring_count=len(self._calibrators),
                managed_active_count=managed_active,
                target_lufs=self._settings.target_lufs,
                chat_mode_duck_db=self._settings.chat_mode_duck_db,
                chat_mode_hotkey=self._settings.chat_mode_hotkey,
                remeasure_hotkey=self._settings.remeasure_hotkey,
                auto_detect_dirs=self._settings.auto_detect_dirs,
                game_dirs=list(self._settings.game_dirs),
                ignore_exes=list(self._settings.ignore_exes),
                sessions=views,
                games=saved_games,
                show_tooltips=self._settings.show_tooltips,
                hide_ignored_sessions=self._settings.hide_ignored_sessions,
                game_feedback=feedback,
                measurements=measurements,
            )

    def _queue_reapply_for_exe_locked(self, norm_exe: str, base_volume: float) -> None:
        if self._bypass:
            return
        eff = compute_effective_volume(
            base_volume,
            self._chat_mode,
            self._settings.chat_mode_duck_db,
            self._settings.min_volume,
        )
        for s in self._last_sessions:
            if s.exe_path == norm_exe:
                self._pending_volumes[s.session_key] = eff

    def _queue_reapply_all_locked(self) -> None:
        if self._bypass:
            return
        for s in self._last_sessions:
            entry = self._settings.get_game(s.exe_path)
            if entry is not None and entry.enabled and entry.exe_path not in self._calibrators:
                eff = compute_effective_volume(
                    entry.volume,
                    self._chat_mode,
                    self._settings.chat_mode_duck_db,
                    self._settings.min_volume,
                )
                self._pending_volumes[s.session_key] = eff

    # --- ワーカースレッド処理 ---

    def step(self, now: float | None = None) -> float:
        """1 ステップ実行し、次の待機秒数を返す（単体テスト可能）。"""
        ts = time.monotonic() if now is None else now

        # 1. GUI/トレイからの即時音量反映キューを処理
        with self._lock:
            pending = {} if self._bypass else dict(self._pending_volumes)
            self._pending_volumes.clear()
            for skey, vol in pending.items():
                if self._backend.set_volume(skey, vol):
                    self._applied_volumes[skey] = vol

        # 2. 定期セッションスキャン（最低 2 秒間隔）
        if (ts - self._last_scan_time) >= self.SCAN_DURING_MEASURE_SEC or not self._last_sessions:
            sessions = self._backend.scan_sessions()
            self._last_scan_time = ts
            self._process_scanned_sessions(sessions)

        # 3. 稼働中の管理対象ゲームから PCM のモメンタリ値を取得
        has_active_calibrator = self._step_calibrators()

        # 4. 非アクティブ時自動ミュート処理（対象ゲーム稼働時のみ 5Hz で軽量フォーカス判定）
        with self._lock:
            has_live_measurement = not self._bypass and any(
                s.exe_path in self._calibrators and s.active and not s.muted
                for s in self._last_sessions
            )
        foreground = self._backend.get_foreground_info() if has_live_measurement else None
        with self._lock:
            self._foreground_info = foreground or (0, "", False)
        has_focus_watch = self._step_inactive_mute(foreground)

        self._emit_state()
        if has_active_calibrator:
            return self.MEASURE_INTERVAL_SEC
        if has_focus_watch or has_live_measurement:
            return self.FOCUS_INTERVAL_SEC
        return self.IDLE_INTERVAL_SEC

    def _step_inactive_mute(self, foreground: tuple[int, str, bool] | None = None) -> bool:
        """非アクティブ時自動ミュート対象セッションのフォーカス状態に応じてミュート/解除する。"""
        with self._lock:
            bypass = self._bypass
            sessions = self._last_sessions

            watch_sessions: list[AudioSessionSnapshot] = []
            if not bypass:
                for s in sessions:
                    entry = self._settings.get_game(s.exe_path)
                    if entry is not None and entry.enabled and entry.mute_when_inactive:
                        watch_sessions.append(s)
            watch_keys = {s.session_key for s in watch_sessions} if self._auto_muted_keys else ()

            # バイパス中・無効化・対象外になった自動ミュート済みセッションは即座に解除
            unmute_now: list[str] = []
            for skey in list(self._auto_muted_keys):
                if bypass or skey not in watch_keys:
                    unmute_now.append(skey)

        for skey in unmute_now:
            if self._backend.set_mute(skey, False) is not None:
                with self._lock:
                    self._auto_muted_keys.discard(skey)

        if bypass or not watch_sessions:
            return False

        fg_pid, fg_exe, is_minimized = foreground or self._backend.get_foreground_info()

        for s in watch_sessions:
            is_foreground = (not is_minimized) and (
                (fg_pid > 0 and s.pid == fg_pid)
                or (bool(fg_exe) and s.exe_path == fg_exe)
            )
            with self._lock:
                already_auto_muted = s.session_key in self._auto_muted_keys

            if not is_foreground:
                # Do not create a mute we cannot safely restore after a rescan.
                if not already_auto_muted and s.instance_id and s.mute_identity:
                    if self._backend.set_mute(s.session_key, True):
                        with self._lock:
                            self._auto_muted_keys.add(s.session_key)
                        log.info("非アクティブのため自動ミュート: %s", s.exe_name)
            else:
                if already_auto_muted:
                    if self._backend.set_mute(s.session_key, False) is not None:
                        with self._lock:
                            self._auto_muted_keys.discard(s.session_key)
                        log.info("アクティブ復帰のためミュート解除: %s", s.exe_name)

        return True

    def unmute_all_auto_muted(self) -> None:
        """終了時クリーンアップ: このアプリが自動ミュートしたセッションをすべて解除する。"""
        with self._lock:
            keys = list(self._auto_muted_keys)
            self._auto_muted_keys.clear()
            self._missing_auto_mutes.clear()
        for skey in keys:
            try:
                self._backend.set_mute(skey, False)
            except Exception:
                pass

    def _reconcile_auto_mutes_locked(self, sessions: list[AudioSessionSnapshot]) -> None:
        """Windows can retain mute after exit. Remember only in this engine run.

        An intervening manual change while the session is absent is unobservable.
        Never infer ownership from the executable or PID alone.
        """
        if not self._auto_muted_keys and not self._missing_auto_mutes:
            return
        previous = Counter(s.mute_identity for s in self._last_sessions)
        current = Counter(s.mute_identity for s in sessions)
        by_key = {s.session_key: s for s in sessions}
        owned: set[str] = set()
        for old in self._last_sessions:
            if old.session_key not in self._auto_muted_keys:
                continue
            identity = old.mute_identity
            new = by_key.get(old.session_key)
            # Concurrent instances may share a stable ID. Never transfer ownership
            # between them, even if all but one sibling subsequently disappear.
            if (new and new.instance_id and new.instance_id == old.instance_id
                    and identity and new.mute_identity == identity):
                if new.muted:
                    owned.add(new.session_key)
            elif identity and previous[identity] == 1:
                self._missing_auto_mutes.add(identity)

        for s in sessions:
            identity = s.mute_identity
            if identity and identity in self._missing_auto_mutes:
                # Consume the claim even on ambiguity or an already unmuted
                # session, so it cannot clear a later manual mute.
                self._missing_auto_mutes.remove(identity)
                if current[identity] == 1 and s.instance_id and s.muted:
                    owned.add(s.session_key)
        self._auto_muted_keys = owned

    def _process_scanned_sessions(self, sessions: list[AudioSessionSnapshot]) -> None:
        settings_dirty = False
        apply_list: list[tuple[str, float]] = []

        with self._lock:
            self._reconcile_auto_mutes_locked(sessions)
            self._last_sessions = sessions
            active_exes = {s.exe_path for s in sessions if s.active}
            present_exes = {s.exe_path for s in sessions}
            present_keys = {s.session_key for s in sessions}

            # 終了したゲームの未完了キャリブレータと適用履歴を片付け
            for stale_exe in list(self._calibrators.keys()):
                if stale_exe not in present_exes:
                    self._cancel_calibration_locked(stale_exe)
            for stale_key in list(self._applied_volumes.keys()):
                if stale_key not in present_keys:
                    self._applied_volumes.pop(stale_key, None)

            if self._bypass:
                return

            for s in sessions:
                is_game, _ = is_game_exe(s.exe_path, self._settings)
                if not is_game:
                    continue

                entry = self._settings.get_game(s.exe_path)
                if entry is not None:
                    if not entry.enabled:
                        continue
                    if s.active:
                        entry.touch()
                    # 既に計測済み or 手動固定なら記憶音量を適用（既に適用済みのセッションで
                    # ユーザーが Windows ミキサー側を手動変更した場合は上書きせず学習する）
                    if entry.measured_lufs is not None or entry.locked:
                        if s.exe_path not in self._calibrators:
                            eff = compute_effective_volume(
                                entry.volume,
                                self._chat_mode,
                                self._settings.chat_mode_duck_db,
                                self._settings.min_volume,
                            )
                            prev_applied = self._applied_volumes.get(s.session_key)
                            if prev_applied is None:
                                # 新規セッション登場時のみ記憶音量を復元適用
                                if abs(s.volume - eff) >= VOLUME_WRITE_EPSILON:
                                    apply_list.append((s.session_key, eff))
                                else:
                                    self._applied_volumes[s.session_key] = s.volume
                            elif abs(prev_applied - eff) >= VOLUME_WRITE_EPSILON:
                                # 雑談モード切替や設定変更で目標自体が変わった場合は反映
                                apply_list.append((s.session_key, eff))
                            elif abs(s.volume - prev_applied) >= 0.008:
                                # ユーザーが Windows 音量ミキサーで手動変更した -> 尊重して記憶
                                new_base = s.volume
                                if self._chat_mode:
                                    duck = max(db_to_linear(self._settings.chat_mode_duck_db), 0.01)
                                    new_base = s.volume / duck
                                entry.volume = clamp(new_base, self._settings.min_volume, 1.0)
                                entry.locked = True
                                self._volume_undo.pop(s.exe_path, None)
                                self._volume_reasons[s.exe_path] = "Windowsミキサーの手動変更を記憶"
                                entry.touch()
                                self._applied_volumes[s.session_key] = s.volume
                                settings_dirty = True
                                log.info(
                                    "Windows ミキサーの手動変更を記憶しました: %s -> %.0f%%",
                                    entry.display_name,
                                    entry.volume * 100.0,
                                )
                        continue

                # 未計測の新規ゲームが音声出力中ならキャリブレータ開始
                if s.exe_path in active_exes and (entry is None or s.exe_path not in self._calibrators):
                    if entry is not None and entry.volume < s.volume:
                        # 旧版の記憶音量を再計測の開始時にも尊重する。
                        apply_list.append((s.session_key, compute_effective_volume(
                            entry.volume, self._chat_mode, self._settings.chat_mode_duck_db,
                            self._settings.min_volume,
                        )))
                    if entry is None:
                        entry = GameEntry(
                            exe_path=s.exe_path,
                            display_name=s.display_name,
                            volume=s.volume,
                            measured_lufs=None,
                            enabled=True,
                            locked=False,
                        )
                        entry.touch()
                        self._settings.upsert_game(entry)
                        settings_dirty = True
                    remeasuring = (s.exe_path in self._measurement_context
                                   and self._measurement_context[s.exe_path].remeasuring)
                    self._start_calibration_locked(s.exe_path, entry, remeasuring=remeasuring)
                    log.info(
                        "新規ゲームの音量計測を開始します: %s (%s)",
                        entry.display_name,
                        s.device_name,
                    )

            if settings_dirty:
                self._save_locked()

        for skey, vol in apply_list:
            with self._lock:
                if self._bypass:
                    break
                if self._backend.set_volume(skey, vol):
                    self._applied_volumes[skey] = vol

    def _step_calibrators(self) -> bool:
        with self._lock:
            targets: dict[str, AudioSessionSnapshot] = {}
            for session in (() if self._bypass else self._last_sessions):
                if not session.active or session.muted or session.exe_path in targets:
                    continue
                entry = self._settings.get_game(session.exe_path)
                if entry and entry.enabled and not entry.locked:
                    # 記憶は exe 単位。同一ゲームの複数セッションを重複積算しない。
                    targets[session.exe_path] = session
            keys = {s.session_key for s in targets.values()}
            for key in self._monitors.keys() - keys:
                del self._monitors[key]
        self._backend.retain_captures(keys)
        has_capture = False
        for exe, session in targets.items():
            key = session.session_key
            with self._lock:
                initial = self._calibrators.get(exe)
                entry = self._settings.get_game(exe)
                if not entry or (initial is None and entry.measured_lufs is None):
                    continue
                if initial is not None:
                    self._monitors.pop(key, None)
                    cal = initial
                else:
                    if key not in self._monitors:
                        self._monitors[key] = self._new_calibrator()
                    cal = self._monitors[key]
            reading = self._backend.read_loudness(key)
            if reading is None:
                cal.feed(float("-inf"), 1.0)
                continue
            levels, current = reading
            has_capture = True
            with self._lock:
                if (self._bypass or not entry.enabled or entry.locked
                        or self._settings.get_game(exe) is not entry
                        or self._calibrators.get(exe) is not initial):
                    continue
                cal.target_lufs = self._settings.target_lufs
                monitoring = initial is None
                if monitoring and abs(current - self._applied_volumes.get(key, current)) >= 0.008:
                    # 次のスキャンでユーザーのミキサー変更を学習する。
                    self._monitors.pop(key, None)
                    continue
                volume = entry.volume if monitoring else current
                for level in levels:
                    guard, result = cal.feed(level, volume, monitoring=monitoring)
                    if result is None and guard is None:
                        continue
                    context = self._measurement_context.get(exe)
                    baseline = context.baseline if context and context.baseline else self._checkpoint(entry)
                    if result is not None:
                        reason = ("目標超過が続いたため再調整" if monitoring else
                                  "再計測の結果、目標音量に合わせて調整" if context and context.remeasuring else
                                  "計測の結果、目標音量に合わせて調整")
                        self._record_adjustment_locked(
                            exe, baseline, result.volume, reason,
                            unchanged_reason="計測完了・音量変更なし",
                        )
                        entry.volume = result.volume
                        entry.measured_lufs = result.measured_lufs
                        entry.touch()
                        self._cancel_calibration_locked(exe)
                        self._save_locked()
                        self._queue_reapply_for_exe_locked(exe, entry.volume)
                        effective = self._pending_volumes.pop(key)
                        log.info("音量確定: %s / %.1f LUFS / ミキサー %.1f%%",
                                 entry.display_name, entry.measured_lufs, entry.volume * 100)
                    else:
                        # 先行減衰は現在の実効音量に対する一度限りの操作。
                        effective = guard
                    if self._backend.set_volume(key, effective):
                        self._applied_volumes[key] = effective
                        if guard is not None and result is None and current > 0:
                            self._record_adjustment_locked(
                                exe, baseline, baseline.volume * (guard / current),
                                "計測中の大きな音を一時的に減衰",
                            )
                    break
        return has_capture

    def run_loop(self, stop: threading.Event, ctx: object | None = None) -> None:
        """trayhost.ThreadWorker 用のメインループ。"""
        self._backend.initialize()
        try:
            self._emit_state()
            while not stop.is_set():
                wait_sec = self.step()
                # wake イベントまたは stop イベントのどちらかが来たら即座に起きる
                if self._wake.wait(timeout=wait_sec):
                    self._wake.clear()
        finally:
            self.unmute_all_auto_muted()
            self._backend.close()
