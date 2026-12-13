"""Startup routing tests without touching actual Run keys or app instances."""

from __future__ import annotations

import sys
import threading
import uuid
from contextlib import nullcontext
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from gvk import __main__ as cli, startup, tray


@pytest.mark.parametrize(
    ("args", "background"),
    [([], False), (["tray"], True), (["--background"], True), (["tray", "--background"], True)],
)
def test_cli_routes_manual_and_background(args, background, monkeypatch):
    run = Mock(return_value=0)
    monkeypatch.setattr(cli, "run_tray", run)
    monkeypatch.setattr(cli, "is_update_restart", lambda: False)
    assert cli.main(args) == 0
    run.assert_called_once_with(background=background)


def test_restarts_from_an_earlier_updater_are_quiet(monkeypatch):
    run = Mock(return_value=0)
    monkeypatch.setattr(cli, "run_tray", run)
    monkeypatch.setattr(cli, "is_update_restart", lambda: True)
    assert cli.main([]) == 0
    run.assert_called_once_with(background=True)


def test_cli_rejects_arguments_without_launching(monkeypatch):
    run = Mock()
    monkeypatch.setattr(cli, "run_tray", run)
    assert cli.main(["tray", "--incorrect"]) == 2
    run.assert_not_called()


def test_generated_startup_commands_are_quiet(tmp_path, monkeypatch):
    exe = tmp_path / "With Space.exe"
    monkeypatch.setattr(startup.sys, "executable", str(exe))
    monkeypatch.setattr(startup.sys, "frozen", True, raising=False)
    assert startup.build_startup_command() == f'"{exe}" --background'

    monkeypatch.setattr(startup.sys, "frozen", False, raising=False)
    pyw = exe.with_name("pythonw.exe")
    pyw.touch()
    assert startup.build_startup_command() == f'"{pyw}" -m gvk tray --background'


@pytest.mark.parametrize("form", ["legacy", "correct", "other-install", "missing"])
def test_migrate_only_legacy_run_value(monkeypatch, tmp_path, form):
    exe = tmp_path / "With Space.exe"
    monkeypatch.setattr(startup.sys, "executable", str(exe))
    monkeypatch.setattr(startup.sys, "frozen", True, raising=False)
    value = {
        "legacy": f'"{exe}"',
        "correct": f'"{exe}" --background',
        "other-install": '"C:\\Elsewhere\\GameVolumeKeeper.exe"',
        "missing": None,
    }[form]
    registry = SimpleNamespace(
        HKEY_CURRENT_USER=object(), KEY_READ=1, KEY_SET_VALUE=2, REG_SZ=3,
        OpenKey=Mock(side_effect=lambda *_: nullcontext("fake-key")),
        QueryValueEx=Mock(return_value=(value, 3)),
        SetValueEx=Mock(),
    )
    if value is None:
        registry.QueryValueEx.side_effect = FileNotFoundError
    monkeypatch.setattr(startup, "winreg", registry)
    startup.migrate_legacy_startup_command()
    if form == "legacy":
        registry.SetValueEx.assert_called_once_with(
            "fake-key", startup.VALUE_NAME, 0, registry.REG_SZ, f'"{exe}" --background',
        )
    else:
        registry.SetValueEx.assert_not_called()


def test_signal_existing_instance_without_opening_a_second_engine(monkeypatch, tmp_path):
    signal = Mock(return_value=True)
    build = Mock()
    monkeypatch.setattr(tray, "_set_app_user_model_id", Mock())
    monkeypatch.setattr(tray, "_resolve_root_and_config", Mock(return_value=(tmp_path, SimpleNamespace(id="gvk"))))
    monkeypatch.setattr(tray, "signal_existing_settings", signal)
    monkeypatch.setattr(tray, "VolumeKeeperEngine", build)
    assert tray.run_tray() == 0
    signal.assert_called_once_with("gvk")
    build.assert_not_called()


@pytest.mark.parametrize(
    ("background", "level_done", "tutorial_done", "expected"),
    [
        (False, False, False, dict(calibrate=True, start_tutorial=True)),
        (False, False, True, dict(calibrate=True, start_tutorial=False)),
        (False, True, True, dict(calibrate=False, start_tutorial=False)),
        (False, True, False, dict(calibrate=False, start_tutorial=False)),
        (True, False, False, None),
        (True, True, True, None),
    ],
)
def test_settings_open_is_explicit_even_on_new_background_launch(
    monkeypatch, tmp_path, background, level_done, tutorial_done, expected,
):
    cfg = SimpleNamespace(id="gvk")
    monkeypatch.setattr(tray, "_set_app_user_model_id", Mock())
    monkeypatch.setattr(tray, "_resolve_root_and_config", Mock(return_value=(tmp_path, cfg)))
    for name in ("TkThread", "TrayApp", "HotkeyManager", "SettingsWindowController",
                 "ThreadWorker", "SettingsOpenListener", "migrate_legacy_startup_command",
                 "MeasurementOverlay"):
        monkeypatch.setattr(tray, name, Mock())
    signal = Mock(return_value=False)
    monkeypatch.setattr(tray, "signal_existing_settings", signal)
    monkeypatch.setattr(tray, "threading", SimpleNamespace(
        Lock=threading.Lock, Thread=Mock(), local=threading.local,
    ))
    engine = Mock()
    engine.settings = SimpleNamespace(
        chat_mode_hotkey="", remeasure_hotkey="", level_setup_completed=level_done,
        tutorial_completed=tutorial_done,
    )
    monkeypatch.setattr(tray, "VolumeKeeperEngine", Mock(return_value=engine))
    app = tray.TrayApp.return_value
    app.run.side_effect = lambda _: tray.TrayApp.call_args.kwargs["on_start"](app) or 0
    assert tray.run_tray(background=background) == 0
    gui = tray.SettingsWindowController.return_value
    if expected is None:
        signal.assert_not_called()
        gui.open.assert_not_called()
    else:
        signal.assert_called_once_with("gvk")
        gui.open.assert_called_once_with(**expected)
    _, listener = tray.SettingsOpenListener.call_args.args
    listener()
    gui.open.assert_called_with(
        calibrate=not level_done, start_tutorial=not level_done and not tutorial_done,
    )
    tray.SettingsOpenListener.return_value.close.assert_called_once()


@pytest.mark.skipif(sys.platform != "win32", reason="requires Windows named events")
def test_settings_event_round_trip_uses_only_isolated_test_event():
    app_id = f"gvk-test-{uuid.uuid4().hex}"
    opened = threading.Event()
    assert not startup.signal_existing_settings(app_id)
    listener = startup.SettingsOpenListener(app_id, opened.set)
    try:
        assert startup.signal_existing_settings(app_id)
        assert opened.wait(timeout=3)
    finally:
        listener.close()
    assert not startup.signal_existing_settings(app_id)
