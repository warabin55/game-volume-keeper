"""The preview is calibrated; opening setup never plays audio or adjusts the mixer."""

import io
import threading
import tkinter as tk
import wave
from concurrent.futures import Future
from tkinter import ttk
from unittest.mock import Mock

import numpy as np
import pytest

from gvk import config
from gvk.engine import VolumeKeeperEngine
from gvk.gui import SettingsWindowController
from gvk.level_setup import PREVIEW_PEAK_LIMIT, PreviewPlayer, make_preview_wav
from gvk.loopback import STEREO
from gvk.loudness import LoudnessMeter, integrated_lufs


@pytest.mark.parametrize("target", [-60, -34.5, -15])
def test_preview_wav_matches_target_loudness(target):
    with wave.open(io.BytesIO(make_preview_wav(target))) as sample:
        assert (sample.getnchannels(), sample.getframerate(), sample.getsampwidth()) == (2, 48000, 2)
        pcm = np.frombuffer(sample.readframes(sample.getnframes()), dtype="<i2").reshape((-1, 2)) / 32768
    assert integrated_lufs(LoudnessMeter(STEREO).feed(pcm)) == pytest.approx(target, abs=0.1)
    assert np.max(np.abs(pcm)) <= PREVIEW_PEAK_LIMIT


def test_preview_never_plays_two_samples_at_once():
    entered = threading.Event()
    released = threading.Event()

    def player(_wav):
        entered.set()
        assert released.wait(2)

    p = PreviewPlayer(player)
    first = p.play(-50)
    try:
        assert first is not None and entered.wait(2)
        assert p.play(-50) is None
    finally:
        released.set()
    first.result(timeout=2)


def test_setup_migration_preserves_existing_users(tmp_path, monkeypatch):
    monkeypatch.setattr(config, "default_game_dirs", lambda: [])
    path = tmp_path / "config.json"
    assert not config.load_settings(path).level_setup_completed
    path.write_text('{"tutorial_completed": true, "game_dirs": []}', encoding="utf-8")
    assert config.load_settings(path).level_setup_completed
    path.write_text('{"tutorial_completed": true, "level_setup_completed": false, "game_dirs": []}',
                    encoding="utf-8")
    assert not config.load_settings(path).level_setup_completed


def test_first_run_dialog_sets_lufs_only_after_explicit_confirmation(tmp_path, monkeypatch):
    monkeypatch.setattr(config, "default_game_dirs", lambda: [])
    path = tmp_path / "config.json"
    engine = VolumeKeeperEngine(path)
    root = tk.Tk()
    root.withdraw()
    tk_thread = Mock()
    tk_thread.call.side_effect = lambda operation: operation(root)
    controller = SettingsWindowController(tk_thread, engine)
    player = controller._preview_player = Mock()
    completed = Future()
    completed.set_result(None)
    player.play.return_value = completed
    try:
        controller.open(calibrate=True)
        root.update()
        dialog = controller._level_setup
        assert dialog is not None
        player.play.assert_not_called()
        assert not engine.settings.level_setup_completed
        dialog.scale.set(-55)
        dialog.play_button.invoke()
        player.play.assert_called_once_with(-55)
        assert engine.settings.target_lufs == config.DEFAULT_TARGET_LUFS
        confirm = next(w for w in dialog.play_button.master.winfo_children()
                       if isinstance(w, ttk.Button) and w.cget("text") == "\u3053\u306e\u5024\u3092\u4f7f\u3046")
        confirm.invoke()
        root.update()
        assert controller._level_setup is None
        assert controller._target_lufs_var.get() == -55
        settings = config.load_settings(path)
        assert settings.level_setup_completed and settings.target_lufs == -55
    finally:
        controller._close_on_tk(root)
        root.destroy()
