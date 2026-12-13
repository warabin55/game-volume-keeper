"""trayhost v0.3.5 ベースのトレイ常駐エントリポイント。"""

from __future__ import annotations

import logging
import sys
import threading
import time
import webbrowser
from pathlib import Path
from tkinter import messagebox

from trayhost import Color, ThreadWorker, TrayApp
from trayhost.config import AppConfig
from trayhost.config import load as load_tray_config
from trayhost.tk import TkThread

from gvk.engine import VolumeKeeperEngine
from gvk.gui import SettingsWindowController
from gvk.hotkey import HotkeyManager
from gvk.overlay import MeasurementOverlay
from gvk.startup import (
    SettingsOpenListener,
    is_startup_enabled,
    migrate_legacy_startup_command,
    signal_existing_settings,
    toggle_startup,
)
from gvk.updater import (
    UpdateInfo,
    can_self_update,
    check_for_update,
    download_and_verify_update,
    launch_self_replace_helper,
    mark_update_ready,
)

log = logging.getLogger(__name__)


def _bundled_icon() -> Path | None:
    """トレイ・ウィンドウ共通のアプリアイコン（assets/icon.ico）のパス。"""
    base = Path(getattr(sys, "_MEIPASS", "")) if getattr(sys, "frozen", False)         else Path(__file__).resolve().parent.parent
    icon = base / "assets" / "icon.ico"
    return icon if icon.exists() else None


def _set_app_user_model_id() -> None:
    """タスクバーを python(w).exe とは別アプリとして扱わせ、ウィンドウのアイコンを使わせる。"""
    try:
        import ctypes

        ctypes.windll.shell32.SetCurrentProcessExplicitAppUserModelID("warabin55.GameVolumeKeeper")
    except Exception:
        log.debug("AppUserModelID を設定できませんでした", exc_info=True)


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
            args=("--background",),
            required_modules=(),
            task_name="GameVolumeKeeper",
            icon=_bundled_icon(),
        )
    root_dir = Path(__file__).resolve().parent.parent
    return root_dir, load_tray_config(root_dir)


