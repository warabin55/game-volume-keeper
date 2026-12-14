"""GameVolumeKeeper 単体テスト（実トレイ・実オーディオ・タスク登録は使わずモック検証）。"""

from __future__ import annotations

from dataclasses import replace
from pathlib import Path

import pytest

from gvk.audio import AudioSessionSnapshot
from gvk.config import (
    AppSettings,
    GameEntry,
    db_to_linear,
    is_game_exe,
    load_settings,
    normalize_path,
    save_settings,
)
from gvk.engine import VolumeKeeperEngine
from gvk.hotkey import MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, parse_hotkey
from gvk.normalizer import (
    SessionCalibrator,
    compute_effective_volume,
    compute_volume_for_lufs,
)


class FakeAudioBackend:
    def __init__(self) -> None:
        self.initialized = False
        self.closed = False
        self.sessions: list[AudioSessionSnapshot] = []
        self.levels: dict[str, float] = {}
        self.set_calls: list[tuple[str, float]] = []
        self.mute_calls: list[tuple[str, bool]] = []
        self.foreground: tuple[int, str, bool] = (0, "", False)

    def initialize(self) -> None:
        self.initialized = True

    def close(self) -> None:
        self.closed = True

    def scan_sessions(self) -> list[AudioSessionSnapshot]:
        return list(self.sessions)

    def retain_captures(self, keys: set[str]) -> None:
        self.capture_keys = keys

    def read_loudness(self, session_key: str) -> tuple[list[float], float] | None:
        for s in self.sessions:
            if s.session_key == session_key:
                return [self.levels.get(session_key, float("-inf"))], s.volume
        return None

    def set_volume(self, session_key: str, volume: float) -> bool:
        self.set_calls.append((session_key, volume))
        for s in self.sessions:
            if s.session_key == session_key:
                s.volume = volume
                return True
        return False

    def set_mute(self, session_key: str, muted: bool) -> bool | None:
        self.mute_calls.append((session_key, muted))
        for s in self.sessions:
            if s.session_key == session_key:
                if s.muted == muted:
                    return False
                s.muted = muted
                return True
        return None

    def get_foreground_info(self) -> tuple[int, str, bool]:
        return self.foreground


def test_config_roundtrip_and_game_detection(tmp_path: Path) -> None:
    cfg_path = tmp_path / "config.json"
    s = AppSettings(
        target_lufs=-20.0,
        chat_mode_duck_db=-10.0,
        chat_mode_hotkey="ctrl+alt+v",
        game_dirs=[r"C:\SquareEnix", r"M:\SteamLibrary\steamapps\common"],
    )
    s.upsert_game(
        GameEntry(
            exe_path=r"C:\SquareEnix\FINAL FANTASY XIV - A Realm Reborn\game\ffxiv_dx11.exe",
            display_name="FFXIV",
            volume=0.35,
            measured_lufs=-9.5,
        )
    )
    save_settings(cfg_path, s)
    loaded = load_settings(cfg_path)

    assert loaded.target_lufs == pytest.approx(-20.0)
    assert loaded.chat_mode_duck_db == pytest.approx(-10.0)
    assert loaded.chat_mode_hotkey == "Ctrl+Alt+V"

    ok, reason = is_game_exe(
        r"C:\SquareEnix\FINAL FANTASY XIV - A Realm Reborn\game\ffxiv_dx11.exe", loaded
    )
    assert ok and reason == "registered"

    ok2, reason2 = is_game_exe(r"M:\SteamLibrary\steamapps\common\VRChat\VRChat.exe", loaded)
    assert ok2 and reason2 == "game_dir"

    ok3, reason3 = is_game_exe(r"C:\Users\me\AppData\Local\Discord\Discord.exe", loaded)
    assert not ok3 and reason3 == "ignored"

    ok4, reason4 = is_game_exe(
        r"M:\SteamLibrary\steamapps\common\Overwatch\CrashMailer_64.exe", loaded
    )
    assert not ok4 and reason4 == "helper_exe"


