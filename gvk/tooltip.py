"""設定画面のウィジェットにマウスホバー説明（ツールチップ）を付ける。"""

from __future__ import annotations

import tkinter as tk
import tkinter.font as tkfont
from typing import Callable

from gvk import theme
from gvk.textwrap_ja import wrap_ja

_DELAY_MS = 450
_WRAP_PX = 360


class Tooltip:
    """ホバー後に少し待ってから説明を表示し、離れる・クリックで消す。"""

    def __init__(self, widget: tk.Misc, text: str, enabled: Callable[[], bool]) -> None:
        self.widget = widget
        self.text = text
        self._enabled = enabled
        self._after_id: str | None = None
        self.popup: tk.Toplevel | None = None
        widget.bind("<Enter>", self._schedule, add="+")
        widget.bind("<Leave>", self.hide, add="+")
        widget.bind("<ButtonPress>", self.hide, add="+")
        widget.bind("<Destroy>", self.hide, add="+")

    def _schedule(self, _event: object = None) -> None:
        self._cancel()
        if self._enabled():
            self._after_id = self.widget.after(_DELAY_MS, self.show)

    def _cancel(self) -> None:
        if self._after_id is not None:
            try:
                self.widget.after_cancel(self._after_id)
            except tk.TclError:
                pass
            self._after_id = None

    def show(self) -> None:
        self._after_id = None
        if self.popup is not None or not self._enabled():
            return
        try:
            if not self.widget.winfo_viewable():
                return
            popup = tk.Toplevel(self.widget)
        except tk.TclError:
            return
        self.popup = popup
        popup.withdraw()
        popup.overrideredirect(True)
        popup.attributes("-topmost", True)
        font = tkfont.Font(root=popup, font=theme.FONT)
        tk.Label(
            popup, text=wrap_ja(self.text, font, _WRAP_PX), justify=tk.LEFT,
            bg=theme.BORDER, fg=theme.TEXT, font=font, padx=8, pady=5,
        ).pack()
        popup.update_idletasks()
        x = self.widget.winfo_rootx() + 8
        y = self.widget.winfo_rooty() + self.widget.winfo_height() + 4
        # 画面右端・下端からはみ出さないよう補正する
        sw, sh = popup.winfo_screenwidth(), popup.winfo_screenheight()
        pw, ph = popup.winfo_reqwidth(), popup.winfo_reqheight()
        x = max(0, min(x, sw - pw - 4))
        if y + ph > sh:
            y = max(0, self.widget.winfo_rooty() - ph - 4)
        popup.geometry(f"+{x}+{y}")
        popup.deiconify()

    def hide(self, _event: object = None) -> None:
        self._cancel()
        if self.popup is not None:
            try:
                self.popup.destroy()
            except tk.TclError:
                pass
            self.popup = None
