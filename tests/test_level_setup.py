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
from gvk.level_setup import (
    PREVIEW_PEAK_LIMIT, PreviewPlayer, _PREVIEW_BLOCK, _PreviewLoop, make_preview_wav,
)
from gvk.loopback import STEREO
from gvk.loudness import LoudnessMeter, integrated_lufs


@pytest.mark.parametrize("target", [-60, -34.5, -15])
def test_preview_wav_matches_target_loudness(target):
    with wave.open(io.BytesIO(make_preview_wav(target))) as sample:
        assert (sample.getnchannels(), sample.getframerate(), sample.getsampwidth()) == (2, 48000, 2)
        pcm = np.frombuffer(sample.readframes(sample.getnframes()), dtype="<i2").reshape((-1, 2)) / 32768
    assert integrated_lufs(LoudnessMeter(STEREO).feed(pcm)) == pytest.approx(target, abs=0.1)
    assert np.max(np.abs(pcm)) <= PREVIEW_PEAK_LIMIT


def test_preview_has_a_smooth_stereo_mix_with_bass_and_dynamic_passages():
    with wave.open(io.BytesIO(make_preview_wav(-40))) as sample:
        rate = sample.getframerate()
        pcm = np.frombuffer(sample.readframes(sample.getnframes()), dtype="<i2").reshape(-1, 2)
    assert 5 <= len(pcm) / rate <= 8
    assert not pcm[[0, -1]].any()
    assert not np.array_equal(pcm[:, 0], pcm[:, 1])

    freqs = np.fft.rfftfreq(len(pcm), 1 / rate)
    energy = np.sum(np.abs(np.fft.rfft(pcm, axis=0)) ** 2, axis=1)
    assert energy[(freqs > 30) & (freqs < 250)].sum() / energy.sum() > 0.10
    assert energy[(freqs >= 1500)].sum() / energy.sum() > 0.01

    blocks = np.array_split(pcm.astype(float), 16)
    rms = np.sqrt([np.mean(block ** 2) for block in blocks])
    dynamic_db = 20 * np.log10(np.percentile(rms, 90) / np.percentile(rms, 10))
    assert dynamic_db > 6


def test_preview_loop_wraps_and_adjusts_smoothly_without_restarting():
    count = _PREVIEW_BLOCK + 3
    values = np.linspace(0.4, 0.8, count)
    loop = _PreviewLoop(np.column_stack((values, values)), -20)
    first = np.frombuffer(loop.render(-40), dtype="<i2").reshape((-1, 2))[:, 0]
    changed = np.frombuffer(loop.render(-20), dtype="<i2").reshape((-1, 2))[:, 0]
    index = np.arange(_PREVIEW_BLOCK, 2 * _PREVIEW_BLOCK) % count
    expected = np.rint(values[index] * np.linspace(0.1, PREVIEW_PEAK_LIMIT / 0.8, _PREVIEW_BLOCK) * 32767)
    np.testing.assert_array_equal(changed, expected)
    assert first[-1] < changed[-1]
    assert loop.cursor == 2 * _PREVIEW_BLOCK % count


def test_preview_loop_updates_target_and_never_overlaps_another_output():
    entered = threading.Event()
    changed = threading.Event()
    targets = []

    def player(read_target, stop):
        targets.append(read_target())
        entered.set()
        assert changed.wait(2)
        targets.append(read_target())
        assert stop.wait(2)

    p = PreviewPlayer(player)
    first = p.play(-50)
    try:
        assert first is not None and entered.wait(2)
        assert p.play(-30) is None
        p.set_target(-40)
        changed.set()
    finally:
        p.stop()
    first.result(timeout=2)
    assert targets == [-50, -40]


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
    playing = Future()
    player.play.return_value = playing
    try:
        controller.open(calibrate=True)
        root.update()
        dialog = controller._level_setup
        assert dialog is not None
        player.play.assert_not_called()
        assert not engine.settings.level_setup_completed
        scheduled = []
        def schedule(_delay, callback):
            scheduled.append(callback)
            return "preview-poll"

        monkeypatch.setattr(dialog.window, "after", schedule)
        cancel = Mock()
        monkeypatch.setattr(dialog.window, "after_cancel", cancel)
        dialog.scale.set(-55)
        dialog.play_button.invoke()
        player.play.assert_called_once_with(-55)
        assert dialog.play_button.cget("text") == "サンプルを停止"
        dialog.scale.set(-52)
        player.set_target.assert_called_once_with(-52)
        dialog.play_button.invoke()
        player.stop.assert_called_once()
        playing.set_result(None)
        # Pump only this dialog's stop callback; no sleeps or actual playback.
        assert dialog.play_button.instate(("disabled",))
        scheduled.pop(0)()
        assert dialog.play_button.cget("text") == "サンプルを再生"
        assert dialog.play_button.instate(("!disabled",))
        player.play.return_value = Future()
        dialog.play_button.invoke()
        assert player.play.call_count == 2

        assert engine.settings.target_lufs == config.DEFAULT_TARGET_LUFS
        confirm = next(w for w in dialog.play_button.master.winfo_children()
                       if isinstance(w, ttk.Button) and w.cget("text") == "\u3053\u306e\u5024\u3092\u4f7f\u3046")
        confirm.invoke()
        root.update()
        assert controller._level_setup is None
        assert player.stop.call_count == 2
        cancel.assert_called_once_with("preview-poll")
        assert controller._target_lufs_var.get() == -52
        settings = config.load_settings(path)
        assert settings.level_setup_completed and settings.target_lufs == -52
    finally:
        controller._close_on_tk(root)
        root.destroy()
