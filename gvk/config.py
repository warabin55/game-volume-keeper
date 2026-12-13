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
from functools import lru_cache
from pathlib import Path

from .hotkey import parse_hotkey

if sys.platform == "win32":
    import winreg
else:
    winreg = None

DEFAULT_TARGET_LUFS = -34.5
MIN_TARGET_LUFS = -60.0
MIN_AUTO_VOLUME = 0.01
VOLUME_WRITE_EPSILON = 0.0001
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


@lru_cache(maxsize=2048)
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
    level_setup_completed: bool = False
    show_tooltips: bool = True  # 設定画面のマウスホバー説明を表示する
    hide_ignored_sessions: bool = False  # 起動中アプリ一覧で「除外」状態を隠す

    def normalized_ignore_set(self) -> set[str]:
        return set(_normalized_ignored(tuple(self.ignore_exes)))

    def normalized_game_dirs(self) -> list[str]:
        return list(_normalized_dirs(tuple(self.game_dirs)))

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
    """Classify the path without rebuilding the same exclusion/directory sets at each poll."""
    norm = normalize_path(exe_path)
    if not norm:
        return False, "empty"
    # Registration changes reclassify immediately, without relying on cache invalidation.
    if norm in settings.games:
        return True, "registered"
    return _classify_unregistered(
        norm, tuple(settings.ignore_exes),
        tuple(settings.game_dirs) if settings.auto_detect_dirs else (),
    )


@lru_cache(maxsize=32)
def _normalized_ignored(exes: tuple[str, ...]) -> frozenset[str]:
    return frozenset(x.strip().lower() for x in exes if x.strip())


@lru_cache(maxsize=32)
def _normalized_dirs(directories: tuple[str, ...]) -> tuple[str, ...]:
    return tuple(
        norm if norm.endswith(os.sep) else norm + os.sep
        for path in directories if (norm := normalize_path(path))
    )


@lru_cache(maxsize=1024)
def _classify_unregistered(
    norm: str, ignored: tuple[str, ...], directories: tuple[str, ...],
) -> tuple[bool, str]:
    # The rule lists are immutable snapshots. Even direct list edits are picked up
    # on the next check, and caches stay bounded as applications/folders change.
    exe_name = os.path.basename(norm).lower()
    if exe_name in _normalized_ignored(ignored):
        return False, "ignored"
    if norm.startswith(_normalized_dirs(directories)):
        if any(token in exe_name for token in (
            "crash", "unins", "setup", "updater", "redist", "dxsetup",
            "vc_redist", "obs-nvenc-test", "obs-amf-test", "obs-qsv-test",
            "get-graphics-offsets",
        )):
            return False, "helper_exe"
        return True, "game_dir"
    return False, "unmatched"


def _setting_float(value: object) -> float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float, str)):
        return None
    try:
        number = float(value)
    except (ValueError, OverflowError):
        return None
    return number if math.isfinite(number) else None


def _bounded_setting(value: object, default: float, lo: float, hi: float) -> float:
    number = _setting_float(value)
    return default if number is None else clamp(number, lo, hi)


def _setting_bool(value: object, default: bool) -> bool:
    return value if isinstance(value, bool) else default


def _setting_samples(value: object) -> int:
    if isinstance(value, bool) or not isinstance(value, (int, float, str)):
        return DEFAULT_MEASURE_SAMPLES
    try:
        return max(10, int(value))
    except (ValueError, OverflowError):
        return DEFAULT_MEASURE_SAMPLES


def _setting_hotkey(value: object, default: str) -> str:
    if not isinstance(value, str):
        return default
    if not value.strip():
        return ""  # Explicitly disabled.
    normalized = normalize_hotkey(value)
    return normalized if parse_hotkey(normalized) is not None else default


def _setting_text(value: object) -> str:
    return value.strip() if isinstance(value, str) and "\0" not in value else ""


def _setting_text_list(values: list) -> list[str]:
    return [value for item in values if (value := _setting_text(item))]


def load_settings(config_path: Path) -> AppSettings:
    """Load settings, keeping healthy fields when individual saved values are invalid."""
    try:
        raw = json.loads(config_path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return AppSettings()
    except (OSError, UnicodeError, json.JSONDecodeError):
        return AppSettings(tutorial_completed=True, level_setup_completed=True)
    if not isinstance(raw, dict):
        return AppSettings(tutorial_completed=True, level_setup_completed=True)

    games: dict[str, GameEntry] = {}
    raw_games = raw.get("games")
    if isinstance(raw_games, dict):
        for key, entry in raw_games.items():
            if not isinstance(entry, dict):
                continue
            exe_path = normalize_path(_setting_text(entry.get("exe_path")) or _setting_text(key))
            if not exe_path:
                continue
            volume = _setting_float(entry.get("volume", 1.0))
            games[exe_path] = GameEntry(
                exe_path=exe_path,
                display_name=_setting_text(entry.get("display_name")) or os.path.basename(exe_path),
                volume=1.0 if volume is None else clamp(volume, DEFAULT_MIN_VOLUME, 1.0),
                # A corrupt saved volume must not be immediately restored as a measured/manual value.
                measured_lufs=None if volume is None else _setting_float(entry.get("measured_lufs")),
                enabled=_setting_bool(entry.get("enabled"), True),
                locked=volume is not None and _setting_bool(entry.get("locked"), False),
                mute_when_inactive=_setting_bool(entry.get("mute_when_inactive"), False),
                last_seen=_setting_text(entry.get("last_seen")),
            )

    game_dirs = raw.get("game_dirs")
    ignore_exes = raw.get("ignore_exes")
    return AppSettings(
        target_lufs=_bounded_setting(raw.get("target_lufs"), DEFAULT_TARGET_LUFS, MIN_TARGET_LUFS, -1.0),
        chat_mode_duck_db=_bounded_setting(raw.get("chat_mode_duck_db"), DEFAULT_CHAT_DUCK_DB, -36.0, -1.0),
        chat_mode_hotkey=_setting_hotkey(raw.get("chat_mode_hotkey"), DEFAULT_CHAT_HOTKEY),
        remeasure_hotkey=_setting_hotkey(raw.get("remeasure_hotkey"), DEFAULT_REMEASURE_HOTKEY),
        tutorial_completed=_setting_bool(raw.get("tutorial_completed"), True),
        level_setup_completed=_setting_bool(
            raw.get("level_setup_completed"), _setting_bool(raw.get("tutorial_completed"), True),
        ),
        show_tooltips=_setting_bool(raw.get("show_tooltips"), True),
        hide_ignored_sessions=_setting_bool(raw.get("hide_ignored_sessions"), False),
        measure_samples=_setting_samples(raw.get("measure_samples")),
        min_volume=_bounded_setting(raw.get("min_volume"), DEFAULT_MIN_VOLUME, 0.005, 0.5),
        auto_detect_dirs=_setting_bool(raw.get("auto_detect_dirs"), True),
        game_dirs=_setting_text_list(game_dirs) if isinstance(game_dirs, list) else default_game_dirs(),
        ignore_exes=_setting_text_list(ignore_exes) if isinstance(ignore_exes, list) else list(DEFAULT_IGNORE_EXES),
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
        "level_setup_completed": settings.level_setup_completed,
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