def test_normalizer_never_boosts_and_calibrates_lufs() -> None:
    # 静かなゲーム（-30 LUFS）は 100% のまま（増幅しない）
    assert compute_volume_for_lufs(-30.0, target_lufs=-18.0) == pytest.approx(1.0)
    # 爆音ゲーム（0 LUFS）を -18 LUFS に下げる -> 約 0.1259
    assert compute_volume_for_lufs(0.0, target_lufs=-18.0) == pytest.approx(
        db_to_linear(-18.0), rel=1e-3
    )

    cal = SessionCalibrator(target_lufs=-18.0, measure_samples=10)
    # 無音はカウントされない
    for _ in range(5):
        interim, res = cal.feed(-80, 1.0)
        assert interim is None and res is None
    assert cal.sample_count == 0

    # 有音 -6.02 LUFS を 10 サンプル投入 -> -18 - (-6) = -12 dB -> 約 0.251
    # 途中で音量が下がっても未減衰換算のラウドネスは同じ
    final_res = None
    cur_vol = 1.0
    for _ in range(10):
        interim, res = cal.feed(-6.02, cur_vol)
        if interim is not None:
            cur_vol = interim
        if res is not None:
            final_res = res

    assert final_res is not None
    assert final_res.measured_lufs == pytest.approx(-6.02, abs=0.2)
    assert final_res.volume == pytest.approx(db_to_linear(-12.0), rel=0.05)

    # 低音量(13%)のまま再計測しても 0.0 LUFS へ張り付かず正しく -6.0 LUFS を計測する
    cal2 = SessionCalibrator(target_lufs=-18.0, measure_samples=10)
    res2 = None
    for _ in range(10):
        _, res2 = cal2.feed(-6.02, 0.13)
    assert res2 is not None
    assert res2.measured_lufs == pytest.approx(-6.02, abs=0.2)
    assert res2.volume == pytest.approx(db_to_linear(-12.0), rel=0.05)


def test_chat_mode_effective_volume() -> None:
    base = 0.5
    assert compute_effective_volume(base, False, -12.0) == pytest.approx(0.5)
    assert compute_effective_volume(base, True, -12.0) == pytest.approx(
        0.5 * db_to_linear(-12.0), rel=1e-3
    )


def test_parse_hotkey() -> None:
    parsed = parse_hotkey("ctrl+alt+g")
    assert parsed == (MOD_NOREPEAT | MOD_CONTROL | MOD_ALT, ord("G"))
    assert parse_hotkey("") is None
    assert parse_hotkey("ctrl+invalidkey") is None


