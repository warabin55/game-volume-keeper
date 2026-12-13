"""GameVolumeKeeper 設定・リアルタイム監視 GUI（trayhost.tk.TkThread 上で動作）。"""

from __future__ import annotations

import logging
import re
import sys
import tkinter as tk
from difflib import SequenceMatcher
from itertools import chain
from pathlib import Path
from tkinter import filedialog, messagebox, simpledialog, ttk
from typing import TYPE_CHECKING, Callable, Literal

from trayhost.tk import TkThread

from gvk import __version__, startup, theme
from gvk.config import (
    DEFAULT_CHAT_HOTKEY, DEFAULT_REMEASURE_HOTKEY, MIN_TARGET_LUFS,
    discover_steam_game_dirs, normalize_path,
)
from gvk.engine import EngineSnapshot, VolumeKeeperEngine
from gvk.hotkey_capture import HotkeyCapture
from gvk.level_setup import LevelSetupDialog, PreviewPlayer
from gvk.tooltip import Tooltip
from gvk.tutorial import Tutorial, work_area
from gvk.updater import UpdateInfo

if TYPE_CHECKING:
    from gvk.engine import GameFeedback

log = logging.getLogger(__name__)


def _format_target_lufs_label(lufs: float) -> str:
    return f"{lufs:.1f} LUFS"


def _whole_percent(pct: float) -> int:
    return int(pct + 0.5)


def _format_pct(vol: float) -> str:
    return f"{_whole_percent(vol * 100.0)}%"


Column = tuple[str, str, int, Literal["w", "center", "e"]]
_TclValue = str | tuple[str, ...]
_WidgetCommand = tuple[_TclValue, ...]
_RenderedRow = tuple[tuple[str, ...], tuple[str, ...]]

_STATUS_LABEL = {
    "measuring": "計測中",
    "locked": "固定済み",
    "disabled": "無効",
    "ignored": "除外",
    "unmanaged": "未対象",
}


def _measurement_status(feedback: GameFeedback) -> str:
    label = "再計測中" if feedback.remeasuring else "計測中"
    return f"{label} {feedback.samples}/{feedback.total_samples}"


