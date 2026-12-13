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


def test_capture_keys_live_and_skip_tutorial(window):
    from types import SimpleNamespace

    root, controller, path = window
    controller._chat_key_capture._key_press(SimpleNamespace(state=0, keysym="BackSpace", keycode=8))
    controller._remeasure_key_capture._key_press(SimpleNamespace(state=4, keysym="F9", keycode=120))
    assert not any(isinstance(w, ttk.Button) and w.cget("text") == "基本設定を適用"
                   for w in widgets(controller._win))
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


def _game_feedback_snapshot(controller, *, remeasuring=False, can_undo=True):
    from dataclasses import replace

    from gvk.engine import GameFeedback, LiveSessionView

    engine = controller._engine
    _add_games(engine, ["a", "b"])
    snap = engine.get_snapshot()
    a = next(game for game in snap.games if game.display_name == "a")
    b = next(game for game in snap.games if game.display_name == "b")
    status = "measuring" if remeasuring else "locked"
    common = dict(pid=123, exe_path=a.exe_path, exe_name="a.exe",
                  display_name="a", current_volume=0.5, saved_volume=0.5,
                  measured_lufs=-30.0, active=True, muted=False, auto_muted=False,
                  mute_when_inactive=False, status=status, measure_progress=0.7)
    sessions = [LiveSessionView(session_key=f"a-{suffix}", device_name=suffix, **common)
                for suffix in ("headphones", "speaker")]
    feedback = GameFeedback(
        exe_path=a.exe_path, display_name="a",
        reason="音量を −4.0 dB 調整" if not remeasuring else "有音を収集中",
        measuring=remeasuring, remeasuring=remeasuring, samples=42, total_samples=60,
        target_lufs=-34.5, can_undo=can_undo, foreground=True,
    )
    return a.exe_path, b.exe_path, replace(snap, sessions=sessions,
                                          game_feedback={a.exe_path: feedback})


def test_game_feedback_remeasurement_progress_and_reason_in_both_tables(window):
    _, controller, _ = window
    path, _, snapshot = _game_feedback_snapshot(controller, remeasuring=True)
    controller._apply_snapshot(snapshot)
    assert controller._live_tree.set("a-headphones", "status") == "再計測中 42/60"
    assert controller._games_tree.set(path, "mode") == "再計測中 42/60"
    assert controller._live_tree.set("a-headphones", "reason") == "有音を収集中"
    assert controller._games_tree.set(path, "reason") == "有音を収集中"


@pytest.mark.parametrize("source", ["games", "live"])
def test_undo_volume_button_only_restores_selected_eligible_game(window, monkeypatch, source):
    from dataclasses import replace

    root, controller, _ = window
    path, unrelated_path, snapshot = _game_feedback_snapshot(controller)
    monkeypatch.setattr(controller._engine, "get_snapshot", lambda: snapshot)
    controller._apply_snapshot(snapshot)
    assert controller._games_tree.set(path, "reason") == "音量を −4.0 dB 調整"
    assert controller._game_undo_btn.instate(("disabled",))
    assert controller._live_undo_btn.instate(("disabled",))
    if source == "live":
        controller._notebook.select(0)
        controller._live_tree.selection_set("a-headphones", "a-speaker")
        undo_button = controller._live_undo_btn
    else:
        controller._notebook.select(1)
        controller._games_tree.selection_set(unrelated_path)
        root.update()
        assert controller._game_undo_btn.instate(("disabled",))
        controller._games_tree.selection_set(path, unrelated_path)
        undo_button = controller._game_undo_btn
    root.update()
    assert not undo_button.instate(("disabled",))

    restored_feedback = replace(snapshot.game_feedback[path], can_undo=False)
    restored_snapshot = replace(snapshot, game_feedback={path: restored_feedback})
    monkeypatch.setattr(controller._engine, "get_snapshot", lambda: restored_snapshot)
    undo = Mock(return_value=True)
    monkeypatch.setattr(controller._engine, "undo_game_volume", undo)
    undo_button.invoke()
    undo.assert_called_once_with(path)
    root.update_idletasks()
    assert undo_button.instate(("disabled",))


def test_game_waiting_for_first_audio_is_not_labeled_locked(window):
    from dataclasses import replace

    _, controller, _ = window
    _, _, snapshot = _game_feedback_snapshot(controller)
    waiting = replace(
        snapshot.sessions[0], active=False, saved_volume=None, measured_lufs=None,
    )
    controller._apply_snapshot(replace(snapshot, sessions=[waiting], games=[], game_feedback={}))
    assert controller._live_tree.set(waiting.session_key, "status") == "計測待ち (無音)"


