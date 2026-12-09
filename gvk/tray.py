"""trayhost v0.3.5 ベースのトレイ常駐エントリポイント。"""

from __future__ import annotations

import logging
import sys
from pathlib import Path

from trayhost import Color, ThreadWorker, TrayApp
from trayhost.config import AppConfig
from trayhost.config import load as load_tray_config
from trayhost.tk import TkThread

from gvk.engine import VolumeKeeperEngine
from gvk.gui import SettingsWindowController
from gvk.hotkey import HotkeyManager
from gvk.startup import is_startup_enabled, toggle_startup

log = logging.getLogger(__name__)


def _resolve_root_and_config(project_dir: Path | None) -> tuple[Path, AppConfig]:
    """実行形態（ソース実行 / PyInstaller 単一 exe）に応じて基準ディレクトリと AppConfig を返す。"""
    if project_dir is not None:
        root_dir = project_dir.resolve()
        return root_dir, load_tray_config(root_dir)
    if getattr(sys, "frozen", False):
        exe_path = Path(sys.executable).resolve()
        root_dir = exe_path.parent
        if (root_dir / "tray.toml").exists():
            return root_dir, load_tray_config(root_dir)
        return root_dir, AppConfig(
            project_dir=root_dir,
            id="game-volume-keeper",
            name="GameVolumeKeeper",
            letter="G",
            python=exe_path,
            module=None,
            script=exe_path,
            args=(),
            required_modules=(),
            task_name="GameVolumeKeeper",
        )
    root_dir = Path(__file__).resolve().parent.parent
    return root_dir, load_tray_config(root_dir)


def run_tray(project_dir: Path | None = None) -> int:
    """トレイ常駐アプリを起動する。"""
    root_dir, cfg = _resolve_root_and_config(project_dir)
    config_path = root_dir / "data" / "config.json"

    tk_thread = TkThread()
    hotkey_mgr: HotkeyManager | None = None
    app_ref: dict[str, TrayApp] = {}

    def on_state(state: str, detail: str) -> None:
        if "app" in app_ref:
            app_ref["app"].set_state(state, detail)

    def on_hotkey_change(new_spec: str) -> None:
        if hotkey_mgr is not None:
            hotkey_mgr.start(new_spec)

    engine = VolumeKeeperEngine(
        config_path=config_path,
        on_state_change=on_state,
        on_hotkey_change=on_hotkey_change,
    )

    def on_hotkey_pressed() -> None:
        enabled = engine.toggle_chat_mode()
        if "app" in app_ref:
            app_ref["app"].notify(
                f"雑談モードを {'ON' if enabled else 'OFF'} にしました",
                key=f"chat_{enabled}",
            )

    hotkey_mgr = HotkeyManager(on_trigger=on_hotkey_pressed)
    gui = SettingsWindowController(
        tk_thread=tk_thread,
        engine=engine,
        get_hotkey_status=lambda: hotkey_mgr.is_registered,
    )

    def on_start(_app: TrayApp) -> None:
        hk = engine.settings.chat_mode_hotkey
        if hk:
            hotkey_mgr.start(hk)

    app = TrayApp(
        cfg,
        states={
            "running": Color.OK,
            "measuring": Color.WARN,
            "chat": Color.INFO,
            "bypass": Color.IDLE,
            "error": Color.ERROR,
        },
        initial_state="running",
        on_start=on_start,
    )
    app_ref["app"] = app

    app.add_menu("設定を開く", gui.open, default=True)
    app.add_menu(
        lambda: f"雑談モード ({engine.settings.chat_mode_duck_db:+.0f} dB)",
        engine.toggle_chat_mode,
        checked=lambda: engine.chat_mode,
    )
    app.add_menu(
        "バイパス（一時停止）",
        engine.toggle_bypass,
        checked=lambda: engine.bypass,
    )
    def on_toggle_startup() -> None:
        try:
            enabled = toggle_startup()
            if "app" in app_ref:
                app_ref["app"].notify(
                    f"Windows 起動時の自動起動を {'ON' if enabled else 'OFF'} にしました",
                    key=f"startup_{enabled}",
                )
        except OSError as exc:
            log.warning("スタートアップ設定の変更に失敗しました: %s", exc)

    app.add_menu("アクティブゲームを再計測", engine.remeasure_active_games)
    app.add_menu(
        "Windows 起動時に自動起動",
        on_toggle_startup,
        checked=is_startup_enabled,
    )
    app.add_separator()

    try:
        return int(app.run(ThreadWorker(engine.run_loop)))
    finally:
        hotkey_mgr.stop()
        try:
            gui.close()
        except Exception:
            pass
        tk_thread.stop()
        tk_thread.join(timeout=3.0)