class SettingsWindowController:
    """TkThread 上に単一の設定ウィンドウを開閉・更新するコントローラ。"""

    def __init__(
        self,
        tk_thread: TkThread,
        engine: VolumeKeeperEngine,
        get_hotkey_status: Callable[[], bool] | None = None,
        get_update_info: Callable[[], UpdateInfo | None] | None = None,
        on_check_update: Callable[[], None] | None = None,
        get_remeasure_status: Callable[[], bool] | None = None,
        on_exit_app: Callable[[], None] | None = None,
        on_hotkey_capture: Callable[[bool], None] | None = None,
    ) -> None:
        self._tk = tk_thread
        self._engine = engine
        self._get_hotkey_status = get_hotkey_status
        self._get_remeasure_status = get_remeasure_status
        self._on_exit_app = on_exit_app
        self._on_hotkey_capture = on_hotkey_capture
        self._capturing_hotkeys: set[str] = set()
        self._capture_paused = False
        self._capture_after_id: str | None = None
        self._basics_after_id: str | None = None
        self._pending_levels: dict[str, float] = {}
        self._dialog: tk.Toplevel | None = None
        self._startup_var: tk.BooleanVar | None = None
        self._level_setup: LevelSetupDialog | None = None
        self._preview_player = PreviewPlayer()
        self._key_states: list[ttk.Label] = []
        self._tutorial: Tutorial | None = None
        self._get_update_info = get_update_info
        self._on_check_update = on_check_update
        self._win: tk.Toplevel | None = None
        self._after_id: str | None = None
        self._selection_after_id: str | None = None
        self._selection_button_states: tuple[tuple[bool, bool], ...] | None = None
        self._refreshing_ui: bool = False
        self._tooltips: list[Tooltip] = []
        self._live_actions: list[ttk.Widget] = []
        self._game_actions: list[ttk.Widget] = []
        self._undoable_exes: set[str] = set()
        self._rendered_headers: set[_WidgetCommand] = set()
        self._rendered_live: dict[str, _RenderedRow] = {}
        self._rendered_games: dict[str, _RenderedRow] = {}
        self._rendered_rules: tuple[tuple[str, ...], tuple[str, ...]] = ((), ())

    def open(self, start_tutorial: bool = False, *, calibrate: bool = False) -> None:
        def show(root: tk.Tk) -> None:
            try:
                self._open_on_tk(root, start_tutorial and not calibrate)
                if calibrate:
                    self._start_level_setup(onboarding=True, tutorial_after=start_tutorial)
            except Exception as exc:
                # Tk オブジェクトを保持するトレースバックをスレッド外へ渡さない。
                log.error("設定画面を開けませんでした: %s", str(exc))
                self._close_on_tk(root)

        self._tk.call(show)

    def refresh(self) -> None:
        def apply(_root: tk.Tk) -> None:
            if self._win is not None:
                self._apply_snapshot(self._engine.get_snapshot())

        self._tk.call(apply)

    def close(self) -> None:
        # TkThread.stop より先にウィンドウと変数を Tk スレッド上で解放する。
        self._tk.call(self._close_on_tk).result(timeout=3.0)

    def _close_on_tk(self, _root: tk.Tk) -> None:
        if self._win is not None:
            self._win.destroy()

    def _on_window_destroy(self, event: tk.Event) -> None:
        win = self._win
        if win is None or event.widget is not win:
            return

        # ルートの破棄から呼ばれた場合も、Tk スレッドで参照を解放する。
        self._flush_basic_settings(repaint=False)
        if self._capture_after_id is not None:
            win.after_cancel(self._capture_after_id)
            self._capture_after_id = None
        self._capturing_hotkeys.clear()
        self._set_capture_paused(False)
        if self._after_id is not None:
            win.after_cancel(self._after_id)
            self._after_id = None
        if self._selection_after_id is not None:
            win.after_cancel(self._selection_after_id)
            self._selection_after_id = None
        self._selection_button_states = None
        self._rendered_headers.clear()
        self._rendered_live.clear()
        self._rendered_games.clear()
        self._rendered_rules = ((), ())
        if self._tutorial is not None:
            self._tutorial.close()
            self._tutorial = None
        # 破棄済みの子ウィジェットも Tcl インタープリターを参照する。
        # TkThread 終了後にメインスレッドで最後の参照が外れないよう、ここで解放する。
        self._level_setup = None
        self._key_states.clear()
        for tip in self._tooltips:
            tip.hide()
        self._tooltips.clear()
        self._live_actions.clear()
        self._game_actions.clear()
        for name, value in vars(self).items():
            if isinstance(value, (tk.Misc, tk.Variable)):
                setattr(self, name, None)

    def _open_on_tk(self, root: tk.Tk, start_tutorial: bool = False) -> None:
        if self._win is not None and self._win.winfo_exists():
            self._win.deiconify()
            self._win.lift()
            if self._dialog is not None:
                self._dialog.lift()
                self._dialog.focus_set()
            elif self._level_setup is not None:
                self._level_setup.raise_window()
            elif start_tutorial:
                self._start_tutorial()
            else:
                self._win.focus_force()
            return

        win = tk.Toplevel(root)
        self._win = win
        win.bind("<Destroy>", self._on_window_destroy, add="+")
        win.title("GameVolumeKeeper 設定")
        for base in (
            Path(getattr(sys, "_MEIPASS", "")) if getattr(sys, "frozen", False) else None,
            Path(__file__).resolve().parent.parent,
        ):
            if base and (base / "assets" / "icon.ico").exists():
                try:
                    win.iconbitmap(str(base / "assets" / "icon.ico"))
                    win.iconbitmap(default=str(base / "assets" / "icon.ico"))
                except Exception:
                    pass
                break
        win.withdraw()
        win.protocol("WM_DELETE_WINDOW", lambda: self._confirm_close(root))
        theme.apply_theme(win)
        self._build_ui(win)
        win.bind("<Button-1>", self._on_settings_click, add="+")
        self._tutorial = Tutorial(win, self._notebook, {
            "target": self._target_scale, "chat": self._chat_btn,
            "remeasure": self._remeasure_btn, "mute": self._mute_btn, "folders": self._steam_btn,
        }, self._engine.complete_tutorial)
        self._refresh_ui()
        self._schedule_selection_controls()
        win.update_idletasks()
        width = max(880, win.winfo_reqwidth())
        height = max(550, win.winfo_reqheight())
        win.minsize(width, height)
        win.geometry(f"{max(width, 1000)}x{max(height, 675)}")
        theme.dark_titlebar(win)
        win.deiconify()
        if start_tutorial:
            self._start_tutorial()

    def _start_level_setup(self, *, onboarding: bool = False, tutorial_after: bool = False) -> None:
        if self._win is None or self._dialog is not None:
            return
        if self._level_setup is not None:
            self._level_setup.raise_window()
            return
        if self._tutorial:
            self._tutorial.close()

        def finish(target: float | None) -> None:
            self._level_setup = None
            if self._win is None:
                return
            if target is None and onboarding:
                self._engine.skip_level_setup()
            if target is not None:
                self._engine.update_global_settings(target_lufs=target, level_setup_completed=True)
                self._target_lufs_var.set(target)
                self._target_lufs_label.configure(text=_format_target_lufs_label(target))
                self._apply_snapshot(self._engine.get_snapshot())
            if tutorial_after:
                self._start_tutorial()

        self._flush_basic_settings()
        self._level_setup = LevelSetupDialog(
            self._win, self._engine.get_snapshot().target_lufs, self._preview_player, finish,
        )

    def _start_tutorial(self) -> None:
        if self._tutorial:
            snap = self._engine.get_snapshot()
            self._tutorial.start(snap.chat_mode_hotkey, snap.remeasure_hotkey)

    def _cancel_close(self) -> None:
        if self._dialog is not None:
            self._dialog.destroy()
            self._dialog = None
            self._startup_var = None
            if self._win:
                self._win.focus_set()

    def _confirm_close(self, root: tk.Tk) -> None:
        win = self._win
        if win is None:
            return
        if self._dialog:
            self._dialog.lift()
            return
        if self._level_setup is not None:
            self._level_setup.raise_window()
            return
        if self._tutorial:
            self._tutorial.close()
        dialog = self._dialog = tk.Toplevel(win, bg=theme.BG)
        dialog.withdraw()
        dialog.title("GameVolumeKeeper")
        if icon := win.iconbitmap():
            dialog.iconbitmap(icon)
        dialog.transient(win)
        dialog.resizable(False, False)
        dialog.protocol("WM_DELETE_WINDOW", self._cancel_close)
        dialog.bind("<Escape>", lambda _event: self._cancel_close())
        panel = ttk.Frame(dialog, padding=20)
        panel.pack(fill=tk.BOTH, padx=1, pady=1)
        ttk.Label(panel, text="設定画面を閉じますか？", style="Heading.TLabel").pack(anchor=tk.W)
        ttk.Label(panel, text="トレイに最小化すると、ゲームの音量調整を続けます。",
                  style="Muted.TLabel").pack(anchor=tk.W, pady=(5, 16))
        self._startup_var = tk.BooleanVar(dialog, value=startup.is_startup_enabled())
        ttk.Checkbutton(panel, text="Windows 起動時に自動起動（次回自動起動）",
                        variable=self._startup_var).pack(anchor=tk.W)
        bar = ttk.Frame(panel)
        bar.pack(fill=tk.X, pady=(22, 0))
        minimize = ttk.Button(bar, text="トレイに最小化", style="Primary.TButton",
                              command=lambda: self._accept_close(root, False))
        minimize.pack(side=tk.LEFT)
        ttk.Button(bar, text="アプリを終了", style="Danger.TButton",
                   command=lambda: self._accept_close(root, True)).pack(
                       side=tk.LEFT, padx=10)
        ttk.Button(bar, text="キャンセル", command=self._cancel_close).pack(side=tk.RIGHT)
        theme.dark_titlebar(dialog)
        x, y = win.winfo_rootx(), win.winfo_rooty()
        w, h = win.winfo_width(), win.winfo_height()
        left, top, right, bottom = work_area(win, (x, y, x + w, y + h))
        dw, dh = dialog.winfo_reqwidth(), dialog.winfo_reqheight()
        x = max(left, min(x + (w - dw) // 2, right - dw))
        y = max(top + 32, min(y + (h - dh) // 2, bottom - dh))
        dialog.geometry(f"+{x}+{y}")
        dialog.deiconify()
        dialog.grab_set()
        minimize.focus_set()

    def _accept_close(self, root: tk.Tk, exit_app: bool) -> None:
        if self._startup_var is None:
            return
        enabled = self._startup_var.get()
        try:
            if enabled != startup.is_startup_enabled():
                startup.set_startup_enabled(enabled)
        except OSError as exc:
            messagebox.showerror("自動起動の設定エラー", f"変更を保存できませんでした。\n{exc}",
                                 parent=self._dialog or root)
            return
        self._close_on_tk(root)
        if exit_app and self._on_exit_app:
            self._on_exit_app()

    def _build_ui(self, win: tk.Toplevel) -> None:
        snap = self._engine.get_snapshot()

        top = ttk.Frame(win, style="Page.TFrame", padding=(18, 14))
        top.pack(fill=tk.X)
        ttk.Label(top, text="GameVolumeKeeper", style="Title.TLabel").pack(side=tk.LEFT)
        self._status_var = tk.StringVar(win)
        self._badge = ttk.Label(top, textvariable=self._status_var, padding=(10, 5))
        self._badge.pack(side=tk.LEFT, padx=14)
        self._bypass_btn = ttk.Button(top, style="Page.TButton", width=14, command=self._on_toggle_bypass)
        self._bypass_btn.pack(side=tk.RIGHT)
        self._chat_btn = ttk.Button(top, style="Page.TButton", width=16, command=self._on_toggle_chat)
        self._chat_btn.pack(side=tk.RIGHT)
        tutorial_btn = ttk.Button(top, style="Page.TButton", text="チュートリアル", command=self._start_tutorial)
        tutorial_btn.pack(side=tk.RIGHT, padx=8)
        self._tips_var = tk.BooleanVar(win, value=snap.show_tooltips)
        tips_chk = ttk.Checkbutton(top, text="ヒント表示", variable=self._tips_var,
                                   command=self._on_toggle_tooltips)
        tips_chk.pack(side=tk.RIGHT, padx=(0, 6))
        level_setup_btn = ttk.Button(top, style="Page.TButton", text="初期音量設定", command=self._start_level_setup)
        level_setup_btn.pack(side=tk.RIGHT, padx=(0, 6))
        self._tip(level_setup_btn, "サンプル音を試聴して、基準にする目標音量（LUFS）を決めます。")
        self._tip(tips_chk, "ボタンなどにマウスを重ねたときの説明表示を ON/OFF します。")
        self._tip(tutorial_btn, "使い方ガイドをもう一度表示します。")
        self._tip(self._chat_btn, "稼働中ゲームの音量を「雑談モード減衰量」だけ一時的に下げます。"
                                  "もう一度押すと元に戻ります。")
        self._tip(self._bypass_btn, "自動音量調整を一時停止します。もう一度押すと再開します。")

        cfg = theme.card(win)
        cfg.pack(fill=tk.X, padx=18, pady=(0, 14))
        header = ttk.Frame(cfg)
        header.pack(fill=tk.X, padx=16, pady=(12, 6))
        ttk.Label(header, text="基本設定", style="Heading.TLabel").pack(side=tk.LEFT)
        self._update_status_var = tk.StringVar(win, value=f"v{__version__}")
        if self._on_check_update is not None:
            self._update_btn = ttk.Button(
                header, text="アップデート確認", command=self._on_check_update
            )
            self._update_btn.pack(side=tk.RIGHT)
            self._tip(self._update_btn, "GitHub の最新版を確認し、新しい版があれば更新します。")
        ttk.Label(header, textvariable=self._update_status_var, style="Muted.TLabel").pack(
            side=tk.RIGHT, padx=10)

        controls = ttk.Frame(cfg)
        controls.pack(fill=tk.X, padx=16)
        levels = ttk.Frame(controls)
        levels.pack(side=tk.LEFT, fill=tk.X, expand=True)
        levels.columnconfigure(0, weight=1)
        self._target_lufs_var = tk.DoubleVar(win, value=snap.target_lufs)
        self._duck_db_var = tk.DoubleVar(win, value=snap.chat_mode_duck_db)
        ttk.Label(levels, text="目標音量 (LUFS)").grid(row=0, column=0, sticky=tk.W)
        self._target_lufs_label = ttk.Label(
            levels, text=_format_target_lufs_label(snap.target_lufs), foreground="#88B3FF"
        )
        self._target_lufs_label.grid(row=0, column=1, sticky=tk.E)
        self._target_scale = ttk.Scale(
            levels, from_=MIN_TARGET_LUFS, to=-6.0, variable=self._target_lufs_var,
            command=lambda v: self._on_level_changed("target_lufs", v),
        )
        ttk.Label(levels, text="雑談モード減衰量").grid(row=2, column=0, sticky=tk.W, pady=(6, 0))
        self._duck_db_label = ttk.Label(
            levels, text=f"{snap.chat_mode_duck_db:+.0f} dB", foreground="#88B3FF"
        )
        self._duck_db_label.grid(row=2, column=1, sticky=tk.E, pady=(6, 0))
        self._duck_scale = ttk.Scale(
            levels, from_=-30.0, to=-3.0, variable=self._duck_db_var,
            command=lambda v: self._on_level_changed("chat_mode_duck_db", v),
        )
        for row, scale in ((1, self._target_scale), (3, self._duck_scale)):
            scale.grid(row=row, column=0, columnspan=2, sticky=tk.EW, pady=2)
            scale.bind("<ButtonRelease-1>", lambda _e: self._flush_basic_settings())
            scale.bind("<FocusOut>", lambda _e: self._flush_basic_settings())
        self._tip(self._target_scale, "ゲーム音量をそろえる目標ラウドネスです。変更は自動保存されます。")
        self._tip(self._duck_scale, "雑談モード中の追加の減衰量です。変更は自動保存されます。")

        keys = ttk.Frame(controls)
        keys.pack(side=tk.RIGHT, padx=(30, 0))
        for i, (title, field, value, default, attribute) in enumerate((
            ("雑談ホットキー", "chat_mode_hotkey", snap.chat_mode_hotkey,
             DEFAULT_CHAT_HOTKEY, "_chat_key_capture"),
            ("再計測ホットキー", "remeasure_hotkey", snap.remeasure_hotkey,
             DEFAULT_REMEASURE_HOTKEY, "_remeasure_key_capture"),
        )):
            ttk.Label(keys, text=title).grid(row=i, column=0, sticky=tk.W)
            entry = HotkeyCapture(
                keys, value=value, width=19, font=("Segoe UI", 10),
                on_change=lambda spec, key=field: self._save_hotkey(key, spec),
                on_capture=lambda active, key=field: self._on_capture_focus(key, active),
            )
            setattr(self, attribute, entry)
            entry.grid(row=i, column=1, padx=(10, 4), pady=5)
            self._tip(entry, f"{title}の枠を選び、設定するキーの組み合わせを押します。"
                             "Backspace または Esc で解除できます。")
            reset = ttk.Button(
                keys, text="↺", style="HotkeyReset.TButton", width=2,
                command=lambda widget=entry, key=field, spec=default: self._reset_hotkey(widget, key, spec),
            )
            reset.grid(row=i, column=2, padx=(0, 6))
            self._tip(reset, f"{title}を初期設定（{default}）に戻します。")
            state = ttk.Label(keys, width=9, anchor=tk.E)
            state.grid(row=i, column=3, sticky=tk.E)
            self._key_states.append(state)

        actions = ttk.Frame(cfg)
        actions.pack(fill=tk.X, padx=16, pady=(8, 14))
        ttk.Label(actions, text="変更は自動保存  ·  Backspace / Esc でホットキー解除", style="Muted.TLabel").pack(
            side=tk.LEFT)
        unlock_all_btn = ttk.Button(actions, text="全ゲームへ適用（固定解除）",
                                    command=lambda: self._flush_basic_settings(unlock_all=True))
        unlock_all_btn.pack(side=tk.RIGHT, padx=8)
        self._tip(unlock_all_btn, "全ゲームの手動固定を解除し、現在の目標音量で音量を再計算します。")

        nb = self._notebook = ttk.Notebook(win)
        nb.pack(fill=tk.BOTH, expand=True, padx=18, pady=(0, 16))
        self._build_live_tab(nb)
        self._build_games_tab(nb)
        self._build_rules_tab(nb)

    def _tip(self, widget: tk.Misc, text: str) -> None:
        self._tooltips.append(Tooltip(widget, text, self._tooltips_enabled))

    def _tooltips_enabled(self) -> bool:
        var = getattr(self, "_tips_var", None)
        return bool(var.get()) if var is not None else False

    def _on_toggle_tooltips(self) -> None:
        enabled = bool(self._tips_var.get())
        if not enabled:
            for tip in self._tooltips:
                tip.hide()
        self._engine.set_ui_preferences(show_tooltips=enabled)

    def _context_menu(
        self, tree: ttk.Treeview, entries: list[tuple[str, Callable[[], None]]],
    ) -> tk.Menu:
        """右クリックした行は選択し、何も選択されていなければ操作を無効にする。"""
        menu = tk.Menu(tree, tearoff=0, bg=theme.CARD, fg=theme.TEXT, activebackground="#284D83",
                       activeforeground=theme.TEXT, disabledforeground=theme.MUTED,
                       relief="flat", font=theme.FONT)

        def dispatch(command: Callable[[], None]) -> None:
            if tree.selection():
                command()

        for label, command in entries:
            menu.add_command(label=label, state=tk.DISABLED,
                             command=lambda cmd=command: dispatch(cmd))

        def popup(event: tk.Event) -> None:
            row = tree.identify_row(event.y)
            if row and row not in tree.selection():
                tree.selection_set(row)
            # A popup must reflect the new selection before it is posted.
            self._apply_widget_commands(self._menu_state_commands(menu, bool(tree.selection())))
            self._schedule_selection_controls()
            try:
                menu.tk_popup(event.x_root, event.y_root)
            finally:
                menu.grab_release()

        tree.bind("<Button-3>", popup, add="+")
        return menu

    def _on_settings_click(self, event: tk.Event) -> None:
        """一覧の操作に関係しない場所をクリックしたら選択を解除する。"""
        if self._refreshing_ui or self._win is None:
            return
        widget = event.widget
        trees = (self._live_tree, self._games_tree)
        if isinstance(widget, (ttk.Button, ttk.Checkbutton, ttk.Radiobutton,
                               tk.Button, tk.Checkbutton, tk.Radiobutton, tk.Menu)):
            return
        if widget in trees and widget.identify_row(event.y):
            if widget.identify_region(event.x, event.y) in {"tree", "cell"}:
                return
        if isinstance(widget, ttk.Scrollbar) and any(widget.master is tree.master for tree in trees):
            return
        if isinstance(widget, ttk.Scale) and (widget in self._live_actions or widget in self._game_actions):
            return

        for tree in trees:
            selection = tree.selection()
            if selection:
                tree.selection_remove(*selection)
        self._schedule_selection_controls()

    @staticmethod
    def _select_all(tree: ttk.Treeview) -> str:
        tree.selection_set(tree.get_children())
        return "break"

    @staticmethod
    def _table(
        tab: ttk.Frame, columns: tuple[Column, ...], *, horizontal: bool = False,
    ) -> ttk.Treeview:
        area = ttk.Frame(tab)
        area.pack(fill=tk.BOTH, expand=True)
        cols = tuple(col[0] for col in columns)
        # Shift / Ctrl + クリックで複数選択できるようにする
        tree = ttk.Treeview(area, columns=cols, show="headings", selectmode="extended", height=4)
        for col, label, width, anchor in columns:
            tree.heading(col, text=label)
            tree.column(col, width=width, anchor=anchor,
                        minwidth=width if horizontal else 20)
        tree.tag_configure("odd", background="#1D2028")
        scroll = ttk.Scrollbar(area, command=tree.yview)
        tree.configure(yscrollcommand=scroll.set)
        scroll.pack(side=tk.RIGHT, fill=tk.Y)
        if horizontal:
            hscroll = ttk.Scrollbar(area, orient=tk.HORIZONTAL, command=tree.xview)
            tree.configure(xscrollcommand=hscroll.set)
            hscroll.pack(side=tk.BOTTOM, fill=tk.X)
        tree.pack(fill=tk.BOTH, expand=True)
        tree.bind("<Control-a>", lambda _e: SettingsWindowController._select_all(tree))
        tree.bind("<Escape>", lambda _e: tree.selection_set(()))
        return tree

    def _build_live_tab(self, nb: ttk.Notebook) -> None:
        tab = ttk.Frame(nb, padding=12)
        nb.add(tab, text="起動中の音声アプリ")
        tree = self._live_tree = self._table(tab, (
            ("name", "アプリ名", 150, tk.W), ("status", "状態", 145, tk.CENTER),
            ("cur_vol", "現在音量", 70, tk.E), ("saved_vol", "記憶音量", 70, tk.E),
            ("raw_db", "計測 LUFS", 82, tk.E), ("reason", "調整理由", 185, tk.W),
            ("device", "出力デバイス", 152, tk.W),
        ), horizontal=True)
        self._live_map: dict[str, tuple[str, str]] = {}
        tree.bind("<<TreeviewSelect>>", self._on_live_select)
        self._tip(tree, "Shift / Ctrl + クリックで複数選択、Ctrl+A で全選択できます。"
                        "下のボタンは選択中のすべてのアプリに適用されます。")

        bar = ttk.Frame(tab, padding=(0, 10, 0, 0))
        bar.pack(fill=tk.X)
        self._remeasure_btn = ttk.Button(bar, text="再計測", command=self._on_live_remeasure)
        self._remeasure_btn.pack(side=tk.LEFT, padx=(0, 6))
        add_btn = ttk.Button(bar, text="対象に追加", command=self._on_live_add_game)
        add_btn.pack(side=tk.LEFT)
        ignore_btn = ttk.Button(bar, text="除外", command=self._on_live_ignore)
        ignore_btn.pack(side=tk.LEFT, padx=6)
        self._mute_btn = ttk.Button(
            bar, text="非アクティブ消音切替", command=self._on_live_toggle_inactive_mute
        )
        self._mute_btn.pack(side=tk.LEFT)
        target_btn = ttk.Button(bar, text="この音量を目標基準にする",
                                command=self._on_live_set_target_ref)
        target_btn.pack(side=tk.LEFT, padx=6)
        self._live_count_var = tk.StringVar(tab)
        ttk.Label(bar, textvariable=self._live_count_var, style="Muted.TLabel").pack(
            side=tk.RIGHT, padx=10)
        self._live_menu = self._context_menu(tree, [
            ("再計測", self._on_live_remeasure), ("対象に追加", self._on_live_add_game),
            ("除外", self._on_live_ignore),
            ("非アクティブ消音切替", self._on_live_toggle_inactive_mute),
        ])
        self._hide_ignored_var = tk.BooleanVar(tab, value=self._engine.settings.hide_ignored_sessions)
        hide_chk = ttk.Checkbutton(bar, text="除外を非表示", variable=self._hide_ignored_var,
                                   command=self._on_toggle_hide_ignored)
        hide_chk.pack(side=tk.RIGHT)
        self._tip(self._remeasure_btn, "選択したアプリの音量を測り直します。")
        self._tip(add_btn, "選択したアプリを音量管理の対象に登録します。（除外リストからも外します）")
        self._tip(ignore_btn, "選択したアプリを除外リストに追加し、音量管理の対象から外します。")
        self._tip(self._mute_btn, "選択したアプリが背面（非アクティブ）にある間だけ自動ミュートする設定を"
                                  "切り替えます。複数選択時は先頭の状態の反対にそろえます。")
        self._tip(target_btn, "選択したアプリ（先頭の 1 件）の計測音量を新しい目標音量にします。")
        self._tip(hide_chk, "状態が「除外」のアプリを一覧に表示しません。")
        self._live_actions.extend((self._remeasure_btn, add_btn, ignore_btn,
                                   self._mute_btn, target_btn))
        self._live_vol_var, self._live_vol_lbl, self._live_undo_btn = self._volume_bar(
            tab, 100, "固定", self._on_live_set_volume,
            "スライダーの音量で、選択したアプリを手動固定します。",
            self._on_live_undo_volume, self._live_actions)

    def _build_games_tab(self, nb: ttk.Notebook) -> None:
        tab = ttk.Frame(nb, padding=12)
        nb.add(tab, text="記憶済みゲーム一覧")
        tree = self._games_tree = self._table(tab, (
            ("name", "ゲーム名", 145, tk.W), ("enabled", "有効", 45, tk.CENTER),
            ("vol", "記憶音量", 70, tk.E), ("raw_db", "計測 LUFS", 82, tk.E),
            ("mode", "状態", 105, tk.CENTER), ("reason", "調整理由", 185, tk.W),
            ("bg_mute", "非アクティブ消音", 111, tk.CENTER),
            ("last_seen", "最終検出", 128, tk.CENTER),
        ), horizontal=True)
        self._games_map: dict[str, str] = {}
        tree.bind("<<TreeviewSelect>>", self._on_game_select)
        tree.bind("<Delete>", lambda _e: self._on_game_remove())
        self._tip(tree, "Shift / Ctrl + クリックで複数選択、Ctrl+A で全選択できます。"
                        "下のボタンは選択中のすべてのゲームに適用されます。")

        bar = ttk.Frame(tab, padding=(0, 10, 0, 0))
        bar.pack(fill=tk.X)
        for label, command, tip in (
            ("有効/無効", self._on_game_toggle_enabled,
             "選択したゲームの音量管理を有効/無効に切り替えます。複数選択時は先頭の状態の反対にそろえます。"),
            ("再計測", self._on_game_remeasure, "選択したゲームの音量を次回の有音時に測り直します。"),
            ("固定解除", self._on_game_unlock, "手動固定を解除し、現在の目標音量で自動計算に戻します。"),
            ("非アクティブ消音", self._on_game_toggle_inactive_mute,
             "選択したゲームが背面にある間だけ自動ミュートする設定を切り替えます。"),
            ("目標基準にする", self._on_game_set_target_ref,
             "選択したゲーム（先頭の 1 件）の計測音量を新しい目標音量にします。"),
        ):
            btn = ttk.Button(bar, text=label, command=command)
            btn.pack(side=tk.LEFT, padx=(0, 6))
            self._game_actions.append(btn)
            self._tip(btn, tip)
        remove_btn = ttk.Button(bar, text="削除", style="Danger.TButton", command=self._on_game_remove)
        remove_btn.pack(side=tk.RIGHT)
        self._game_actions.append(remove_btn)
        self._game_count_var = tk.StringVar(tab)
        ttk.Label(bar, textvariable=self._game_count_var, style="Muted.TLabel").pack(
            side=tk.RIGHT, padx=10)
        self._game_menu = self._context_menu(tree, [
            ("有効/無効", self._on_game_toggle_enabled), ("再計測", self._on_game_remeasure),
            ("固定解除", self._on_game_unlock),
            ("非アクティブ消音", self._on_game_toggle_inactive_mute),
            ("削除", self._on_game_remove),
        ])
        self._tip(remove_btn, "選択したゲームの記憶を削除します（Delete キーでも可）。"
                              "除外はされず、対象フォルダ内なら再検出されます。")
        self._game_vol_var, self._game_vol_lbl, self._game_undo_btn = self._volume_bar(
            tab, 5, "保存", self._on_game_set_volume,
            "スライダーの音量を、選択したゲームの記憶音量として手動固定します。",
            self._on_game_undo_volume, self._game_actions)

    def _volume_bar(
        self, tab: ttk.Frame, value: int, action: str, command: Callable[[], None],
        tip: str, undo_command: Callable[[], None], actions: list[ttk.Widget],
    ) -> tuple[tk.IntVar, ttk.Label, ttk.Button]:
        bar = ttk.Frame(tab, padding=(0, 8, 0, 0))
        bar.pack(fill=tk.X)
        ttk.Label(bar, text="手動音量").pack(side=tk.LEFT)
        var = tk.IntVar(tab, value=value)
        label = ttk.Label(bar, text=f"{value}%", width=6, anchor=tk.E)

        def on_volume_change(value: str) -> None:
            pct = _whole_percent(float(value))
            var.set(pct)
            label.configure(text=f"{pct}%")

        scale = ttk.Scale(bar, from_=1.0, to=100.0, variable=var, command=on_volume_change)
        scale.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=12)
        label.pack(side=tk.LEFT, padx=(0, 10))
        button = ttk.Button(bar, text=action, command=command)
        button.pack(side=tk.LEFT)
        self._tip(button, tip)
        button.state(("disabled",))
        scale.state(("disabled",))
        actions.extend((scale, button))
        undo_btn = ttk.Button(bar, text="音量を戻す", command=undo_command, state=tk.DISABLED)
        undo_btn.pack(side=tk.LEFT, padx=(8, 0))
        self._tip(undo_btn, "今回の起動後に行われた最後の自動調整前の音量に戻して固定します。"
                            "自動調整に戻したい場合は「再計測」を選んでください。")
        return var, label, undo_btn

    def _build_rules_tab(self, nb: ttk.Notebook) -> None:
        tab = ttk.Frame(nb, padding=8)
        nb.add(tab, text="対象フォルダ・除外設定")

        paned = ttk.Panedwindow(tab, orient=tk.HORIZONTAL)
        paned.pack(fill=tk.BOTH, expand=True)

        # 左: ゲーム検出フォルダ
        left = ttk.LabelFrame(paned, text="自動検出するゲームフォルダ", padding=6)
        paned.add(left, weight=1)
        lbar = ttk.Frame(left, padding=(0, 6, 0, 0))
        lbar.pack(side=tk.BOTTOM, fill=tk.X)
        add_dir_btn = ttk.Button(lbar, text="フォルダ追加", command=self._on_add_dir)
        add_dir_btn.pack(side=tk.LEFT)
        rm_dir_btn = self._remove_dir_btn = ttk.Button(
            lbar, text="削除", command=self._on_remove_dir, state=tk.DISABLED)
        rm_dir_btn.pack(side=tk.LEFT, padx=6)
        self._steam_btn = ttk.Button(lbar, text="Steam フォルダを再検出",
                                     command=self._on_discover_steam)
        self._steam_btn.pack(side=tk.RIGHT)
        self._dir_list = theme.listbox(left)
        self._dir_list.bind("<Delete>", lambda _e: self._on_remove_dir())
        self._dir_list.bind("<<ListboxSelect>>", self._on_rule_selection)
        self._tip(self._dir_list, "Shift / Ctrl + クリックで複数選択できます。Delete キーで削除。")
        self._tip(add_dir_btn, "ゲームの検出対象にするフォルダを追加します。")
        self._tip(rm_dir_btn, "選択したフォルダを検出対象から外します（複数選択可）。")
        self._tip(self._steam_btn, "Steam ライブラリを検出し、未登録のフォルダだけ追加します。")

        # 右: 除外 exe
        right = ttk.LabelFrame(paned, text="除外する実行ファイル（exe名）", padding=6)
        paned.add(right, weight=1)
        rbar = ttk.Frame(right, padding=(0, 6, 0, 0))
        rbar.pack(side=tk.BOTTOM, fill=tk.X)
        self._ign_list = theme.listbox(right)
        add_ign_btn = ttk.Button(rbar, text="除外追加", command=self._on_add_ignore)
        add_ign_btn.pack(side=tk.LEFT, padx=(0, 6))
        rm_ign_btn = self._remove_ignore_btn = ttk.Button(
            rbar, text="削除", command=self._on_remove_ignore, state=tk.DISABLED)
        rm_ign_btn.pack(side=tk.LEFT)
        self._ign_list.bind("<Delete>", lambda _e: self._on_remove_ignore())
        self._ign_list.bind("<<ListboxSelect>>", self._on_rule_selection)
        self._tip(self._ign_list, "Shift / Ctrl + クリックで複数選択できます。Delete キーで削除。")
        self._tip(add_ign_btn, "除外する exe 名を追加します（カンマ・空白区切りで複数同時に追加可）。")
        self._tip(rm_ign_btn, "選択した exe を除外リストから外します（複数選択可）。")

    # --- 定期リフレッシュ（ウィンドウ表示中のみ 1 秒間隔） ---

    def _refresh_ui(self) -> None:
        if self._win is None or not self._win.winfo_exists():
            return
        snap = self._engine.get_snapshot()
        self._apply_snapshot(snap)
        self._after_id = self._win.after(1000, self._refresh_ui)

    def _header_commands(self, snap: EngineSnapshot) -> list[_WidgetCommand]:
        if snap.bypass:
            st, color = "バイパス中", theme.MUTED
        elif snap.chat_mode:
            st, color = f"雑談モード  {snap.chat_mode_duck_db:+.0f} dB", theme.WARNING
        elif snap.measuring_count > 0:
            st, color = f"計測中  {snap.measuring_count} 件", theme.ACCENT
        else:
            st, color = f"稼働中  ·  対象 {snap.managed_active_count} 件", theme.SUCCESS
        commands: list[_WidgetCommand] = [
            ("set", f"::{self._status_var}", f"●  {st}"),
            (str(self._badge), "configure", "-foreground", color),
            (str(self._chat_btn), "configure", "-text", f"雑談モード  {'ON' if snap.chat_mode else 'OFF'}",
             "-style", "Page.Chat.TButton" if snap.chat_mode else "Page.TButton"),
            (str(self._bypass_btn), "configure", "-text", f"バイパス  {'ON' if snap.bypass else 'OFF'}"),
        ]
        if self._update_status_var is not None:
            info = self._get_update_info() if self._get_update_info else None
            latest = info.latest_version if info is not None and info.has_update else None
            update_text = f"v{__version__} → v{latest} あり" if latest else f"v{__version__}"
            commands.append(("set", f"::{self._update_status_var}", update_text))
            if getattr(self, "_update_btn", None) is not None:
                button_text = f"v{latest} へ更新" if latest else "アップデート確認"
                commands.append((str(self._update_btn), "configure", "-text", button_text))

        for widget, field, spec, registered in (
            (self._key_states[0], "chat_mode_hotkey", snap.chat_mode_hotkey, self._get_hotkey_status),
            (self._key_states[1], "remeasure_hotkey", snap.remeasure_hotkey, self._get_remeasure_status),
        ):
            if field in self._capturing_hotkeys:
                label, color = "入力中", theme.ACCENT
            elif not spec.strip():
                label, color = "無効", theme.MUTED
            elif self._capture_paused:
                label, color = "入力待ち", theme.MUTED
            elif registered:
                label, color = ("登録済み", theme.SUCCESS) if registered() else ("登録失敗", theme.DANGER)
            else:
                # A missing status provider cannot distinguish an active key from a registration error.
                label, color = "", theme.MUTED
            commands.append((str(widget), "configure", "-text", label, "-foreground", color))
        return commands

    @staticmethod
    def _tree_commands(
        tree: ttk.Treeview, old: dict[str, _RenderedRow], new: dict[str, _RenderedRow],
    ) -> tuple[list[_WidgetCommand], bool]:
        """Use only necessary row mutations; leave the existing row identity and selection intact."""
        commands: list[_WidgetCommand] = []
        name = str(tree)
        old_ids, new_ids = tuple(old), tuple(new)
        removed = tuple(iid for iid in old if iid not in new)
        if removed:
            commands.append((name, "delete", removed))
        appended: list[str] = []
        for iid, (values, tags) in new.items():
            previous = old.get(iid)
            if previous is None:
                commands.append((name, "insert", "", tk.END, "-id", iid, "-values", values, "-tags", tags))
                appended.append(iid)
            elif previous != (values, tags):
                options: list[_TclValue] = [name, "item", iid]
                if previous[0] != values:
                    options.extend(("-values", values))
                if previous[1] != tags:
                    options.extend(("-tags", tags))
                commands.append(tuple(options))

        if old_ids != new_ids:
            natural_new_order = tuple(iid for iid in old if iid in new) + tuple(appended)
            if natural_new_order != new_ids:
                commands.append((name, "children", "", new_ids))

            # Keep the top visible surviving row stable when rows above it are added/reordered.
            # If the user was already at the top, show the latest first row instead.
            if old_ids and new_ids:
                start, _ = tree.yview()
                if start > 0:
                    old_top = min(len(old_ids) - 1, round(start * len(old_ids)))
                    candidates = chain(old_ids[old_top:], reversed(old_ids[:old_top]))
                    anchor = next((iid for iid in candidates if iid in new), None)
                    if anchor is not None:
                        new_top = new_ids.index(anchor)
                        if new_top != old_top:
                            commands.append((name, "yview", "moveto", str(new_top / len(new_ids))))
        return commands, bool(removed)

    @staticmethod
    def _rule_commands(
        box: tk.Listbox, old: tuple[str, ...], new: tuple[str, ...],
    ) -> list[_WidgetCommand]:
        if old == new:
            return []
        # Apply splices from the end so earlier offsets remain valid and equal items keep selection.
        commands: list[_WidgetCommand] = []
        name = str(box)
        for op, lo, hi, lo_new, hi_new in reversed(SequenceMatcher(None, old, new, autojunk=False).get_opcodes()):
            if op in {"delete", "replace"}:
                commands.append((name, "delete", str(lo), str(hi - 1)))
            if op in {"insert", "replace"}:
                commands.append((name, "insert", str(lo), *new[lo_new:hi_new]))
        return commands

    def _apply_snapshot(self, snap: EngineSnapshot) -> None:
        headers = self._header_commands(snap)
        commands = [cmd for cmd in headers if cmd not in self._rendered_headers]

        # Derive presentation values independently of row identity: a sub-percent mixer change
        # should not invalidate a row whose rounded percentage on screen is unchanged.
        feedbacks = snap.game_feedback
        live_rows: dict[str, _RenderedRow] = {}
        live_map: dict[str, tuple[str, str]] = {}
        for s in snap.sessions:
            if snap.hide_ignored_sessions and s.status == "ignored":
                continue
            feedback = feedbacks.get(normalize_path(s.exe_path))
            st_text = _STATUS_LABEL.get(s.status, s.status)
            if s.status == "measuring" and feedback and feedback.measuring:
                st_text = _measurement_status(feedback)
            elif s.status == "locked" and s.measured_lufs is None and s.saved_volume is None:
                st_text = "計測待ち"
            if s.auto_muted:
                st_text += " [消音]"
            elif s.mute_when_inactive:
                st_text += " [BG消音ON]"
            if not s.active:
                st_text += " (無音)"
            vals = (
                s.display_name, st_text, _format_pct(s.current_volume),
                _format_pct(s.saved_volume) if s.saved_volume is not None else "-",
                f"{s.measured_lufs:.1f} LUFS" if s.measured_lufs is not None else "-",
                feedback.reason if feedback else "-", s.device_name,
            )
            live_rows[s.session_key] = (vals, ("odd",) if len(live_rows) % 2 else ())
            live_map[s.session_key] = (s.exe_path, s.display_name)

        game_rows: dict[str, _RenderedRow] = {}
        for i, g in enumerate(snap.games):
            feedback = feedbacks.get(normalize_path(g.exe_path))
            status = "手動固定" if g.locked else "自動計測"
            if not g.enabled:
                status = "無効"
            elif feedback and feedback.measuring:
                status = _measurement_status(feedback)
            vals = (
                g.display_name, "ON" if g.enabled else "OFF", _format_pct(g.volume),
                f"{g.measured_lufs:.1f} LUFS" if g.measured_lufs is not None else "-", status,
                feedback.reason if feedback else "-", "ON" if g.mute_when_inactive else "OFF",
                g.last_seen or "-",
            )
            game_rows[g.exe_path] = (vals, ("odd",) if i % 2 else ())

        live_changes, live_removed = self._tree_commands(self._live_tree, self._rendered_live, live_rows)
        game_changes, game_removed = self._tree_commands(self._games_tree, self._rendered_games, game_rows)
        commands.extend(live_changes)
        commands.extend(game_changes)
        rules = tuple(snap.game_dirs), tuple(snap.ignore_exes)
        rules_changed = rules != self._rendered_rules
        if rules_changed:
            commands.extend(self._rule_commands(self._dir_list, self._rendered_rules[0], rules[0]))
            commands.extend(self._rule_commands(self._ign_list, self._rendered_rules[1], rules[1]))

        if commands:
            # Tk sees row and header differences as one transaction with no nested event loop.
            self._refreshing_ui = True
            try:
                self._apply_widget_commands(commands)
            finally:
                self._refreshing_ui = False
        undoable = {path for path, feedback in feedbacks.items() if feedback.can_undo}
        selection_may_change = live_removed or game_removed or undoable != self._undoable_exes
        if self._live_map != live_map:
            self._live_map = live_map
            selection_may_change = True
        if self._games_map.keys() != game_rows.keys():
            self._games_map = {iid: iid for iid in game_rows}
            selection_may_change = True
        self._undoable_exes = undoable
        self._rendered_headers = set(headers)
        self._rendered_live = live_rows
        self._rendered_games = game_rows
        self._rendered_rules = rules
        if selection_may_change:
            self._schedule_selection_controls()
        if rules_changed:
            self._on_rule_selection()

    # --- UI イベントハンドラ ---

    def _on_toggle_chat(self) -> None:
        self._engine.toggle_chat_mode()
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_toggle_bypass(self) -> None:
        self._engine.toggle_bypass()
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_level_changed(self, field: str, value: str | float) -> None:
        win = self._win
        if win is None:
            return
        amount = round(float(value), 1)
        if field == "target_lufs":
            self._target_lufs_label.configure(text=_format_target_lufs_label(amount))
        else:
            self._duck_db_label.configure(text=f"{amount:+.0f} dB")
        self._pending_levels[field] = amount
        if self._basics_after_id is not None:
            win.after_cancel(self._basics_after_id)
        self._basics_after_id = win.after(200, self._flush_basic_settings)

    def _flush_basic_settings(self, *, unlock_all: bool = False, repaint: bool = True) -> None:
        if self._basics_after_id is not None and self._win is not None:
            self._win.after_cancel(self._basics_after_id)
        self._basics_after_id = None
        settings = self._engine.settings
        changed = {key: value for key, value in self._pending_levels.items()
                   if getattr(settings, key) != value}
        self._pending_levels.clear()
        if changed or unlock_all:
            self._engine.update_global_settings(**changed, unlock_all_games=unlock_all)
            if repaint and self._win is not None:
                self._apply_snapshot(self._engine.get_snapshot())

    def _save_hotkey(self, field: str, spec: str) -> None:
        if getattr(self._engine.settings, field) != spec:
            self._engine.update_global_settings(**{field: spec})
        if self._win is not None:
            self._apply_snapshot(self._engine.get_snapshot())

    def _reset_hotkey(self, widget: HotkeyCapture, field: str, spec: str) -> None:
        widget.set_value(spec)
        self._save_hotkey(field, spec)

    def _on_capture_focus(self, field: str, active: bool) -> None:
        if self._win is None:
            return
        if active:
            self._capturing_hotkeys.add(field)
            if self._capture_after_id is not None:
                self._win.after_cancel(self._capture_after_id)
                self._capture_after_id = None
            self._set_capture_paused(True)
            self._apply_snapshot(self._engine.get_snapshot())
        else:
            self._capturing_hotkeys.discard(field)
            if self._capture_after_id is None:
                self._capture_after_id = self._win.after_idle(self._finish_capture_blur)

    def _finish_capture_blur(self) -> None:
        self._capture_after_id = None
        if self._win is not None and not self._capturing_hotkeys:
            self._set_capture_paused(False)
            self._apply_snapshot(self._engine.get_snapshot())

    def _set_capture_paused(self, paused: bool) -> None:
        if self._capture_paused != paused:
            self._capture_paused = paused
            if self._on_hotkey_capture is not None:
                self._on_hotkey_capture(paused)

    def _apply_target_from_exe(self, exe_path: str) -> None:
        if self._win is None:
            return
        self._flush_basic_settings()
        new_target = self._engine.set_target_from_game(exe_path, unlock_all=True)
        if new_target is None:
            messagebox.showinfo(
                "目標基準の設定",
                "このゲームはまだ音量計測が完了していません。先に「再計測」を実行してください。",
                parent=self._win,
            )
            return
        self._target_lufs_var.set(new_target)
        self._target_lufs_label.config(text=_format_target_lufs_label(new_target))
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_toggle_hide_ignored(self) -> None:
        self._engine.set_ui_preferences(hide_ignored_sessions=bool(self._hide_ignored_var.get()))
        self._apply_snapshot(self._engine.get_snapshot())

    def _selected_lives(self) -> list[tuple[str, str]]:
        """選択中の起動中アプリ（exe_path, 表示名）。同じ exe の複数セッションは 1 件にまとめる。"""
        items: dict[str, tuple[str, str]] = {}
        for iid in self._live_tree.selection():
            item = self._live_map.get(iid)
            if item and normalize_path(item[0]) not in items:
                items[normalize_path(item[0])] = item
        return list(items.values())

    def _selected_live(self) -> tuple[str, str] | None:
        items = self._selected_lives()
        return items[0] if items else None

    @staticmethod
    def _set_control_enabled(widget: ttk.Widget, enabled: bool) -> None:
        widget.state(("!disabled",) if enabled else ("disabled",))

    @staticmethod
    def _menu_state_commands(menu: tk.Menu, selected: bool) -> list[_WidgetCommand]:
        state = tk.NORMAL if selected else tk.DISABLED
        last = menu.index(tk.END)
        if last is None or menu.entrycget(0, "state") == state:
            return []
        return [(str(menu), "entryconfigure", str(index), "-state", state) for index in range(last + 1)]

    def _apply_widget_commands(self, commands: list[_WidgetCommand]) -> None:
        if commands and self._win is not None:
            # One Tcl batch, with no event-loop dispatch between widget changes.
            self._win.tk.call("apply", ("commands", "foreach command $commands {{*}$command}"),
                              tuple(commands))

    def _schedule_selection_controls(self) -> None:
        if self._win is not None and self._selection_after_id is None:
            self._selection_after_id = self._win.after_idle(self._paint_selection_controls)

    def _paint_selection_controls(self) -> None:
        self._selection_after_id = None
        if self._win is None:
            return
        groups = (
            ([path for path, _name in self._selected_lives()],
             self._live_actions, self._live_menu, self._live_undo_btn),
            (self._selected_game_paths(), self._game_actions, self._game_menu, self._game_undo_btn),
        )
        states = tuple(
            (bool(paths), any(normalize_path(path) in self._undoable_exes for path in paths))
            for paths, _, _, _ in groups
        )
        previous = self._selection_button_states
        commands: list[_WidgetCommand] = []
        for index, ((_, actions, menu, undo), (selected, can_undo)) in enumerate(zip(groups, states)):
            prior_selected, prior_undo = previous[index] if previous is not None else (None, None)
            if selected != prior_selected:
                state = "!disabled" if selected else "disabled"
                commands.extend((str(action), "state", state) for action in actions)
            if can_undo != prior_undo:
                commands.append((str(undo), "state", "!disabled" if can_undo else "disabled"))
            commands.extend(self._menu_state_commands(menu, selected))
        self._apply_widget_commands(commands)
        self._selection_button_states = states

    def _on_rule_selection(self, _event: object = None) -> None:
        self._set_control_enabled(self._remove_dir_btn, bool(self._dir_list.curselection()))
        self._set_control_enabled(self._remove_ignore_btn, bool(self._ign_list.curselection()))

    def _restore_pre_adjustment_volume(self, paths: list[str]) -> None:
        for path in paths:
            if normalize_path(path) in self._undoable_exes:
                self._engine.undo_game_volume(path)
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_live_undo_volume(self) -> None:
        self._restore_pre_adjustment_volume([path for path, _name in self._selected_lives()])

    def _on_game_undo_volume(self) -> None:
        self._restore_pre_adjustment_volume(self._selected_game_paths())

    def _on_live_select(self, _event: object) -> None:
        if self._refreshing_ui:
            return
        self._schedule_selection_controls()
        sel = self._live_tree.selection()
        self._live_count_var.set(f"{len(sel)} 件選択中" if len(sel) > 1 else "")
        if not sel:
            return
        vals = self._live_tree.item(sel[0], "values")
        if vals and len(vals) >= 3:
            try:
                pct = max(1, int(str(vals[2]).removesuffix("%")))
                self._live_vol_var.set(pct)
                self._live_vol_lbl.configure(text=f"{pct}%")
            except ValueError:
                pass

    def _on_live_remeasure(self) -> None:
        for exe_path, _name in self._selected_lives():
            self._engine.remeasure_game(exe_path)
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_live_add_game(self) -> None:
        for exe_path, name in self._selected_lives():
            self._engine.add_game(exe_path, name)

    def _on_live_ignore(self) -> None:
        for exe_path, _name in self._selected_lives():
            self._engine.ignore_exe(exe_path)

    def _on_live_toggle_inactive_mute(self) -> None:
        items = self._selected_lives()
        if not items:
            return
        # 複数選択時は先頭の状態を反転した値にそろえる
        entry = self._engine.settings.get_game(items[0][0])
        new_val = not entry.mute_when_inactive if entry is not None else True
        for exe_path, name in items:
            self._engine.set_game_mute_when_inactive(exe_path, new_val, display_name=name)

    def _on_live_set_target_ref(self) -> None:
        item = self._selected_live()
        if item:
            self._apply_target_from_exe(item[0])

    def _on_live_set_volume(self) -> None:
        for exe_path, name in self._selected_lives():
            self._engine.set_game_volume(
                exe_path, self._live_vol_var.get() / 100.0, display_name=name, locked=True
            )

    def _selected_game_paths(self) -> list[str]:
        return [path for iid in self._games_tree.selection()
                if (path := self._games_map.get(iid))]

    def _selected_game_path(self) -> str | None:
        paths = self._selected_game_paths()
        return paths[0] if paths else None

    def _on_game_select(self, _event: object) -> None:
        if self._refreshing_ui:
            return
        self._schedule_selection_controls()
        sel = self._games_tree.selection()
        self._game_count_var.set(f"{len(sel)} 件選択中" if len(sel) > 1 else "")
        if not sel:
            return
        vals = self._games_tree.item(sel[0], "values")
        if vals and len(vals) >= 3:
            try:
                pct = max(1, int(str(vals[2]).removesuffix("%")))
                self._game_vol_var.set(pct)
                self._game_vol_lbl.configure(text=f"{pct}%")
            except ValueError:
                pass

    def _on_game_toggle_enabled(self) -> None:
        paths = self._selected_game_paths()
        entry = self._engine.settings.get_game(paths[0]) if paths else None
        if entry is None:
            return
        # 複数選択時は先頭の状態を反転した値にそろえる
        new_val = not entry.enabled
        for path in paths:
            self._engine.set_game_enabled(path, new_val)

    def _on_game_remeasure(self) -> None:
        for path in self._selected_game_paths():
            self._engine.remeasure_game(path)
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_game_unlock(self) -> None:
        for path in self._selected_game_paths():
            self._engine.unlock_game(path)

    def _on_game_toggle_inactive_mute(self) -> None:
        paths = self._selected_game_paths()
        entry = self._engine.settings.get_game(paths[0]) if paths else None
        if entry is None:
            return
        new_val = not entry.mute_when_inactive
        for path in paths:
            self._engine.set_game_mute_when_inactive(path, new_val)

    def _on_game_set_target_ref(self) -> None:
        path = self._selected_game_path()
        if path:
            self._apply_target_from_exe(path)

    def _on_game_remove(self) -> None:
        paths = self._selected_game_paths()
        if not paths:
            return
        for path in paths:
            self._engine.remove_game(path)
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_game_set_volume(self) -> None:
        for path in self._selected_game_paths():
            self._engine.set_game_volume(path, self._game_vol_var.get() / 100.0, locked=True)

    def _on_add_dir(self) -> None:
        chosen = filedialog.askdirectory(parent=self._win, title="ゲームフォルダを選択")
        if chosen:
            self._add_dirs([chosen])

    def _add_dirs(self, candidates: list[str]) -> int:
        dirs = list(self._engine.settings.game_dirs)
        seen = {normalize_path(path).casefold() for path in dirs}
        added = 0
        for path in candidates:
            key = normalize_path(path).casefold()
            if key and key not in seen:
                dirs.append(path)
                seen.add(key)
                added += 1
        if added:
            self._engine.update_global_settings(game_dirs=dirs)
            self._apply_snapshot(self._engine.get_snapshot())
        return added

    def _on_discover_steam(self) -> None:
        added = self._add_dirs(discover_steam_game_dirs())
        if self._win:
            text = (f"対象フォルダに {added} 件追加しました。" if added
                    else "未登録の Steam フォルダは見つかりませんでした。")
            messagebox.showinfo("Steam フォルダを再検出", text, parent=self._win)

    def _on_remove_dir(self) -> None:
        sel = set(self._dir_list.curselection())
        if not sel:
            return
        dirs = [d for i, d in enumerate(self._engine.settings.game_dirs) if i not in sel]
        self._engine.update_global_settings(game_dirs=dirs)
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_add_ignore(self) -> None:
        exe = simpledialog.askstring(
            "除外 exe 追加",
            "除外する実行ファイル名（例: spotify.exe）を入力してください:",
            parent=self._win,
        )
        if not exe or not exe.strip():
            return
        igns = list(self._engine.settings.ignore_exes)
        igns.extend(x.lower() for x in re.split(r"[,\s;]+", exe) if x)
        self._engine.update_global_settings(ignore_exes=igns)

    def _on_remove_ignore(self) -> None:
        sel = set(self._ign_list.curselection())
        if not sel:
            return
        igns = [x for i, x in enumerate(self._engine.settings.ignore_exes) if i not in sel]
        self._engine.update_global_settings(ignore_exes=igns)
        self._apply_snapshot(self._engine.get_snapshot())
