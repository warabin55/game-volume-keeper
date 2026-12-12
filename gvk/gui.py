"""GameVolumeKeeper 設定・リアルタイム監視 GUI（trayhost.tk.TkThread 上で動作）。"""

from __future__ import annotations

import logging
import sys
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, messagebox, simpledialog, ttk
from typing import Callable, Literal

from trayhost.tk import TkThread

from gvk import __version__, startup, theme
from gvk.config import db_to_linear, discover_steam_game_dirs, normalize_path
from gvk.engine import EngineSnapshot, VolumeKeeperEngine
from gvk.tutorial import Tutorial, work_area
from gvk.updater import UpdateInfo

log = logging.getLogger(__name__)


def _format_target_db_label(db: float) -> str:
    """目標 dBFS と標準ゲーム(-12 dBFS)換算の目安ミキサー%を返す。"""
    est_pct = min(100.0, db_to_linear(min(0.0, db - (-12.0))) * 100.0)
    if est_pct < 10.0:
        return f"{db:.0f} dB (目安 {est_pct:.1f}%)"
    return f"{db:.0f} dB (目安 {est_pct:.0f}%)"


def _format_pct(vol: float) -> str:
    pct = vol * 100.0
    if pct < 10.0:
        return f"{pct:.1f}%"
    return f"{pct:.0f}%"


Column = tuple[str, str, int, Literal["w", "center", "e"]]