def run_tray(project_dir: Path | None = None, *, background: bool = False) -> int:
    """トレイ常駐アプリを起動する。"""
    _set_app_user_model_id()
    root_dir, cfg = _resolve_root_and_config(project_dir)
    if not background and signal_existing_settings(cfg.id):
        return 0
    config_path = root_dir / "data" / "config.json"
    settings_listener: SettingsOpenListener | None = None
    became_primary = False

    tk_thread = TkThread()
    app_ref: dict[str, TrayApp] = {}
    update_lock = threading.Lock()
    update_probe = threading.local()
    update_state: dict[str, object] = {"info": None, "busy": False}

    def on_state(state: str, detail: str) -> None:
        if "app" in app_ref:
            app_ref["app"].set_state(state, detail)
            # The first worker state only confirms audio initialization.
            # The second comes after a complete polling step.
            states = getattr(update_probe, "states", None)
            if states is not None:
                update_probe.states = states + 1
                if states >= 1:
                    mark_update_ready()
        overlay.request_refresh()

    def on_hotkey_change(new_spec: str) -> None:
        hotkey_mgr.start(new_spec, engine.settings.remeasure_hotkey)

    engine = VolumeKeeperEngine(
        config_path=config_path,
        on_state_change=on_state,
        on_hotkey_change=on_hotkey_change,
    )

    overlay = MeasurementOverlay(tk_thread, engine.get_measurements)

    def on_hotkey_pressed() -> None:
        enabled = engine.toggle_chat_mode()
        gui.refresh()
        if "app" in app_ref:
            app_ref["app"].notify(
                f"雑談モードを {'ON' if enabled else 'OFF'} にしました",
                key=f"chat_{enabled}",
            )

    def on_remeasure() -> None:
        count = engine.remeasure_active_games()
        log.info("再計測を受け付けました（対象 %d 件）", count)
        gui.refresh()

    def get_update_info() -> UpdateInfo | None:
        with update_lock:
            val = update_state["info"]
            return val if isinstance(val, UpdateInfo) else None

    def _apply_update_in_background(info: UpdateInfo) -> None:
        if "app" in app_ref:
            app_ref["app"].notify(
                f"v{info.latest_version} をダウンロード・検証しています...",
                key=f"updating_{info.latest_version}",
            )
        update_handed_off = False
        try:
            exe_path = Path(sys.executable).resolve()
            staged = exe_path.with_suffix(exe_path.suffix + ".new")
            download_and_verify_update(info, staged)
            launch_self_replace_helper(staged, target_exe=exe_path)
            if "app" in app_ref:
                app_ref["app"].stop()
            update_handed_off = True
        except Exception as exc:
            log.exception("自動アップデートに失敗しました")
            tk_thread.call(
                lambda root, error=str(exc): messagebox.showerror(
                    "アップデート失敗",
                    f"自動アップデートに失敗しました:\n{error}\n\nGitHub Releases から手動でダウンロードしてください。",
                    parent=root,
                )
            )
        finally:
            if not update_handed_off:
                with update_lock:
                    update_state["busy"] = False

    def on_check_update_interactive() -> None:
        with update_lock:
            if update_state["busy"]:
                return
            update_state["busy"] = True

        def _worker() -> None:
            keep_busy = False
            try:
                info = check_for_update()
                with update_lock:
                    update_state["info"] = info

                if not info.has_update:
                    tk_thread.call(
                        lambda root: messagebox.showinfo(
                            "アップデート確認",
                            f"最新バージョンです (v{info.current_version})。",
                            parent=root,
                        )
                    )
                    return

                if can_self_update() and info.exe_url:
                    confirmed = tk_thread.call(
                        lambda root: messagebox.askyesno(
                            "アップデートがあります",
                            f"新しいバージョン v{info.latest_version} が公開されています"
                            f"（現在 v{info.current_version}）。\n\n"
                            "今すぐダウンロードして自動更新・再起動しますか？",
                            parent=root,
                        )
                    ).result(timeout=300)
                    if confirmed:
                        keep_busy = True
                        threading.Thread(
                            target=_apply_update_in_background,
                            args=(info,),
                            daemon=True,
                            name="gvk-updater-apply",
                        ).start()
                else:
                    confirmed = tk_thread.call(
                        lambda root: messagebox.askyesno(
                            "アップデートがあります",
                            f"新しいバージョン v{info.latest_version} が公開されています"
                            f"（現在 v{info.current_version}）。\n\n"
                            "GitHub のリリースページを開きますか？",
                            parent=root,
                        )
                    ).result(timeout=300)
                    if confirmed:
                        webbrowser.open(info.release_url)
            except Exception as exc:
                log.warning("アップデート確認に失敗しました: %s", exc)
                tk_thread.call(
                    lambda root, error=str(exc): messagebox.showerror(
                        "アップデート確認エラー",
                        f"最新バージョンの確認に失敗しました:\n{error}",
                        parent=root,
                    )
                )
            finally:
                if not keep_busy:
                    with update_lock:
                        update_state["busy"] = False

        threading.Thread(target=_worker, daemon=True, name="gvk-updater-check").start()

    def _startup_update_check() -> None:
        time.sleep(5.0)
        try:
            info = check_for_update()
            with update_lock:
                update_state["info"] = info
            if info.has_update and "app" in app_ref:
                app_ref["app"].notify(
                    f"新しいバージョン v{info.latest_version} が公開されています（トレイメニューまたは設定画面から更新可能）",
                    key=f"update_avail_{info.latest_version}",
                )
        except Exception as exc:
            log.debug("起動時アップデート確認をスキップしました: %s", exc)

    hotkey_mgr = HotkeyManager(on_trigger=on_hotkey_pressed, on_remeasure=on_remeasure)
    gui = SettingsWindowController(
        tk_thread=tk_thread,
        engine=engine,
        get_hotkey_status=lambda: hotkey_mgr.is_registered,
        get_remeasure_status=lambda: hotkey_mgr.remeasure_registered,
        get_update_info=get_update_info,
        on_check_update=on_check_update_interactive,
        on_exit_app=lambda: app.stop(),
        on_hotkey_capture=hotkey_mgr.set_suspended,
    )

    def show_settings() -> None:
        settings = engine.settings
        calibrate = not settings.level_setup_completed
        gui.open(
            calibrate=calibrate,
            start_tutorial=calibrate and not settings.tutorial_completed,
        )

    def on_start(_app: TrayApp) -> None:
        nonlocal settings_listener, became_primary
        became_primary = True
        on_hotkey_change(engine.settings.chat_mode_hotkey)
        migrate_legacy_startup_command()
        try:
            settings_listener = SettingsOpenListener(cfg.id, show_settings)
        except OSError:
            log.warning("Could not listen for settings requests", exc_info=True)
        if not background:
            show_settings()
        threading.Thread(
            target=_startup_update_check, daemon=True, name="gvk-updater-startup"
        ).start()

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

    def update_menu_label() -> str:
        info = get_update_info()
        if info is not None and info.has_update:
            return f"アップデート (v{info.latest_version} あり)"
        return "アップデートを確認"

    app.add_menu("アクティブゲームを再計測", on_remeasure)
    app.add_menu(
        "Windows 起動時に自動起動",
        on_toggle_startup,
        checked=is_startup_enabled,
    )
    app.add_menu(update_menu_label, on_check_update_interactive)
    app.add_separator()

    def run_worker(stop: threading.Event, ctx: object) -> None:
        update_probe.states = 0
        try:
            engine.run_loop(stop, ctx)
        finally:
            del update_probe.states

    try:
        result = int(app.run(ThreadWorker(run_worker)))
        if result == 0 and not became_primary and not background:
            # A simultaneous launch may win the singleton just before its
            # on_start callback creates the event.
            for _ in range(5):
                if signal_existing_settings(cfg.id):
                    break
                time.sleep(0.05)
        return result
    finally:
        if settings_listener is not None:
            try:
                settings_listener.close()
            except Exception:
                log.exception("Could not close the settings request listener")
        hotkey_mgr.stop()
        try:
            gui.close()
        except Exception:
            log.exception("設定画面の終了処理に失敗しました")
        try:
            overlay.close()
        except Exception:
            log.exception("Could not close the measurement overlay")
        tk_thread.stop()
        tk_thread.join(timeout=3.0)
