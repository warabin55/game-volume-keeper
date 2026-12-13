"""設定画面の操作対象を指すチュートリアル。"""

from __future__ import annotations

import ctypes
import tkinter as tk
import tkinter.font as tkfont
from ctypes import wintypes
from tkinter import ttk
from typing import Callable, NamedTuple

from gvk import theme
from gvk.textwrap_ja import wrap_ja


class Step(NamedTuple):
    target: str
    tab: int | None
    title: str
    body: str


TUTORIAL_STEPS = (
    Step("target", 0, "目標音量を決める",
         "ゲームの音が鳴ると自動で計測し、目標音量を超えた分だけ下げます。"
         "小さな音はそのままです。調整した音量はゲームごとに記憶します。"),
    Step("chat", None, "会話中は雑談モードに",
         "「雑談モード」ボタン{chat}で、ゲーム音を一時的に下げます。"
         "もう一度押すと元の音量に戻ります。"),
    Step("remeasure", 0, "ゲーム音を再計測する",
         "ゲーム内の音量を変えたら、一覧からアプリを選んで「再計測」を押します。"
         "{remeasure}再計測すると手動固定も解除されます。"),
    Step("mute", 0, "裏画面のゲームだけ消音する",
         "ゲームを選んで「非アクティブ消音切替」を押します。"
         "裏画面や最小化中だけ自動でミュートし、ゲームに戻るとすぐに解除します。"),
    Step("folders", 2, "ゲームの対象フォルダを選ぶ",
         "別ドライブの Steam ライブラリも自動検出します。移動や追加後は「Steam フォルダを再検出」を押します。"
         "ほかのゲームは「フォルダ追加」で登録できます。"),
    Step("close", None, "× で閉じ方を選ぶ",
         "「トレイに最小化」で音量調整を続けるか、「アプリを終了」で停止します。"
         "どちらの場合も、次回の Windows 起動時に自動起動するかを選べます。"),
)

Rect = tuple[int, int, int, int]


class _MonitorInfo(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("monitor", wintypes.RECT),
                ("work", wintypes.RECT), ("flags", wintypes.DWORD)]


def work_area(win: tk.Toplevel, target: Rect) -> Rect:
    """対象に最も近いモニターの作業領域。左側の画面では座標が負になる。"""
    try:
        user = ctypes.windll.user32
        user.MonitorFromRect.restype = wintypes.HANDLE
        monitor = user.MonitorFromRect(ctypes.byref(wintypes.RECT(*target)), 2)
        info = _MonitorInfo()
        info.size = ctypes.sizeof(info)
        if user.GetMonitorInfoW(wintypes.HANDLE(monitor), ctypes.byref(info)):
            r = info.work
            return r.left, r.top, r.right, r.bottom
    except (AttributeError, OSError):
        pass
    return 0, 0, win.winfo_screenwidth(), win.winfo_screenheight()