def test_target_scale_selects_and_saves_minimum_loudness(window):
    root, controller, config_path = window
    controller._target_scale.set(-60)
    complete = tk.BooleanVar(root, value=False)
    root.after(260, complete.set, True)
    root.wait_variable(complete)
    assert controller._target_lufs_var.get() == -60
    assert load_settings(config_path).target_lufs == -60


def test_header_toggle_width_does_not_change_with_state(window):
    root, controller, _ = window
    toggles = (controller._chat_btn, controller._bypass_btn)
    root.update_idletasks()
    initial = [(button.winfo_reqwidth(), button.winfo_width()) for button in toggles]
    assert all(button.cget("text").endswith("OFF") for button in toggles)
    for button in toggles:
        button.invoke()
        root.update_idletasks()
        assert button.cget("text").endswith("ON")
        assert [(control.winfo_reqwidth(), control.winfo_width()) for control in toggles] == initial


def _menu_states(menu):
    return [menu.entrycget(index, "state") for index in range(menu.index(tk.END) + 1)]


def test_selection_needed_for_toolbar_menu_and_keyboard_actions(window, monkeypatch):
    root, controller, _ = window
    game_path, _, snapshot = _game_feedback_snapshot(controller)
    monkeypatch.setattr(controller._engine, "get_snapshot", lambda: snapshot)
    controller._apply_snapshot(snapshot)
    ctl_groups = (controller._live_actions, controller._game_actions)
    menus = (controller._live_menu, controller._game_menu)
    assert all(control.instate(("disabled",)) for group in ctl_groups for control in group)
    assert all(set(_menu_states(menu)) == {"disabled"} for menu in menus)
    assert not controller._bypass_btn.instate(("disabled",))
    assert not controller._steam_btn.instate(("disabled",))

    # A context menu on the empty part of the list cannot execute a command.
    controller._notebook.select(1)
    root.update()
    game_tree = controller._games_tree
    popup = Mock()
    monkeypatch.setattr(controller._game_menu, "tk_popup", popup)
    monkeypatch.setattr(controller._game_menu, "grab_release", Mock())
    game_tree.event_generate("<Button-3>", x=10, y=2)
    popup.assert_called_once()
    removed = Mock()
    monkeypatch.setattr(controller._engine, "remove_game", removed)
    controller._game_menu.invoke("削除")
    game_tree.focus_force()
    game_tree.event_generate("<Delete>")
    root.update()
    removed.assert_not_called()

    # Right-clicking an actual row selects it and enables the commands.
    x, y, _, _ = game_tree.bbox(game_path)
    game_tree.event_generate("<Button-3>", x=x + 2, y=y + 2)
    root.update()
    assert game_tree.selection() == (game_path,)
    assert all(not control.instate(("disabled",)) for control in controller._game_actions)
    assert set(_menu_states(controller._game_menu)) == {"normal"}
    assert not controller._game_undo_btn.instate(("disabled",))

    game_tree.event_generate("<Escape>")
    root.update()
    assert not game_tree.selection()
    assert all(control.instate(("disabled",)) for control in controller._game_actions)
    assert set(_menu_states(controller._game_menu)) == {"disabled"}

    controller._notebook.select(0)
    controller._live_tree.selection_set("a-headphones")
    root.update()
    assert all(not control.instate(("disabled",)) for control in controller._live_actions)
    assert set(_menu_states(controller._live_menu)) == {"normal"}


def test_rule_removal_buttons_follow_each_lists_selection(window):
    root, controller, _ = window
    engine = controller._engine
    engine.update_global_settings(ignore_exes=["speaker.exe"])
    controller._apply_snapshot(engine.get_snapshot())
    assert controller._remove_dir_btn.instate(("disabled",))
    assert controller._remove_ignore_btn.instate(("disabled",))
    controller._notebook.select(2)
    root.update()
    controller._dir_list.selection_set(0)
    controller._dir_list.event_generate("<<ListboxSelect>>")
    root.update()
    assert not controller._remove_dir_btn.instate(("disabled",))
    assert controller._remove_ignore_btn.instate(("disabled",))
    controller._ign_list.selection_set(0)
    controller._ign_list.event_generate("<<ListboxSelect>>")
    root.update()
    assert not controller._remove_ignore_btn.instate(("disabled",))
    controller._remove_ignore_btn.invoke()
    assert not engine.settings.ignore_exes
    assert controller._remove_ignore_btn.instate(("disabled",))
    assert not controller._remove_dir_btn.instate(("disabled",))