def test_engine_calibrate_lock_chat_mode_and_restore(tmp_path: Path) -> None:
    cfg_path = tmp_path / "config.json"
    save_settings(
        cfg_path,
        AppSettings(
            target_lufs=-18.0,
            chat_mode_duck_db=-12.0,
            measure_samples=10,
            game_dirs=[r"C:\SquareEnix"],
        ),
    )

    backend = FakeAudioBackend()
    exe = normalize_path(r"C:\SquareEnix\FFXIV\ffxiv_dx11.exe")
    sess = AudioSessionSnapshot(
        session_key="dev1|100",
        pid=100,
        exe_path=exe,
        exe_name="ffxiv_dx11.exe",
        display_name="ffxiv_dx11",
        device_id="dev1",
        device_name="Voicemeeter Input",
        volume=1.0,
        muted=False,
        active=True,
    )
    backend.sessions = [sess]
    backend.levels["dev1|100"] = -6.02  # -6 LUFS のゲーム音

    engine = VolumeKeeperEngine(cfg_path, backend=backend)

    # 計測完了までステップ実行
    t = 10.0
    for _ in range(15):
        wait_s = engine.step(now=t)
        t += wait_s

    # 固定後も大きな場面を監視し、音量が約 25% に固定される
    assert engine.step(now=t) == pytest.approx(engine.MEASURE_INTERVAL_SEC)
    saved_entry = engine.settings.get_game(exe)
    assert saved_entry is not None
    assert saved_entry.measured_lufs == pytest.approx(-6.02, abs=0.2)
    assert sess.volume == pytest.approx(db_to_linear(-12.0), rel=0.05)

    # 雑談モード ON -> さらに -12 dB 下がる
    base_vol = sess.volume
    engine.toggle_chat_mode()
    engine.step(now=t + 0.1)
    assert sess.volume == pytest.approx(base_vol * db_to_linear(-12.0), rel=0.05)

    # 雑談モード OFF -> 元の固定音量へ戻る
    engine.toggle_chat_mode()
    engine.step(now=t + 0.2)
    assert sess.volume == pytest.approx(base_vol, rel=0.02)

    # 手動音量固定した後に target_lufs を変えても手動固定値は維持される
    engine.set_game_volume(exe, 0.42, locked=True)
    engine.step(now=t + 0.3)
    assert sess.volume == pytest.approx(0.42, rel=0.02)

    engine.update_global_settings(target_lufs=-24.0)
    engine.step(now=t + 0.4)
    assert engine.settings.get_game(exe).volume == pytest.approx(0.42, rel=0.02)

    # 13% より低い手動音量(5%)に設定しても戻らない
    engine.set_game_volume(exe, 0.05, locked=True)
    engine.step(now=t + 3.0)
    assert sess.volume == pytest.approx(0.05, rel=0.02)

    # Windows 音量ミキサー側でユーザーが直接 3% に下げた場合も上書きせず学習する
    sess.volume = 0.03
    engine.step(now=t + 6.0)
    assert sess.volume == pytest.approx(0.03, rel=0.02)
    assert engine.settings.get_game(exe).volume == pytest.approx(0.03, rel=0.02)
    assert engine.settings.get_game(exe).locked is True

    # 「この音量を目標基準にする」で新しい target_lufs を算出し、全ゲームのロックを解除して再計算できる
    new_target = engine.set_target_from_game(exe, unlock_all=True)
    assert new_target is not None
    # -6.02 LUFS + 20*log10(0.03) ≈ -6.02 - 30.46 = -36.5 LUFS
    assert new_target == pytest.approx(-36.5, abs=0.3)
    assert engine.settings.get_game(exe).locked is False

    # unlock_all_games=True で target_lufs を -38 LUFS に下げると約 2.5% へ再計算される
    engine.update_global_settings(target_lufs=-38.0, unlock_all_games=True)
    engine.step(now=t + 6.5)
    assert sess.volume == pytest.approx(db_to_linear(-38.0 - (-6.02)), rel=0.05)


