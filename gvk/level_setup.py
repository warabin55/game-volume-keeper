"""A short, loudness-calibrated preview for choosing the initial target."""

from __future__ import annotations

import io
import math
import threading
import tkinter as tk
import wave
from concurrent.futures import Future
from functools import lru_cache
from tkinter import ttk
from typing import Callable

import numpy as np

from gvk import theme
from gvk.config import DEFAULT_TARGET_LUFS, MIN_TARGET_LUFS, clamp, db_to_linear
from gvk.loudness import SAMPLE_RATE, LoudnessMeter, integrated_lufs
from gvk.loopback import STEREO
from gvk.preview_output import play_pcm

PREVIEW_MAX_LUFS = -15.0
PREVIEW_PEAK_LIMIT = 0.5
_PREVIEW_BLOCK = SAMPLE_RATE // 50  # 20 ms


@lru_cache(maxsize=1)
def _reference() -> tuple[np.ndarray, float]:
    # Original little exploration scene: a warm score, footsteps, and a pickup.
    # Synthesize once on the playback worker; no assets, devices, or extra dependencies.
    t = np.arange(32 * SAMPLE_RATE // 5) / SAMPLE_RATE
    left, right = np.zeros_like(t), np.zeros_like(t)

    def mix(signal: np.ndarray, pan: float = 0.0) -> None:
        left[:] += signal * math.sqrt((1.0 - pan) / 2.0)
        right[:] += signal * math.sqrt((1.0 + pan) / 2.0)

    def phase(midi: int, time: np.ndarray) -> np.ndarray:
        return (2 * np.pi * 440.0 * 2 ** ((midi - 69) / 12)) * time

    chords = ((45, 60, 64, 67), (41, 60, 65, 69), (48, 62, 64, 67), (43, 59, 62, 67))
    for i, (bass, *notes) in enumerate(chords):
        age = t - i * 1.6
        swell = np.clip(age / 0.27, 0, 1) * np.clip((1.83 - age) / 0.43, 0, 1)
        low = phase(bass, age)
        mix(0.105 * swell * (np.sin(low) + 0.25 * np.sin(2 * low)))
        for j, note in enumerate(notes):
            ph = phase(note, age)
            shimmer = 0.23 * np.sin(2 * np.pi * (0.33 + j * 0.11) * age + j)
            mix(0.12 * swell * (np.sin(ph + shimmer) + 0.16 * np.sin(2 * ph)), (j - 1) * 0.58)

    melody = ((0.25, 72), (0.72, 76), (1.33, 79), (2.04, 77), (2.49, 76),
              (3.23, 74), (3.81, 76), (4.20, 79), (4.98, 74), (5.52, 72))
    for i, (when, note) in enumerate(melody):
        age = np.maximum(t - when, 0)
        env = np.clip(age / 0.022, 0, 1) * np.exp(-age / 0.26)
        ph = phase(note, age)
        mix(0.29 * env * (np.sin(ph) + 0.33 * np.sin(2 * ph) + 0.17 * np.sin(3 * ph) + 0.10 * np.sin(5 * ph)),
            (-1) ** i * 0.32)

    rng = np.random.default_rng(42)
    # Smooth the noise so the steps sound more like ground contact than clicks.
    kernel = np.hanning(31)
    ground = np.convolve(rng.uniform(-1, 1, t.size), kernel / kernel.sum(), mode="same")
    for when, pan in ((1.07, -0.45), (1.64, 0.30), (2.21, -0.30), (3.67, 0.48)):
        age = np.maximum(t - when, 0)
        hit = np.clip(age / 0.016, 0, 1) * np.exp(-age / 0.062)
        mix(0.28 * hit * (np.sin(2 * np.pi * (78 * age + 2 * (1 - np.exp(-age / 0.07))))
                          + 2.9 * ground), pan)
    for j, note in enumerate((79, 84, 88)):
        age = np.maximum(t - (4.52 + j * 0.094), 0)
        ring = np.clip(age / 0.014, 0, 1) * np.exp(-age / 0.13)
        ph = phase(note, age)
        mix(0.35 * ring * (np.sin(ph) + 0.19 * np.sin(3 * ph)), 0.47 - j * 0.23)

    # Fade the whole scene and soften coincident peaks before LUFS calibration.
    fade = np.clip((t[-1] - t) / 0.38, 0, 1) * np.clip(t / 0.10, 0, 1)
    phrase = np.interp(t, (0, 1.1, 2.0, 2.65, 3.55, 4.6, 5.15, 6.4),
                       (0.60, 1.08, 0.87, 0.30, 0.85, 1.24, 0.77, 0.55))
    stereo = np.tanh(3.1 * np.column_stack((left, right)) * phrase[:, None]) * fade[:, None]
    lufs = integrated_lufs(LoudnessMeter(STEREO).feed(stereo))
    return stereo, lufs


def _preview_gain(target_lufs: float, lufs: float, peak: float) -> float:
    if not math.isfinite(target_lufs):
        target_lufs = DEFAULT_TARGET_LUFS
    target_lufs = clamp(target_lufs, MIN_TARGET_LUFS, PREVIEW_MAX_LUFS)
    return min(db_to_linear(target_lufs - lufs), PREVIEW_PEAK_LIMIT / peak)


def _pcm16(samples: np.ndarray, gain: float | np.ndarray) -> bytes:
    return np.rint(samples * gain * 32767).astype("<i2").tobytes()


def make_preview_wav(target_lufs: float) -> bytes:
    """Encode one cycle of the preview for offline loudness measurements."""
    pcm, lufs = _reference()
    gain = _preview_gain(target_lufs, lufs, float(np.max(np.abs(pcm))))
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as output:
        output.setnchannels(2)
        output.setsampwidth(2)
        output.setframerate(SAMPLE_RATE)
        output.writeframes(_pcm16(pcm, gain))
    return buffer.getvalue()


class _PreviewLoop:
    def __init__(self, pcm: np.ndarray, lufs: float) -> None:
        self.pcm = pcm
        self.lufs = lufs
        self.peak = float(np.max(np.abs(pcm)))
        self.cursor = 0
        self.gain: float | None = None

    def render(self, target_lufs: float) -> bytes:
        target = _preview_gain(target_lufs, self.lufs, self.peak)
        end = self.cursor + _PREVIEW_BLOCK
        block = self.pcm[self.cursor:end]
        if end > len(self.pcm):
            indexes = np.arange(self.cursor, end) % len(self.pcm)
            block = self.pcm[indexes]
        self.cursor = end % len(self.pcm)
        gain = target
        if self.gain is not None and self.gain != target:
            # Smooth live adjustments across a block, without moving playback position.
            ramp = np.linspace(self.gain, target, _PREVIEW_BLOCK)[:, None]
            output = _pcm16(block, ramp)
        else:
            output = _pcm16(block, gain)
        self.gain = target
        return output


def _play_loop(read_target: Callable[[], float], stop: threading.Event) -> None:
    if not stop.is_set():
        loop = _PreviewLoop(*_reference())
        play_pcm(SAMPLE_RATE, _PREVIEW_BLOCK, lambda: loop.render(read_target()), stop)


class PreviewPlayer:
    def __init__(
        self, playback: Callable[[Callable[[], float], threading.Event], None] = _play_loop,
    ) -> None:
        self._playback = playback
        self._lock = threading.Lock()
        self._current: Future[None] | None = None
        self._stop: threading.Event | None = None
        self._target = DEFAULT_TARGET_LUFS

    def set_target(self, target_lufs: float) -> None:
        with self._lock:
            self._target = target_lufs

    def _read_target(self) -> float:
        with self._lock:
            return self._target

    def stop(self) -> None:
        with self._lock:
            if self._stop is not None:
                self._stop.set()

    def play(self, target_lufs: float) -> Future[None] | None:
        """Start a single loop; a previous output must close before restarting."""
        with self._lock:
            if self._current is not None and not self._current.done():
                return None
            result: Future[None] = Future()
            stop = threading.Event()
            self._current, self._stop = result, stop
            self._target = target_lufs

        def worker() -> None:
            try:
                self._playback(self._read_target, stop)
            except Exception as exc:
                result.set_exception(exc)
            else:
                result.set_result(None)

        try:
            threading.Thread(target=worker, name="gvk-level-preview", daemon=True).start()
        except RuntimeError as exc:
            result.set_exception(exc)
        return result


class LevelSetupDialog:
    def __init__(
        self,
        parent: tk.Toplevel,
        target_lufs: float,
        player: PreviewPlayer,
        on_finish: Callable[[float | None], None],
    ) -> None:
        self._player = player
        self._on_finish = on_finish
        self._after: str | None = None
        self._outcome: Future[None] | None = None
        win = self.window = tk.Toplevel(parent, bg=theme.BG)
        win.withdraw()
        win.title("目標音量の初期設定")
        win.transient(parent)
        win.resizable(False, False)
        win.protocol("WM_DELETE_WINDOW", lambda: self._finish(None))
        win.bind("<Escape>", lambda _event: self._finish(None))
        win.bind("<Destroy>", self._on_destroy, add="+")

        panel = ttk.Frame(win, padding=22)
        panel.pack(fill=tk.BOTH, expand=True, padx=1, pady=1)
        ttk.Label(panel, text="試聴して目標音量を決める", style="Heading.TLabel").pack(anchor=tk.W)
        ttk.Label(
            panel,
            text="普段使うヘッドホンやスピーカーで試聴してください。\n"
                 "BGMと効果音のサンプルを聴いて、ちょうどよい音量を選べます。",
            style="Muted.TLabel",
            justify=tk.LEFT,
        ).pack(anchor=tk.W, pady=(6, 14))
        self.value = tk.DoubleVar(win, value=clamp(target_lufs, MIN_TARGET_LUFS, PREVIEW_MAX_LUFS))
        self.label = ttk.Label(panel, foreground=theme.ACCENT)
        self.label.pack(anchor=tk.W)
        self.scale = ttk.Scale(
            panel, from_=MIN_TARGET_LUFS, to=PREVIEW_MAX_LUFS, length=350,
            variable=self.value, command=self._update_label,
        )
        self.scale.pack(fill=tk.X, pady=(5, 10))
        self._update_label(self.value.get())
        actions = ttk.Frame(panel)
        actions.pack(fill=tk.X, pady=(4, 0))
        self.play_button = ttk.Button(actions, text="サンプルを再生", command=self._preview)
        self.play_button.pack(side=tk.LEFT)
        ttk.Button(actions, text="この値を使う", style="Primary.TButton", command=self._confirm).pack(side=tk.RIGHT)
        ttk.Button(actions, text="後で設定", command=lambda: self._finish(None)).pack(side=tk.RIGHT, padx=(0, 8))
        self.status = ttk.Label(panel, text="試聴はボタンを押したときだけ鳴ります。", style="Muted.TLabel")
        self.status.pack(anchor=tk.W, pady=(9, 0))

        win.update_idletasks()
        x = parent.winfo_rootx() + max(0, (parent.winfo_width() - win.winfo_reqwidth()) // 2)
        y = parent.winfo_rooty() + max(0, (parent.winfo_height() - win.winfo_reqheight()) // 2)
        win.geometry(f"{x:+d}{y:+d}")
        theme.dark_titlebar(win)
        win.deiconify()
        self.raise_window()

    def raise_window(self) -> None:
        self.window.lift()
        self.play_button.focus_set()

    def _update_label(self, value: float | str) -> None:
        target = round(float(value), 1)
        self.label.configure(text=f"{target:.1f} LUFS")
        if self._outcome is not None:
            self._player.set_target(target)

    def _preview(self) -> None:
        if self._outcome is not None:
            self._player.stop()
            self.play_button.state(("disabled",))
            return
        outcome = self._player.play(round(self.value.get(), 1))
        if outcome is None:
            self.status.configure(text="停止処理中です。少し待ってから再生してください。")
            return
        self._outcome = outcome
        self.play_button.configure(text="サンプルを停止")
        self.status.configure(text="ループ再生中。スライダーで音量を調整できます。")

        def poll() -> None:
            self._after = None
            if not outcome.done():
                self._after = self.window.after(75, poll)
                return
            self._outcome = None
            self.play_button.configure(text="サンプルを再生")
            self.play_button.state(("!disabled",))
            message = ("停止しました。" if outcome.exception() is None
                       else "再生できませんでした。Windowsの出力先を確認してください。")
            self.status.configure(text=message)

        self._after = self.window.after(75, poll)

    def _confirm(self) -> None:
        self._finish(round(self.value.get(), 1))

    def _finish(self, selection: float | None) -> None:
        self.window.destroy()
        self._on_finish(selection)

    def _on_destroy(self, event: tk.Event) -> None:
        if event.widget is not self.window:
            return
        if self._outcome is not None:
            self._player.stop()
            self._outcome = None
        if self._after is not None:
            self.window.after_cancel(self._after)
            self._after = None
