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

PREVIEW_MAX_LUFS = -15.0
PREVIEW_PEAK_LIMIT = 0.5


@lru_cache(maxsize=1)
def _reference() -> tuple[np.ndarray, float]:
    # A soft, changing three-note sound. It has no external audio dependency.
    t = np.arange(int(SAMPLE_RATE * 1.8)) / SAMPLE_RATE
    pcm = np.zeros_like(t)
    for i, hz in enumerate((392.0, 493.88, 587.33)):
        local = t - i * 0.42
        envelope = np.clip(local / 0.055, 0.0, 1.0) * np.clip((0.78 - local) / 0.30, 0.0, 1.0)
        pcm += envelope * (np.sin(2 * np.pi * hz * local)
                           + 0.16 * np.sin(4 * np.pi * hz * local))
    stereo = np.column_stack((pcm, pcm))
    lufs = integrated_lufs(LoudnessMeter(STEREO).feed(stereo))
    return stereo, lufs


def make_preview_wav(target_lufs: float) -> bytes:
    """Generate 48 kHz stereo PCM at the selected preview level, with a safe peak cap."""
    if not math.isfinite(target_lufs):
        target_lufs = DEFAULT_TARGET_LUFS
    target_lufs = clamp(target_lufs, MIN_TARGET_LUFS, PREVIEW_MAX_LUFS)
    pcm, lufs = _reference()
    gain = min(db_to_linear(target_lufs - lufs), PREVIEW_PEAK_LIMIT / float(np.max(np.abs(pcm))))
    frames = np.rint(pcm * gain * 32767).astype("<i2")
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as output:
        output.setnchannels(2)
        output.setsampwidth(2)
        output.setframerate(SAMPLE_RATE)
        output.writeframes(frames.tobytes())
    return buffer.getvalue()


def _play_wav(data: bytes) -> None:
    import winsound

    # Play the preview only; no device or mixer settings are changed.
    winsound.PlaySound(data, winsound.SND_MEMORY | winsound.SND_NODEFAULT)


class PreviewPlayer:
    def __init__(self, playback: Callable[[bytes], None] = _play_wav) -> None:
        self._playback = playback
        self._lock = threading.Lock()
        self._current: Future[None] | None = None

    def play(self, target_lufs: float) -> Future[None] | None:
        """Allow a single short preview at a time, even if the dialog is reopened."""
        with self._lock:
            if self._current is not None and not self._current.done():
                return None
            result: Future[None] = Future()
            self._current = result

        def worker() -> None:
            try:
                self._playback(make_preview_wav(target_lufs))
            except Exception as exc:
                result.set_exception(exc)
            else:
                result.set_result(None)

        threading.Thread(target=worker, name="gvk-level-preview", daemon=True).start()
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
                 "サンプルを聴きながら、ゲームにちょうどよい音量を選べます。",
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
        self.label.configure(text=f"{float(value):.1f} LUFS")

    def _preview(self) -> None:
        outcome = self._player.play(round(self.value.get(), 1))
        if outcome is None:
            self.status.configure(text="前のサンプルが終わってから試聴してください。")
            return
        self.play_button.state(("disabled",))
        self.status.configure(text="試聴中…")

        def poll() -> None:
            self._after = None
            if not outcome.done():
                self._after = self.window.after(100, poll)
                return
            self.play_button.state(("!disabled",))
            message = ("値を変えてもう一度試聴できます。" if outcome.exception() is None
                       else "試聴できませんでした。Windowsの出力先を確認してください。")
            self.status.configure(text=message)

        self._after = self.window.after(100, poll)

    def _confirm(self) -> None:
        self._finish(round(self.value.get(), 1))

    def _finish(self, selection: float | None) -> None:
        self.window.destroy()
        self._on_finish(selection)

    def _on_destroy(self, event: tk.Event) -> None:
        if event.widget is self.window and self._after is not None:
            self.window.after_cancel(self._after)
            self._after = None