def test_engine_mute_when_inactive(tmp_path: Path) -> None:
    cfg_path = tmp_path / "config.json"
    exe = normalize_path(r"C:\YostarGames\AzuPro_JP\AzurPromiliaJP.exe")
    settings = AppSettings(target_lufs=-38.0)
    settings.upsert_game(
        GameEntry(
            exe_path=exe,
            display_name="azurpromiliajp",
            volume=0.05,
            measured_lufs=-9.0,
            enabled=True,
            mute_when_inactive=True,
        )
    )
    save_settings(cfg_path, settings)

    # 再読込でも mute_when_inactive が保持される
    reloaded = load_settings(cfg_path)
    assert reloaded.get_game(exe).mute_when_inactive is True

    backend = FakeAudioBackend()
    sess = AudioSessionSnapshot(
        session_key="dev1|200",
        session_id="azur", instance_id="azur-200",
        pid=200,
        exe_path=exe,
        exe_name="azurpromiliajp.exe",
        display_name="azurpromiliajp",
        device_id="dev1",
        device_name="Voicemeeter VAIO3 Input",
        volume=0.05,
        muted=False,
        active=True,
    )
    backend.sessions = [sess]
    engine = VolumeKeeperEngine(cfg_path, backend=backend)

    # フォアグラウンドが別アプリ -> 自動ミュートとラウドネス監視
    backend.foreground = (999, r"c:\windows\explorer.exe", False)
    wait_s = engine.step(now=10.0)
    assert wait_s == pytest.approx(engine.MEASURE_INTERVAL_SEC)
    assert sess.muted is True

    # 対象ゲームへフォーカス復帰 -> 即ミュート解除
    backend.foreground = (200, exe, False)
    engine.step(now=10.2)
    assert sess.muted is False

    # 最小化時は非アクティブ扱いでミュート
    backend.foreground = (200, exe, True)
    engine.step(now=10.4)
    assert sess.muted is True

    # バイパス ON -> 自動ミュート解除
    engine.set_bypass(True)
    engine.step(now=10.6)
    assert sess.muted is False

    # バイパス OFF -> 再びミュート、その後機能自体を OFF にすれば即解除
    engine.set_bypass(False)
    engine.step(now=10.8)
    assert sess.muted is True

    engine.set_game_mute_when_inactive(exe, False)
    engine.step(now=11.0)
    assert sess.muted is False

    # 再び有効化してミュート状態から終了クリーンアップ -> 解除される
    engine.set_game_mute_when_inactive(exe, True)
    engine.step(now=11.2)
    assert sess.muted is True
    engine.unmute_all_auto_muted()
    assert sess.muted is False


def test_resolve_root_and_config_frozen(tmp_path: Path, monkeypatch) -> None:
    import sys
    from gvk.tray import _resolve_root_and_config

    fake_exe = tmp_path / "GameVolumeKeeper.exe"
    fake_exe.write_bytes(b"")
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", str(fake_exe))

    root_dir, cfg = _resolve_root_and_config(None)
    assert root_dir == tmp_path.resolve()
    assert cfg.id == "game-volume-keeper"
    assert cfg.name == "GameVolumeKeeper"
    assert cfg.log_dir == tmp_path.resolve() / "logs"


def test_startup_registry_helpers(tmp_path: Path, monkeypatch) -> None:
    import sys
    from gvk import startup

    fake_exe = tmp_path / "GameVolumeKeeper.exe"
    fake_exe.write_bytes(b"")
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", str(fake_exe))
    assert startup.build_startup_command() == f'"{fake_exe.resolve()}" --background'

    # Mock winreg so unit tests never touch the real Windows registry
    store: dict[str, str] = {}

    class FakeKey:
        def __enter__(self):
            return self

        def __exit__(self, *args):
            return False

    class FakeWinreg:
        HKEY_CURRENT_USER = object()
        KEY_READ = 1
        KEY_SET_VALUE = 2
        REG_SZ = 1

        def OpenKey(self, root, path, reserved=0, access=0):
            return FakeKey()

        def CreateKey(self, root, path):
            return FakeKey()

        def QueryValueEx(self, key, name):
            if name not in store:
                raise FileNotFoundError(name)
            return store[name], self.REG_SZ

        def SetValueEx(self, key, name, reserved, reg_type, value):
            store[name] = value

        def DeleteValue(self, key, name):
            if name not in store:
                raise FileNotFoundError(name)
            del store[name]

    monkeypatch.setattr(startup, "winreg", FakeWinreg())
    assert startup.is_startup_enabled() is False
    assert startup.set_startup_enabled(True) is True
    assert startup.is_startup_enabled() is True
    assert store[startup.VALUE_NAME] == f'"{fake_exe.resolve()}" --background'
    assert startup.toggle_startup() is False
    assert startup.is_startup_enabled() is False
    # Disabling again is idempotent
    assert startup.set_startup_enabled(False) is False


