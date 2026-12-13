"""設定・ゲーム音量記憶・ゲーム自動判定ロジック。"""

from __future__ import annotations

import ctypes
import json
import math
import os
import re
import string
import sys
from dataclasses import asdict, dataclass, field
from datetime import datetime
from pathlib import Path

if sys.platform == "win32":
    import winreg
else:
    winreg = None

DEFAULT_TARGET_LUFS = -34.5
DEFAULT_CHAT_DUCK_DB = -12.0
DEFAULT_MEASURE_SAMPLES = 60  # 10Hz で有音フレーム 60 サンプル（約 6 秒）
DEFAULT_MIN_VOLUME = 0.005
DEFAULT_REMEASURE_HOTKEY = "Ctrl+Alt+F11"
DEFAULT_CHAT_HOTKEY = "Ctrl+Alt+F10"


def normalize_hotkey(spec: str) -> str:
    """ホットキー表記を 'Ctrl+Alt+F10' 形式へ統一する（修飾キーは先頭大文字、F キー・英字は大文字）。"""
    names = {"ctrl": "Ctrl", "control": "Ctrl", "alt": "Alt", "shift": "Shift", "win": "Win", "meta": "Win"}
    out = []
    for part in (p.strip() for p in (spec or "").split("+")):
        if not part:
            continue
        low = part.lower()
        if low in names:
            out.append(names[low])
        elif len(low) == 1 or (low[0] == "f" and low[1:].isdigit()):
            out.append(low.upper())
        else:
            out.append(low.capitalize())
    return "+".join(out)

# ゲーム以外の常駐・配信・通信・ブラウザ系は既定で除外
DEFAULT_IGNORE_EXES: list[str] = [
    "discord.exe",
    "discordptb.exe",
    "discordcanary.exe",
    "discordbotclient.exe",
    "obs64.exe",
    "obs32.exe",
    "obs-browser-page.exe",
    "chrome.exe",
    "msedge.exe",
    "msedgewebview2.exe",
    "firefox.exe",
    "brave.exe",
    "vivaldi.exe",
    "opera.exe",
    "comet.exe",
    "spotify.exe",
    "itunes.exe",
    "musicbee.exe",
    "foobar2000.exe",
    "vlc.exe",
    "mpv.exe",
    "voicemeeter.exe",
    "voicemeeterpro.exe",
    "voicemeeter8.exe",
    "voicemeeter8x64.exe",
    "prismlens.exe",
    "prismlenscore.exe",
    "nvidia broadcast.exe",
    "nvidia overlay.exe",
    "steam.exe",
    "steamwebhelper.exe",
    "explorer.exe",
    "audiodg.exe",
    "svchost.exe",
    "system",
    "python.exe",
    "pythonw.exe",
    "claude.exe",
    "chatgpt.exe",
    "antigravity ide.exe",
    "code.exe",
    "vrcx.exe",
    "vrc friend connect.exe",
    "teamviewer.exe",
    "anydesk.exe",
    "parsecd.exe",
    "mstsc.exe",
    "lghub_agent.exe",
    "inzonehub.exe",
    "xsoverlay.exe",
    "vrserver.exe",
    "vrmonitor.exe",
    "service.exe",
    "googleplaygamesservices.exe",
]

DEFAULT_GAME_DIR_CANDIDATES: list[str] = [
    r"C:\SquareEnix",
    r"C:\Riot Games",
    r"C:\Program Files\Epic Games",
    r"C:\Program Files (x86)\Epic Games",
    r"C:\XboxGames",
    r"C:\Program Files\Petit Planet Launcher\games",
    r"C:\Program Files\HoYoPlay\games",
]


def normalize_path(path: str) -> str:
    """実行ファイルパスを比較用に正規化する（小文字・バックスラッシュ統一）。"""
    if not path:
        return ""
    return os.path.normcase(os.path.normpath(path.strip()))


def db_to_linear(db: float) -> float:
    """dB を線形ゲイン（0.0〜1.0+）へ変換する。"""
    return 10.0 ** (db / 20.0)


def linear_to_db(linear: float, floor_db: float = -80.0) -> float:
    """線形ゲインを dB へ変換する。"""
    if linear <= 1e-6:
        return floor_db
    return max(floor_db, 20.0 * math.log10(linear))


def clamp(value: float, lo: float, hi: float) -> float:
    return max(lo, min(hi, value))


def _fixed_drives() -> list[Path]:
    """ドライブのルートだけを照会し、固定ディスクを列挙する。"""
    try:
        kernel = ctypes.windll.kernel32
        try:
            mask = kernel.GetLogicalDrives()
        except (AttributeError, OSError):
            mask = 0
        roots = (
            f"{letter}:\\" for i, letter in enumerate(string.ascii_uppercase)
            if not mask or mask & (1 << i)
        )
        return [Path(root) for root in roots if kernel.GetDriveTypeW(root) == 3]  # DRIVE_FIXED
    except (AttributeError, OSError):
        return [Path(os.environ.get("SystemDrive", "C:") + "\\")]