def _left_click(widget, x=2, y=2, *, state=0):
    widget.event_generate("<ButtonPress-1>", x=x, y=y, state=state)
    widget.event_generate("<ButtonRelease-1>", x=x, y=y, state=state)


@pytest.mark.parametrize("tab", [0, 1])
def test_outside_click_clears_selection_but_row_and_action_clicks_keep_it(window, monkeypatch, tab):
    root, controller, _ = window
    game_path, other_path, snapshot = _game_feedback_snapshot(controller)
    monkeypatch.setattr(controller._engine, "get_snapshot", lambda: snapshot)
    controller._apply_snapshot(snapshot)
    controller._notebook.select(tab)
    root.update()

    if tab == 0:
        tree, actions, first, second = (
            controller._live_tree, controller._live_actions, "a-headphones", "a-speaker",
        )
    else:
        tree, actions, first, second = controller._games_tree, controller._game_actions, game_path, other_path
    tree.selection_set(first)
    root.update()
    x, y, _, _ = tree.bbox(second)
    _left_click(tree, x=x + 2, y=y + 2, state=0x4)  # Ctrl click
    assert set(tree.selection()) == {first, second}

    scale = next(control for control in actions if isinstance(control, ttk.Scale))
    _left_click(scale, x=100)
    assert set(tree.selection()) == {first, second}
    scrollbar = next(control for control in tree.master.winfo_children()
                     if isinstance(control, ttk.Scrollbar))
    _left_click(scrollbar)
    assert set(tree.selection()) == {first, second}
    _left_click(controller._chat_btn)
    assert set(tree.selection()) == {first, second}

    blank_y = tree.winfo_height() - 3
    assert not tree.identify_row(blank_y)
    _left_click(tree, x=12, y=blank_y)
    assert not tree.selection()
    root.update_idletasks()
    assert all(control.instate(("disabled",)) for control in actions)

    controller._live_tree.selection_set("a-headphones")
    controller._games_tree.selection_set(game_path)
    _left_click(controller._badge)
    assert not controller._live_tree.selection()
    assert not controller._games_tree.selection()


def test_volume_percentages_round_to_integers_without_changing_lufs(window, monkeypatch):
    from dataclasses import replace

    root, controller, _ = window
    game_path, _, snap = _game_feedback_snapshot(controller)
    sessions = [replace(s, current_volume=0.0524, saved_volume=0.005, measured_lufs=-30.3)
                for s in snap.sessions]
    games = [replace(g, volume=0.076, measured_lufs=-31.4) if g.exe_path == game_path else g
             for g in snap.games]
    snap = replace(snap, sessions=sessions, games=games)
    monkeypatch.setattr(controller._engine, "get_snapshot", lambda: snap)
    controller._apply_snapshot(snap)

    assert controller._live_tree.set("a-headphones", "cur_vol") == "5%"
    assert controller._live_tree.set("a-headphones", "saved_vol") == "1%"
    assert controller._live_tree.set("a-headphones", "raw_db") == "-30.3 LUFS"
    assert controller._games_tree.set(game_path, "vol") == "8%"
    assert controller._games_tree.set(game_path, "raw_db") == "-31.4 LUFS"

    controller._games_tree.selection_set(game_path)
    root.update()
    manual_scale = next(control for control in controller._game_actions if isinstance(control, ttk.Scale))
    manual_scale.set(8.6)
    assert controller._game_vol_var.get() == 9
    assert controller._game_vol_lbl.cget("text") == "9%"
    set_volume = Mock()
    monkeypatch.setattr(controller._engine, "set_game_volume", set_volume)
    controller._on_game_set_volume()
    set_volume.assert_called_once_with(game_path, 0.09, locked=True)