def test_updater_version_check_and_sha256_verify(tmp_path: Path) -> None:
    import hashlib
    import json
    from gvk.updater import (
        check_for_update,
        download_and_verify_update,
        is_newer_version,
        parse_version,
    )

    assert parse_version("v0.2.0") == (0, 2, 0)
    assert is_newer_version("v0.2.0", "0.1.1") is True
    assert is_newer_version("0.2.0", "0.2.0") is False
    assert is_newer_version("0.1.9", "0.2.0") is False

    fake_exe = b"MZ" + b"\x00" * 2048
    valid_sha = hashlib.sha256(fake_exe).hexdigest()
    release_payload = json.dumps(
        {
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/warabin55/game-volume-keeper/releases/tag/v0.3.0",
            "assets": [
                {
                    "name": "GameVolumeKeeper.exe",
                    "browser_download_url": "https://example.test/GameVolumeKeeper.exe",
                },
                {
                    "name": "GameVolumeKeeper.exe.sha256",
                    "browser_download_url": "https://example.test/GameVolumeKeeper.exe.sha256",
                },
            ],
        }
    ).encode("utf-8")

    def ok_fetcher(url: str, timeout: float) -> bytes:
        if url.endswith("latest"):
            return release_payload
        if url.endswith(".sha256"):
            return f"{valid_sha}  GameVolumeKeeper.exe\n".encode("ascii")
        return fake_exe

    info = check_for_update("0.2.0", api_url="https://example.test/latest", fetcher=ok_fetcher)
    assert info.has_update is True
    assert info.latest_version == "0.3.0"
    assert info.exe_url == "https://example.test/GameVolumeKeeper.exe"
    assert info.sha256_url == "https://example.test/GameVolumeKeeper.exe.sha256"

    dest = tmp_path / "GameVolumeKeeper.exe.new"
    saved = download_and_verify_update(info, dest, fetcher=ok_fetcher)
    assert saved == dest
    assert dest.read_bytes() == fake_exe

    # Mismatched SHA256 must fail and not overwrite
    def bad_sha_fetcher(url: str, timeout: float) -> bytes:
        if url.endswith(".sha256"):
            return ("0" * 64 + "  GameVolumeKeeper.exe\n").encode("ascii")
        return fake_exe

    bad_dest = tmp_path / "bad.exe.new"
    with pytest.raises(ValueError, match="SHA256"):
        download_and_verify_update(info, bad_dest, fetcher=bad_sha_fetcher)
    assert not bad_dest.exists()


def _make_audio_control_case(monkeypatch, *, application_already_muted=False):
    exe = normalize_path(r"C:\Games\Test\game.exe")
    settings = AppSettings(game_dirs=[])
    settings.upsert_game(GameEntry(
        exe_path=exe, display_name="Test", volume=0.65, locked=True,
        mute_when_inactive=True,
    ))
    session = AudioSessionSnapshot(
        session_key="game", device_id="device", device_name="Device",
        session_id="stable", instance_id="first",
        pid=56, exe_path=exe, exe_name="game.exe", display_name="Test",
        volume=0.65, muted=application_already_muted, active=True,
    )
    backend = FakeAudioBackend()
    backend.sessions = [session]
    monkeypatch.setattr("gvk.engine.load_settings", lambda _: settings)
    monkeypatch.setattr("gvk.engine.save_settings", lambda *_: None)
    return VolumeKeeperEngine(Path("unused.json"), backend), backend, session


@pytest.mark.parametrize("scenario", ["gap", "foreground", "background", "bypass", "disabled"])
def test_auto_mute_restores_after_session_disappears(monkeypatch, scenario):
    engine, backend, old = _make_audio_control_case(monkeypatch)
    engine.step(now=10)
    assert old.muted
    backend.sessions = []
    engine.step(now=13)
    new = replace(old) if scenario == "gap" else replace(
        old, session_key="new", pid=57, instance_id="second",
    )
    backend.sessions = [new]
    if scenario == "bypass":
        engine.set_bypass(True)
    elif scenario == "disabled":
        engine.set_game_mute_when_inactive(old.exe_path, False)
    elif scenario != "background":
        backend.foreground = (new.pid, new.exe_path, False)
    engine.step(now=16)
    if scenario == "background":
        assert new.muted
        backend.foreground = (new.pid, new.exe_path, False)
        engine.step(now=16.2)
    assert not new.muted
    assert backend.mute_calls == [(old.session_key, True), (new.session_key, False)]


