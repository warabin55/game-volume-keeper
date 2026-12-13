"""実際の Tk ウィジェットで設定画面・終了確認・ガイドを検証する。"""

from __future__ import annotations

import tkinter as tk
from threading import current_thread
from tkinter import ttk
from unittest.mock import Mock

import pytest
from trayhost.tk import TkThread

from gvk import gui, startup
from gvk.config import AppSettings, load_settings, save_settings
from gvk.engine import VolumeKeeperEngine
from gvk.tutorial import TUTORIAL_STEPS, placement


@pytest.mark.parametrize("scenario", ["tutorial", "close_dialog", "startup_error"])
def test_tk_thread_releases_window_variables(tmp_path, monkeypatch, caplog, scenario):
    finalized_on = []
    original_del = tk.Variable.__del__

    def record_del(var):
        finalized_on.append(current_thread())
        original_del(var)

    monkeypatch.setattr(tk.Variable, "__del__", record_del)
    monkeypatch.setattr(startup, "is_startup_enabled", lambda: False)
    tk_thread = TkThread()
    controller = gui.SettingsWindowController(
        tk_thread, VolumeKeeperEngine(tmp_path / "config.json")
    )
    if scenario == "startup_error":
        build_ui = controller._build_ui

        def fail_build(win):
            build_ui(win)
            var = tk.StringVar(win, value="起動失敗のテスト")
            raise RuntimeError(var.get())

        monkeypatch.setattr(controller, "_build_ui", fail_build)

    try:
        controller.open(start_tutorial=True)

        def verify_open(root):
            if scenario == "startup_error":
                assert controller._win is None
                return
            assert controller._tutorial.popup is not None
            if scenario == "close_dialog":
                controller._confirm_close(root)
                assert controller._startup_var is not None

        tk_thread.call(verify_open).result(timeout=5)
    finally:
        # close() が実行されずルートが先に破棄される経路を検証する。
        tk_thread.stop()
        tk_thread.join(timeout=5)

    assert not tk_thread.thread.is_alive()
    assert controller._win is None
    assert controller._tutorial is None
    assert controller._startup_var is None
    assert finalized_on and all(thread is tk_thread.thread for thread in finalized_on)
    if scenario == "startup_error":
        record = next(record for record in caplog.records if record.name == gui.__name__)
        assert "起動失敗のテスト" in record.getMessage()
        assert record.exc_info is None


def widgets(parent):
    for child in parent.winfo_children():
        yield child
        yield from widgets(child)


def click(parent, label):
    button = next(w for w in widgets(parent)
                  if isinstance(w, ttk.Button) and w.cget("text") == label)
    button.invoke()


@pytest.fixture(scope="module")
def tk_root():
    root = tk.Tk()
    root.withdraw()
    yield root
    root.destroy()


@pytest.fixture
def window(tmp_path, monkeypatch, tk_root):
    path = tmp_path / "config.json"
    save_settings(path, AppSettings(game_dirs=[r"D:\Games"]))
    engine = VolumeKeeperEngine(path)
    root = tk_root
    errors = []
    root.report_callback_exception = lambda kind, exc, tb: errors.append(exc)
    monkeypatch.setattr(startup, "is_startup_enabled", Mock(return_value=False))
    monkeypatch.setattr(startup, "set_startup_enabled", Mock(return_value=True))
    controller = gui.SettingsWindowController(
        Mock(), engine, get_hotkey_status=lambda: True,
        get_remeasure_status=lambda: False, on_exit_app=Mock(),
    )
    try:
        controller._open_on_tk(root)
        root.update()
        yield root, controller, path
    finally:
        controller._close_on_tk(root)
        root.update()
        assert not errors


def test_tutorial_button_is_left_of_chat_button(window):
    _, controller, _ = window
    chat = controller._chat_btn
    tutorial = next(widget for widget in chat.master.winfo_children()
                    if isinstance(widget, ttk.Button) and widget.cget("text") == "チュートリアル")
    assert tutorial.winfo_x() + tutorial.winfo_width() <= chat.winfo_x()


def test_guide_steps_and_bounds():
    assert [step.target for step in TUTORIAL_STEPS] == [
        "target", "chat", "remeasure", "mute", "folders", "close",
    ]
    assert "再計測" in TUTORIAL_STEPS[2].body
    assert "非アクティブ消音切替" in TUTORIAL_STEPS[3].body
    assert "自動起動" in TUTORIAL_STEPS[5].body
    area = (-1280, 0, 0, 720)
    assert placement((-1280, 0, -1270, 32), area, 380, 180) == (-1280, 32, 14, True)
    assert placement((-10, 688, 0, 720), area, 380, 180) == (-380, 508, 366, False)


def test_tutorial_tracks_tabs_and_finishes(window):
    root, controller, path = window
    controller._open_on_tk(root, start_tutorial=True)
    guide = controller._tutorial
    win = controller._win
    win.geometry("950x620+60+60")
    for i, step in enumerate(TUTORIAL_STEPS):
        root.update()
        popup = guide.popup
        assert popup.winfo_viewable() and popup.overrideredirect()
        assert guide.counter.cget("text") == f"{i+1} / 6"
        if step.tab is not None:
            assert controller._notebook.index("current") == step.tab
        if step.target != "close":
            target = guide.targets[step.target]
            assert target.winfo_viewable()
            arrow = guide.canvas.coords(guide.canvas.find_all()[0])
            tip_x = popup.winfo_rootx() + arrow[2]
            assert target.winfo_rootx() <= tip_x <= target.winfo_rootx() + target.winfo_width()
        if i == 0:
            before = popup.winfo_rootx()
            win.geometry("970x630+100+65")
            root.update()
            assert popup.winfo_rootx() != before
            win.withdraw()
            root.update()
            assert not popup.winfo_viewable()
            win.deiconify()
            root.update()
            assert popup.winfo_viewable()
        if i == 2:
            assert "Ctrl+Alt+F11" in guide.description.cget("text")
        assert not load_settings(path).tutorial_completed
        click(popup, "完了" if i == 5 else "次へ")
    assert guide.popup is None
    assert load_settings(path).tutorial_completed
    click(win, "チュートリアル")
    root.update()
    assert guide.index == 0 and guide.popup.winfo_viewable()
    controller._close_on_tk(root)
    assert guide.popup is None