def test_selection_actions_coalesce_pending_state_changes(window, monkeypatch):
    root, controller, _ = window
    path, _, snapshot = _game_feedback_snapshot(controller)
    monkeypatch.setattr(controller._engine, "get_snapshot", lambda: snapshot)
    controller._apply_snapshot(snapshot)
    root.update()
    commands_written = []
    original = controller._apply_widget_commands

    def capture(commands):
        if commands:
            commands_written.append(commands)
        original(commands)

    monkeypatch.setattr(controller, "_apply_widget_commands", capture)
    tree = controller._games_tree
    tree.selection_set(path)
    controller._on_game_select(None)
    first_paint = controller._selection_after_id
    tree.selection_remove(path)
    controller._on_game_select(None)
    tree.selection_set(path)
    controller._on_game_select(None)
    assert first_paint is not None and controller._selection_after_id == first_paint
    assert all(control.instate(("disabled",)) for control in controller._game_actions)
    assert not commands_written

    root.update()
    assert len(commands_written) == 1
    assert all((str(control), "state", "!disabled") in commands_written[0]
               for control in controller._game_actions)
    assert (str(controller._game_undo_btn), "state", "!disabled") in commands_written[0]
    assert all(not control.instate(("disabled",)) for control in controller._game_actions)

    controller._apply_snapshot(snapshot)
    root.update()
    assert len(commands_written) == 1  # Periodic refresh with the same state never redraws controls.


def test_closing_settings_cancels_pending_selection_paint(window, monkeypatch):
    root, controller, _ = window
    apply_states = Mock(wraps=controller._paint_selection_controls)
    monkeypatch.setattr(controller, "_paint_selection_controls", apply_states)
    apply_widgets = Mock(wraps=controller._apply_widget_commands)
    monkeypatch.setattr(controller, "_apply_widget_commands", apply_widgets)
    controller._schedule_selection_controls()
    assert controller._selection_after_id is not None
    controller._close_on_tk(root)
    root.update()
    assert controller._selection_after_id is None
    apply_states.assert_not_called()

    controller._open_on_tk(root)
    root.update()
    control_batches = [call for call in apply_widgets.call_args_list
                       if any(command[1] == "state" for command in call.args[0])]
    assert len(control_batches) == 1
    assert all(control.instate(("disabled",)) for control in controller._game_actions)


def _many_rows_snapshot(controller, count=100):
    from dataclasses import replace

    _, _, sample = _game_feedback_snapshot(controller)
    return replace(
        sample,
        sessions=[replace(sample.sessions[0], session_key=f"session {i}",
                          display_name=f"Game {i}", exe_path=rf"d:\games\game{i}.exe",
                          current_volume=0.081, saved_volume=0.081) for i in range(count)],
        games=[replace(sample.games[0], exe_path=rf"d:\games\game{i}.exe",
                       display_name=f"Game {i}", volume=0.081) for i in range(count)],
        game_feedback={},
    )


def test_snapshot_updates_only_actual_rendered_differences(window, monkeypatch):
    from dataclasses import replace

    root, controller, _ = window
    snapshot = _many_rows_snapshot(controller)
    monkeypatch.setattr(controller._engine, "get_snapshot", lambda: snapshot)
    controller._apply_snapshot(snapshot)
    root.update_idletasks()
    calls = Mock(wraps=controller._apply_widget_commands)
    monkeypatch.setattr(controller, "_apply_widget_commands", calls)
    for _ in range(5):
        controller._apply_snapshot(snapshot)
    calls.assert_not_called()

    sessions = list(snapshot.sessions)
    sessions[0] = replace(sessions[0], current_volume=0.082, pid=9999)
    snapshot = replace(snapshot, sessions=sessions)
    controller._apply_snapshot(snapshot)
    calls.assert_not_called()  # Both raw mixer values render as 8%.

    games = list(snapshot.games)
    sessions[0] = replace(sessions[0], current_volume=0.44)
    games[1] = replace(games[1], volume=0.12)
    snapshot = replace(snapshot, sessions=sessions, games=games)
    controller._apply_snapshot(snapshot)
    calls.assert_called_once()
    commands = calls.call_args.args[0]
    assert [(command[0], command[1], command[2]) for command in commands] == [
        (str(controller._live_tree), "item", sessions[0].session_key),
        (str(controller._games_tree), "item", games[1].exe_path),
    ]
    assert controller._live_tree.set(sessions[0].session_key, "cur_vol") == "44%"
    assert controller._games_tree.set(games[1].exe_path, "vol") == "12%"

    calls.reset_mock()
    snapshot = replace(snapshot, chat_mode=True)
    controller._apply_snapshot(snapshot)
    calls.assert_called_once()
    commands = calls.call_args.args[0]
    assert len(commands) == 3  # Text, color and chat toggle.
    assert "雑談モード" in controller._status_var.get()
    assert controller._chat_btn.cget("text").endswith("ON")