@pytest.mark.parametrize("changes", [
    {"session_id": "another"}, {"session_id": ""}, {"device_id": "other"},
    {"exe_path": r"c:\other\game.exe"},
])
def test_auto_mute_does_not_follow_reused_key(monkeypatch, changes):
    engine, backend, old = _make_audio_control_case(monkeypatch)
    engine.step(now=10)
    new = replace(old, instance_id="second", **changes)
    backend.sessions = [new]
    backend.foreground = (new.pid, new.exe_path, False)
    engine.step(now=13)
    engine.unmute_all_auto_muted()
    assert new.muted
    assert backend.mute_calls == [(old.session_key, True)]


def test_auto_mute_never_claims_manual_sibling(monkeypatch):
    engine, backend, old = _make_audio_control_case(monkeypatch)
    sibling = replace(old, pid=57, session_key="sibling", instance_id="second", muted=True)
    backend.sessions = [old, sibling]
    engine.step(now=10)
    assert old.muted
    backend.sessions = [sibling]
    backend.foreground = (sibling.pid, sibling.exe_path, False)
    engine.step(now=13)
    engine.unmute_all_auto_muted()
    assert sibling.muted


def test_auto_mute_drops_ambiguous_claim(monkeypatch):
    engine, backend, old = _make_audio_control_case(monkeypatch)
    engine.step(now=10)
    backend.sessions = []
    engine.step(now=13)
    first = replace(old, pid=57, session_key="first", instance_id="new")
    second = replace(old, pid=58, session_key="second", instance_id="another")
    backend.sessions = [first, second]
    backend.foreground = (first.pid, first.exe_path, False)
    engine.step(now=16)
    assert first.muted and second.muted
    backend.sessions = [first]
    engine.step(now=19)
    assert first.muted


def test_unmuted_relaunch_consumes_claim_before_later_manual_mute(monkeypatch):
    engine, backend, old = _make_audio_control_case(monkeypatch)
    engine.step(now=10)
    new = replace(old, pid=57, session_key="new", instance_id="new", muted=False)
    backend.sessions = [new]
    backend.foreground = (new.pid, new.exe_path, False)
    engine.step(now=13)
    new.muted = True
    engine.step(now=16)
    engine.unmute_all_auto_muted()
    assert new.muted
    assert backend.mute_calls == [(old.session_key, True)]


def test_auto_mute_skips_missing_identity(monkeypatch):
    engine, backend, session = _make_audio_control_case(monkeypatch)
    session.session_id = ""
    engine.step(now=10)
    assert not backend.mute_calls


def test_auto_mute_preserves_preexisting_manual_mute(monkeypatch):
    engine, backend, session = _make_audio_control_case(
        monkeypatch, application_already_muted=True,
    )
    engine.step(now=10)
    backend.foreground = (session.pid, session.exe_path, False)
    engine.step(now=10.2)
    engine.set_bypass(True)
    engine.step(now=10.4)
    engine.unmute_all_auto_muted()
    assert session.muted
    assert not any(not muted for _, muted in backend.mute_calls)


@pytest.mark.parametrize("toggle", [True, False])
def test_bypass_discards_queued_volume_and_reapplies_when_resumed(monkeypatch, toggle):
    engine, backend, session = _make_audio_control_case(monkeypatch)
    backend.foreground = (session.pid, session.exe_path, False)
    engine.step(now=10)
    engine.set_chat_mode(True)
    if toggle:
        engine.toggle_bypass()
    else:
        engine.set_bypass(True)
    engine.step(now=10.2)
    assert backend.set_calls == []
    assert session.volume == pytest.approx(0.65)

    engine.set_bypass(False)
    engine.step(now=10.4)
    assert session.volume == pytest.approx(0.65 * db_to_linear(-12))
