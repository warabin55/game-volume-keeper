"""日本語文を読みやすい位置で折り返す（Tk の wraplength は任意の文字で改行するため）。

方針:
- 文（。！？）ごとに行を改める。
- 1 文が幅を超える場合は、文節に近い切れ目（読点・閉じ括弧の後、開き括弧の前、
  ひらがな→漢字/カナ/英数の境）から、行の長さがそろうように分割する。
- 数文字だけはみ出す程度なら折り返さず 1 行のままにする。
"""

from __future__ import annotations

import re
import tkinter.font as tkfont

_SENTENCE_END = "。！？"
_BREAK_AFTER = "。、，．！？）」』】"  # 直後で改行してよい文字
_BREAK_BEFORE = "（「『【"  # 直前で改行してよい文字
_NO_LINE_START = set("。、，．！？）」』】ー・:;,.)!?ゃゅょっぁぃぅぇぉ")
_NO_BREAK_BEFORE = set("間中時後前内外分")  # 直前の語と一体で読む形式名詞
_HIRAGANA = re.compile(r"[ぁ-ん]")
_SLACK_CHARS = 3  # この文字数分までのはみ出しは折り返さない


def _sentences(paragraph: str) -> list[str]:
    out: list[str] = []
    buf = ""
    for ch in paragraph:
        buf += ch
        if ch in _SENTENCE_END:
            out.append(buf)
            buf = ""
    if buf:
        out.append(buf)
    return out


def _segments(sentence: str) -> list[str]:
    """改行候補位置で区切った断片に分ける。"""
    parts: list[str] = []
    buf = ""
    for ch in sentence:
        if buf and (
            ch in _BREAK_BEFORE
            or (_HIRAGANA.match(buf[-1]) and not _HIRAGANA.match(ch)
                and ch not in _NO_LINE_START and ch not in _NO_BREAK_BEFORE and ch != " ")
        ):
            parts.append(buf)
            buf = ""
        buf += ch
        if ch in _BREAK_AFTER:
            parts.append(buf)
            buf = ""
    if buf:
        parts.append(buf)
    return parts


def _split_chars(seg: str, font: tkfont.Font, limit: int) -> list[str]:
    """1 断片が幅を超える場合の最終手段（文字単位・禁則つき）。"""
    pieces: list[str] = []
    while font.measure(seg) > limit:
        n = len(seg)
        while n > 1 and font.measure(seg[:n]) > limit:
            n -= 1
        while n > 1 and n < len(seg) and seg[n] in _NO_LINE_START:
            n -= 1
        pieces.append(seg[:n])
        seg = seg[n:]
    if seg:
        pieces.append(seg)
    return pieces


def _wrap_sentence(sentence: str, font: tkfont.Font, max_px: int, slack: int) -> list[str]:
    limit = max_px + slack
    if font.measure(sentence) <= limit:
        return [sentence]
    segs: list[str] = []
    for seg in _segments(sentence):
        segs.extend(_split_chars(seg, font, limit) if font.measure(seg) > limit else [seg])
    n = len(segs)
    width = [[0] * (n + 1) for _ in range(n + 1)]
    for i in range(n):
        for j in range(i + 1, n + 1):
            width[i][j] = font.measure("".join(segs[i:j]))
    inf = 1 << 30
    tail_bias = font.measure("あ")
    for lines in range(2, n + 1):
        # best[k][j]: 先頭 j 断片を k 行に分けたときの最長行の最小値
        best = [[inf] * (n + 1) for _ in range(lines + 1)]
        prev = [[0] * (n + 1) for _ in range(lines + 1)]
        best[0][0] = 0
        for k in range(1, lines + 1):
            for j in range(k, n + 1):
                for i in range(k - 1, j):
                    # 最終行は 1 文字分重く評価し、同程度なら後ろの行を短く（前を長く）する
                    cand = max(best[k - 1][i], width[i][j] + (tail_bias if j == n else 0))
                    if cand < best[k][j]:
                        best[k][j], prev[k][j] = cand, i
        if best[lines][n] <= limit + tail_bias:
            cuts, j = [], n
            for k in range(lines, 0, -1):
                cuts.append((prev[k][j], j))
                j = prev[k][j]
            return ["".join(segs[i:j]) for i, j in reversed(cuts)]
    return segs


def wrap_ja(text: str, font: tkfont.Font, max_px: int) -> str:
    """text を max_px 幅を目安に、文ごと・読みやすい位置で改行して返す。"""
    slack = font.measure("あ") * _SLACK_CHARS
    out: list[str] = []
    for paragraph in text.split("\n"):
        for sentence in _sentences(paragraph) or [""]:
            out.extend(_wrap_sentence(sentence, font, max_px, slack))
    return "\n".join(out)
