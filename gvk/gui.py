"""GameVolumeKeeper 設定・リアルタイム監視 GUI（trayhost.tk.TkThread 上で動作）。"""

from __future__ import annotations

import logging
import sys
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, messagebox, simpledialog, ttk
from typing import Callable

from trayhost.tk import TkThread

from gvk import __version__
from gvk.config import db_to_linear
from gvk.engine import EngineSnapshot, VolumeKeeperEngine
from gvk.startup import is_startup_enabled, set_startup_enabled
from gvk.updater import UpdateInfo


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

log = logging.getLogger(__name__)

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
    ) -> None:
        self._tk = tk_thread
        self._engine = engine
        self._get_hotkey_status = get_hotkey_status
        self._get_update_info = get_update_info
        self._on_check_update = on_check_update
        self._win: tk.Toplevel | None = None
        self._after_id: str | None = None
        self._refreshing_ui: bool = False

    def open(self) -> None:
        self._tk.call(self._open_on_tk)

    def close(self) -> None:
        self._tk.call(self._close_on_tk)

    def _close_on_tk(self, _root: tk.Tk) -> None:
        if self._win is not None:
            try:
                if self._after_id is not None:
                    self._win.after_cancel(self._after_id)
            except Exception:
                pass
            self._after_id = None
            try:
                self._win.destroy()
            except Exception:
                pass
            self._win = None
        # Tk スレッド上で Variable 参照を解放し、終了時の MainThread GC 警告を防ぐ
        for attr in (
            "_status_var",
            "_target_db_var",
            "_duck_db_var",
            "_hotkey_var",
            "_hotkey_state_var",
            "_live_vol_var",
            "_game_vol_var",
            "_startup_var",
            "_update_status_var",
        ):
            if hasattr(self, attr):
                setattr(self, attr, None)

    def _open_on_tk(self, root: tk.Tk) -> None:
        if self._win is not None and self._win.winfo_exists():
            self._win.deiconify()
            self._win.lift()
            self._win.focus_force()
            return

        win = tk.Toplevel(root)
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
        win.geometry("860x620")
        win.minsize(760, 520)
        win.protocol("WM_DELETE_WINDOW", lambda: self._close_on_tk(root))
        self._win = win

        self._build_ui(win)
        self._refresh_ui()

    def _build_ui(self, win: tk.Toplevel) -> None:
        snap = self._engine.get_snapshot()

        # --- 上部ステータス・クイック操作バー ---
        top = ttk.Frame(win, padding=(12, 10, 12, 6))
        top.pack(fill=tk.X)

        self._status_var = tk.StringVar(value="")
        ttk.Label(top, textvariable=self._status_var, font=("Yu Gothic UI", 11, "bold")).pack(
            side=tk.LEFT
        )

        self._bypass_btn = ttk.Button(top, text="バイパス: OFF", command=self._on_toggle_bypass)
        self._bypass_btn.pack(side=tk.RIGHT, padx=(6, 0))

        self._chat_btn = ttk.Button(top, text="雑談モード: OFF", command=self._on_toggle_chat)
        self._chat_btn.pack(side=tk.RIGHT, padx=(6, 0))

        # --- グローバル設定 ---
        cfg = ttk.LabelFrame(win, text="基本設定", padding=(12, 8))
        cfg.pack(fill=tk.X, padx=12, pady=(0, 8))

        # 目標音量 dB
        row1 = ttk.Frame(cfg)
        row1.pack(fill=tk.X, pady=2)
        ttk.Label(row1, text="目標音量 (dBFS):", width=20).pack(side=tk.LEFT)
        self._target_db_var = tk.DoubleVar(value=snap.target_db)
        self._target_db_label = ttk.Label(
            row1, text=_format_target_db_label(snap.target_db), width=20
        )
        target_scale = ttk.Scale(
            row1,
            from_=-54.0,
            to=-6.0,
            variable=self._target_db_var,
            command=lambda v: self._target_db_label.config(
                text=_format_target_db_label(float(v))
            ),
        )
        target_scale.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=6)
        target_scale.bind("<ButtonRelease-1>", lambda _e: self._on_apply_global(unlock_all=False))
        self._target_db_label.pack(side=tk.LEFT)

        # 雑談モード減衰量 dB
        row2 = ttk.Frame(cfg)
        row2.pack(fill=tk.X, pady=2)
        ttk.Label(row2, text="雑談モード減衰量:", width=20).pack(side=tk.LEFT)
        self._duck_db_var = tk.DoubleVar(value=snap.chat_mode_duck_db)
        self._duck_db_label = ttk.Label(
            row2, text=f"{snap.chat_mode_duck_db:+.0f} dB", width=20
        )
        duck_scale = ttk.Scale(
            row2,
            from_=-30.0,
            to=-3.0,
            variable=self._duck_db_var,
            command=lambda v: self._duck_db_label.config(text=f"{float(v):+.0f} dB"),
        )
        duck_scale.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=6)
        duck_scale.bind("<ButtonRelease-1>", lambda _e: self._on_apply_global(unlock_all=False))
        self._duck_db_label.pack(side=tk.LEFT)

        # ホットキー & 保存ボタン
        row3 = ttk.Frame(cfg)
        row3.pack(fill=tk.X, pady=(4, 0))
        ttk.Label(row3, text="雑談モードホットキー:", width=20).pack(side=tk.LEFT)
        self._hotkey_var = tk.StringVar(value=snap.chat_mode_hotkey)
        ttk.Entry(row3, textvariable=self._hotkey_var, width=20).pack(side=tk.LEFT, padx=(6, 8))
        self._hotkey_state_var = tk.StringVar(value="")
        ttk.Label(row3, textvariable=self._hotkey_state_var).pack(side=tk.LEFT)
        ttk.Button(
            row3,
            text="全ゲームへ適用(固定解除)",
            command=lambda: self._on_apply_global(unlock_all=True),
        ).pack(side=tk.RIGHT, padx=(6, 0))
        ttk.Button(
            row3,
            text="基本設定を適用",
            command=lambda: self._on_apply_global(unlock_all=False),
        ).pack(side=tk.RIGHT)

        # Windows スタートアップ自動起動 & アップデート確認
        row4 = ttk.Frame(cfg)
        row4.pack(fill=tk.X, pady=(6, 0))
        self._startup_var = tk.BooleanVar(value=is_startup_enabled())
        ttk.Checkbutton(
            row4,
            text="Windows 起動時に自動起動",
            variable=self._startup_var,
            command=self._on_toggle_startup,
        ).pack(side=tk.LEFT)

        if self._on_check_update is not None:
            self._update_btn = ttk.Button(
                row4, text="アップデート確認", command=self._on_check_update
            )
            self._update_btn.pack(side=tk.RIGHT)
        self._update_status_var = tk.StringVar(value=f"v{__version__}")
        ttk.Label(row4, textvariable=self._update_status_var).pack(side=tk.RIGHT, padx=(0, 8))

        # --- タブ ---
        nb = ttk.Notebook(win)
        nb.pack(fill=tk.BOTH, expand=True, padx=12, pady=(0, 10))

        self._build_live_tab(nb)
        self._build_games_tab(nb)
        self._build_rules_tab(nb)

    def _build_live_tab(self, nb: ttk.Notebook) -> None:
        tab = ttk.Frame(nb, padding=8)
        nb.add(tab, text="起動中の音声アプリ")

        cols = ("name", "status", "cur_vol", "saved_vol", "raw_db", "device")
        tree = ttk.Treeview(tab, columns=cols, show="headings", selectmode="browse")
        tree.heading("name", text="アプリ名")
        tree.heading("status", text="状態")
        tree.heading("cur_vol", text="現在音量")
        tree.heading("saved_vol", text="記憶音量")
        tree.heading("raw_db", text="計測ピーク")
        tree.heading("device", text="出力デバイス")
        tree.column("name", width=180)
        tree.column("status", width=95, anchor=tk.CENTER)
        tree.column("cur_vol", width=80, anchor=tk.E)
        tree.column("saved_vol", width=80, anchor=tk.E)
        tree.column("raw_db", width=90, anchor=tk.E)
        tree.column("device", width=240)
        tree.pack(fill=tk.BOTH, expand=True)
        self._live_tree = tree
        self._live_map: dict[str, tuple[str, str]] = {}  # iid -> (exe_path, display_name)

        bar = ttk.Frame(tab, padding=(0, 8, 0, 0))
        bar.pack(fill=tk.X)
        ttk.Button(bar, text="再計測", command=self._on_live_remeasure).pack(
            side=tk.LEFT, padx=(0, 4)
        )
        ttk.Button(bar, text="対象に追加", command=self._on_live_add_game).pack(
            side=tk.LEFT, padx=(0, 4)
        )
        ttk.Button(bar, text="除外", command=self._on_live_ignore).pack(
            side=tk.LEFT, padx=(0, 4)
        )
        ttk.Button(
            bar, text="非アクティブ消音切替", command=self._on_live_toggle_inactive_mute
        ).pack(side=tk.LEFT, padx=(0, 4))
        ttk.Button(
            bar, text="この音量を目標基準にする", command=self._on_live_set_target_ref
        ).pack(side=tk.LEFT, padx=(0, 4))

        # 手動音量微調整
        ttk.Label(bar, text="手動:").pack(side=tk.LEFT, padx=(10, 2))
        self._live_vol_var = tk.DoubleVar(value=100.0)
        self._live_vol_lbl = ttk.Label(bar, text="100%", width=5)
        ttk.Scale(
            bar,
            from_=1.0,
            to=100.0,
            variable=self._live_vol_var,
            command=lambda v: self._live_vol_lbl.config(text=f"{float(v):.0f}%"),
            length=110,
        ).pack(side=tk.LEFT)
        self._live_vol_lbl.pack(side=tk.LEFT, padx=3)
        ttk.Button(bar, text="固定", command=self._on_live_set_volume).pack(side=tk.LEFT)

        tree.bind("<<TreeviewSelect>>", self._on_live_select)

    def _build_games_tab(self, nb: ttk.Notebook) -> None:
        tab = ttk.Frame(nb, padding=8)
        nb.add(tab, text="記憶済みゲーム一覧")

        cols = ("name", "enabled", "vol", "raw_db", "mode", "bg_mute", "last_seen")
        tree = ttk.Treeview(tab, columns=cols, show="headings", selectmode="browse")
        tree.heading("name", text="ゲーム名")
        tree.heading("enabled", text="有効")
        tree.heading("vol", text="記憶音量")
        tree.heading("raw_db", text="計測ピーク")
        tree.heading("mode", text="方式")
        tree.heading("bg_mute", text="非アクティブ消音")
        tree.heading("last_seen", text="最終検出")
        tree.column("name", width=185)
        tree.column("enabled", width=55, anchor=tk.CENTER)
        tree.column("vol", width=75, anchor=tk.E)
        tree.column("raw_db", width=85, anchor=tk.E)
        tree.column("mode", width=75, anchor=tk.CENTER)
        tree.column("bg_mute", width=105, anchor=tk.CENTER)
        tree.column("last_seen", width=145, anchor=tk.CENTER)
        tree.pack(fill=tk.BOTH, expand=True)
        self._games_tree = tree
        self._games_map: dict[str, str] = {}  # iid -> exe_path

        bar = ttk.Frame(tab, padding=(0, 8, 0, 0))
        bar.pack(fill=tk.X)
        ttk.Button(bar, text="有効/無効", command=self._on_game_toggle_enabled).pack(
            side=tk.LEFT, padx=(0, 4)
        )
        ttk.Button(bar, text="再計測", command=self._on_game_remeasure).pack(
            side=tk.LEFT, padx=(0, 4)
        )
        ttk.Button(bar, text="固定解除", command=self._on_game_unlock).pack(
            side=tk.LEFT, padx=(0, 4)
        )
        ttk.Button(
            bar, text="非アクティブ消音", command=self._on_game_toggle_inactive_mute
        ).pack(side=tk.LEFT, padx=(0, 4))
        ttk.Button(
            bar, text="目標基準にする", command=self._on_game_set_target_ref
        ).pack(side=tk.LEFT, padx=(0, 4))
        ttk.Button(bar, text="削除", command=self._on_game_remove).pack(
            side=tk.LEFT, padx=(0, 4)
        )

        ttk.Label(bar, text="手動:").pack(side=tk.LEFT, padx=(10, 2))
        self._game_vol_var = tk.DoubleVar(value=5.0)
        self._game_vol_lbl = ttk.Label(bar, text="5%", width=5)
        ttk.Scale(
            bar,
            from_=1.0,
            to=100.0,
            variable=self._game_vol_var,
            command=lambda v: self._game_vol_lbl.config(text=f"{float(v):.0f}%"),
            length=110,
        ).pack(side=tk.LEFT)
        self._game_vol_lbl.pack(side=tk.LEFT, padx=3)
        ttk.Button(bar, text="保存", command=self._on_game_set_volume).pack(side=tk.LEFT)

        tree.bind("<<TreeviewSelect>>", self._on_game_select)

    def _build_rules_tab(self, nb: ttk.Notebook) -> None:
        tab = ttk.Frame(nb, padding=8)
        nb.add(tab, text="対象フォルダ・除外設定")

        paned = ttk.Panedwindow(tab, orient=tk.HORIZONTAL)
        paned.pack(fill=tk.BOTH, expand=True)

        # 左: ゲーム検出フォルダ
        left = ttk.LabelFrame(paned, text="自動検出するゲームフォルダ", padding=6)
        paned.add(left, weight=1)
        self._dir_list = tk.Listbox(left)
        self._dir_list.pack(fill=tk.BOTH, expand=True)
        lbar = ttk.Frame(left, padding=(0, 6, 0, 0))
        lbar.pack(fill=tk.X)
        ttk.Button(lbar, text="フォルダ追加", command=self._on_add_dir).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(lbar, text="削除", command=self._on_remove_dir).pack(side=tk.LEFT)

        # 右: 除外 exe
        right = ttk.LabelFrame(paned, text="除外する実行ファイル（exe名）", padding=6)
        paned.add(right, weight=1)
        self._ign_list = tk.Listbox(right)
        self._ign_list.pack(fill=tk.BOTH, expand=True)
        rbar = ttk.Frame(right, padding=(0, 6, 0, 0))
        rbar.pack(fill=tk.X)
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
            st = "状態: バイパス中（自動調整停止）"
        elif snap.chat_mode:
            st = f"状態: 雑談モード ON ({snap.chat_mode_duck_db:+.0f} dB)"
        elif snap.measuring_count > 0:
            st = f"状態: 音量計測中 ({snap.measuring_count}件)"
        else:
            st = f"状態: 稼働中（アクティブ対象 {snap.managed_active_count}件）"
        self._status_var.set(st)
        if getattr(self, "_startup_var", None) is not None:
            self._startup_var.set(is_startup_enabled())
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

        self._chat_btn.config(text=f"雑談モード: {'ON' if snap.chat_mode else 'OFF'}")
        self._bypass_btn.config(text=f"バイパス: {'ON' if snap.bypass else 'OFF'}")

        if self._get_hotkey_status is not None:
            if not snap.chat_mode_hotkey:
                self._hotkey_state_var.set("（無効）")
            elif self._get_hotkey_status():
                self._hotkey_state_var.set("（登録済み）")
            else:
                self._hotkey_state_var.set("（登録失敗・競合）")

        # 起動中セッション一覧の更新（スライダー巻き戻し防止のためインプレース更新＆ガード）
        self._refreshing_ui = True
        try:
            self._live_map.clear()
            desired_live_ids: list[str] = []
            for s in snap.sessions:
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
                if self._live_tree.exists(iid):
                    self._live_tree.item(iid, values=vals)
                else:
                    self._live_tree.insert("", tk.END, iid=iid, values=vals)
            for existing in list(self._live_tree.get_children()):
                if existing not in self._live_map:
                    self._live_tree.delete(existing)
            for idx, iid in enumerate(desired_live_ids):
                if self._live_tree.exists(iid):
                    self._live_tree.move(iid, "", idx)

            # 記憶済みゲーム一覧の更新（インプレース更新）
            self._games_map.clear()
            desired_game_ids: list[str] = []
            for g in snap.games:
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
                if self._games_tree.exists(iid):
                    self._games_tree.item(iid, values=vals)
                else:
                    self._games_tree.insert("", tk.END, iid=iid, values=vals)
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

    def _on_toggle_startup(self) -> None:
        desired = bool(self._startup_var.get())
        try:
            actual = set_startup_enabled(desired)
            self._startup_var.set(actual)
        except OSError as exc:
            messagebox.showerror("スタートアップ設定エラー", f"設定を変更できませんでした:\n{exc}")
            self._startup_var.set(is_startup_enabled())

    def _on_apply_global(self, unlock_all: bool = False) -> None:
        self._engine.update_global_settings(
            target_db=round(self._target_db_var.get(), 1),
            chat_mode_duck_db=round(self._duck_db_var.get(), 1),
            chat_mode_hotkey=self._hotkey_var.get().strip(),
            unlock_all_games=unlock_all,
        )
        self._apply_snapshot(self._engine.get_snapshot())

    def _apply_target_from_exe(self, exe_path: str) -> None:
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
        if not chosen:
            return
        dirs = list(self._engine.settings.game_dirs)
        if chosen not in dirs:
            dirs.append(chosen)
            self._engine.update_global_settings(game_dirs=dirs)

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
