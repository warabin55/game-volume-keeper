"""ホットキー、設定移行、Steam 検出、トレイ連携の回帰テスト。"""

from __future__ import annotations

import json
import queue
import threading
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, call

import pytest

from gvk import config, hotkey, tray
from gvk.audio import AudioSessionSnapshot
from gvk.config import AppSettings, GameEntry, load_settings, save_settings
from gvk.engine import VolumeKeeperEngine
from gvk.hotkey import HotkeyManager, WM_HOTKEY, WM_QUIT, parse_hotkey


def test_settings_migration_and_completion(tmp_path, monkeypatch):
    monkeypatch.setattr(config, "discover_steam_game_dirs", lambda: [])
    path = tmp_path / "config.json"
    fresh = load_settings(path)
    assert not fresh.tutorial_completed
    assert fresh.remeasure_hotkey == "Ctrl+Alt+F11"
    save_settings(path, fresh)
    assert not load_settings(path).tutorial_completed
    engine = VolumeKeeperEngine(path)
    engine.complete_tutorial()
    assert load_settings(path).tutorial_completed

    path.write_text('{"game_dirs": [], "target_db": -32}', encoding="utf-8")
    old = load_settings(path)
    assert old.tutorial_completed
    assert old.remeasure_hotkey == "Ctrl+Alt+F11"
    old.remeasure_hotkey = ""
    save_settings(path, old)
    assert load_settings(path) == old


def test_fixed_drives(monkeypatch):
    kernel = Mock()
    kernel.GetLogicalDrives.return_value = (1 << 2) | (1 << 3) | (1 << 12)
    kernel.GetDriveTypeW.side_effect = lambda root: 3 if root[0] in "DM" else 2
    monkeypatch.setattr(config, "ctypes", SimpleNamespace(windll=SimpleNamespace(kernel32=kernel)))
    assert config._fixed_drives() == [Path("D:/"), Path("M:/")]
    assert kernel.GetDriveTypeW.call_count == 3
    kernel.GetLogicalDrives.side_effect = OSError()
    assert config._fixed_drives() == [Path("D:/"), Path("M:/")]
    kernel.GetDriveTypeW.side_effect = OSError()
    monkeypatch.setenv("SystemDrive", "E:")
    assert config._fixed_drives() == [Path("E:/")]


