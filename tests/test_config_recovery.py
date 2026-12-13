"""Load-settings regressions without touching a user config or audio state."""

from unittest.mock import Mock

import pytest

from gvk import config


@pytest.fixture(autouse=True)
def predictable_default_dirs(monkeypatch):
    monkeypatch.setattr(config, "discover_steam_game_dirs", lambda: [])
    monkeypatch.setattr(config, "DEFAULT_GAME_DIR_CANDIDATES", [])


def config_path_with(payload):
    path = Mock()
    path.read_text.return_value = payload
    return path


@pytest.mark.parametrize("payload", ["[]", "null", "{", '"wrong top level"'])
def test_invalid_root_loads_defaults(payload):
    settings = config.load_settings(config_path_with(payload))
    assert settings.target_lufs == config.DEFAULT_TARGET_LUFS
    assert settings.games == {}
    assert settings.tutorial_completed is True


def test_bad_encoding_loads_defaults():
    path = Mock()
    path.read_text.side_effect = UnicodeDecodeError("utf-8", b"\xff", 0, 1, "bad byte")
    assert config.load_settings(path).target_lufs == config.DEFAULT_TARGET_LUFS


def test_missing_config_still_shows_the_first_run_tutorial():
    path = Mock()
    path.read_text.side_effect = FileNotFoundError
    assert config.load_settings(path).tutorial_completed is False


def test_bad_fields_do_not_reset_healthy_fields_or_games():
    settings = config.load_settings(config_path_with("""{
        "target_lufs": "loud", "chat_mode_duck_db": -7, "min_volume": NaN,
        "measure_samples": Infinity, "auto_detect_dirs": false,
        "show_tooltips": "false", "chat_mode_hotkey": "",
        "remeasure_hotkey": "Ctrl+not-a-key",
        "game_dirs": ["Games", null, false], "ignore_exes": [],
        "games": {
            "good.exe": {"volume": 0.42, "locked": true, "enabled": false,
                         "mute_when_inactive": true, "measured_lufs": -25.0},
            "bad.exe": {"exe_path": 99, "volume": null, "locked": true,
                        "measured_lufs": -20, "display_name": "Still here"},
            "needs-scan.exe": {"volume": "0.36", "measured_lufs": "bad"},
            "unreadable.exe": 3
        }
    }"""))
    assert settings.target_lufs == config.DEFAULT_TARGET_LUFS
    assert settings.chat_mode_duck_db == -7
    assert settings.min_volume == config.DEFAULT_MIN_VOLUME
    assert settings.measure_samples == config.DEFAULT_MEASURE_SAMPLES
    assert settings.auto_detect_dirs is False
    assert settings.show_tooltips is True
    assert settings.chat_mode_hotkey == ""
    assert settings.remeasure_hotkey == config.DEFAULT_REMEASURE_HOTKEY
    assert settings.game_dirs == ["Games"]
    assert settings.ignore_exes == []
    assert set(settings.games) == {"good.exe", "bad.exe", "needs-scan.exe"}
    good = settings.games["good.exe"]
    assert (good.volume, good.locked, good.enabled, good.mute_when_inactive, good.measured_lufs) == (
        0.42, True, False, True, -25.0
    )
    recovered = settings.games["bad.exe"]
    assert (recovered.display_name, recovered.volume, recovered.locked, recovered.measured_lufs) == (
        "Still here", 1.0, False, None
    )
    needs_scan = settings.games["needs-scan.exe"]
    assert (needs_scan.volume, needs_scan.measured_lufs) == (0.36, None)


def test_invalid_games_mapping_preserves_valid_global_settings():
    settings = config.load_settings(config_path_with('{"games": [1], "target_lufs": -28}'))
    assert settings.target_lufs == -28
    assert settings.games == {}
