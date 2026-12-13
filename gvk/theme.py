"""設定画面、確認ダイアログ、ガイド共通の配色とウィンドウ装飾。"""

from __future__ import annotations

import ctypes
import tkinter as tk
from ctypes import wintypes
from tkinter import ttk

BG = "#181A20"
CARD = "#22252E"
BORDER = "#323746"
TEXT = "#F1F3F5"
MUTED = "#9BA3B4"
ACCENT = "#4C8DFF"
SUCCESS = "#3FB97C"
WARNING = "#F59E0B"
DANGER = "#EF4444"
FONT = ("Yu Gothic UI", 10)
HEADING = ("Yu Gothic UI", 12, "bold")


def dark_titlebar(win: tk.Toplevel) -> None:
    """Tk の外枠にダークモードを適用。古い Windows では標準のままにする。"""
    try:
        win.update_idletasks()
        get_parent = ctypes.windll.user32.GetParent
        get_parent.restype = wintypes.HWND
        hwnd = wintypes.HWND(get_parent(wintypes.HWND(win.winfo_id())))
        enabled = wintypes.BOOL(1)
        for attr in (20, 19):
            if ctypes.windll.dwmapi.DwmSetWindowAttribute(
                hwnd, attr, ctypes.byref(enabled), ctypes.sizeof(enabled)
            ) == 0:
                break
    except (OSError, AttributeError, tk.TclError):
        pass


def apply_theme(win: tk.Toplevel) -> None:
    style = ttk.Style(win)
    style.theme_use("clam")
    win.configure(bg=BG)
    style.configure(".", background=CARD, foreground=TEXT, font=FONT, bordercolor=BORDER,
                    lightcolor=BORDER, darkcolor=BORDER, focuscolor=ACCENT)
    style.configure("Page.TFrame", background=BG)
    style.configure("Title.TLabel", background=BG, font=("Segoe UI", 15, "bold"))
    style.configure("Heading.TLabel", font=HEADING)
    style.configure("Muted.TLabel", foreground=MUTED)
    style.configure("TLabelframe.Label", font=("Yu Gothic UI", 10, "bold"))
    style.configure("TEntry", fieldbackground=BG, insertcolor=TEXT, padding=6)
    style.map("TEntry", bordercolor=[("focus", ACCENT)])
    style.configure("TCheckbutton", indicatorbackground=BG, indicatorforeground=TEXT)
    style.map("TCheckbutton", background=[("active", CARD)],
              indicatorbackground=[("selected", ACCENT), ("!selected", BG)])
    style.configure("TButton", padding=(12, 6), width=0, relief="flat", borderwidth=0)
    for name, base, hover, fg in (
        ("TButton", BORDER, "#434B60", TEXT),
        ("Primary.TButton", ACCENT, "#75A7FF", "#08152C"),
        ("Danger.TButton", "#502B33", "#75313B", "#FFB2B2"),
        ("Chat.TButton", WARNING, "#FFBC48", BG),
    ):
        style.configure(name, background=base, foreground=fg)
        style.map(name, background=[("pressed", "#5976A7"), ("active", hover)],
                  foreground=[("disabled", MUTED), ("pressed", TEXT)])
    style.configure("TNotebook", background=BG, borderwidth=0, tabmargins=0)
    style.configure("TNotebook.Tab", padding=(18, 8), background=BG, foreground=MUTED,
                    font=("Yu Gothic UI", 10, "bold"), borderwidth=0)
    style.map("TNotebook.Tab", background=[("selected", CARD), ("active", BORDER)],
              foreground=[("selected", "#88B3FF"), ("active", TEXT)],
              lightcolor=[("selected", ACCENT)], bordercolor=[("selected", ACCENT)])
    style.configure("TScale", background=ACCENT, troughcolor=BORDER, borderwidth=0,
                    gripcount=0, sliderlength=18, lightcolor=ACCENT, darkcolor=ACCENT)
    style.map("TScale", background=[("active", "#88B3FF")])
    style.configure("TScrollbar", background=BORDER, troughcolor=BG, arrowcolor=MUTED,
                    arrowsize=12, gripcount=0)
    style.map("TScrollbar", background=[("active", "#4A5267")])
    style.configure("Treeview", background=BG, fieldbackground=BG, rowheight=32,
                    borderwidth=0, foreground=TEXT)
    style.configure("Treeview.Cell", padding=(6, 0))
    style.map("Treeview", background=[("selected", "#284D83")], foreground=[("selected", TEXT)])
    style.configure("Treeview.Heading", background=BORDER, foreground=TEXT,
                    relief="flat", padding=(4, 6), font=("Yu Gothic UI", 10, "bold"))
    style.map("Treeview.Heading", background=[("active", "#434B60")])


def card(parent: tk.Misc) -> tk.Frame:
    return tk.Frame(parent, bg=CARD, highlightthickness=1, highlightbackground=BORDER)


def listbox(parent: tk.Misc) -> tk.Listbox:
    box = tk.Listbox(parent, font=FONT, height=4, bg=BG, fg=TEXT, selectbackground="#284D83",
                     selectforeground=TEXT, relief="flat", highlightthickness=1,
                     highlightbackground=BORDER, highlightcolor=ACCENT, activestyle="none",
                     selectmode=tk.EXTENDED, exportselection=False)
    scroll = ttk.Scrollbar(parent, command=box.yview)
    box.configure(yscrollcommand=scroll.set)
    scroll.pack(side=tk.RIGHT, fill=tk.Y)
    box.pack(fill=tk.BOTH, expand=True)
    return box