def placement(target: Rect, area: Rect, width: int, height: int) -> tuple[int, int, int, bool]:
    """左上座標、矢印の水平位置、下側に表示するかを返す。"""
    left, top, right, bottom = area
    x1, y1, x2, y2 = target
    mid = (x1 + x2) // 2
    x = max(left, min(mid - width // 2, right - width))
    below = bottom - y2 >= height or bottom - y2 >= y1 - top
    y = max(top, min(y2 if below else y1 - height, bottom - height))
    return x, y, max(14, min(mid - x, width - 14)), below


class Tutorial:
    """ガイドの描画と移動を Tk スレッドだけで行う。"""

    def __init__(
        self, win: tk.Toplevel, notebook: ttk.Notebook, targets: dict[str, tk.Widget],
        on_finish: Callable[[], None],
    ) -> None:
        self.win = win
        self.notebook = notebook
        self.targets = targets
        self.on_finish = on_finish
        self.popup: tk.Toplevel | None = None
        self._pending: str | None = None
        win.bind("<Configure>", self._follow, add="+")
        win.bind("<Map>", self._follow, add="+")
        win.bind("<Unmap>", self._hide, add="+")
        notebook.bind("<<NotebookTabChanged>>", self._follow, add="+")
        # 初回表示とタブ切替では、親より遅れて子の座標が確定する。
        for widget in targets.values():
            widget.bind("<Configure>", self._follow, add="+")
            widget.bind("<Map>", self._follow, add="+")

    def start(self, chat: str, remeasure: str) -> None:
        self.close()
        self._keys = {
            "chat": f"または {chat}" if chat else "（雑談ホットキーは無効）",
            "remeasure": (f"{remeasure} なら起動中の対象ゲームをまとめて再計測できます。"
                          if remeasure else "再計測ホットキーは基本設定で指定できます。"),
        }
        popup = self.popup = tk.Toplevel(self.win)
        popup.bind("<Destroy>", self._on_popup_destroy, add="+")
        popup.withdraw()
        popup.overrideredirect(True)
        popup.transient(self.win)
        transparent = "#FF00FF"
        popup.attributes("-transparentcolor", transparent)
        self.canvas = tk.Canvas(popup, bg=transparent, highlightthickness=0)
        self.canvas.pack()
        self.body = tk.Frame(self.canvas, bg=theme.CARD, highlightbackground=theme.ACCENT,
                             highlightthickness=2, padx=18, pady=14)
        self.heading = ttk.Label(self.body, style="Heading.TLabel")
        self.heading.pack(anchor=tk.W)
        self.description = ttk.Label(self.body, justify=tk.LEFT)
        self.description.pack(fill=tk.X, pady=(8, 14))
        bar = ttk.Frame(self.body)
        bar.pack(fill=tk.X)
        self.counter = ttk.Label(bar, foreground="#88B3FF", font=("Segoe UI", 10, "bold"))
        self.counter.pack(side=tk.LEFT)
        self.next_button = ttk.Button(bar, style="Primary.TButton", command=self.advance)
        self.next_button.pack(side=tk.RIGHT)
        ttk.Button(bar, text="スキップ", command=self.finish).pack(side=tk.RIGHT, padx=8)
        self.index = -1
        self.advance()

    def advance(self) -> None:
        self.index += 1
        if self.index == len(TUTORIAL_STEPS):
            self.finish()
            return
        step = TUTORIAL_STEPS[self.index]
        if step.tab is not None:
            self.notebook.select(step.tab)
        self.counter.configure(text=f"{self.index + 1} / {len(TUTORIAL_STEPS)}")
        self.heading.configure(text=step.title)
        font = tkfont.Font(root=self.description, font=ttk.Style(self.description).lookup("TLabel", "font")
                           or "TkDefaultFont")
        self.description.configure(text=wrap_ja(step.body.format(**self._keys), font, 340))
        self.next_button.configure(text="完了" if self.index + 1 == len(TUTORIAL_STEPS) else "次へ")
        self._schedule()

    def finish(self) -> None:
        self.close()
        self.on_finish()

    def close(self) -> None:
        if self._pending is not None:
            self.win.after_cancel(self._pending)
            self._pending = None
        if self.popup is not None:
            self.popup.destroy()

    def _on_popup_destroy(self, event: tk.Event) -> None:
        if event.widget is self.popup:
            self.popup = None
            self.canvas = self.body = self.heading = self.description = None
            self.counter = self.next_button = None

    def _hide(self, event: tk.Event) -> None:
        if event.widget == self.win and self.popup:
            self.popup.withdraw()

    def _follow(self, event: tk.Event) -> None:
        if self.popup and event.widget in (
            self.win, self.notebook, self.targets.get(TUTORIAL_STEPS[self.index].target)
        ):
            self._schedule()

    def _schedule(self) -> None:
        if self._pending is None:
            self._pending = self.win.after_idle(self._position)

    def _position(self) -> None:
        self._pending = None
        popup = self.popup
        if popup is None or not self.win.winfo_viewable():
            return
        step = TUTORIAL_STEPS[self.index]
        if step.tab is not None and self.notebook.index("current") != step.tab:
            self.notebook.select(step.tab)
            return
        self.win.update_idletasks()
        if step.target == "close":
            x = self.win.winfo_rootx() + self.win.winfo_width() - 24
            y = self.win.winfo_rooty()
            target = (x, y - 30, x, y)
        else:
            widget = self.targets[step.target]
            x, y = widget.winfo_rootx(), widget.winfo_rooty()
            target = (x, y, x + widget.winfo_width(), y + widget.winfo_height())
        tail = 13
        width = max(384, self.body.winfo_reqwidth())
        height = self.body.winfo_reqheight() + tail
        area = work_area(self.win, target)
        # 上下に余裕があるときも、なるべく設定画面の中に収める。
        y1 = max(area[1], self.win.winfo_rooty())
        y2 = min(area[3], self.win.winfo_rooty() + self.win.winfo_height())
        if max(target[1] - y1, y2 - target[3]) >= height:
            area = area[0], y1, area[2], y2
        left, top, tip, below = placement(target, area, width, height)
        self.canvas.configure(width=width, height=height)
        self.canvas.delete("all")
        base, point = (tail, 0) if below else (height - tail, height)
        self.canvas.create_polygon(tip - tail, base, tip, point, tip + tail, base,
                                   fill=theme.ACCENT)
        self.canvas.create_window(0, tail if below else 0, anchor=tk.NW, width=width,
                                  window=self.body)
        popup.geometry(f"{width}x{height}+{left}+{top}")
        popup.deiconify()
        popup.lift()