def _registry_steam_roots() -> list[Path]:
    roots = []
    if winreg is None:
        return roots
    for hive, subkey, name in (
        (winreg.HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
        (winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"),
        (winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"),
    ):
        try:
            with winreg.OpenKey(hive, subkey) as key:
                path, _ = winreg.QueryValueEx(key, name)
                if isinstance(path, str) and path.strip():
                    roots.append(Path(os.path.expandvars(path.strip())))
        except OSError:
            continue
    return roots


def _vdf_libraries(vdf_path: Path) -> list[Path]:
    try:
        text = vdf_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return []
    paths = []
    for match in re.finditer(r'(?i)//[^\r\n]*|"(?:path|\d+)"\s+"([^"\r\n]+)"', text):
        if not match[1]:
            continue
        path = Path(match[1].strip().replace("\\\\", "\\"))
        if path.is_absolute():  # apps セクション内の数値ペアは除く
            paths.append(path)
    return paths


def discover_steam_game_dirs(vdf_path: Path | None = None) -> list[str]:
    """レジストリ、固定ドライブの定番配置、Steam のライブラリ設定を調べる。"""
    if vdf_path is not None:
        libraries = _vdf_libraries(vdf_path)
    else:
        drives = _fixed_drives()
        roots = _registry_steam_roots()
        for drive in drives:
            roots.extend(drive / name for name in (
                "Program Files (x86)/Steam", "Program Files/Steam", "Steam", "Games/Steam"
            ))
        libraries = []
        for root in dict.fromkeys(roots):
            if root.is_dir():
                libraries.append(root)
                for folder in ("steamapps", "config"):
                    libraries.extend(_vdf_libraries(root / folder / "libraryfolders.vdf"))
        for drive in drives:
            libraries.extend((drive / "SteamLibrary", drive / "Games/SteamLibrary"))
    result: dict[str, str] = {}
    for library in libraries:
        common = os.path.normpath(library / "steamapps" / "common")
        key = normalize_path(common).casefold()
        if key not in result and (vdf_path is not None or Path(common).is_dir()):
            result[key] = common
    return list(result.values())


def default_game_dirs() -> list[str]:
    """既定のゲーム検出フォルダ一覧を構築する。"""
    result: list[str] = []
    for d in discover_steam_game_dirs():
        if d not in result:
            result.append(d)
    for d in DEFAULT_GAME_DIR_CANDIDATES:
        if Path(d).exists() and d not in result:
            result.append(d)
    return result


@dataclass
class GameEntry:
    """ゲームごとの音量記憶エントリ。"""

    exe_path: str
    display_name: str
    volume: float = 1.0  # 0.005〜1.00
    measured_lufs: float | None = None
    enabled: bool = True
    locked: bool = False  # True: ユーザーが手動固定（目標LUFS変更で上書きしない）
    mute_when_inactive: bool = False  # True: 非アクティブ（バックグラウンド）時に自動ミュート
    last_seen: str = ""

    def touch(self) -> None:
        self.last_seen = datetime.now().strftime("%Y-%m-%d %H:%M:%S")


@dataclass
class AppSettings:
    """アプリ全体の設定とゲーム別記憶。"""

    target_lufs: float = DEFAULT_TARGET_LUFS
    chat_mode_duck_db: float = DEFAULT_CHAT_DUCK_DB
    chat_mode_hotkey: str = DEFAULT_CHAT_HOTKEY
    measure_samples: int = DEFAULT_MEASURE_SAMPLES
    min_volume: float = DEFAULT_MIN_VOLUME
    auto_detect_dirs: bool = True
    game_dirs: list[str] = field(default_factory=default_game_dirs)
    ignore_exes: list[str] = field(default_factory=lambda: list(DEFAULT_IGNORE_EXES))
    games: dict[str, GameEntry] = field(default_factory=dict)
    remeasure_hotkey: str = DEFAULT_REMEASURE_HOTKEY
    tutorial_completed: bool = False
    show_tooltips: bool = True  # 設定画面のマウスホバー説明を表示する
    hide_ignored_sessions: bool = False  # 起動中アプリ一覧で「除外」状態を隠す

    def normalized_ignore_set(self) -> set[str]:
        return {x.strip().lower() for x in self.ignore_exes if x.strip()}

    def normalized_game_dirs(self) -> list[str]:
        dirs = []
        for d in self.game_dirs:
            nd = normalize_path(d)
            if nd and not nd.endswith(os.sep):
                nd += os.sep
            if nd:
                dirs.append(nd)
        return dirs

    def get_game(self, exe_path: str) -> GameEntry | None:
        return self.games.get(normalize_path(exe_path))

    def upsert_game(self, entry: GameEntry) -> GameEntry:
        key = normalize_path(entry.exe_path)
        entry.exe_path = key
        self.games[key] = entry
        return entry

    def remove_game(self, exe_path: str) -> bool:
        key = normalize_path(exe_path)
        return self.games.pop(key, None) is not None


def is_game_exe(exe_path: str, settings: AppSettings) -> tuple[bool, str]:
    """指定 exe が音量管理対象のゲームかどうか判定する。"""
    norm = normalize_path(exe_path)
    if not norm:
        return False, "empty"

    exe_name = os.path.basename(norm).lower()

    # 1. 明示登録済みなら最優先（enabled の有無は別判定）
    if norm in settings.games:
        return True, "registered"

    # 2. 除外リストに含まれていれば対象外
    if exe_name in settings.normalized_ignore_set():
        return False, "ignored"

    # 3. 登録済みゲームフォルダ配下ならゲームとみなす
    if settings.auto_detect_dirs:
        for gdir in settings.normalized_game_dirs():
            if norm.startswith(gdir):
                # ランチャーやクラッシュレポーター・テスト実行ファイルを弾く
                if any(
                    tok in exe_name
                    for tok in (
                        "crash",
                        "unins",
                        "setup",
                        "updater",
                        "redist",
                        "dxsetup",
                        "vc_redist",
                        "obs-nvenc-test",
                        "obs-amf-test",
                        "obs-qsv-test",
                        "get-graphics-offsets",
                    )
                ):
                    return False, "helper_exe"
                return True, "game_dir"

    return False, "unmatched"


def load_settings(config_path: Path) -> AppSettings:
    """JSON 設定ファイルを読み込む。存在しなければ既定値を生成する。"""
    if not config_path.exists():
        return AppSettings()
    try:
        raw = json.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return AppSettings(tutorial_completed=True)

    games: dict[str, GameEntry] = {}
    for k, v in (raw.get("games") or {}).items():
        if not isinstance(v, dict):
            continue
        nk = normalize_path(v.get("exe_path") or k)
        if not nk:
            continue
        games[nk] = GameEntry(
            exe_path=nk,
            display_name=str(v.get("display_name") or os.path.basename(nk)),
            volume=clamp(float(v.get("volume", 1.0)), DEFAULT_MIN_VOLUME, 1.0),
            measured_lufs=(
                float(v["measured_lufs"])
                if v.get("measured_lufs") is not None
                else None
            ),
            enabled=bool(v.get("enabled", True)),
            locked=bool(v.get("locked", False)),
            mute_when_inactive=bool(v.get("mute_when_inactive", False)),
            last_seen=str(v.get("last_seen", "")),
        )

    game_dirs = raw.get("game_dirs")
    if not isinstance(game_dirs, list):
        game_dirs = default_game_dirs()

    ignore_exes = raw.get("ignore_exes")
    if not isinstance(ignore_exes, list):
        ignore_exes = list(DEFAULT_IGNORE_EXES)

    return AppSettings(
        target_lufs=clamp(float(raw.get("target_lufs", DEFAULT_TARGET_LUFS)), -60.0, -1.0),
        chat_mode_duck_db=clamp(
            float(raw.get("chat_mode_duck_db", DEFAULT_CHAT_DUCK_DB)), -36.0, -1.0
        ),
        chat_mode_hotkey=normalize_hotkey(
            str(raw.get("chat_mode_hotkey", DEFAULT_CHAT_HOTKEY))
        ),
        remeasure_hotkey=normalize_hotkey(
            str(raw.get("remeasure_hotkey", DEFAULT_REMEASURE_HOTKEY))
        ),
        tutorial_completed=bool(raw.get("tutorial_completed", True)),
        show_tooltips=bool(raw.get("show_tooltips", True)),
        hide_ignored_sessions=bool(raw.get("hide_ignored_sessions", False)),
        measure_samples=max(10, int(raw.get("measure_samples", DEFAULT_MEASURE_SAMPLES))),
        min_volume=clamp(float(raw.get("min_volume", DEFAULT_MIN_VOLUME)), 0.005, 0.5),
        auto_detect_dirs=bool(raw.get("auto_detect_dirs", True)),
        game_dirs=[str(x) for x in game_dirs],
        ignore_exes=[str(x) for x in ignore_exes],
        games=games,
    )


def save_settings(config_path: Path, settings: AppSettings) -> None:
    """設定をアトミックに JSON へ保存する。"""
    config_path.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "target_lufs": round(settings.target_lufs, 2),
        "chat_mode_duck_db": round(settings.chat_mode_duck_db, 2),
        "chat_mode_hotkey": settings.chat_mode_hotkey,
        "remeasure_hotkey": settings.remeasure_hotkey,
        "tutorial_completed": settings.tutorial_completed,
        "show_tooltips": settings.show_tooltips,
        "hide_ignored_sessions": settings.hide_ignored_sessions,
        "measure_samples": settings.measure_samples,
        "min_volume": round(settings.min_volume, 4),
        "auto_detect_dirs": settings.auto_detect_dirs,
        "game_dirs": settings.game_dirs,
        "ignore_exes": settings.ignore_exes,
        "games": {k: asdict(v) for k, v in sorted(settings.games.items())},
    }
    tmp_path = config_path.with_suffix(".tmp")
    tmp_path.write_text(
        json.dumps(payload, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )
    os.replace(tmp_path, config_path)
