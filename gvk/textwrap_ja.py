"""日本語文を文節に近い区切りで折り返す（Tk の wraplength は任意の文字で改行するため）。"""

from __future__ import annotations

import re
import tkinter.font as tkfont

# 直後で改行してよい文字（句読点・閉じ括弧）
_BREAK_AFTER = "。、，．！？）」』】"
# 行頭に置かない文字（禁則）
_NO_LINE_START = set("。、，．！？）」』】ー・:;,.)!?ゃゅょっぁぃぅぇぉ")
_HIRAGANA = re.compile(r"[ぁ-ん]")


def _segments(text: str) -> list[str]:
    """句読点・閉じ括弧の直後と、ひらがな→漢字/カナ/英数の切れ目で細かく区切る。"""
    parts: list[str] = []
    buf = ""
    for ch in text:
        if buf and _HIRAGANA.match(buf[-1]) and not _HIRAGANA.match(ch) \
                and ch not in _NO_LINE_START and ch != " ":
            parts.append(buf)
            buf = ""
        buf += ch
        if ch in _BREAK_AFTER:
            parts.append(buf)
            buf = ""
    if buf:
        parts.append(buf)
    return parts


def _chunks(text: str) -> list[str]:
    """文節に近い単位。句読点で区切った節を基本単位とし、節は後で必要なら細分化する。"""
    clauses: list[str] = []
    buf = ""
    for ch in text:
        buf += ch
        if ch in _BREAK_AFTER:
            clauses.append(buf)
            buf = ""
    if buf:
        clauses.append(buf)
    return clauses


def wrap_ja(text: str, font: tkfont.Font, max_px: int) -> str:
    """text を max_px 幅に収まるよう、読点・句点を優先した位置で改行して返す。"""
    lines_out: list[str] = []
    for paragraph in text.split("\n"):
        line = ""
        for clause in _chunks(paragraph):
            if font.measure(line + clause) <= max_px:
                line += clause
                continue
            if line:
                lines_out.append(line)
                line = ""
            if font.measure(clause) <= max_px:
                line = clause
                continue
            # 1 節が 1 行を超える場合のみ、文節に近い切れ目で細分化する
            for seg in _segments(clause):
                if font.measure(line + seg) <= max_px:
                    line += seg
                    continue
                if line:
                    lines_out.append(line)
                    line = ""
                while font.measure(seg) > max_px:  # 最後の手段: 文字単位（禁則つき）
                    n = len(seg)
                    while n > 1 and font.measure(seg[:n]) > max_px:
                        n -= 1
                    while n > 1 and n < len(seg) and seg[n] in _NO_LINE_START:
                        n -= 1
                    lines_out.append(seg[:n])
                    seg = seg[n:]
                line = seg
        lines_out.append(line)
    return "\n".join(lines_out)
