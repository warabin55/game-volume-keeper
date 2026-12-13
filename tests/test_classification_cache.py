"""Game classification caches cannot hide settings edits."""

from pathlib import Path

from gvk.config import AppSettings, GameEntry, is_game_exe


def test_registered_paths_and_in_place_rule_changes_are_seen_immediately():
    root = Path("test-games")
    path = str(root / "example" / "example.exe")
    rules = AppSettings(game_dirs=[], ignore_exes=[])
    assert is_game_exe(path, rules) == (False, "unmatched")
    rules.game_dirs.append(str(root))
    assert is_game_exe(path, rules) == (True, "game_dir")
    rules.ignore_exes.append(" EXAMPLE.EXE ")
    assert is_game_exe(path, rules) == (False, "ignored")
    rules.upsert_game(GameEntry(path, "Example", enabled=False))
    assert is_game_exe(path, rules) == (True, "registered")
    rules.remove_game(path)
    assert is_game_exe(path, rules) == (False, "ignored")
    rules.ignore_exes.clear()
    rules.auto_detect_dirs = False
    assert is_game_exe(path, rules) == (False, "unmatched")
    rules.auto_detect_dirs = True
    assert is_game_exe(path, rules) == (True, "game_dir")
    assert is_game_exe(str(root / "crashreporter.exe"), rules) == (False, "helper_exe")
    assert is_game_exe("test-games-copy/example.exe", rules) == (False, "unmatched")


def test_public_normalized_rule_lists_are_independent_copies():
    rules = AppSettings(game_dirs=["games"], ignore_exes=["one.exe"])
    rules.normalized_game_dirs().clear()
    rules.normalized_ignore_set().clear()
    assert rules.normalized_game_dirs()
    assert rules.normalized_ignore_set() == {"one.exe"}