def test_apply_keys_and_skip_tutorial(window):
    root, controller, path = window
    controller._hotkey_var.set("")
    controller._remeasure_var.set("  Ctrl+F9 ")
    click(controller._win, "基本設定を適用")
    saved = load_settings(path)
    assert saved.chat_mode_hotkey == "" and saved.remeasure_hotkey == "Ctrl+F9"
    assert [w.cget("text") for w in controller._key_states] == ["無効", "登録失敗"]
    click(controller._win, "チュートリアル")
    guide = controller._tutorial
    root.update()
    click(guide.popup, "次へ")
    assert "無効" in guide.description.cget("text")
    click(guide.popup, "次へ")
    assert "Ctrl+F9" in guide.description.cget("text")
    click(guide.popup, "スキップ")
    assert guide.popup is None
    assert load_settings(path).tutorial_completed


@pytest.mark.parametrize("action,initial", [
    ("トレイに最小化", False), ("アプリを終了", True), ("キャンセル", True)
])
def test_close_dialog(window, action, initial):
    root, controller, path = window
    win = controller._win
    assert not any(isinstance(w, ttk.Checkbutton) and "自動起動" in str(w.cget("text"))
                   for w in widgets(win))
    startup.is_startup_enabled.return_value = initial
    click(win, "チュートリアル")
    root.update()
    win.tk.call(win.protocol("WM_DELETE_WINDOW"))
    root.update()
    dialog = controller._dialog
    assert dialog.grab_current() == dialog
    assert controller._tutorial.popup is None
    check = next(w for w in widgets(dialog) if isinstance(w, ttk.Checkbutton))
    assert check.instate(["selected"]) == initial
    check.invoke()
    click(dialog, action)
    root.update()
    assert controller._dialog is None
    if action == "キャンセル":
        startup.set_startup_enabled.assert_not_called()
        assert controller._win == win
    else:
        startup.set_startup_enabled.assert_called_once_with(not initial)
        assert controller._win is None
    assert controller._on_exit_app.call_count == int(action == "アプリを終了")
    assert not load_settings(path).tutorial_completed


def test_close_startup_error_and_retry(window, monkeypatch):
    root, controller, _ = window
    monkeypatch.setattr(gui.messagebox, "showerror", Mock())
    startup.set_startup_enabled.side_effect = PermissionError()
    controller._confirm_close(root)
    dialog = controller._dialog
    check = next(w for w in widgets(dialog) if isinstance(w, ttk.Checkbutton))
    check.invoke()
    click(dialog, "アプリを終了")
    gui.messagebox.showerror.assert_called_once()
    assert controller._dialog is dialog
    controller._on_exit_app.assert_not_called()
    check.invoke()
    click(dialog, "アプリを終了")
    assert startup.set_startup_enabled.call_count == 1
    controller._on_exit_app.assert_called_once()


def test_steam_rediscovery_merges_only_new_dirs(window, monkeypatch):
    root, controller, path = window
    monkeypatch.setattr(gui, "discover_steam_game_dirs",
                        lambda: ["d:/GAMES/", "E:/New", "e:/new/."])
    monkeypatch.setattr(gui.messagebox, "showinfo", Mock())
    controller._notebook.select(2)
    root.update()
    for _ in range(2):
        click(controller._win, "Steam フォルダを再検出")
        assert load_settings(path).game_dirs == [r"D:\Games", "E:/New"]
        assert controller._dir_list.get(0, tk.END) == (r"D:\Games", "E:/New")


def _add_games(engine, names):
    for name in names:
        engine.add_game(rf"D:\Games\{name}\{name}.exe", name)


def test_games_tree_supports_multi_select_actions(window):
    root, controller, _ = window
    engine = controller._engine
    _add_games(engine, ["a", "b", "c"])
    controller._apply_snapshot(engine.get_snapshot())
    tree = controller._games_tree
    assert str(tree.cget("selectmode")) == "extended"
    tree.selection_set(tree.get_children())
    root.update()
    assert len(controller._selected_game_paths()) == 3
    click(controller._win, "有効/無効")
    assert all(not g.enabled for g in engine.settings.games.values())
    click(controller._win, "削除")
    assert engine.settings.games == {}


def test_ignore_list_multi_remove_and_multi_add(window, monkeypatch):
    root, controller, _ = window
    engine = controller._engine
    engine.update_global_settings(ignore_exes=["a.exe", "b.exe", "c.exe"])
    controller._apply_snapshot(engine.get_snapshot())
    controller._ign_list.selection_set(0, 1)
    controller._on_remove_ignore()
    assert engine.settings.ignore_exes == ["c.exe"]


def test_hide_ignored_and_tooltip_preferences(window):
    root, controller, path = window
    engine = controller._engine
    controller._hide_ignored_var.set(True)
    controller._on_toggle_hide_ignored()
    controller._tips_var.set(False)
    controller._on_toggle_tooltips()
    saved = load_settings(path)
    assert saved.hide_ignored_sessions is True and saved.show_tooltips is False
    assert controller._tooltips_enabled() is False
    controller._tips_var.set(True)
    assert controller._tooltips_enabled() is True
