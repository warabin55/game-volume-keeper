"""Regression tests for measurement feedback and an audio-safe undo."""
from dataclasses import FrozenInstanceError
from pathlib import Path

import pytest

from gvk.audio import AudioSessionSnapshot
from gvk.config import AppSettings, GameEntry, normalize_path
from gvk.engine import VolumeKeeperEngine


class AudioStub:
    def __init__(self, path, volume, level=-10.0):
        self.session = AudioSessionSnapshot(
            session_key="device|1", pid=11, exe_path=path, exe_name="game.exe",
            display_name="Game", device_id="device", device_name="Test audio",
            volume=volume, muted=False, active=True,
        )
        self.sessions = [self.session]
        self.foreground = (11, path, False)
        self.level = level
        self.writes = []

    def scan_sessions(self):
        return self.sessions

    def retain_captures(self, keys):
        pass

    def read_loudness(self, session_key):
        return [self.level], self.session.volume

    def get_foreground_info(self):
        return self.foreground

    def set_volume(self, session_key, volume):
        self.writes.append(volume)
        self.session.volume = volume
        return True

    def set_mute(self, session_key, muted):
        raise AssertionError("The feature should not change mute")


def make_engine(monkeypatch, *, measured_lufs=None, volume=0.75, locked=False):
    path = normalize_path(r"C:\Games\sample\game.exe")
    settings = AppSettings(game_dirs=[], target_lufs=-34.0, measure_samples=10)
    entry = GameEntry(
        exe_path=path, display_name="Sample Game", volume=volume,
        measured_lufs=measured_lufs, locked=locked,
    )
    settings.upsert_game(entry)
    audio = AudioStub(path, volume)
    monkeypatch.setattr("gvk.engine.load_settings", lambda _: settings)
    saved_state = []
    monkeypatch.setattr(
        "gvk.engine.save_settings",
        lambda _, config: saved_state.append((config.games[path].volume, config.games[path].locked)),
    )
    engine = VolumeKeeperEngine(Path("unused.json"), audio)
    return engine, audio, entry, path, saved_state


def step_many(engine, start, count):
    for i in range(count):
        engine.step(now=start + i * 0.1)


def test_initial_and_explicit_measurement_feedback(monkeypatch):
    engine, audio, entry, path, _ = make_engine(monkeypatch)
    engine.step(now=10.0)
    snapshot = engine.get_snapshot()
    (progress,) = snapshot.measurements
    assert engine.get_measurements() == snapshot.measurements
    assert progress == snapshot.game_feedback[path]
    assert progress.display_name == "Sample Game"
    assert progress.foreground and progress.measuring and not progress.remeasuring
    assert (progress.samples, progress.total_samples, progress.target_lufs) == (1, 10, -34.0)
    with pytest.raises(FrozenInstanceError):
        progress.samples = 2

    audio.foreground = (99, "unrelated.exe", False)
    engine.remeasure_game(path)
    engine.step(now=10.1)
    (progress,) = engine.get_snapshot().measurements
    assert progress.measuring and progress.remeasuring and not progress.foreground
    assert (progress.samples, progress.total_samples) == (1, 10)

    engine.set_bypass(True)
    snapshot = engine.get_snapshot()
    assert snapshot.measurements == ()
    assert not snapshot.game_feedback[path].measuring


def test_undo_final_adjustment_restores_and_pins_original_volume(monkeypatch):
    engine, audio, entry, path, saved_state = make_engine(monkeypatch)
    step_many(engine, 10.0, 10)
    assert audio.session.volume < 0.75
    snapshot = engine.get_snapshot()
    assert snapshot.measurements == ()
    assert snapshot.game_feedback[path].can_undo
    assert "dB" in snapshot.game_feedback[path].reason

    assert engine.undo_game_volume(path)
    engine.step(now=11.1)
    assert audio.session.volume == pytest.approx(0.75)
    assert entry.locked
    assert saved_state[-1] == (0.75, True)
    assert not engine.get_snapshot().game_feedback[path].can_undo
    assert not engine.undo_game_volume(path)

    write_count = len(audio.writes)
    step_many(engine, 12.0, 40)
    assert len(audio.writes) == write_count
    engine.remeasure_game(path)
    engine.step(now=17.0)
    feedback = engine.get_snapshot().game_feedback[path]
    assert not entry.locked
    assert feedback.remeasuring and feedback.samples == 1


def test_undo_also_available_after_early_guard(monkeypatch):
    engine, audio, entry, path, _ = make_engine(monkeypatch)
    step_many(engine, 10.0, 3)
    assert audio.session.volume < 0.75
    assert engine.get_snapshot().game_feedback[path].can_undo
    assert engine.undo_game_volume(path)
    engine.step(now=10.3)
    assert audio.session.volume == pytest.approx(0.75)
    assert entry.locked
    assert engine.get_snapshot().measurements == ()


def test_monitor_adjustment_can_be_undone_and_manual_edit_clears_checkpoint(monkeypatch):
    engine, audio, entry, path, _ = make_engine(monkeypatch, measured_lufs=-25.0)
    step_many(engine, 10.0, 30)
    assert audio.session.volume < 0.75
    assert engine.get_snapshot().game_feedback[path].can_undo
    assert engine.undo_game_volume(path)
    engine.step(now=13.0)
    assert audio.session.volume == pytest.approx(0.75)
    assert entry.measured_lufs == -25.0

    engine.remeasure_game(path)
    step_many(engine, 20.0, 10)
    assert engine.get_snapshot().game_feedback[path].can_undo
    engine.set_game_volume(path, 0.5)
    engine.step(now=21.0)
    assert audio.session.volume == pytest.approx(0.5)
    assert not engine.get_snapshot().game_feedback[path].can_undo
