"""設定画面、確認ダイアログ、ガイド共通の配色とウィンドウ装飾。"""

from __future__ import annotations

import ctypes
import tkinter as tk
from ctypes import wintypes
from tkinter import ttk

from PIL import Image, ImageDraw, ImageTk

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


def _win_function(dll, name, result, *args):
    fn = getattr(dll, name)
    fn.argtypes = args
    fn.restype = result
    return fn


def dark_titlebar(win: tk.Toplevel) -> None:
    """Apply a dark Windows title bar and small top-level window corners."""
    try:
        win.update_idletasks()
        user32 = ctypes.windll.user32
        ancestor = _win_function(user32, "GetAncestor", wintypes.HWND, wintypes.HWND, wintypes.UINT)
        hwnd = ancestor(win.winfo_id(), 2)  # GA_ROOT: the native Tk wrapper.
        if not hwnd:
            return
        set_attribute = _win_function(
            ctypes.windll.dwmapi, "DwmSetWindowAttribute", ctypes.c_long,
            wintypes.HWND, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD,
        )
        enabled = wintypes.BOOL(1)
        for attr in (20, 19):
            if set_attribute(hwnd, attr, ctypes.byref(enabled), ctypes.sizeof(enabled)) == 0:
                break
        corners = ctypes.c_int(3)  # DWMWCP_ROUNDSMALL
        # Older Windows ignores this preference. Do not set a window region:
        # doing so changes native caption controls and the normal resize frame.
        set_attribute(hwnd, 33, ctypes.byref(corners), ctypes.sizeof(corners))
    except (OSError, AttributeError, tk.TclError):
        pass


def _rounded_image(root: tk.Misc, radius: int, background: str, border: str | None = None):
    size = 2 * radius + 6
    # Oversample the corner for a clean alpha edge; ttk stretches only the center.
    factor = 3
    image = Image.new("RGBA", (size * factor, size * factor))
    ImageDraw.Draw(image).rounded_rectangle(
        (0, 0, size * factor - 1, size * factor - 1),
        radius=radius * factor, fill=background, outline=border, width=factor if border else 1,
    )
    return ImageTk.PhotoImage(
        image.resize((size, size), Image.Resampling.LANCZOS), master=root,
    )


def _round_button(style: ttk.Style, win: tk.Toplevel, name: str, base: str, hover: str) -> None:
    root = win._root()
    images = getattr(root, "_gvk_button_images", None)
    if images is None:
        images = root._gvk_button_images = {}

        def release(event: tk.Event) -> None:
            if event.widget is root:
                images.clear()

        root.bind("<Destroy>", release, add="+")
    element = f"Gvk.{name}.rounded"
    if element not in images:
        radius = max(4, round(6 * win.winfo_fpixels("1i") / 96))
        pressed = "#5976A7"
        colors = (
            (base, None), (CARD, BORDER), (pressed, ACCENT), (pressed, None),
            (hover, ACCENT), (hover, None), (base, ACCENT),
        )
        variants = tuple(_rounded_image(root, radius, fill, outline) for fill, outline in colors)
        style.element_create(
            element, "image", variants[0],
            ("disabled", variants[1]), ("pressed", "focus", variants[2]),
            ("pressed", variants[3]), ("active", "focus", variants[4]),
            ("active", variants[5]), ("focus", variants[6]),
            border=radius + 1, padding=0, sticky="nsew",
        )
        images[element] = variants
    style.layout(name, [
        (element, {"sticky": "nswe", "children": [
            ("Button.padding", {"sticky": "nswe", "children": [
                ("Button.label", {"sticky": "nswe"}),
            ]}),
        ]}),
    ])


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
    style.configure("HotkeyCapture.TEntry", fieldbackground=CARD, foreground=TEXT)
    style.map("HotkeyCapture.TEntry", fieldbackground=[("readonly", CARD)],
              foreground=[("readonly", TEXT)], bordercolor=[("focus", ACCENT)])
    style.configure("HotkeyReset.TButton", font=("Segoe UI Symbol", 11), padding=(5, 4))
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
        # Tk also paints a rectangular widget background underneath its layout.
        # Match it to the surface, not to the fill in the rounded image.
        style.configure(name, background=CARD, foreground=fg)
        style.map(name, background=[("disabled", CARD), ("!disabled", CARD)],
                  foreground=[("disabled", MUTED), ("pressed", TEXT)])
        _round_button(style, win, name, base, hover)
    for name in ("Page.TButton", "Page.Chat.TButton"):
        style.configure(name, background=BG)
        style.map(name, background=[("disabled", BG), ("!disabled", BG)])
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