def test_steam_registry_drives_and_vdf(tmp_path, monkeypatch):
    drive_d, drive_m = tmp_path / "D", tmp_path / "M"
    roots = {
        ("HKCU", r"Software\Valve\Steam", "SteamPath"): tmp_path / "client1",
        ("HKLM", r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"): tmp_path / "client2",
        ("HKLM", r"SOFTWARE\Valve\Steam", "InstallPath"): tmp_path / "client3",
    }
    registry = SimpleNamespace(
        HKEY_CURRENT_USER="HKCU", HKEY_LOCAL_MACHINE="HKLM",
        OpenKey=lambda hive, key: nullcontext((hive, key)),
        QueryValueEx=lambda key, name: (str(roots[(*key, name)]), 1),
    )
    monkeypatch.setattr(config, "winreg", registry)
    monkeypatch.setattr(config, "_fixed_drives", lambda: [drive_d, drive_m])
    new, old = tmp_path / "Extra A", tmp_path / "Extra B"
    libraries = [
        *roots.values(), new, old,
        drive_d / "Program Files (x86)/Steam", drive_d / "Program Files/Steam",
        drive_m / "Steam", drive_m / "Games/Steam",
        drive_d / "SteamLibrary", drive_m / "Games/SteamLibrary",
    ]
    expected = [path / "steamapps/common" for path in libraries]
    for path in expected:
        path.mkdir(parents=True)
    (drive_m / "Other/Steam/steamapps/common").mkdir(parents=True)
    vdf = tmp_path / "client1/steamapps/libraryfolders.vdf"
    vdf.write_text(
        '"libraryfolders" { "0" { "path" ' + json.dumps(str(new)) +
        ' "apps" { "123" "456" } } }\n// "2" "E:\\\\comment"\n'
        '"path" ' + json.dumps(new.as_posix().upper() + "/.") + '\n',
        encoding="utf-8",
    )
    assert config.discover_steam_game_dirs(vdf) == [str(new / "steamapps/common")]
    other = drive_d / "Program Files/Steam/config/libraryfolders.vdf"
    other.parent.mkdir()
    other.write_text('"1" ' + json.dumps(str(old)), encoding="utf-8")
    result = config.discover_steam_game_dirs()
    assert len(result) == len(expected)
    assert set(map(Path, result)) == set(expected)
    registry.OpenKey = Mock(side_effect=PermissionError())
    assert config._registry_steam_roots() == []
    assert str(old / "steamapps/common") in config.discover_steam_game_dirs()


class FakeUser32:
    """キーを実機に登録せず、登録と受信・解除のスレッドを照合する。"""

    def __init__(self):
        self.messages = queue.Queue()
        self.registered = {}
        self.removed = []
        self.blocked = set()
        self.threads = set()

    def PeekMessageW(self, *args):
        return 0

    def RegisterHotKey(self, hwnd, key_id, mods, vk):
        self.threads.add(threading.get_ident())
        if (mods, vk) in self.blocked:
            return 0
        self.registered[key_id] = mods, vk
        return 1

    def GetMessageW(self, msg, *args):
        self.threads.add(threading.get_ident())
        event, key_id = self.messages.get(timeout=5)
        msg._obj.message, msg._obj.wParam = event, key_id
        return int(event != WM_QUIT)

    def PostThreadMessageW(self, tid, message, key_id, param):
        self.messages.put((message, key_id))
        return 1

    def UnregisterHotKey(self, hwnd, key_id):
        self.threads.add(threading.get_ident())
        self.removed.append(key_id)
        del self.registered[key_id]
        return 1


@pytest.fixture
def user32(monkeypatch):
    user = FakeUser32()
    dll = SimpleNamespace(user32=user, kernel32=SimpleNamespace(GetCurrentThreadId=threading.get_ident))
    monkeypatch.setattr(hotkey, "ctypes", SimpleNamespace(windll=dll, byref=hotkey.ctypes.byref))
    return user


def test_hotkey_single_compatibility(user32):
    manager = HotkeyManager(on_trigger=Mock())
    try:
        assert manager.start(" ctrl+g ")
        assert manager.spec == "ctrl+g" and manager.is_registered
        assert not manager.remeasure_registered
        assert not manager.start("")
        assert not manager.is_registered and user32.removed == [1]
    finally:
        manager.stop()


def test_hotkeys_dispatch_and_reregister(user32):
    events = queue.Queue()
    manager = HotkeyManager(lambda: events.put("chat"), lambda: events.put("measure"))
    try:
        assert manager.start("Ctrl+Alt+F10", "Ctrl+Alt+F11")
        assert manager.is_registered and manager.remeasure_registered
        assert user32.registered == {1: parse_hotkey("Ctrl+Alt+F10"), 2: parse_hotkey("Ctrl+Alt+F11")}
        for key_id in (99, 2, 1):
            user32.messages.put((WM_HOTKEY, key_id))
        assert events.get(timeout=2) == "measure"
        assert events.get(timeout=2) == "chat"
        assert manager.start("", "Shift+G")
        assert sorted(user32.removed) == [1, 2]
        assert len(user32.threads) <= 2
        assert not manager.is_registered and manager.remeasure_registered
        assert user32.registered == {2: parse_hotkey("Shift+G")}
    finally:
        manager.stop()
    assert not user32.registered
    assert sorted(user32.removed) == [1, 2, 2]


def test_hotkey_conflicts_and_partial_failure(user32, caplog):
    manager = HotkeyManager(Mock(), Mock())
    try:
        assert manager.start("Ctrl+A", "control+a")
        assert manager.is_registered and not manager.remeasure_registered
        assert "重複" in caplog.text
        user32.blocked.add(parse_hotkey("Ctrl+B"))
        assert manager.start("Ctrl+B", "Ctrl+C")
        assert "登録できません" in caplog.text
        assert not manager.is_registered and manager.remeasure_registered
        assert manager.start("Ctrl+C", "Ctrl+C")
        assert not manager.is_registered and manager.remeasure_registered
        assert manager.start("Ctrl+A", "invalid")
        assert manager.is_registered and not manager.remeasure_registered
        assert not manager.start("Ctrl+B", "")
    finally:
        manager.stop()


@pytest.mark.parametrize("existing", [False, True])
def test_tray_start_hotkeys_and_exit(tmp_path, monkeypatch, existing):
    path = tmp_path / "data/config.json"
    if existing:
        path.parent.mkdir()
        path.write_text('{"game_dirs":[]}', encoding="utf-8")
    monkeypatch.setattr(config, "discover_steam_game_dirs", lambda: [])
    monkeypatch.setattr(tray, "_resolve_root_and_config", lambda _: (tmp_path, Mock()))
    for name in ("TkThread", "TrayApp", "HotkeyManager", "SettingsWindowController",
                 "mark_update_ready", "ThreadWorker", "SettingsOpenListener",
                 "migrate_legacy_startup_command"):
        monkeypatch.setattr(tray, name, Mock())
    monkeypatch.setattr(tray, "signal_existing_settings", Mock(return_value=False))
    monkeypatch.setattr(tray, "threading", SimpleNamespace(
        Lock=threading.Lock, Thread=Mock(), local=threading.local,
    ))
    app = tray.TrayApp.return_value
    manager = tray.HotkeyManager.return_value
    gui = tray.SettingsWindowController.return_value

    def run(worker):
        tray.TrayApp.call_args.kwargs["on_start"](app)
        gui.open.assert_called_once_with(calibrate=not existing, start_tutorial=not existing)
        manager.start.assert_called_once_with("Ctrl+Alt+F10", "Ctrl+Alt+F11")
        args = tray.SettingsWindowController.call_args.kwargs
        engine = args["engine"]
        engine.update_global_settings(remeasure_hotkey=" Shift+G ")
        engine.update_global_settings(chat_mode_hotkey="")
        assert manager.start.call_args_list[-2:] == [call("Ctrl+Alt+F10", "Shift+G"), call("", "Shift+G")]
        assert load_settings(path).remeasure_hotkey == "Shift+G"
        assert engine.get_snapshot().remeasure_hotkey == "Shift+G"
        exe = r"d:\games\sample.exe"
        engine.settings.upsert_game(GameEntry(exe, "Sample", locked=True))
        engine._last_sessions = [
            AudioSessionSnapshot("dev|1", 1, exe, "sample.exe", "Sample", "dev", "Audio", .2, False, True)
        ]
        tray.HotkeyManager.call_args.kwargs["on_remeasure"]()
        assert not engine.settings.get_game(exe).locked
        assert engine.get_snapshot().measuring_count == 1
        gui.refresh.assert_called_once()
        tray.mark_update_ready.assert_not_called()

        def fake_loop(_stop, _ctx):
            engine._emit_state()
            tray.mark_update_ready.assert_not_called()
            engine._emit_state()
            tray.mark_update_ready.assert_called_once_with()

        engine.run_loop = fake_loop
        tray.ThreadWorker.call_args.args[0](threading.Event(), None)
        args["on_exit_app"]()
        app.stop.assert_called_once()
        return 0

    app.run.side_effect = run
    assert tray.run_tray() == 0
    manager.stop.assert_called_once()
    gui.close.assert_called_once()
    tray.TkThread.return_value.stop.assert_called_once()