@pytest.mark.parametrize("tab", [0, 1])
def test_reordering_keeps_tree_selection_focus_and_top_visible_row(window, monkeypatch, tab):
    from dataclasses import replace

    root, controller, _ = window
    snapshot = _many_rows_snapshot(controller)
    monkeypatch.setattr(controller._engine, "get_snapshot", lambda: snapshot)
    controller._apply_snapshot(snapshot)
    controller._notebook.select(tab)
    root.update()
    tree = controller._live_tree if tab == 0 else controller._games_tree
    tree.yview_moveto(0.42)
    root.update_idletasks()
    before = tree.get_children()
    top_before = before[round(tree.yview()[0] * len(before))]
    tree.selection_set(top_before, before[5])
    tree.focus(top_before)
    root.update_idletasks()
    original_commands = controller._apply_widget_commands
    calls = Mock(wraps=original_commands)
    monkeypatch.setattr(controller, "_apply_widget_commands", calls)

    # Move eight rows above the viewport without changing the per-row zebra striping.
    order = lambda items: items[-8:] + items[:-8]
    snapshot = replace(snapshot, sessions=order(snapshot.sessions), games=order(snapshot.games))
    controller._apply_snapshot(snapshot)
    root.update_idletasks()
    after = tree.get_children()
    assert after == order(before)
    assert set(tree.selection()) == {top_before, before[5]}
    assert tree.focus() == top_before
    assert after[round(tree.yview()[0] * len(after))] == top_before
    assert sum(command[0] == str(tree) and command[1] == "children"
               for call in calls.call_args_list for command in call.args[0]) == 1


def test_rule_splice_preserves_unmodified_selection(window, monkeypatch):
    from dataclasses import replace

    root, controller, _ = window
    snapshot = replace(controller._engine.get_snapshot(), ignore_exes=["first.exe", "second.exe"])
    monkeypatch.setattr(controller._engine, "get_snapshot", lambda: snapshot)
    controller._notebook.select(2)
    controller._apply_snapshot(snapshot)
    root.update_idletasks()
    controller._ign_list.selection_set(1)
    controller._on_rule_selection()
    snapshot = replace(snapshot, ignore_exes=["new.exe", "first.exe", "second.exe"])
    controller._apply_snapshot(snapshot)
    assert controller._ign_list.get(0, tk.END) == ("new.exe", "first.exe", "second.exe")
    assert controller._ign_list.curselection() == (2,)
    assert not controller._remove_ignore_btn.instate(("disabled",))



def test_hotkey_reset_icon_only_restores_its_field(window):
    from types import SimpleNamespace

    _, controller, path = window
    controller._chat_key_capture._key_press(SimpleNamespace(state=4, keysym="F8", keycode=119))
    controller._remeasure_key_capture._key_press(SimpleNamespace(state=4, keysym="F9", keycode=120))
    reset = [w for w in widgets(controller._win)
             if isinstance(w, ttk.Button) and w.cget("text") == "↺"]
    assert len(reset) == 2
    reset[0].invoke()
    assert controller._chat_key_capture.value == "Ctrl+Alt+F10"
    assert controller._remeasure_key_capture.value == "Ctrl+F9"
    saved = load_settings(path)
    assert (saved.chat_mode_hotkey, saved.remeasure_hotkey) == ("Ctrl+Alt+F10", "Ctrl+F9")
    reset[1].invoke()
    assert load_settings(path).remeasure_hotkey == "Ctrl+Alt+F11"


def test_basic_levels_coalesce_and_save_on_close(window, monkeypatch):
    root, controller, path = window
    real_apply = controller._engine.update_global_settings
    update = Mock(wraps=real_apply)
    monkeypatch.setattr(controller._engine, "update_global_settings", update)
    for target in (-37, -39, -42):
        controller._target_scale.set(target)
    controller._duck_scale.set(-18)
    assert update.call_count == 0
    controller._close_on_tk(root)
    update.assert_called_once_with(target_lufs=-42.0, chat_mode_duck_db=-18.0, unlock_all_games=False)
    saved = load_settings(path)
    assert (saved.target_lufs, saved.chat_mode_duck_db) == (-42, -18)


def test_capture_focus_transfer_keeps_shortcuts_suspended(window):
    root, controller, _ = window
    capture = Mock()
    controller._on_hotkey_capture = capture
    controller._on_capture_focus("chat_mode_hotkey", True)
    controller._on_capture_focus("chat_mode_hotkey", False)
    controller._on_capture_focus("remeasure_hotkey", True)
    root.update_idletasks()
    assert [call.args for call in capture.call_args_list] == [(True,)]
    controller._on_capture_focus("remeasure_hotkey", False)
    root.update_idletasks()
    assert [call.args for call in capture.call_args_list] == [(True,), (False,)]