_STATUS_LABEL = {
    "measuring": "計測中",
    "locked": "固定済み",
    "disabled": "無効",
    "ignored": "除外",
    "unmanaged": "未対象",
}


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
    ) -> None:
        self._tk = tk_thread
        self._engine = engine
        self._get_hotkey_status = get_hotkey_status
        self._get_remeasure_status = get_remeasure_status
        self._on_exit_app = on_exit_app
        self._dialog: tk.Toplevel | None = None
        self._startup_var: tk.BooleanVar | None = None
        self._key_states: list[ttk.Label] = []
        self._tutorial: Tutorial | None = None
        self._get_update_info = get_update_info
        self._on_check_update = on_check_update
        self._win: tk.Toplevel | None = None
        self._after_id: str | None = None
        self._refreshing_ui: bool = False

    def open(self, start_tutorial: bool = False) -> None:
        def show(root: tk.Tk) -> None:
            try:
                self._open_on_tk(root, start_tutorial)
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
        if self._after_id is not None:
            win.after_cancel(self._after_id)
            self._after_id = None
        if self._tutorial is not None:
            self._tutorial.close()
            self._tutorial = None
        # 破棄済みの子ウィジェットも Tcl インタープリターを参照する。
        # TkThread 終了後にメインスレッドで最後の参照が外れないよう、ここで解放する。
        self._key_states.clear()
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
                except Exception:
                    pass
                break
        win.withdraw()
        win.protocol("WM_DELETE_WINDOW", lambda: self._confirm_close(root))
        theme.apply_theme(win)
        self._build_ui(win)
        self._tutorial = Tutorial(win, self._notebook, {
            "target": self._target_scale, "chat": self._chat_btn,
            "remeasure": self._remeasure_btn, "mute": self._mute_btn, "folders": self._steam_btn,
        }, self._engine.complete_tutorial)
        self._refresh_ui()
        win.update_idletasks()
        width = max(880, win.winfo_reqwidth())
        height = max(550, win.winfo_reqheight())
        win.minsize(width, height)
        win.geometry(f"{max(width, 1000)}x{max(height, 675)}")
        theme.dark_titlebar(win)
        win.deiconify()
        if start_tutorial:
            self._start_tutorial()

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
        self._bypass_btn = ttk.Button(top, command=self._on_toggle_bypass)
        self._bypass_btn.pack(side=tk.RIGHT)
        self._chat_btn = ttk.Button(top, command=self._on_toggle_chat)
        self._chat_btn.pack(side=tk.RIGHT)
        ttk.Button(top, text="チュートリアル", command=self._start_tutorial).pack(
            side=tk.RIGHT, padx=8)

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
        ttk.Label(header, textvariable=self._update_status_var, style="Muted.TLabel").pack(
            side=tk.RIGHT, padx=10)

        controls = ttk.Frame(cfg)
        controls.pack(fill=tk.X, padx=16)
        levels = ttk.Frame(controls)
        levels.pack(side=tk.LEFT, fill=tk.X, expand=True)
        levels.columnconfigure(0, weight=1)
        self._target_db_var = tk.DoubleVar(win, value=snap.target_db)
        self._duck_db_var = tk.DoubleVar(win, value=snap.chat_mode_duck_db)
        ttk.Label(levels, text="目標音量 (dBFS)").grid(row=0, column=0, sticky=tk.W)
        self._target_db_label = ttk.Label(
            levels, text=_format_target_db_label(snap.target_db), foreground="#88B3FF"
        )
        self._target_db_label.grid(row=0, column=1, sticky=tk.E)
        self._target_scale = ttk.Scale(
            levels, from_=-54.0, to=-6.0, variable=self._target_db_var,
            command=lambda v: self._target_db_label.config(text=_format_target_db_label(float(v))),
        )
        ttk.Label(levels, text="雑談モード減衰量").grid(row=2, column=0, sticky=tk.W, pady=(6, 0))
        self._duck_db_label = ttk.Label(
            levels, text=f"{snap.chat_mode_duck_db:+.0f} dB", foreground="#88B3FF"
        )
        self._duck_db_label.grid(row=2, column=1, sticky=tk.E, pady=(6, 0))
        duck_scale = ttk.Scale(
            levels, from_=-30.0, to=-3.0, variable=self._duck_db_var,
            command=lambda v: self._duck_db_label.config(text=f"{float(v):+.0f} dB"),
        )
        for row, scale in ((1, self._target_scale), (3, duck_scale)):
            scale.grid(row=row, column=0, columnspan=2, sticky=tk.EW, pady=2)
            scale.bind("<ButtonRelease-1>", lambda _e: self._on_apply_global())

        keys = ttk.Frame(controls)
        keys.pack(side=tk.RIGHT, padx=(30, 0))
        self._hotkey_var = tk.StringVar(win, value=snap.chat_mode_hotkey)
        self._remeasure_var = tk.StringVar(win, value=snap.remeasure_hotkey)
        for i, (title, var) in enumerate((
            ("雑談ホットキー", self._hotkey_var), ("再計測ホットキー", self._remeasure_var)
        )):
            ttk.Label(keys, text=title).grid(row=i, column=0, sticky=tk.W)
            ttk.Entry(keys, textvariable=var, width=19, font=("Segoe UI", 10)).grid(
                row=i, column=1, padx=10, pady=5)
            state = ttk.Label(keys, width=9, anchor=tk.E)
            state.grid(row=i, column=2, sticky=tk.E)
            self._key_states.append(state)

        actions = ttk.Frame(cfg)
        actions.pack(fill=tk.X, padx=16, pady=(8, 14))
        ttk.Label(actions, text="ホットキーは空欄で無効にできます。", style="Muted.TLabel").pack(
            side=tk.LEFT)
        ttk.Button(actions, text="基本設定を適用", style="Primary.TButton",
                   command=self._on_apply_global).pack(side=tk.RIGHT)
        ttk.Button(actions, text="全ゲームへ適用（固定解除）",
                   command=lambda: self._on_apply_global(unlock_all=True)).pack(side=tk.RIGHT, padx=8)

        nb = self._notebook = ttk.Notebook(win)
        nb.pack(fill=tk.BOTH, expand=True, padx=18, pady=(0, 16))
        self._build_live_tab(nb)
        self._build_games_tab(nb)
        self._build_rules_tab(nb)

    @staticmethod
    def _table(tab: ttk.Frame, columns: tuple[Column, ...]) -> ttk.Treeview:
        area = ttk.Frame(tab)
        area.pack(fill=tk.BOTH, expand=True)
        cols = tuple(col[0] for col in columns)
        tree = ttk.Treeview(area, columns=cols, show="headings", selectmode="browse", height=4)
        for col, label, width, anchor in columns:
            tree.heading(col, text=label)
            tree.column(col, width=width, anchor=anchor)
        tree.tag_configure("odd", background="#1D2028")
        scroll = ttk.Scrollbar(area, command=tree.yview)
        tree.configure(yscrollcommand=scroll.set)
        scroll.pack(side=tk.RIGHT, fill=tk.Y)
        tree.pack(fill=tk.BOTH, expand=True)
        return tree

    def _build_live_tab(self, nb: ttk.Notebook) -> None:
        tab = ttk.Frame(nb, padding=12)
        nb.add(tab, text="起動中の音声アプリ")
        tree = self._live_tree = self._table(tab, (
            ("name", "アプリ名", 164, tk.W), ("status", "状態", 180, tk.CENTER),
            ("cur_vol", "現在音量", 78, tk.E), ("saved_vol", "記憶音量", 78, tk.E),
            ("raw_db", "計測ピーク", 92, tk.E), ("device", "出力デバイス", 180, tk.W),
        ))
        self._live_map: dict[str, tuple[str, str]] = {}
        tree.bind("<<TreeviewSelect>>", self._on_live_select)

        bar = ttk.Frame(tab, padding=(0, 10, 0, 0))
        bar.pack(fill=tk.X)
        self._remeasure_btn = ttk.Button(bar, text="再計測", command=self._on_live_remeasure)
        self._remeasure_btn.pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(bar, text="対象に追加", command=self._on_live_add_game).pack(side=tk.LEFT)
        ttk.Button(bar, text="除外", command=self._on_live_ignore).pack(side=tk.LEFT, padx=6)
        self._mute_btn = ttk.Button(
            bar, text="非アクティブ消音切替", command=self._on_live_toggle_inactive_mute
        )
        self._mute_btn.pack(side=tk.LEFT)
        ttk.Button(bar, text="この音量を目標基準にする", command=self._on_live_set_target_ref).pack(
            side=tk.LEFT, padx=6)
        self._live_vol_var, self._live_vol_lbl = self._volume_bar(
            tab, 100, "固定", self._on_live_set_volume)

    def _build_games_tab(self, nb: ttk.Notebook) -> None:
        tab = ttk.Frame(nb, padding=12)
        nb.add(tab, text="記憶済みゲーム一覧")
        tree = self._games_tree = self._table(tab, (
            ("name", "ゲーム名", 178, tk.W), ("enabled", "有効", 52, tk.CENTER),
            ("vol", "記憶音量", 78, tk.E), ("raw_db", "計測ピーク", 90, tk.E),
            ("mode", "方式", 78, tk.CENTER), ("bg_mute", "非アクティブ消音", 118, tk.CENTER),
            ("last_seen", "最終検出", 150, tk.CENTER),
        ))
        self._games_map: dict[str, str] = {}
        tree.bind("<<TreeviewSelect>>", self._on_game_select)

        bar = ttk.Frame(tab, padding=(0, 10, 0, 0))
        bar.pack(fill=tk.X)
        for label, command in (
            ("有効/無効", self._on_game_toggle_enabled), ("再計測", self._on_game_remeasure),
            ("固定解除", self._on_game_unlock), ("非アクティブ消音", self._on_game_toggle_inactive_mute),
            ("目標基準にする", self._on_game_set_target_ref),
        ):
            ttk.Button(bar, text=label, command=command).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(bar, text="削除", style="Danger.TButton", command=self._on_game_remove).pack(
            side=tk.RIGHT)
        self._game_vol_var, self._game_vol_lbl = self._volume_bar(
            tab, 5, "保存", self._on_game_set_volume)

    @staticmethod
    def _volume_bar(
        tab: ttk.Frame, value: int, action: str, command: Callable[[], None]
    ) -> tuple[tk.DoubleVar, ttk.Label]:
        bar = ttk.Frame(tab, padding=(0, 8, 0, 0))
        bar.pack(fill=tk.X)
        ttk.Label(bar, text="手動音量").pack(side=tk.LEFT)
        var = tk.DoubleVar(tab, value=value)
        label = ttk.Label(bar, text=f"{value}%", width=6, anchor=tk.E)
        ttk.Scale(bar, from_=1.0, to=100.0, variable=var,
                  command=lambda v: label.config(text=f"{float(v):.0f}%")).pack(
                      side=tk.LEFT, fill=tk.X, expand=True, padx=12)
        label.pack(side=tk.LEFT, padx=(0, 10))
        ttk.Button(bar, text=action, command=command).pack(side=tk.LEFT)
        return var, label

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
        ttk.Button(lbar, text="フォルダ追加", command=self._on_add_dir).pack(side=tk.LEFT)
        ttk.Button(lbar, text="削除", command=self._on_remove_dir).pack(side=tk.LEFT, padx=6)
        self._steam_btn = ttk.Button(lbar, text="Steam フォルダを再検出",
                                     command=self._on_discover_steam)
        self._steam_btn.pack(side=tk.RIGHT)
        self._dir_list = theme.listbox(left)

        # 右: 除外 exe
        right = ttk.LabelFrame(paned, text="除外する実行ファイル（exe名）", padding=6)
        paned.add(right, weight=1)
        rbar = ttk.Frame(right, padding=(0, 6, 0, 0))
        rbar.pack(side=tk.BOTTOM, fill=tk.X)
        self._ign_list = theme.listbox(right)
        ttk.Button(rbar, text="除外追加", command=self._on_add_ignore).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(rbar, text="削除", command=self._on_remove_ignore).pack(side=tk.LEFT)

    # --- 定期リフレッシュ（ウィンドウ表示中のみ 1 秒間隔） ---

    def _refresh_ui(self) -> None:
        if self._win is None or not self._win.winfo_exists():
            return
        snap = self._engine.get_snapshot()
        self._apply_snapshot(snap)
        self._after_id = self._win.after(1000, self._refresh_ui)

    def _apply_snapshot(self, snap: EngineSnapshot) -> None:
        if snap.bypass:
            st, color = "バイパス中", theme.MUTED
        elif snap.chat_mode:
            st, color = f"雑談モード  {snap.chat_mode_duck_db:+.0f} dB", theme.WARNING
        elif snap.measuring_count > 0:
            st, color = f"計測中  {snap.measuring_count} 件", theme.ACCENT
        else:
            st, color = f"稼働中  ·  対象 {snap.managed_active_count} 件", theme.SUCCESS
        self._status_var.set(f"●  {st}")
        self._badge.configure(foreground=color)
        if getattr(self, "_update_status_var", None) is not None:
            info = self._get_update_info() if self._get_update_info else None
            if info is not None and info.has_update:
                self._update_status_var.set(f"v{__version__} → v{info.latest_version} あり")
                if hasattr(self, "_update_btn"):
                    self._update_btn.config(text=f"v{info.latest_version} へ更新")
            else:
                self._update_status_var.set(f"v{__version__}")
                if hasattr(self, "_update_btn"):
                    self._update_btn.config(text="アップデート確認")

        self._chat_btn.config(text=f"雑談モード  {'ON' if snap.chat_mode else 'OFF'}",
                              style="Chat.TButton" if snap.chat_mode else "TButton")
        self._bypass_btn.config(text=f"バイパス  {'ON' if snap.bypass else 'OFF'}")
        for state, spec, registered in (
            (self._key_states[0], snap.chat_mode_hotkey, self._get_hotkey_status),
            (self._key_states[1], snap.remeasure_hotkey, self._get_remeasure_status),
        ):
            if not spec.strip():
                state.configure(text="無効", foreground=theme.MUTED)
            elif registered:
                if registered():
                    state.configure(text="登録済み", foreground=theme.SUCCESS)
                else:
                    state.configure(text="登録失敗", foreground=theme.DANGER)

        # 起動中セッション一覧の更新（スライダー巻き戻し防止のためインプレース更新＆ガード）
        self._refreshing_ui = True
        try:
            self._live_map.clear()
            desired_live_ids: list[str] = []
            for i, s in enumerate(snap.sessions):
                st_text = _STATUS_LABEL.get(s.status, s.status)
                if s.status == "measuring":
                    st_text = f"計測中 {int(s.measure_progress * 100)}%"
                if s.auto_muted:
                    st_text += " [消音]"
                elif s.mute_when_inactive:
                    st_text += " [BG消音ON]"
                if not s.active:
                    st_text += " (無音)"
                iid = s.session_key
                desired_live_ids.append(iid)
                self._live_map[iid] = (s.exe_path, s.display_name)
                vals = (
                    s.display_name,
                    st_text,
                    _format_pct(s.current_volume),
                    _format_pct(s.saved_volume) if s.saved_volume is not None else "-",
                    f"{s.measured_raw_db:.1f} dB" if s.measured_raw_db is not None else "-",
                    s.device_name,
                )
                tags = ("odd",) if i % 2 else ()
                if self._live_tree.exists(iid):
                    self._live_tree.item(iid, values=vals, tags=tags)
                else:
                    self._live_tree.insert("", tk.END, iid=iid, values=vals, tags=tags)
            for existing in list(self._live_tree.get_children()):
                if existing not in self._live_map:
                    self._live_tree.delete(existing)
            for idx, iid in enumerate(desired_live_ids):
                if self._live_tree.exists(iid):
                    self._live_tree.move(iid, "", idx)

            # 記憶済みゲーム一覧の更新（インプレース更新）
            self._games_map.clear()
            desired_game_ids: list[str] = []
            for i, g in enumerate(snap.games):
                iid = g.exe_path
                desired_game_ids.append(iid)
                self._games_map[iid] = g.exe_path
                vals = (
                    g.display_name,
                    "ON" if g.enabled else "OFF",
                    _format_pct(g.volume),
                    f"{g.measured_raw_db:.1f} dB" if g.measured_raw_db is not None else "-",
                    "手動固定" if g.locked else "自動計測",
                    "ON" if g.mute_when_inactive else "OFF",
                    g.last_seen or "-",
                )
                tags = ("odd",) if i % 2 else ()
                if self._games_tree.exists(iid):
                    self._games_tree.item(iid, values=vals, tags=tags)
                else:
                    self._games_tree.insert("", tk.END, iid=iid, values=vals, tags=tags)
            for existing in list(self._games_tree.get_children()):
                if existing not in self._games_map:
                    self._games_tree.delete(existing)
            for idx, iid in enumerate(desired_game_ids):
                if self._games_tree.exists(iid):
                    self._games_tree.move(iid, "", idx)
        finally:
            self._refreshing_ui = False

        # フォルダ・除外リスト（要素が変わったときのみ再描画）
        cur_dirs = list(self._dir_list.get(0, tk.END))
        if cur_dirs != snap.game_dirs:
            self._dir_list.delete(0, tk.END)
            for d in snap.game_dirs:
                self._dir_list.insert(tk.END, d)

        cur_igns = list(self._ign_list.get(0, tk.END))
        if cur_igns != snap.ignore_exes:
            self._ign_list.delete(0, tk.END)
            for x in snap.ignore_exes:
                self._ign_list.insert(tk.END, x)

    # --- UI イベントハンドラ ---

    def _on_toggle_chat(self) -> None:
        self._engine.toggle_chat_mode()
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_toggle_bypass(self) -> None:
        self._engine.toggle_bypass()
        self._apply_snapshot(self._engine.get_snapshot())

    def _on_apply_global(self, unlock_all: bool = False) -> None:
        self._engine.update_global_settings(
            target_db=round(self._target_db_var.get(), 1),
            chat_mode_duck_db=round(self._duck_db_var.get(), 1),
            chat_mode_hotkey=self._hotkey_var.get().strip(),
            remeasure_hotkey=self._remeasure_var.get().strip(),
            unlock_all_games=unlock_all,
        )
        self._apply_snapshot(self._engine.get_snapshot())

    def _apply_target_from_exe(self, exe_path: str) -> None:
        if self._win is None:
            return
        new_target = self._engine.set_target_from_game(exe_path, unlock_all=True)
        if new_target is None:
            messagebox.showinfo(
                "目標基準の設定",
                "このゲームはまだ音量計測が完了していません。先に「再計測」を実行してください。",
                parent=self._win,
            )
            return
        self._target_db_var.set(new_target)
        self._target_db_label.config(text=_format_target_db_label(new_target))
        self._apply_snapshot(self._engine.get_snapshot())

    def _selected_live(self) -> tuple[str, str] | None:
        sel = self._live_tree.selection()
        if not sel:
            return None
        return self._live_map.get(sel[0])

    def _on_live_select(self, _event: object) -> None:
        if self._refreshing_ui:
            return
        sel = self._live_tree.selection()
        if not sel:
            return
        vals = self._live_tree.item(sel[0], "values")
        if vals and len(vals) >= 3:
            try:
                pct = float(str(vals[2]).rstrip("%"))
                self._live_vol_var.set(pct)
                self._live_vol_lbl.config(text=f"{pct:.0f}%")
            except ValueError:
                pass

    def _on_live_remeasure(self) -> None:
        item = self._selected_live()
        if item:
            self._engine.remeasure_game(item[0])

    def _on_live_add_game(self) -> None:
        item = self._selected_live()
        if item:
            self._engine.add_game(item[0], item[1])

    def _on_live_ignore(self) -> None:
        item = self._selected_live()
        if item:
            self._engine.ignore_exe(item[0])

    def _on_live_toggle_inactive_mute(self) -> None:
        item = self._selected_live()
        if not item:
            return
        entry = self._engine.settings.get_game(item[0])
        new_val = not entry.mute_when_inactive if entry is not None else True
        self._engine.set_game_mute_when_inactive(item[0], new_val, display_name=item[1])

    def _on_live_set_target_ref(self) -> None:
        item = self._selected_live()
        if item:
            self._apply_target_from_exe(item[0])

    def _on_live_set_volume(self) -> None:
        item = self._selected_live()
        if item:
            self._engine.set_game_volume(
                item[0], self._live_vol_var.get() / 100.0, display_name=item[1], locked=True
            )

    def _selected_game_path(self) -> str | None:
        sel = self._games_tree.selection()
        if not sel:
            return None
        return self._games_map.get(sel[0])

    def _on_game_select(self, _event: object) -> None:
        if self._refreshing_ui:
            return
        sel = self._games_tree.selection()
        if not sel:
            return
        vals = self._games_tree.item(sel[0], "values")
        if vals and len(vals) >= 3:
            try:
                pct = float(str(vals[2]).rstrip("%"))
                self._game_vol_var.set(pct)
                self._game_vol_lbl.config(text=f"{pct:.0f}%")
            except ValueError:
                pass

    def _on_game_toggle_enabled(self) -> None:
        path = self._selected_game_path()
        if not path:
            return
        entry = self._engine.settings.get_game(path)
        if entry is not None:
            self._engine.set_game_enabled(path, not entry.enabled)

    def _on_game_remeasure(self) -> None:
        path = self._selected_game_path()
        if path:
            self._engine.remeasure_game(path)

    def _on_game_unlock(self) -> None:
        path = self._selected_game_path()
        if path:
            self._engine.unlock_game(path)

    def _on_game_toggle_inactive_mute(self) -> None:
        path = self._selected_game_path()
        if not path:
            return
        entry = self._engine.settings.get_game(path)
        if entry is not None:
            self._engine.set_game_mute_when_inactive(path, not entry.mute_when_inactive)

    def _on_game_set_target_ref(self) -> None:
        path = self._selected_game_path()
        if path:
            self._apply_target_from_exe(path)

    def _on_game_remove(self) -> None:
        path = self._selected_game_path()
        if path:
            self._engine.remove_game(path)

    def _on_game_set_volume(self) -> None:
        path = self._selected_game_path()
        if path:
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
        sel = self._dir_list.curselection()
        if not sel:
            return
        idx = sel[0]
        dirs = list(self._engine.settings.game_dirs)
        if 0 <= idx < len(dirs):
            dirs.pop(idx)
            self._engine.update_global_settings(game_dirs=dirs)

    def _on_add_ignore(self) -> None:
        exe = simpledialog.askstring(
            "除外 exe 追加",
            "除外する実行ファイル名（例: spotify.exe）を入力してください:",
            parent=self._win,
        )
        if not exe or not exe.strip():
            return
        igns = list(self._engine.settings.ignore_exes)
        igns.append(exe.strip().lower())
        self._engine.update_global_settings(ignore_exes=igns)

    def _on_remove_ignore(self) -> None:
        sel = self._ign_list.curselection()
        if not sel:
            return
        idx = sel[0]
        igns = list(self._engine.settings.ignore_exes)
        if 0 <= idx < len(igns):
            igns.pop(idx)
            self._engine.update_global_settings(ignore_exes=igns)
