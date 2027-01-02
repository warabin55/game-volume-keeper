//! Native Windows UI. Only the message thread owns windows; all mixer work is
//! performed by the engine. Drawing and hit testing use the same DIP layout.
use crate::engine::{Command, View};
use crate::view_mailbox::ViewReceiver;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
};

pub(crate) const TITLE: &str = "SoundKeeper";
const MAIN_CLASS: &str = "GameVolumeKeeper Rust";
const POP_CLASS: &str = "GameVolumeKeeper Rust Meter";
const TRAY_MSG: u32 = 0x8000 + 42;
const SHOW_MSG: u32 = TRAY_MSG + 1;
const MODE_PROP: &str = "GVK.Rust.LaunchMode";
const PENDING_MODE_PROP: &str = "GVK.Rust.PendingLaunchMode";
use crate::design_tokens::{
    Surface, ThemeTokens,
    component::{self as comp, Button, CONTROL, ROW, TAB_HEIGHT},
    global::{radius, space as sp, stroke, typography as ty},
};

const COMPACT_WIDTH: i32 = 944;
const LANGUAGE_ROW: i32 = CONTROL + sp::S;
const COMPACT_HEIGHT: i32 = 532 + LANGUAGE_ROW;
const EDGE: i32 = comp::DOCK_X;
const CONTENT: i32 = EDGE + comp::CARD_PADDING;
const SETTINGS_TOP: i32 = comp::DOCK_HEIGHT + comp::ITEM_GAP;
const SETTINGS_HEADER: i32 = SETTINGS_TOP + comp::CARD_PADDING;
const TARGET_Y: i32 = SETTINGS_HEADER + CONTROL;
const SLIDER_Y: i32 = TARGET_Y + CONTROL;
const SETTINGS_OPTIONS_Y: i32 = SLIDER_Y + CONTROL;
const LANGUAGE_Y: i32 = SETTINGS_OPTIONS_Y + CONTROL + ty::CAPTION_1.line + sp::S;
const SETTINGS_BOTTOM: i32 = LANGUAGE_Y + CONTROL + comp::CARD_PADDING;
const TAB_TOP: i32 = SETTINGS_BOTTOM + comp::ITEM_GAP + comp::DOCK_Y;
const LIST_TOP: i32 = TAB_TOP + TAB_HEIGHT + comp::DOCK_Y;
const RULE_HEADER: i32 = LIST_TOP + sp::S;
const FIRST: i32 = RULE_HEADER + ROW;
const RULE_FIRST: i32 = FIRST;
const RULE_BUTTON_BOTTOM: i32 = comp::DOCK_Y + CONTROL;
const RULE_BOTTOM_MARGIN: i32 = comp::DOCK_HEIGHT + comp::ITEM_GAP;
const ADD_RULE_WIDTH: i32 = 112;
const VOLUME_BOTTOM: i32 = comp::DOCK_Y + CONTROL;
const ACTION_BOTTOM: i32 = VOLUME_BOTTOM + comp::ITEM_GAP + CONTROL;
const LIST_BOTTOM: i32 = ACTION_BOTTOM + comp::DOCK_Y + comp::ITEM_GAP;
const SCROLL_WIDTH: i32 = sp::L;
const HOTKEY_LABEL: i32 = 120;
const HOTKEY_INPUT: i32 = 164;
const HOTKEY_RESET: i32 = HOTKEY_LABEL + sp::XS + HOTKEY_INPUT + sp::S;
const HOTKEY_STATE: i32 = HOTKEY_RESET + CONTROL + sp::S;
const HOTKEY_WIDTH: i32 = HOTKEY_STATE + 72;
const MEASURE_WIDTH: i32 = 128;
const MUTE_WIDTH: i32 = 156;
const ACTION_GAP: i32 = sp::S;
const ADD_WIDTH: i32 = 92;
const IGNORE_WIDTH: i32 = 72;
const LIVE_MUTE_X: i32 = EDGE + MEASURE_WIDTH + ADD_WIDTH + IGNORE_WIDTH + 3 * ACTION_GAP;
fn reference_label() -> &'static str {
    tr("目標基準に設定", "Set as target")
}
fn scope_label() -> &'static str {
    tr("すべての音声アプリにも適用", "Include all audio apps")
}
const SCOPE_X: i32 = EDGE + ADD_RULE_WIDTH + 60 + 2 * ACTION_GAP;
const SCOPE_WIDTH: i32 = 248;
const APP_TITLE_WIDTH: i32 = 208;
const STATUS_X: i32 = EDGE + APP_TITLE_WIDTH + sp::S;
const SAMPLE_WIDTH: i32 = 104;
const TIPS_WIDTH: i32 = 100;
const GUIDE_WIDTH: i32 = 116;
const BYPASS_WIDTH: i32 = 116;

use crate::i18n::{LanguagePreference, message};
use crate::i18n::{tf, tr};
use crate::{
    config::{normalize_path, step_initial_sample_count},
    dialogs, startup, update,
};
use std::time::{Duration, Instant};
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
#[derive(Debug, PartialEq)]
enum Setup {
    Scope,
    Level,
    Guide,
}
fn interactive_setup(background: bool, view: &View, visible: bool) -> Option<Setup> {
    if background || !visible || !view.activated || !view.armed {
        return None;
    }
    if !view.settings.all_audio_apps_prompted {
        return Some(Setup::Scope);
    }
    after_scope(view)
}
fn after_scope(view: &View) -> Option<Setup> {
    if !view.settings.level_setup_completed {
        Some(Setup::Level)
    } else if !view.settings.tutorial_completed {
        Some(Setup::Guide)
    } else {
        None
    }
}
fn visible_rows(height: i32) -> usize {
    ((height - FIRST - LIST_BOTTOM) / ROW).max(1) as usize
}
fn rule_visible_rows(height: i32) -> usize {
    ((height - RULE_FIRST - RULE_BOTTOM_MARGIN) / ROW).max(1) as usize
}
#[cfg(test)]
#[test]
fn compact_settings_leave_room_for_game_and_rule_rows() {
    assert_eq!(visible_rows(COMPACT_HEIGHT), 3);
    assert_eq!(rule_visible_rows(COMPACT_HEIGHT), 4);
    for h in [COMPACT_HEIGHT, 675] {
        assert!(FIRST + visible_rows(h) as i32 * ROW <= h - LIST_BOTTOM);
        assert!(RULE_FIRST + rule_visible_rows(h) as i32 * ROW <= h - RULE_BOTTOM_MARGIN);
    }
}
fn percentage(v: f32) -> i32 {
    (v.clamp(0.0, 1.0) * 100.0).round() as i32
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Row(usize),
    Rule(usize, usize),
    Tab(usize),
    JumpToLive,
    ShowExcluded,
    Bypass,
    Enable,
    Mute,
    SessionMute(bool),
    Measure,
    Undo,
    Remove,
    Ignore,
    Unlock,
    Reference,
    Exit,
    Hide,
    Prev,
    Next,
    Check,
    Install,
    Sample,
    Guide,
    OpenMixer,
    Language(LanguagePreference),
    Link(WebLink),
    Tips,
    PreferMixerVolume,
    InitialDuration(bool),
    All,
    Startup,
    HideIgnored,
    Bind(usize),
    Reset(usize),
    Slider(usize),
    AutoDirs,
    AllAudio,
    AddDir,
    DelDir,
    AddIgnore,
    DelIgnore,
}
fn tab_focus_after_switch(focus: Option<Action>, destination: usize) -> Option<Action> {
    use Action::*;
    match focus {
        Some(
            Row(_)
            | Rule(_, _)
            | Slider(1)
            | JumpToLive
            | ShowExcluded
            | Enable
            | Mute
            | SessionMute(_)
            | Measure
            | Undo
            | Remove
            | Ignore
            | Unlock
            | Reference
            | Prev
            | Next
            | HideIgnored
            | AutoDirs
            | AllAudio
            | AddDir
            | DelDir
            | AddIgnore
            | DelIgnore,
        ) => Some(Tab(destination)),
        _ => focus,
    }
}
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{
        Dwm::{
            DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_TEXT_COLOR,
            DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
            DwmSetWindowAttribute,
        },
        Gdi::*,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
thread_local! { static STATE:RefCell<Option<Ui>>=const {RefCell::new(None)}; }
struct SessionEnd {
    hwnd: HWND,
    tx: Sender<Command>,
    finished: Receiver<()>,
}
thread_local! {
    // Separate from STATE: Windows can send these messages inside a modal dialog.
    static SESSION_END: RefCell<Option<SessionEnd>> = const { RefCell::new(None) };
    static UPDATE_CONFIRM: RefCell<Option<UpdateConfirm>> = const { RefCell::new(None) };
    static UPDATE_MODAL: Cell<bool> = const { Cell::new(false) };
    static OPEN_LINK: Cell<Option<(HWND,WebLink)>> = const { Cell::new(None) };
    static OPEN_MIXER: Cell<Option<HWND>> = const { Cell::new(None) };
    static APPLY_ALL: Cell<Option<HWND>> = const { Cell::new(None) };
    static REMOVAL: RefCell<Option<Removal>> = const { RefCell::new(None) };
    static ROW_MENU: RefCell<Option<RowMenu>> = const { RefCell::new(None) };
    static ROW_MENU_MODAL: Cell<bool> = const { Cell::new(false) };
    static REMOVAL_MODAL: Cell<bool> = const { Cell::new(false) };
}

struct UpdateConfirm {
    owner: HWND,
    offer: update::Offer,
}

fn present_update(
    present: impl FnOnce(&UpdateConfirm) -> bool,
    resolve: impl FnOnce(UpdateConfirm),
) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            UPDATE_MODAL.with(|busy| busy.set(false));
        }
    }
    if UPDATE_MODAL.with(Cell::get)
        || REMOVAL_MODAL.with(Cell::get)
        || !STATE.with(|state| state.try_borrow_mut().is_ok())
    {
        return;
    }
    let Some(request) = UPDATE_CONFIRM.with(|pending| pending.borrow_mut().take()) else {
        return;
    };
    UPDATE_MODAL.with(|busy| busy.set(true));
    let _reset = Reset;
    if present(&request) {
        resolve(request);
    }
}

struct RowMenu {
    owner: HWND,
    point: POINT,
    tab: usize,
    selected: Vec<String>,
    items: Vec<(String, Action, Vec<String>)>,
}

fn present_row_menu(
    present: impl FnOnce(&RowMenu) -> Option<usize>,
    resolve: impl FnOnce(RowMenu, usize),
) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ROW_MENU_MODAL.with(|busy| busy.set(false));
        }
    }
    if ROW_MENU_MODAL.with(Cell::get) || !STATE.with(|state| state.try_borrow_mut().is_ok()) {
        return;
    }
    let Some(request) = ROW_MENU.with(|pending| pending.borrow_mut().take()) else {
        return;
    };
    ROW_MENU_MODAL.with(|busy| busy.set(true));
    let _reset = Reset;
    if let Some(index) = present(&request) {
        resolve(request, index);
    }
}
struct Removal {
    owner: HWND,
    paths: Vec<String>,
    question: String,
}

fn present_removal(present: impl FnOnce(&Removal) -> bool, resolve: impl FnOnce(Removal)) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REMOVAL_MODAL.with(|busy| busy.set(false));
        }
    }
    if UPDATE_MODAL.with(Cell::get)
        || REMOVAL_MODAL.with(Cell::get)
        || !STATE.with(|state| state.try_borrow_mut().is_ok())
    {
        return;
    }
    let Some(request) = REMOVAL.with(|pending| pending.borrow_mut().take()) else {
        return;
    };
    REMOVAL_MODAL.with(|busy| busy.set(true));
    let _reset = Reset;
    if present(&request) {
        resolve(request);
    }
}

const APPLY_ALL_WARNING: u32 = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2;
fn apply_all_question() -> &'static str {
    tr(
        "除外されていない記憶済みゲームすべての音量固定を解除し、目標音量に合わせて調整し直します。\n\nゲームごとの目標音量は残ります。ゲーム単位で0%に固定している場合も固定が解除され、音が出ることがあります。再生セッションだけを0%に固定している場合はその固定を保持します。\n\n続けますか？",
        "Clear volume locks and adjust all saved games to their targets? Excluded games will be skipped.\n\nIndividual targets will be kept. Games locked at 0% may become audible. Session-only locks at 0% will stay in place.\n\nContinue?",
    )
}

fn present_apply_all(present: impl FnOnce(HWND) -> bool, resolve: impl FnOnce(HWND)) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REMOVAL_MODAL.with(|busy| busy.set(false));
        }
    }
    if UPDATE_MODAL.with(Cell::get)
        || REMOVAL_MODAL.with(Cell::get)
        || ROW_MENU_MODAL.with(Cell::get)
        || !STATE.with(|state| state.try_borrow_mut().is_ok())
    {
        return;
    }
    let Some(owner) = APPLY_ALL.take() else {
        return;
    };
    REMOVAL_MODAL.with(|busy| busy.set(true));
    let _reset = Reset;
    if present(owner) {
        resolve(owner);
    }
}

fn removal_still_current(request: &Removal, view: &View, tab: usize, selected: &[String]) -> bool {
    view.activated
        && view.armed
        && tab == 1
        && remembered_removals(&entries(view, tab), selected)
            .iter()
            .map(|row| &row.path)
            .eq(request.paths.iter())
}

struct Ui {
    hwnd: HWND,
    popup: HWND,
    rx: ViewReceiver,
    tx: Sender<Command>,
    view: Option<View>,
    initial_view: Option<View>,
    apply_all_pressed: bool,
    volume_drag: Option<VolumeTargets>,
    preview_sent: Option<(Instant, i32)>,
    row_pressed: Option<RowPress>,
    selected: Vec<String>,
    auto_selected: bool,
    anchor: Option<String>,
    tab: usize,
    rule: [Option<String>; 2],
    rule_top: [usize; 2],
    displayed_rules: [Vec<String>; 2],
    wheel_remainder: [i32; 4],
    current: i32,
    drag: Option<(usize, RECT, f64)>,
    scrollbar: Option<ScrollBar>,
    scroll_drag_offset: Option<i32>,
    slider_display: SliderDisplay,
    displayed_rows: Vec<(usize, String)>,
    painted_rows_cache: [Option<Vec<Entry>>; 2],
    capture: Option<usize>,
    hover: Option<(Action, Instant)>,
    tip_visible: bool,
    autostart: startup::Status,
    offer_startup_default: bool,
    notice: String,
    recovery_notice: Option<String>,
    update_text: String,
    background: bool,
    interactive_exit: bool,
    suppress_exit_warning: bool,
    ready: bool,
    first: bool,
    top: usize,
    rows: usize,
    hits: Vec<(RECT, Action)>,
    accessibility_tab_rects: [Option<RECT>; 3],
    focus: Option<Action>,
    focus_row: Option<String>,
    key_registered: bool,
    key_id: i32,
    spec: String,
    tray: bool,
    taskbar_created: u32,
    last_popup: Option<PopupState>,
    foreground_feedback: Option<(u64, u32, String, Instant)>,
    popup_trace: Option<PopupTrace>,
}
#[derive(Debug, PartialEq, Eq)]
struct PopupTrace {
    pid: u32,
    path: String,
    remeasuring: bool,
    state: &'static str,
}
fn should_log_popup_trace(previous: Option<&PopupTrace>, next: &PopupTrace) -> bool {
    previous != Some(next)
}

type PopupState = (i32, i32, i32, i32, String);

fn update_popup_state(
    last: &mut Option<PopupState>,
    next: PopupState,
    position: impl FnOnce() -> bool,
) -> bool {
    if last.as_ref() == Some(&next) {
        return false;
    }
    let moved = last
        .as_ref()
        .is_none_or(|old| (old.0, old.1, old.2, old.3) != (next.0, next.1, next.2, next.3));
    if moved && !position() {
        return false;
    }
    *last = Some(next);
    true
}

#[test]
fn popup_retries_failed_position_before_committing() {
    let mut last = None;
    let first = (0, 0, 400, 60, "first".to_owned());
    let next = (0, 0, 400, 60, "next".to_owned());
    assert!(!update_popup_state(&mut last, first.clone(), || false));
    assert!(last.is_none());
    assert!(update_popup_state(&mut last, first, || true));
    assert!(update_popup_state(&mut last, next.clone(), || panic!(
        "no move"
    )));
    assert_eq!(last, Some(next));
}

fn overlay_log(event: &str, trace: &PopupTrace, reason: &str) {
    use std::{fs, io::Write};
    let path = crate::config::default_path().with_file_name("overlay.log");
    let name = trace.path.rsplit(['\\', '/']).next().unwrap_or("");
    let name: String = name.chars().filter(|c| !c.is_control()).take(128).collect();
    if fs::metadata(&path).is_ok_and(|m| m.len() >= 256 * 1024)
        && fs::rename(&path, path.with_extension("log.1")).is_err()
    {
        return;
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(
            file,
            "{} {event} pid={} exe={name} mode={} reason={reason}",
            crate::engine::local_timestamp(),
            trace.pid,
            if trace.remeasuring {
                "remeasure"
            } else {
                "measure"
            }
        );
    }
}

fn sample_seconds(count: usize) -> String {
    if count.is_multiple_of(10) {
        (count / 10).to_string()
    } else {
        format!("{}.{}", count / 10, count % 10)
    }
}

fn initial_duration_text(count: usize) -> String {
    tf!("{} 秒", "{} s", sample_seconds(count))
}

fn audible_progress(samples: usize, total: usize) -> String {
    tf!(
        "有音 {} / {}",
        "Audio {} / {}",
        sample_seconds(samples),
        initial_duration_text(total)
    )
}

fn draw_hud(c: &Canvas, message: &str) {
    let (first, second) = message.split_once('\n').unwrap_or((message, ""));
    let style = c.theme.hud();
    c.surface(c.area(0, 0, c.width, c.height), style, comp::HUD_RADIUS);
    let line = |i| {
        c.area(
            comp::HUD_PAD,
            sp::S + i * comp::HUD_LINE,
            c.width - 2 * comp::HUD_PAD,
            comp::HUD_LINE,
        )
    };
    c.label(line(0), first, style.foreground, true, true);
    c.label(line(1), second, c.theme.muted, false, true);
}
fn hud_message(m: &crate::engine::OverlayView) -> String {
    let title = if m.remeasuring {
        tr("ゲーム音量を再計測中", "Remeasuring")
    } else {
        tr("ゲーム音量を計測中", "Measuring")
    };
    let progress = measurement_progress(m);
    tf!(
        "SoundKeeper  |  {title}  |  {}\n{progress}    目標 {:.1} LUFS",
        "SoundKeeper  |  {title}  |  {}\n{progress}    Target {:.1} LUFS",
        m.name.replace(['\r', '\n'], " "),
        m.target_lufs
    )
}

fn measurement_progress(m: &crate::engine::OverlayView) -> String {
    match m.waiting {
        Some("capture_retry") => tr("音声待ち（再試行中）", "Waiting for audio (retrying)").into(),
        Some(_) if m.remeasuring => tr("再計測待ち", "Remeasure queued").into(),
        Some(_) => tr("音声待ち", "Waiting for audio").into(),
        None => audible_progress(m.samples, m.total),
    }
}

fn popup_hide_reason(view: Option<&View>, trace: &PopupTrace, foreground: u32) -> &'static str {
    if foreground != trace.pid {
        return "foreground_changed";
    }
    let Some(view) = view else {
        return "view_unavailable";
    };
    if !view.armed || view.bypass {
        return "control_disabled";
    }
    if !view.healthy {
        return "audio_scan_failed";
    }
    let path = &trace.path;
    match view.reasons.get(path).map(String::as_str) {
        Some(
            "計測完了"
            | "再計測完了"
            | "再計測完了（この再生セッションのみ）"
            | "再計測完了（ゲームの記憶音量に保存）",
        ) => return "measurement_complete",
        Some("計測完了・音量を反映中") => return "applying",
        _ => {}
    }
    if view
        .settings
        .games
        .get(path)
        .is_none_or(|g| !g.enabled || g.manual_volume.is_some())
    {
        return "target_changed";
    }
    "no_matching_measurement"
}

#[derive(Default)]
struct SliderDisplay {
    pending: Option<(u64, f64)>,
    revision: u64,
}
impl SliderDisplay {
    fn next_revision(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }
    fn request(&mut self, value: f64) -> u64 {
        self.next_revision();
        self.pending = Some((self.revision, value));
        self.revision
    }
    fn acknowledge(&mut self, revision: u64) {
        if self.pending.is_some_and(|(sent, _)| sent <= revision) {
            self.pending = None;
        }
    }
    fn value(&self, acknowledged: f64) -> f64 {
        self.pending.map_or(acknowledged, |(_, value)| value)
    }
}
fn painted_index(rows: &[(usize, String)], key: &str) -> Option<usize> {
    rows.iter().find(|(_, k)| k == key).map(|(index, _)| *index)
}

fn manual_default(tab: usize) -> i32 {
    if tab == 1 { 5 } else { 100 }
}

fn selected_volume(rows: &[Entry], selected: &[String], preferred: &str) -> Option<i32> {
    let mut volumes = std::collections::HashMap::with_capacity(rows.len());
    for row in rows.iter().filter(|r| r.actionable) {
        volumes.entry(row.key.as_str()).or_insert(row.volume);
    }
    let volume = |key: &str| volumes.get(key).copied();
    selected
        .iter()
        .find(|key| *key == preferred)
        .and_then(|key| volume(key))
        .or_else(|| selected.iter().rev().find_map(|key| volume(key)))
}

fn keyboard_selection_volume(rows: &[Entry], selected: &[String], row: &Entry, tab: usize) -> i32 {
    selected_volume(rows, selected, &row.key).unwrap_or_else(|| manual_default(tab))
}

fn rendered_row(displayed: &[(usize, String)], rows: &[Entry], index: usize) -> Option<usize> {
    let (_, key) = displayed.iter().find(|(i, _)| *i == index)?;
    rows.iter().position(|row| row.key == *key)
}
fn accept_row_context(
    displayed: &[(usize, String)],
    rows: &[Entry],
    painted_index: usize,
    capture: &mut Option<usize>,
) -> Option<(usize, bool)> {
    let index = rendered_row(displayed, rows, painted_index)?;
    Some((index, capture.take().is_some()))
}

pub(crate) fn scaled(n: i32, dpi: i32) -> i32 {
    (n * dpi + 48) / 96
}
fn foreground_pid() -> u32 {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        pid
    }
}

fn dims(r: &RECT) -> (i32, i32) {
    (r.right - r.left, r.bottom - r.top)
}
fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
#[derive(Clone, Copy)]
struct ScrollBar {
    track: RECT,
    thumb: RECT,
    max_top: usize,
}

impl ScrollBar {
    fn top_for(self, y: i32, offset: i32) -> usize {
        let travel =
            (self.track.bottom - self.track.top - (self.thumb.bottom - self.thumb.top)).max(1);
        let pos = (y - offset - self.track.top).clamp(0, travel);
        ((pos as u64 * self.max_top as u64 + travel as u64 / 2) / travel as u64) as usize
    }
}

fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn hud_opacity() -> u8 {
    if crate::accessibility::high_contrast() {
        u8::MAX
    } else {
        comp::HUD_OPACITY
    }
}

pub(crate) fn apply_window_theme(hwnd: HWND) {
    let theme = crate::accessibility::custom_theme();
    let dark = i32::from(theme.is_some());
    unsafe {
        // 非対応 OS では標準の非クライアント描画が残る。高コントラスト時は明示色を解除する。
        for (attribute, value) in [
            (DWMWA_CAPTION_COLOR, theme.map(|t| t.neutral_background_2)),
            (DWMWA_BORDER_COLOR, theme.map(|t| t.border)),
            (DWMWA_TEXT_COLOR, theme.map(|t| t.text)),
        ] {
            let color = value.unwrap_or(DWMWA_COLOR_DEFAULT);
            DwmSetWindowAttribute(
                hwnd,
                attribute as u32,
                (&color as *const u32).cast(),
                size_of::<u32>() as u32,
            );
        }
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&DWMWCP_ROUND as *const i32).cast(),
            size_of::<i32>() as u32,
        );
    }
}

fn font_for(face: &str, style: ty::Style, dpi: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -scaled(style.size, dpi).max(1),
            0,
            0,
            0,
            style.weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            OUT_DEFAULT_PRECIS.into(),
            CLIP_DEFAULT_PRECIS.into(),
            CLEARTYPE_QUALITY.into(),
            0,
            wide(face).as_ptr(),
        )
    }
}

fn resolved_face(dc: HDC, font: HFONT) -> String {
    if font.is_null() {
        return String::new();
    }
    unsafe {
        let old = SelectObject(dc, font);
        if old.is_null() {
            return String::new();
        }
        let mut name = [0u16; LF_FACESIZE as usize];
        GetTextFaceW(dc, name.len() as i32, name.as_mut_ptr());
        SelectObject(dc, old);
        String::from_utf16_lossy(&name[..name.iter().position(|&v| v == 0).unwrap_or(name.len())])
    }
}

// CreateFontW は未インストールの書体にもハンドルを返すため、実際の選択結果で判定する。
fn font_family(dc: HDC) -> &'static str {
    static FAMILY: std::sync::OnceLock<&str> = std::sync::OnceLock::new();
    FAMILY.get_or_init(|| {
        for face in [ty::VARIABLE, ty::VARIABLE_TEXT] {
            let font = font_for(face, ty::BODY_1, 96);
            let resolved = resolved_face(dc, font);
            unsafe {
                DeleteObject(font);
            }
            if resolved.starts_with(ty::VARIABLE) {
                return face;
            }
        }
        ty::FALLBACK
    })
}

fn inset(mut r: RECT, amount: i32) -> RECT {
    unsafe {
        InflateRect(&mut r, -amount, -amount);
    }
    r
}

// チュートリアル専用。上から下へ並ぶ乗算済み BGRA の描画面。
pub(crate) struct GuideBitmap {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u32,
    size: SIZE,
}

impl GuideBitmap {
    const BLEND: BLENDFUNCTION = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    pub(crate) fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() {
                DeleteObject(bitmap);
                DeleteDC(dc);
                return None;
            }
            Some(Self {
                dc,
                bitmap,
                previous,
                bits: bits.cast(),
                size: SIZE {
                    cx: width,
                    cy: height,
                },
            })
        }
    }

    pub(crate) fn pixels(&mut self) -> &mut [u32] {
        // 32 bpp の各行にはパディングがなく、DIB の寿命は self が管理する。
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.size.cx as usize * self.size.cy as usize)
        }
    }

    pub(crate) fn draw(&mut self, dpi: i32, draw: impl FnOnce(&Canvas)) {
        with_canvas(self.dc, self.size.cx, self.size.cy, dpi, draw);
    }

    pub(crate) fn composite(&self, c: &Canvas, x: i32, y: i32) {
        let SIZE { cx, cy } = self.size;
        unsafe {
            GdiAlphaBlend(c.dc, x, y, cx, cy, self.dc, 0, 0, cx, cy, Self::BLEND);
        }
    }

    pub(crate) fn present(&self, hwnd: HWND) -> bool {
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                null_mut(),
                null(),
                &self.size,
                self.dc,
                &POINT::default(),
                0,
                &Self::BLEND,
                ULW_ALPHA,
            ) != 0
        }
    }
}

impl Drop for GuideBitmap {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

pub(crate) struct Canvas {
    pub(crate) dc: HDC,
    pub(crate) dpi: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) body: HFONT,
    pub(crate) bold: HFONT,
    pub(crate) title: HFONT,
    pub(crate) caption: HFONT,
    header: HFONT,
    arrow: HFONT,
    pub(crate) theme: ThemeTokens,
}
impl Canvas {
    pub(crate) fn area(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        let s = |n| scaled(n, self.dpi);
        RECT {
            left: s(x),
            top: s(y),
            right: s(x + w),
            bottom: s(y + h),
        }
    }
    pub(crate) fn fill(&self, r: RECT, color: u32, radius: i32) {
        unsafe {
            let b = CreateSolidBrush(color);
            if radius > 0 {
                let old = SelectObject(self.dc, b);
                let pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
                let d = scaled(2 * radius, self.dpi);
                // NULL_PEN の RoundRect では右端と下端にペンの 1 画素分が残る。
                RoundRect(self.dc, r.left, r.top, r.right + 1, r.bottom + 1, d, d);
                SelectObject(self.dc, pen);
                SelectObject(self.dc, old);
            } else {
                FillRect(self.dc, &r, b);
            }
            DeleteObject(b);
        }
    }
    pub(crate) fn surface(&self, r: RECT, colors: Surface, corner: i32) {
        self.fill(r, colors.border, corner);
        self.fill(
            inset(r, stroke::THIN),
            colors.background,
            (corner - stroke::THIN).max(0),
        );
    }
    pub(crate) fn dock(&self, y: i32, height: i32) {
        self.surface(
            self.area(0, y, self.width, height),
            self.theme.card(),
            radius::NONE,
        );
    }
    fn badge(&self, x: i32, y: i32, available: i32, label: &str, style: Surface) {
        let mut measured = RECT::default();
        unsafe {
            let old = SelectObject(self.dc, self.caption);
            DrawTextW(
                self.dc,
                wide(label).as_ptr(),
                -1,
                &mut measured,
                DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
            );
            SelectObject(self.dc, old);
        }
        let width =
            ((measured.right * 96 + self.dpi - 1) / self.dpi + 2 * comp::BADGE_X).min(available);
        let top = y + (CONTROL - comp::BADGE_HEIGHT) / 2;
        let r = self.area(x, top, width, comp::BADGE_HEIGHT);
        self.fill(r, style.background, comp::STATUS_RADIUS);
        self.text_with(r, label, style.foreground, self.caption, true);
    }
    fn row(&self, r: RECT, selected: bool, hover: bool) -> Surface {
        let style = self.theme.row(selected, hover);
        if selected || hover {
            self.surface(r, style, radius::NONE);
        }
        style
    }
    pub(crate) fn focus(&self, r: RECT, corner: i32) {
        // 二重の枠をヒット領域の内側に描き、隣の項目を覆わない。
        let mut frame = r;
        let mut rad = scaled(corner, self.dpi);
        unsafe {
            let old_pen = SelectObject(self.dc, GetStockObject(DC_PEN));
            let old_brush = SelectObject(self.dc, GetStockObject(NULL_BRUSH));
            let old_color = GetDCPenColor(self.dc);
            for (color, width) in [
                (self.theme.focus_stroke_outer, stroke::THICK),
                (self.theme.focus_stroke_inner, stroke::THIN),
            ] {
                SetDCPenColor(self.dc, color);
                for _ in 0..scaled(width, self.dpi).max(1) {
                    if rad > 0 {
                        RoundRect(
                            self.dc,
                            frame.left,
                            frame.top,
                            frame.right,
                            frame.bottom,
                            2 * rad,
                            2 * rad,
                        );
                    } else {
                        Rectangle(self.dc, frame.left, frame.top, frame.right, frame.bottom);
                    }
                    frame = inset(frame, stroke::THIN);
                    rad -= stroke::THIN;
                }
            }
            SetDCPenColor(self.dc, old_color);
            SelectObject(self.dc, old_brush);
            SelectObject(self.dc, old_pen);
        }
    }
    pub(crate) fn button(&self, r: RECT, label: &str, colors: Surface) {
        self.surface(r, colors, comp::CONTROL_RADIUS);
        self.label(
            inset(r, scaled(comp::BUTTON_PADDING, self.dpi)),
            label,
            colors.foreground,
            false,
            true,
        );
    }
    pub(crate) fn check_mark(&self, x: i32, y: i32, on: bool, enabled: bool) {
        let side = comp::CHECK_SIZE;
        let r = self.area(x, y + (CONTROL - side) / 2, side, side);
        let style = self.theme.checkbox(on, enabled);
        self.surface(r, style, radius::SMALL);
        if on {
            self.text_with(
                self.area(x, y, side, CONTROL),
                "✓",
                style.foreground,
                self.header,
                true,
            );
        }
    }
    pub(crate) fn slider(&self, x: i32, y: i32, w: i32, fraction: f64, enabled: bool) {
        let thumb = comp::THUMB;
        let track = comp::TRACK;
        let offset = (fraction.clamp(0., 1.) * f64::from(w - thumb)).round() as i32;
        let top = y + (CONTROL - track) / 2;
        let style = self.theme.slider(enabled);
        self.fill(
            self.area(x + thumb / 2, top, w - thumb, track),
            style.background,
            radius::SMALL,
        );
        if offset > 0 {
            self.fill(
                self.area(x + thumb / 2, top, offset, track),
                style.foreground,
                radius::SMALL,
            );
        }
        let r = self.area(x + offset, y + (CONTROL - thumb) / 2, thumb, thumb);
        self.surface(
            r,
            Surface {
                background: style.foreground,
                ..style
            },
            radius::pill(thumb),
        );
    }
    fn tooltip(&self, hit: RECT, client: RECT, text: &str) {
        unsafe {
            let old = SelectObject(self.dc, self.body);
            let multiline = text.contains('\n');
            let text = wide(text);
            let pad = scaled(comp::TOOLTIP_PAD, self.dpi).max(1);
            let edge = scaled(comp::TOOLTIP_EDGE, self.dpi).max(1);
            let gap = scaled(comp::TOOLTIP_GAP, self.dpi).max(1);
            let available = (client.right - client.left - 2 * (edge + pad)).max(1);
            let mut measured = RECT::default();
            DrawTextW(
                self.dc,
                text.as_ptr(),
                -1,
                &mut measured,
                DT_NOPREFIX | DT_SINGLELINE | DT_CALCRECT,
            );
            let flags = DT_NOPREFIX
                | if !multiline && measured.right <= available {
                    DT_SINGLELINE
                } else {
                    measured = RECT {
                        right: available,
                        ..RECT::default()
                    };
                    DT_WORDBREAK | DT_EDITCONTROL
                };
            if flags & DT_WORDBREAK != 0 {
                DrawTextW(
                    self.dc,
                    text.as_ptr(),
                    -1,
                    &mut measured,
                    flags | DT_CALCRECT,
                );
            }
            let (outer, mut inner) = tooltip_layout(
                hit,
                client,
                measured.right.min(available),
                measured.bottom,
                edge,
                pad,
                gap,
            );
            let colors = self.theme.tooltip();
            self.surface(outer, colors, comp::CONTROL_RADIUS);
            SetTextColor(self.dc, colors.foreground);

            DrawTextW(self.dc, text.as_ptr(), -1, &mut inner, flags);
            SelectObject(self.dc, old);
        }
    }
    pub(crate) fn label(&self, r: RECT, s: &str, color: u32, bold: bool, center: bool) {
        self.text_with(
            r,
            s,
            color,
            if bold { self.bold } else { self.body },
            center,
        )
    }
    pub(crate) fn text_with(&self, r: RECT, s: &str, color: u32, font: HFONT, center: bool) {
        let _fits = self.draw_text(r, s, color, font, center);
        #[cfg(test)]
        assert!(_fits, "{} dpi で {s} が収まりません", self.dpi);
    }

    // 表の可変長データは省略した場合だけヒントにも載せる。
    fn draw_text(&self, mut r: RECT, s: &str, color: u32, font: HFONT, center: bool) -> bool {
        unsafe {
            let old = SelectObject(self.dc, font);
            let text = wide(s);
            let measure = || {
                let mut size = RECT::default();
                DrawTextW(
                    self.dc,
                    text.as_ptr(),
                    -1,
                    &mut size,
                    DT_NOPREFIX | DT_SINGLELINE | DT_CALCRECT,
                );
                size.right <= r.right - r.left && size.bottom <= r.bottom - r.top
            };
            let mut fits = measure();
            if !fits && font != self.arrow && font != self.caption {
                SelectObject(self.dc, self.caption);
                fits = measure();
            }

            SetTextColor(self.dc, color);
            DrawTextW(
                self.dc,
                text.as_ptr(),
                -1,
                &mut r,
                DT_NOPREFIX
                    | DT_END_ELLIPSIS
                    | DT_SINGLELINE
                    | DT_VCENTER
                    | if center { DT_CENTER } else { DT_LEFT },
            );
            SelectObject(self.dc, old);
            fits
        }
    }
}
fn tooltip_layout(
    hit: RECT,
    client: RECT,
    width: i32,
    height: i32,
    edge: i32,
    pad: i32,
    gap: i32,
) -> (RECT, RECT) {
    let w = width + 2 * pad;
    let h = height + 2 * pad;
    let x = hit
        .left
        .min(client.right - edge - w)
        .max(client.left + edge);
    let below = hit.bottom + gap;
    let y = if below + h <= client.bottom - gap {
        below
    } else {
        hit.top - gap - h
    };
    let y = y.max(client.top + gap);
    let outer = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: (y + h).min(client.bottom),
    };
    (
        outer,
        RECT {
            left: x + pad,
            top: y + pad,
            right: x + w - pad,
            bottom: outer.bottom - pad,
        },
    )
}

#[test]
fn tooltip_uses_measured_width_with_equal_padding_and_fits_at_corner() {
    let client = RECT {
        right: 350,
        bottom: 200,
        ..RECT::default()
    };
    let hit = RECT {
        left: 316,
        top: 172,
        right: 345,
        bottom: 196,
    };
    for (width, height) in [(52, 18), (310, 48)] {
        let (outer, inner) = tooltip_layout(hit, client, width, height, 8, 9, 4);
        assert_eq!(inner.right - inner.left, width);
        assert_eq!(outer.right - inner.right, 9);
        assert_eq!(inner.left - outer.left, 9);
        assert!(outer.bottom < hit.top);
        assert!(outer.right <= client.right - 8);
    }
}

#[test]
fn apply_all_is_cancel_default_and_resolves_exactly_once_after_yes() {
    assert_eq!(APPLY_ALL_WARNING & MB_DEFMASK, MB_DEFBUTTON2);
    let owner = 1usize as HWND;
    APPLY_ALL.set(Some(owner));
    STATE.with(|state| {
        let _busy = state.borrow_mut();
        present_apply_all(|_| panic!("presented under Ui borrow"), |_| unreachable!());
    });
    let calls = Cell::new(0);
    present_apply_all(
        |hwnd| {
            assert_eq!(hwnd, owner);
            assert!(STATE.with(|state| state.try_borrow_mut().is_ok()));
            false
        },
        |_| calls.set(calls.get() + 1),
    );
    assert_eq!(calls.get(), 0);
    APPLY_ALL.set(Some(owner));
    present_apply_all(
        |_| {
            present_apply_all(|_| panic!("nested confirmation"), |_| unreachable!());
            true
        },
        |hwnd| {
            assert_eq!(hwnd, owner);
            calls.set(calls.get() + 1);
        },
    );
    present_apply_all(
        |_| panic!("confirmation presented twice"),
        |_| unreachable!(),
    );
    assert_eq!(calls.get(), 1);
}

fn canvas_dpi(dpi: i32, width: i32, height: i32) -> i32 {
    dpi.min(width * 96 / COMPACT_WIDTH)
        .min(height * 96 / COMPACT_HEIGHT)
        .max(1)
}

unsafe fn work_area(monitor: HMONITOR) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(info.rcWork)
}

fn working_rect(r: RECT, area: RECT) -> RECT {
    let (w, h) = dims(&r);
    let (available_w, available_h) = dims(&area);
    let w = w.min(available_w);
    let h = h.min(available_h);
    rect(
        r.left.clamp(area.left, area.right - w),
        r.top.clamp(area.top, area.bottom - h),
        w,
        h,
    )
}

pub(crate) fn paint(hwnd: HWND, draw: impl FnOnce(&Canvas)) {
    paint_layout(hwnd, |dpi, _, _| dpi, draw);
}

pub(crate) fn paint_at_dpi(hwnd: HWND, dpi: i32, draw: impl FnOnce(&Canvas)) {
    paint_layout(hwnd, |_, _, _| dpi, draw);
}

fn paint_layout(
    hwnd: HWND,
    layout_dpi: impl FnOnce(i32, i32, i32) -> i32,
    draw: impl FnOnce(&Canvas),
) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let target = BeginPaint(hwnd, &mut ps);
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r);
        let (w, h) = dims(&r);
        if w > 0 && h > 0 && !target.is_null() {
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let dpi = layout_dpi(dpi, w, h);
            let dc = CreateCompatibleDC(target);
            let bm = CreateCompatibleBitmap(target, w, h);
            let prev = SelectObject(dc, bm);
            with_canvas(dc, w, h, dpi, |c| {
                c.fill(r, c.theme.neutral_background_2, radius::NONE);
                draw(c);
            });
            BitBlt(target, 0, 0, w, h, dc, 0, 0, SRCCOPY);
            SelectObject(dc, prev);
            DeleteObject(bm);
            DeleteDC(dc);
        }
        EndPaint(hwnd, &ps);
    }
}
fn with_canvas(dc: HDC, w: i32, h: i32, dpi: i32, draw: impl FnOnce(&Canvas)) {
    unsafe {
        let face = font_family(dc);
        let font = |style| font_for(face, style, dpi);
        let body = font(ty::BODY_1);
        let bold = font(comp::HEADING);
        let title = font(comp::TITLE);
        let caption = font(ty::CAPTION_1);
        let header = font(comp::HEADER);
        let arrow = font(comp::SCROLL_ARROW);

        SetBkMode(dc, TRANSPARENT as i32);
        let c = Canvas {
            dc,
            dpi,
            width: w * 96 / dpi,
            height: h * 96 / dpi,
            body,
            bold,
            title,
            caption,
            header,
            arrow,
            theme: crate::accessibility::theme(),
        };
        draw(&c);
        for f in [body, bold, title, caption, header, arrow] {
            DeleteObject(f);
        }
    }
}

#[cfg(test)]
pub(crate) fn save_preview(c: &Canvas, name: &str) {
    if std::env::var_os("SOUNDKEEPER_PREVIEW").is_none() {
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/soundkeeper-preview");
    std::fs::create_dir_all(&dir).unwrap();
    save_png(c, &dir.join(format!("{name}.png")));
}

#[cfg(test)]
fn save_png(c: &Canvas, path: &std::path::Path) {
    use windows_sys::Win32::Graphics::GdiPlus::*;
    let filename = wide(path.to_str().unwrap());
    let png = windows_sys::core::GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
    unsafe {
        GdiFlush();
        let mut token = 0;
        let start = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        assert_eq!(GdiplusStartup(&mut token, &start, null_mut()), 0);
        let mut image = null_mut();
        let bitmap = GetCurrentObject(c.dc, OBJ_BITMAP as u32);
        assert_eq!(
            GdipCreateBitmapFromHBITMAP(bitmap, null_mut(), &mut image),
            0
        );
        let result = GdipSaveImageToFile(image.cast(), filename.as_ptr(), &png, null());
        GdipDisposeImage(image.cast());
        GdiplusShutdown(token);
        assert_eq!(result, 0);
    }
}

#[cfg(test)]
pub(crate) fn test_canvas(w: i32, h: i32, dpi: i32, draw: impl FnOnce(&Canvas)) {
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let (w, h) = (scaled(w, dpi), scaled(h, dpi));
        let bitmap = CreateBitmap(w, h, 1, 32, null());
        assert!(!dc.is_null() && !bitmap.is_null());
        let prior = SelectObject(dc, bitmap);
        assert!(!prior.is_null());
        with_canvas(dc, w, h, dpi, draw);
        SelectObject(dc, prior);
        DeleteObject(bitmap);
        DeleteDC(dc);
    }
}

struct Screen<'a> {
    c: &'a Canvas,
    hits: &'a mut Vec<(RECT, Action)>,
    hover: Option<Action>,
    pressed: Option<Action>,
    bypass: bool,
}
impl Screen<'_> {
    fn fill(&self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        self.c.fill(self.c.area(x, y, w, h), color, radius::NONE)
    }
    fn text(&self, x: i32, y: i32, w: i32, s: &str, col: u32) {
        self.c
            .label(self.c.area(x, y, w, CONTROL), s, col, false, false)
    }
    fn btn(&mut self, x: i32, y: i32, w: i32, s: &str, a: Action, ok: bool) {
        let r = self.c.area(x, y, w, CONTROL);
        let kind = match a {
            Action::Remove | Action::DelDir | Action::DelIgnore => Button::Danger,
            Action::Sample | Action::JumpToLive => Button::Primary,
            Action::Bypass => Button::Toggle(self.bypass),
            Action::Reset(_) | Action::Guide | Action::OpenMixer | Action::Link(_) => {
                Button::Subtle
            }
            _ => Button::Secondary,
        };
        let hover = self.hover == Some(a);
        self.c.button(
            r,
            s,
            self.c
                .theme
                .button(kind, ok, hover, hover && self.pressed == Some(a)),
        );
        if ok {
            self.hits.push((r, a));
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn check(&mut self, x: i32, y: i32, w: i32, s: &str, a: Action, on: bool, ok: bool) {
        let gap = comp::CHECK_LABEL;
        self.c.check_mark(x + comp::CHECK_INSET, y, on, ok);
        self.text(
            x + gap,
            y,
            w - gap,
            s,
            if ok {
                self.c.theme.text
            } else {
                self.c.theme.disabled
            },
        );
        if ok {
            self.hits.push((self.c.area(x, y, w, CONTROL), a));
        }
    }
    fn slider(&mut self, x: i32, y: i32, w: i32, id: usize, value: f64, ok: bool) {
        let (lo, hi) = range(id);
        self.c.slider(x, y, w, (value - lo) / (hi - lo), ok);
        if ok {
            self.hits
                .push((self.c.area(x, y, w, CONTROL), Action::Slider(id)));
        }
    }
}

fn range(id: usize) -> (f64, f64) {
    match id {
        0 => (-60., -6.),
        _ => (0., 100.),
    }
}
fn tip(a: Action, live: bool) -> &'static str {
    use Action::*;
    match a {
        Language(pref) => language_name(pref),
        Link(link) => link.url(),
        Reset(_) => tr(
            "再計測ホットキーを初期値（Ctrl+Alt+F11）に戻します。",
            "Reset the remeasure shortcut to Ctrl+Alt+F11.",
        ),
        Bind(_) => tr(
            "枠を選び、設定するキーの組み合わせを押します。Backspace または Esc で解除できます。",
            "Select the box and press a key combination. Press Backspace or Esc to clear it.",
        ),
        Slider(0) => tr(
            "ゲーム音量をそろえる目標ラウドネスです。変更は自動保存されます。",
            "Set the target loudness for games. Changes are saved automatically.",
        ),
        Sample => tr(
            "サンプル音を試聴して、基準にする目標音量（LUFS）を決めます。",
            "Play a sample to choose your target loudness in LUFS.",
        ),
        OpenMixer => tr(
            "Windows の音量ミキサーを開きます。アプリごとの音量や出力先を確認できます。",
            "Open the Windows volume mixer to check volume and output devices for each app.",
        ),
        InitialDuration(_) => tr(
            "初回の自動計測と手動の再計測に使う有音時間を変更します。変更は次の計測から適用します。",
            "Set how much audible time to use for initial measurements and remeasurement. Takes effect next time.",
        ),
        Guide => tr(
            "使い方ガイドをもう一度表示します。",
            "Show the tutorial again.",
        ),
        Bypass => tr(
            "自動調整を一時停止します。一時的に下がっていた音量がすぐ戻ることがあります。もう一度押すと再開します。",
            "Pause automatic adjustments. Temporarily lowered volumes may return immediately. Press again to resume.",
        ),
        Row(_) => tr(
            "Shift / Ctrl + クリックで複数選択、Ctrl+A で全選択できます。",
            "Shift-click or Ctrl-click to select multiple rows. Press Ctrl+A to select all.",
        ),
        All => tr(
            "除外中のゲームと再生セッションの0%固定はそのままに、対象ゲームの手動固定を解除して音量を再計算します。ゲーム別の目標音量があればそちらを優先します。",
            "Unlock and recalculate game volumes using individual targets where available. Excluded games and session locks at 0% stay unchanged.",
        ),
        SessionMute(true) => tr(
            "現在はミュート解除中です。選択した再生セッションだけをミュートします。非アクティブ消音の設定は変えません。",
            "Mute only the selected audio session. This leaves the background mute setting unchanged.",
        ),
        SessionMute(false) => tr(
            "選択した出力だけミュートを解除します。非アクティブ消音は、ゲームに戻って再び離れたときに再開します。",
            "Unmute only the selected output. Background muting resumes when you return to the game and switch away again.",
        ),
        Mute => tr(
            "選択したゲームが背面にある間だけ自動ミュートする設定を切り替えます。",
            "Mute the selected games automatically while they are in the background.",
        ),
        Undo => tr(
            "自動調整や手動操作の直前の音量に、再生セッション単位で戻します。",
            "Restore each session's volume to its level before adjustment.",
        ),
        Measure => tr(
            "選択したアプリの音量を少しずつ調整しながら測り直します。完了までは記憶音量を変えません。",
            "Measure the selected apps again while gradually adjusting volume. Saved levels stay unchanged until this finishes.",
        ),
        Reference if live => tr(
            "「目標基準に設定」は、選んだ再生セッションの計測値と現在音量を使います。複数選択時は操作可能なフォーカス行を優先し、なければ操作可能な先頭の 1 件を使います。",
            "Use the session's measured loudness and current volume as the target. For multiple selections, use the focused row if eligible, or the first eligible row.",
        ),
        Reference => tr(
            "「目標基準に設定」は、選んだゲームの計測値と記憶音量を使います。複数選択時は操作可能なフォーカス行を優先し、なければ操作可能な先頭の 1 件を使います。",
            "Use the game's measured loudness and saved volume as the target. For multiple selections, use the focused row if eligible, or the first eligible row.",
        ),
        Check => tr("GitHub の最新版を確認します。", "Check GitHub for updates."),
        Install => tr(
            "更新内容を確認し、同意した場合のみ更新します。",
            "Review the update. Installation requires your confirmation.",
        ),
        Tips => tr(
            "ボタンなどにマウスを重ねたときの説明表示を ON/OFF します。",
            "Show or hide tips when you hover over controls.",
        ),
        PreferMixerVolume => tr(
            "次に開いた再生セッションの音量が100%未満なら、自動の音量調整を見送ります。手動固定、再計測、非アクティブ時の消音は使えます。",
            "Skip automatic adjustments for new sessions below 100%. Manual locks, remeasurement and background muting still work.",
        ),
        HideIgnored => tr(
            "状態が「除外」のアプリを一覧に表示しません。",
            "Hide excluded apps from the list.",
        ),
        Remove => tr(
            "選択したゲームの記憶を削除します。一覧で選択した行にフォーカスがあれば Delete キーでも操作できます。",
            "Forget the selected games. You can also press Delete when a selected row has focus.",
        ),
        Enable if live => tr(
            "選択したアプリを音量管理の対象に追加し、有効にします。",
            "Add the selected apps and enable volume control.",
        ),
        Enable => tr(
            "選択したゲームの音量管理を有効/無効に切り替えます。",
            "Turn volume control on or off for the selected games.",
        ),
        AddDir => tr(
            "自動検出するゲームフォルダを追加します。",
            "Add a game folder for automatic detection.",
        ),
        AddIgnore => tr(
            "選んだ実行ファイルと同じ名前を除外します。一時的に下がっていた音量がすぐ戻ることがあります。",
            "Exclude matching executable names. Temporarily lowered volumes may return immediately.",
        ),
        AllAudio => tr(
            "ゲーム以外の音声アプリも対象にします。除外設定が優先されます。",
            "Adjust non-game apps too. Exclusions always take priority.",
        ),
        AutoDirs => tr(
            "対象フォルダや Steam などのゲームを自動検出します。オフからオンにすると再検索します。",
            "Detect games in your folders and libraries such as Steam. Turn this back on to scan again.",
        ),
        Ignore => tr(
            "選択したアプリと同じ実行ファイル名を、パスに関係なく除外します。一時的に下がっていた音量がすぐ戻ることがあります。",
            "Exclude this executable name in all folders. Temporarily lowered volumes may return immediately.",
        ),
        Unlock => tr(
            "手動固定を解除し、現在の目標音量で自動計算に戻します。",
            "Clear the manual lock and return to automatic adjustment using the current target.",
        ),
        Slider(1) if live => tr(
            "操作中も音量を反映し、選んだ再生セッションだけに固定します。",
            "Adjust volume as you drag and lock it for the selected sessions only.",
        ),
        Slider(1) => tr(
            "操作中も音量を反映し、離すとゲームごとに保存します。キー操作はその都度保存します。",
            "Adjust as you drag and save per game on release. Keyboard changes are saved immediately.",
        ),
        _ => "",
    }
}
fn visible_rule_selection<'a>(
    selected: Option<&'a str>,
    painted: &[String],
    current: &[String],
) -> Option<&'a str> {
    selected.filter(|key| {
        painted.iter().any(|item| item == key) && current.iter().any(|item| item == key)
    })
}

fn display_notice<'a>(
    notice: &'a str,
    recovery: Option<&'a str>,
    fallback: &'a str,
    save_error: Option<&'a str>,
) -> (&'a str, bool) {
    if let Some(error) = save_error {
        (error, true)
    } else if !notice.is_empty() {
        (notice, false)
    } else if let Some(recovery) = recovery {
        (recovery, true)
    } else {
        (fallback, false)
    }
}

#[cfg(test)]
#[test]
fn current_operation_notice_takes_priority_over_update_recovery() {
    let recovery = Some("旧版に戻しました");
    assert_eq!(
        display_notice("登録できません", recovery, "計測不可", None),
        ("登録できません", false)
    );
    assert_eq!(
        display_notice("", recovery, "計測不可", None),
        ("旧版に戻しました", true)
    );
    assert_eq!(
        display_notice("保存できません", None, "計測不可", None),
        ("保存できません", false)
    );
    assert_eq!(
        display_notice("", None, "計測不可", None),
        ("計測不可", false)
    );
}

#[cfg(test)]
#[test]
fn save_error_remains_visible_until_writer_reports_recovery() {
    let recovery = Some("旧版に戻しました");
    let save = Some("設定を保存できません");
    for notice in ["", "別の操作"] {
        assert_eq!(
            display_notice(notice, recovery, "計測不可", save),
            ("設定を保存できません", true)
        );
    }
    assert_eq!(
        display_notice("", recovery, "計測不可", None),
        ("旧版に戻しました", true)
    );
}

fn removal_help(kind: &str, selected: Option<&str>) -> String {
    tf!(
        "{kind}を削除：{}",
        "Remove {kind}: {}",
        selected.unwrap_or(tr("未選択", "Nothing selected"))
    )
}

fn slider_key_value(value: f64, lo: f64, hi: f64, step: f64, vk: u16) -> f64 {
    match vk {
        VK_HOME => lo,
        VK_END => hi,
        _ if slider_up(vk) => {
            if value >= hi {
                value
            } else if value == f64::NEG_INFINITY {
                lo
            } else {
                (value + step).min(hi)
            }
        }
        _ if value <= lo => value,
        _ => (value - step).max(lo),
    }
}

#[test]
fn slider_keyboard_direction_from_imported_or_reference_settings() {
    for (value, lo, hi, step, down, up) in [
        (-36., -30., -3., 1., -36., -35.),
        (-1., -30., -3., 1., -2., -1.),
        (-2., -60., -6., 0.1, -2.1, -2.),
        (-24., -30., -3., 1., -25., -23.),
    ] {
        assert_eq!(slider_key_value(value, lo, hi, step, VK_LEFT), down);
        assert_eq!(slider_key_value(value, lo, hi, step, VK_RIGHT), up);
    }
}

fn drag_value(i: usize, r: RECT, x: i32) -> f64 {
    let (lo, hi) = range(i);
    let knob = (r.bottom - r.top) * comp::THUMB / (2 * CONTROL);
    let pct = f64::from(x - r.left - knob) / f64::from((r.right - r.left - 2 * knob).max(1));
    let raw = lo + (hi - lo) * pct.clamp(0., 1.);
    if i == 0 {
        (raw * 10.).round() / 10.
    } else {
        raw.round()
    }
}

fn slider_up(vk: u16) -> bool {
    matches!(vk, VK_RIGHT | VK_UP | VK_NEXT)
}

#[derive(Debug, PartialEq, Eq)]
struct VolumeTargets {
    tab: usize,
    targets: Vec<(String, String)>,
}

#[derive(Debug, PartialEq, Eq)]
struct RowPress {
    action: Action,
    tab: usize,
    identity: PressIdentity,
}

#[derive(Debug, PartialEq, Eq)]
enum PressIdentity {
    Rows {
        selected: Vec<String>,
        targets: Vec<(String, String)>,
        direction: Option<bool>,
    },
    Rule(String),
    Setting(SettingPress),
}

#[derive(Debug, PartialEq, Eq)]
enum SettingPress {
    Toggle(bool),
    Startup(startup::Status),
    Hotkey { spec: String, registered: bool },
    Request,
}

fn release_row_press(
    pressed: &mut Option<RowPress>,
    captured: bool,
    hit: Option<Action>,
    current: Option<RowPress>,
) -> Option<Action> {
    let original = pressed.take()?;
    (captured && hit == Some(original.action) && current.as_ref() == Some(&original))
        .then_some(original.action)
}

fn finish_apply_all_press(pressed: &mut bool, captured: bool, hit: Option<Action>) -> bool {
    std::mem::take(pressed) && captured && hit == Some(Action::All)
}

fn keyboard_activation_allowed(action: Action, all: bool) -> bool {
    // A captured click already owns activation of the same button until release.
    !(all && action == Action::All)
}

fn observe_provisional_view(ready: &mut bool, view: &View, mark_ready: impl FnOnce()) -> bool {
    if !*ready && view.healthy {
        mark_ready();
        *ready = true;
    }
    // A later device/scan failure does not revoke READY. Once the worker
    // activates, retain its latest diagnostic state rather than aborting.
    *ready && view.activated
}

fn newest_view(rx: &ViewReceiver, mut next: Option<View>) -> Result<Option<View>, TryRecvError> {
    loop {
        match rx.try_recv() {
            Ok(v) => next = Some(v),
            Err(TryRecvError::Empty) => return Ok(next),
            Err(e) => return Err(e),
        }
    }
}

fn after_key_dispatch<R>(
    dispatch: impl FnOnce(&mut Option<String>) -> R,
    present: impl FnOnce(String),
) -> R {
    let mut help = None;
    let result = dispatch(&mut help);
    if let Some(message) = help {
        present(message);
    }
    result
}

fn keydown_allowed(vk: u16, capture: bool, repeat: bool) -> bool {
    !repeat || (!capture && !matches!(vk, VK_RETURN | VK_SPACE | VK_F1 | VK_DELETE))
}

fn wheel_rows(remainder: &mut i32, delta: i16) -> isize {
    let total = *remainder + i32::from(delta);
    *remainder = total % 120;
    -3 * (total / 120) as isize
}

fn arrow_range(
    from: usize,
    to: usize,
    anchor: Option<usize>,
) -> (usize, std::ops::RangeInclusive<usize>) {
    let anchor = anchor.unwrap_or(from);
    (anchor, anchor.min(to)..=anchor.max(to))
}

fn hotkey_registration(spec: &str, armed: bool, registered: bool) -> &'static str {
    if spec.is_empty() || !armed {
        tr("無効", "Off")
    } else if registered {
        tr("登録済み", "Active")
    } else {
        tr("登録失敗", "Failed")
    }
}

fn hotkey_help(spec: &str, armed: bool, registered: bool) -> String {
    tf!(
        "再計測ホットキー：{}（{}）",
        "Remeasure shortcut: {} ({})",
        if spec.is_empty() {
            tr("なし", "None")
        } else {
            spec
        },
        hotkey_registration(spec, armed, registered)
    )
}

fn invalid_hotkey_hint(spec: &str) -> &'static str {
    if spec == "F12" {
        tr(
            "F12 は予約キーです。別のキーを押してください。",
            "F12 is reserved. Choose another key.",
        )
    } else {
        tr(
            "Ctrl・Alt・Win のいずれかと組み合わせるか、ファンクションキーを押してください。",
            "Use Ctrl, Alt or Win with another key, or press a function key.",
        )
    }
}

#[cfg(test)]
#[test]
fn keyboard_help_reports_hotkey_registration_state() {
    for (spec, armed, registered, expected) in [
        (
            "Ctrl+Alt+F11",
            true,
            true,
            "再計測ホットキー：Ctrl+Alt+F11（登録済み）",
        ),
        (
            "Ctrl+Alt+F11",
            true,
            false,
            "再計測ホットキー：Ctrl+Alt+F11（登録失敗）",
        ),
        (
            "Ctrl+Alt+F11",
            false,
            false,
            "再計測ホットキー：Ctrl+Alt+F11（無効）",
        ),
        ("", true, false, "再計測ホットキー：なし（無効）"),
    ] {
        assert_eq!(hotkey_help(spec, armed, registered), expected);
    }
}

#[cfg(test)]
#[test]
fn reserved_f12_hint_suggests_a_different_key() {
    assert_eq!(shortcut("F12"), None);
    assert_eq!(shortcut("A"), None);
    assert!(shortcut("F11").is_some());
    assert_eq!(
        invalid_hotkey_hint("F12"),
        "F12 は予約キーです。別のキーを押してください。"
    );
    assert_eq!(
        invalid_hotkey_hint("A"),
        "Ctrl・Alt・Win のいずれかと組み合わせるか、ファンクションキーを押してください。"
    );
}

fn hotkey_name(vk: u32) -> Option<String> {
    let name = match vk {
        8 | 27 => return Some(String::new()),
        9 => "Tab",
        13 => "Enter",
        19 => "Pause",
        32 => "Space",
        33 => "PageUp",
        34 => "PageDown",
        35 => "End",
        36 => "Home",
        37 => "Left",
        38 => "Up",
        39 => "Right",
        40 => "Down",
        45 => "Insert",
        46 => "Delete",
        144 => "NumLock",
        145 => "ScrollLock",
        48..=57 | 65..=90 => &char::from_u32(vk)?.to_string(),
        112..=135 => &format!("F{}", vk - 111),
        _ => return None,
    };
    let mut parts = Vec::new();
    for (key, label) in [
        (VK_CONTROL, "Ctrl"),
        (VK_MENU, "Alt"),
        (VK_SHIFT, "Shift"),
        (VK_LWIN, "Win"),
    ] {
        if pressed(key) || (key == VK_LWIN && pressed(VK_RWIN)) {
            parts.push(label)
        }
    }
    parts.push(name);
    Some(parts.join("+"))
}
fn pressed(key: u16) -> bool {
    unsafe { GetKeyState(key as i32) < 0 }
}
fn update_action(snapshot: &update::Status) -> Action {
    if matches!(snapshot, update::Status::Available(_)) {
        Action::Install
    } else {
        Action::Check
    }
}
fn update_state() -> (String, String, bool, Action) {
    use update::Status::*;
    let version = concat!("v", env!("CARGO_PKG_VERSION"));
    let snapshot = update::status();
    let action = update_action(&snapshot);
    let (desc, name, ok) = match snapshot {
        Store => (
            format!("{version}  ·  {}", update::store_label()),
            "Microsoft Store".into(),
            false,
        ),
        Idle => (
            version.into(),
            tr("アップデート確認", "Check for updates").into(),
            true,
        ),
        Checking => (
            tr("確認中…", "Checking…").into(),
            tr("アップデート確認", "Check for updates").into(),
            false,
        ),
        Current => (
            tf!("{version}  最新版です", "{version}  Up to date"),
            tr("アップデート確認", "Check for updates").into(),
            true,
        ),
        Available(v) => (
            tf!("{version} → v{v} あり", "{version} → v{v} available"),
            tf!("v{v} へ更新", "Update to v{v}"),
            true,
        ),
        Installing => (
            tr("更新中…", "Updating…").into(),
            tr("アップデート確認", "Check for updates").into(),
            false,
        ),
        Error(e) => (
            tf!("更新失敗：{e}", "Update failed: {e}"),
            tr("アップデート確認", "Check for updates").into(),
            true,
        ),
    };
    (desc, name, ok, action)
}
struct Entry {
    actionable: bool,
    key: String,
    path: String,
    volume: i32,
    enabled: bool,
    mute: bool,
    cells: Vec<String>,
}
fn measure_block<'a>(v: &'a View, path: &str, session_key: Option<&str>) -> Option<&'a str> {
    if !v.armed || v.bypass || !v.settings.level_setup_completed {
        return Some(tr(
            "再計測できません（自動制御が停止中）",
            "Cannot remeasure while automatic control is paused",
        ));
    }
    if !v.healthy {
        return Some(tr(
            "再計測できません（音声一覧を取得できません）",
            "Cannot remeasure while the audio list is unavailable",
        ));
    }
    match session_key {
        Some(key) => v.sessions.iter().find(|s| s.key == key).map_or(
            Some(tr(
                "この再生セッションは終了しました",
                "This audio session has ended",
            )),
            |s| {
                if s.identity_verified {
                    s.remeasure_block.map(message)
                } else {
                    Some(tr(
                        "読み取り専用の再生セッションです",
                        "This audio session is read-only",
                    ))
                }
            },
        ),
        None => v.game_remeasure_block.get(path).copied().map(message),
    }
}

fn can_measure(v: &View, path: &str, session_key: Option<&str>) -> bool {
    measure_block(v, path, session_key).is_none()
}

fn selected_row_command(v: &View, live: bool, row: &Entry, action: Action) -> Option<Command> {
    use Action::*;
    if !row_eligible(v, live, row, action) {
        return None;
    }
    Some(match action {
        Measure => {
            if live {
                Command::RemeasureSession(row.key.clone())
            } else {
                Command::Remeasure(row.path.clone())
            }
        }
        Undo => {
            if live {
                Command::UndoSession(row.key.clone())
            } else {
                Command::Undo(row.path.clone())
            }
        }
        Reference => {
            if live {
                Command::TargetFromSession(row.key.clone())
            } else {
                Command::TargetFromGame(row.path.clone())
            }
        }
        _ => return None,
    })
}

fn reference_row<'a>(
    mut rows: impl Iterator<Item = &'a Entry> + Clone,
    focus: Option<&str>,
) -> Option<&'a Entry> {
    rows.clone()
        .find(|row| Some(row.key.as_str()) == focus)
        .or_else(|| rows.next())
}

fn mute_session<'a>(
    v: &'a View,
    tab: usize,
    selected: &[String],
) -> Option<&'a crate::engine::SessionView> {
    let [key] = selected else { return None };
    if tab != 0 || key.is_empty() {
        return None;
    }
    let mut matches = v.sessions.iter().filter(|s| s.key == *key);
    let s = matches.next()?;
    (matches.next().is_none()
        && s.identity_verified
        && !s.exe_path.is_empty()
        && !(v.settings.hide_ignored
            && crate::engine::excluded(&v.settings, &normalize_path(&s.exe_path))))
    .then_some(s)
}

fn can_mute_session(v: &View, s: &crate::engine::SessionView, target: bool) -> bool {
    v.armed && v.healthy && !v.bypass && v.settings.level_setup_completed && s.muted != target
}

fn row_eligible(v: &View, live: bool, row: &Entry, action: Action) -> bool {
    if !row.actionable || row.path.is_empty() {
        return false;
    }
    match action {
        Action::Measure => can_measure(v, &row.path, live.then_some(row.key.as_str())),
        Action::Undo => can_undo_row(v, live, row),
        Action::Unlock => !live && !crate::engine::excluded(&v.settings, &row.path),
        Action::Mute if live => v.settings.games.contains_key(&row.path),
        Action::Slider(1) if !live => {
            row.enabled && !v.bypass && !crate::engine::excluded(&v.settings, &row.path)
        }
        Action::Slider(1) | Action::Reference if live => {
            row.enabled && !v.bypass && v.settings.level_setup_completed
        }
        _ => true,
    }
}

fn selection_eligibility<'a>(
    v: &View,
    live: bool,
    action: Action,
    rows: impl Iterator<Item = &'a Entry>,
) -> (usize, usize) {
    rows.fold((0, 0), |(count, total), row| {
        (
            count + usize::from(row_eligible(v, live, row, action)),
            total + 1,
        )
    })
}

fn partial_label(label: &str, eligible: usize, total: usize) -> String {
    if eligible > 0 && eligible < total {
        format!("{label} {eligible}/{total}")
    } else {
        label.to_owned()
    }
}

fn can_undo_row(v: &View, live: bool, row: &Entry) -> bool {
    if live {
        v.can_undo_sessions.contains(&row.key)
    } else {
        v.can_undo.contains(&row.path)
    }
}

fn toggle_on<'a>(mut rows: impl Iterator<Item = &'a Entry>, get: fn(&Entry) -> bool) -> bool {
    !rows.all(get)
}

fn selection_target_state<'a>(
    v: &View,
    live: bool,
    action: Action,
    rows: impl Iterator<Item = &'a Entry>,
) -> Option<bool> {
    let mut eligible = rows
        .filter(|row| row_eligible(v, live, row, action))
        .peekable();
    eligible.peek()?;
    match action {
        Action::Enable => Some(live || toggle_on(eligible, |r| r.enabled)),
        Action::Mute => Some(toggle_on(eligible, |r| r.mute)),
        _ => None,
    }
}

fn selection_help(selected: usize, focused_selected: Option<bool>) -> String {
    match focused_selected {
        Some(true) => tf!(
            "フォーカス行：選択済み（{selected} 件選択中）",
            "Focused row selected ({selected} selected)"
        ),
        Some(false) => tf!(
            "フォーカス行：未選択（{selected} 件選択中）",
            "Focused row unselected ({selected} selected)"
        ),
        None => tf!("{selected} 件選択中", "{selected} selected"),
    }
}

fn delete_shortcut(
    tab: usize,
    visible_focus: Option<Action>,
    focused_key: Option<&str>,
    selected: &[String],
) -> bool {
    tab == 1
        && matches!(visible_focus, Some(Action::Row(_)))
        && focused_key.is_some_and(|key| selected.iter().any(|selected| selected == key))
}

fn remembered_removals<'a>(rows: &'a [Entry], selected: &[String]) -> Vec<&'a Entry> {
    rows.iter()
        .filter(|row| !row.path.is_empty() && selected.contains(&row.key))
        .collect()
}

fn local_target_path(path: &str) -> String {
    let mut text = String::new();
    for (index, ch) in path.chars().enumerate() {
        if index != 0 && index % 56 == 0 {
            text.push_str("\n    ");
        }
        // Valid Windows paths cannot contain ASCII control characters. Keep
        // malformed imported values from impersonating a second target.
        if ch.is_control() {
            text.extend(ch.escape_default());
        } else {
            text.push(ch);
        }
    }
    text
}

fn removal_question(rows: &[&Entry]) -> String {
    let names = rows
        .iter()
        .take(4)
        .map(|row| {
            let name = row
                .cells
                .first()
                .filter(|name| !name.is_empty())
                .map(|name| {
                    name.chars()
                        .filter(|ch| !ch.is_control())
                        .collect::<String>()
                })
                .unwrap_or_default();
            if name.is_empty() {
                tf!("・{}", "• {}", local_target_path(&row.path))
            } else {
                tf!(
                    "・{name}\n    {}",
                    "• {name}\n    {}",
                    local_target_path(&row.path)
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let extra = if rows.len() > 4 {
        tf!("\nほか {} 件", "\nAnd {} more", rows.len() - 4)
    } else {
        String::new()
    };
    tf!(
        "選択した {} 件のゲームの記憶音量と設定を削除しますか？\n\n{names}{extra}",
        "Delete saved volumes and settings for the selected games ({})?\n\n{names}{extra}",
        rows.len()
    )
}

fn selection_label(selected: &[String], displayed: &[(usize, String)]) -> Option<String> {
    let unseen = selected
        .iter()
        .filter(|key| painted_index(displayed, key).is_none())
        .count();
    if unseen > 0 {
        Some(tf!("画面外 {unseen}件", "{unseen} offscreen"))
    } else if selected.len() > 1 {
        Some(tf!("{} 件選択中", "{} selected", selected.len()))
    } else {
        None
    }
}

fn entries(v: &View, tab: usize) -> Vec<Entry> {
    let cfg = &v.settings;
    let mut rows = Vec::new();
    let mut add = |path: &str, session: Option<&crate::engine::SessionView>| {
        let p = normalize_path(path);
        let g = cfg.games.get(&p);
        let exe = path.rsplit(['\\', '/']).next().unwrap_or(path);
        let ignored = crate::engine::excluded(cfg, &p);
        if session.is_some() && ignored && cfg.hide_ignored {
            return;
        }
        let name = session
            .map(|s| s.name.clone())
            .or_else(|| g.map(|g| g.display_name.clone()))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| exe.into());
        let enabled =
            !ignored && session.map_or_else(|| g.is_some_and(|g| g.enabled), |s| s.enabled);
        let mute = g.is_some_and(|g| g.mute_when_inactive);
        let vol = g
            .and_then(|g| g.manual_volume.or(g.fixed_volume))
            .map(percentage);
        let saved = vol.map_or("—".into(), |n| format!("{n}%"));
        let lufs = session
            .map_or_else(|| g.and_then(|g| g.measured_lufs), |s| s.reference_lufs)
            .map_or("—".into(), |n| format!("{n:.1}"));
        let reason = match session {
            Some(s) => s.session_reason.clone(),
            None => v.reasons.get(&p).cloned(),
        }
        .unwrap_or_default();
        let actionable = session.is_none_or(|s| s.identity_verified);
        let measurement_applies =
            session.is_none_or(|s| v.measurement_session_keys.get(&p) == Some(&s.key));
        let mode = if !actionable {
            tr("読み取り専用", "Read-only").into()
        } else if ignored {
            tr("除外", "Excluded").into()
        } else if let Some(m) = v
            .overlay
            .as_ref()
            .filter(|m| measurement_applies && normalize_path(&m.exe_path) == p)
        {
            if m.waiting.is_some() {
                measurement_progress(m)
            } else {
                format!(
                    "{} {}",
                    if m.remeasuring {
                        tr("再計測中", "Remeasuring")
                    } else {
                        tr("計測中", "Measuring")
                    },
                    measurement_progress(m)
                )
            }
        } else if reason.starts_with("再計測待ち") || reason.starts_with("再計測一時停止")
        {
            message(&reason).into()
        } else if let Some(n) = v.progress.get(&p).filter(|_| measurement_applies) {
            if *n == 0 {
                tr("音声待ち", "Waiting for audio").into()
            } else {
                let phase = if reason == "再計測中" {
                    tr("再計測中", "Remeasuring")
                } else {
                    tr("計測中", "Measuring")
                };
                if let Some(total) = v.calibration_total.get(&p) {
                    format!("{phase} {}", audible_progress(*n, *total))
                } else {
                    phase.into()
                }
            }
        } else if session.is_some_and(|s| s.muted) {
            tr("ミュート", "Muted").into()
        } else if !enabled {
            tr("対象外", "Unmanaged").into()
        } else if session.is_some_and(|s| s.session_fixed) {
            tr("個別固定", "Session lock").into()
        } else if g.is_some_and(|g| g.manual_volume.is_some()) {
            tr("手動固定", "Manual lock").into()
        } else if session.is_some_and(|s| s.mixer_priority) {
            tr("ミキサー優先", "Mixer priority").into()
        } else if vol.is_some() {
            tr("自動固定", "Auto lock").into()
        } else {
            tr("待機中", "Waiting").into()
        };
        let reason = message(&reason).to_owned();
        let cells = if let Some(s) = session {
            vec![
                name,
                mode,
                format!("{}%", percentage(s.volume)),
                saved,
                lufs,
                reason,
                s.device.clone(),
            ]
        } else {
            let last = g
                .and_then(|g| g.extra.get("last_seen"))
                .and_then(|v| v.as_str())
                .unwrap_or("—");
            vec![
                name,
                if enabled { "ON" } else { "OFF" }.into(),
                saved,
                lufs,
                mode,
                reason,
                if mute { "ON" } else { "OFF" }.into(),
                last.into(),
            ]
        };
        rows.push(Entry {
            actionable,
            key: session.map_or_else(|| p.clone(), |s| s.key.clone()),
            path: p,
            volume: session.map_or(vol.unwrap_or(5), |s| percentage(s.volume)),
            enabled,
            mute,
            cells,
        })
    };
    if tab == 0 {
        for s in &v.sessions {
            add(&s.exe_path, Some(s))
        }
    } else if tab == 1 {
        for p in cfg.games.keys() {
            add(p, None)
        }
    }
    rows
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExclusionChange {
    AddName,
    ReAdd,
    RemoveRule,
}

fn other_exclusion_paths(v: &View, paths: &[String], change: ExclusionChange) -> Vec<String> {
    use std::collections::BTreeSet;
    fn basename(path: &str) -> &str {
        path.rsplit('\\').next().unwrap_or_default()
    }
    let raw_paths = paths;
    let paths: BTreeSet<_> = paths.iter().map(|p| normalize_path(p)).collect();
    let names: BTreeSet<_> = paths.iter().map(|p| basename(p)).collect();
    let before: BTreeSet<_> = v
        .settings
        .exclude_exes
        .iter()
        .map(|p| normalize_path(p))
        .collect();
    let mut after = before.clone();
    match change {
        ExclusionChange::AddName => after.extend(
            names
                .iter()
                .filter(|n| n.len() > 4 && n.ends_with(".exe"))
                .map(|n| (*n).into()),
        ),
        ExclusionChange::ReAdd => {
            after.retain(|r| !paths.contains(r) && !names.contains(r.as_str()))
        }
        ExclusionChange::RemoveRule => {
            after = v
                .settings
                .exclude_exes
                .iter()
                .filter(|rule| !raw_paths.contains(rule))
                .map(|rule| normalize_path(rule))
                .collect();
        }
    }
    let is_excluded =
        |rules: &BTreeSet<String>, p: &str| rules.contains(p) || rules.contains(basename(p));
    v.settings
        .games
        .keys()
        .chain(v.sessions.iter().map(|s| &s.exe_path))
        .map(|p| normalize_path(p))
        .filter(|p| {
            !p.is_empty() && !paths.contains(p) && is_excluded(&before, p) != is_excluded(&after, p)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn plan_hotkey_change(
    old: &str,
    candidate: &str,
    armed: bool,
    registered: bool,
    mut try_register: impl FnMut(u32, u32) -> bool,
) -> Result<Option<bool>, &'static str> {
    if candidate.is_empty() {
        return Ok(Some(false));
    }
    let Some((mods, vk)) = shortcut(candidate) else {
        return Err(tr(
            "このキーの組み合わせは使用できません。元の設定を保持しました。",
            "This shortcut is unavailable. Your previous setting was kept.",
        ));
    };
    if !armed || (registered && shortcut(old) == Some((mods, vk))) {
        return Ok(None);
    }
    if try_register(mods, vk) {
        Ok(Some(true))
    } else {
        Err(tr(
            "ホットキーを登録できませんでした。元の設定を保持しました。",
            "Could not register this shortcut. Your previous setting was kept.",
        ))
    }
}

fn all_rows_selection(v: &View, tab: usize, focus: &str) -> Option<(Vec<String>, Option<i32>)> {
    if tab == 2 {
        return None;
    }
    let rows = entries(v, tab);
    let keys: Vec<_> = rows.iter().map(|row| row.key.clone()).collect();
    let volume = selected_volume(&rows, &keys, focus);
    Some((keys, volume))
}

fn close_startup_choice(
    choice: Option<(startup::Status, bool)>,
    armed: bool,
) -> Option<(startup::Status, bool)> {
    choice.filter(|(shown, _)| armed && shown.editable())
}

#[test]
fn close_keeps_original_startup_choice_and_editability() {
    use startup::Status::*;
    assert_eq!(close_startup_choice(None, true), None);
    assert_eq!(
        close_startup_choice(Some((Off, true)), true),
        Some((Off, true))
    );
    assert_eq!(
        close_startup_choice(Some((ThisInstallation, false)), true),
        Some((ThisInstallation, false))
    );
    assert_eq!(close_startup_choice(Some((Off, true)), false), None);
}

fn local_hotkey(payload: LPARAM) -> Option<u16> {
    let modifiers = (payload as u32) & 0xffff;
    let key = ((payload as u32) >> 16) as u16;
    match (modifiers & !MOD_NOREPEAT, key) {
        (0, VK_F1) | (MOD_SHIFT, VK_F10) | (MOD_CONTROL, 65) => Some(key),
        _ => None,
    }
}

fn dialog_help_forward(key: u16, owner_thread: u32, dialog_thread: u32) -> bool {
    key == VK_F1 && owner_thread != 0 && owner_thread == dialog_thread
}

fn native_close(mods: u32, key: u32) -> bool {
    mods & !MOD_NOREPEAT == MOD_ALT && key == u32::from(VK_F4)
}

fn shortcut(spec: &str) -> Option<(u32, u32)> {
    let mut mods = MOD_NOREPEAT;
    let mut vk = None;
    for part in spec
        .to_ascii_lowercase()
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match part {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "alt" => mods |= MOD_ALT,
            "win" | "meta" => mods |= MOD_WIN,
            _ if vk.is_some() => return None,
            _ => {
                vk = Some(match part {
                    "space" => 0x20,
                    "enter" | "return" => 0x0d,
                    "tab" => 9,
                    "esc" | "escape" => 27,
                    "backspace" => 8,
                    "delete" => 0x2e,
                    "insert" => 0x2d,
                    "home" => 0x24,
                    "end" => 0x23,
                    "pageup" => 0x21,
                    "pagedown" => 0x22,
                    "up" => 0x26,
                    "down" => 0x28,
                    "left" => 0x25,
                    "right" => 0x27,
                    "pause" => 0x13,
                    "scrolllock" => 0x91,
                    "numlock" => 0x90,
                    s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
                        s.as_bytes()[0].to_ascii_uppercase() as u32
                    }
                    s => {
                        0x6f + s
                            .strip_prefix('f')?
                            .parse::<u32>()
                            .ok()
                            .filter(|k| (1..=24).contains(k))?
                    }
                })
            }
        }
    }
    let vk = vk?;
    (!(native_close(mods, vk) || vk == u32::from(VK_F12) && mods == MOD_NOREPEAT)
        && ((mods & (MOD_CONTROL | MOD_ALT | MOD_WIN)) != 0 || (112..=135).contains(&vk)))
    .then_some((mods, vk))
}

fn apps_list_area(w: i32, h: i32) -> RECT {
    let top = FIRST - ROW;
    rect(EDGE, top, w - 2 * EDGE, h - LIST_BOTTOM - top)
}

pub(crate) fn guide_anchor(step: usize, width: i32, height: i32, monitor_dpi: i32) -> (RECT, i32) {
    let dpi = canvas_dpi(monitor_dpi, width, height);
    let target = guide_targets(width * 96 / dpi, height * 96 / dpi)[step];
    (
        RECT {
            left: scaled(target.left, dpi),
            top: scaled(target.top, dpi),
            right: scaled(target.right, dpi),
            bottom: scaled(target.bottom, dpi),
        },
        dpi,
    )
}

fn guide_targets(w: i32, h: i32) -> [RECT; 6] {
    [
        rect(
            EDGE,
            SETTINGS_TOP,
            w - 2 * EDGE,
            SETTINGS_BOTTOM - SETTINGS_TOP,
        ),
        rect(EDGE, h - ACTION_BOTTOM, MEASURE_WIDTH, CONTROL),
        rect(LIVE_MUTE_X, h - ACTION_BOTTOM, MUTE_WIDTH, CONTROL),
        apps_list_area(w, h),
        rect(EDGE, h - RULE_BUTTON_BOTTOM, ADD_RULE_WIDTH, CONTROL),
        rect(SCOPE_X, h - RULE_BUTTON_BOTTOM, SCOPE_WIDTH, CONTROL),
    ]
}

fn guide_extra_target(step: usize, w: i32) -> Option<RECT> {
    (step == 1).then(|| {
        rect(
            w - HOTKEY_WIDTH - CONTENT + HOTKEY_LABEL + sp::XS,
            TARGET_Y + sp::L,
            HOTKEY_INPUT,
            CONTROL,
        )
    })
}

impl Ui {
    fn draw(&mut self, c: &Canvas) {
        self.accessibility_tab_rects = [None; 3];
        use Action::*;
        self.hits.clear();
        self.displayed_rows.clear();
        self.scrollbar = None;
        let (w, h) = (c.width, c.height);
        let t = c.theme;
        let fg = t.text;
        let dim = t.muted;
        let k = w - HOTKEY_WIDTH - CONTENT;
        let slider_width = k - sp::XXL - CONTENT;
        let anchors = guide_targets(w, h);
        dialogs::follow_guide();
        let mut d = Screen {
            c,
            hits: &mut self.hits,
            hover: self.hover.map(|v| v.0),
            bypass: self.view.as_ref().is_some_and(|v| v.bypass),
            pressed: self
                .row_pressed
                .as_ref()
                .map(|p| p.action)
                .or(self.apply_all_pressed.then_some(All)),
        };
        c.dock(0, comp::DOCK_HEIGHT);
        c.text_with(
            c.area(EDGE, comp::DOCK_Y, APP_TITLE_WIDTH, CONTROL),
            TITLE,
            fg,
            c.title,
            false,
        );

        let Some(v) = self.view.as_ref() else {
            d.text(
                STATUS_X,
                comp::DOCK_Y,
                w - STATUS_X - EDGE,
                tr("オーディオセッションを確認中…", "Checking audio sessions…"),
                dim,
            );
            return;
        };
        let cfg = &v.settings;
        let armed = v.armed;
        let slider_value = |i, n| {
            self.drag.filter(|(k, _, _)| *k == i).map_or_else(
                || {
                    if i == 0 {
                        self.slider_display.value(n)
                    } else {
                        n
                    }
                },
                |(_, _, v)| v,
            )
        };
        let target = slider_value(0, cfg.target_lufs);
        let (status, color) = if !armed {
            (tr("プレビュー", "Preview").into(), t.warning)
        } else if !v.healthy {
            (tr("音声接続を確認中", "Checking audio").into(), t.warning)
        } else if !cfg.level_setup_completed {
            (
                tr("初期音量設定待ち", "Set a target first").into(),
                t.warning,
            )
        } else if v.bypass {
            (
                tr("バイパス中", "Bypassed").into(),
                Surface {
                    foreground: t.muted,
                    ..t.well()
                },
            )
        } else if !v.progress.is_empty() {
            (
                tf!("計測中  {} 件", "Measuring  {}", v.progress.len()),
                t.info,
            )
        } else {
            (
                tf!(
                    "稼働中  ·  対象 {} 件",
                    "Active  ·  {} managed",
                    v.sessions.iter().filter(|s| s.enabled).count()
                ),
                t.success,
            )
        };
        let bypass_x = w - EDGE - BYPASS_WIDTH;
        let guide_x = bypass_x - sp::S - GUIDE_WIDTH;
        let tips_x = guide_x - sp::S - TIPS_WIDTH;
        let x = tips_x - sp::S - SAMPLE_WIDTH;
        c.badge(
            STATUS_X,
            comp::DOCK_Y,
            x - STATUS_X - sp::M,
            &format!("●  {status}"),
            color,
        );
        d.btn(
            x,
            comp::DOCK_Y,
            SAMPLE_WIDTH,
            tr("初期音量設定", "Set level"),
            Sample,
            true,
        );
        d.check(
            tips_x,
            comp::DOCK_Y,
            TIPS_WIDTH,
            tr("ヒント表示", "Tooltips"),
            Tips,
            cfg.show_tooltips,
            true,
        );
        d.btn(
            guide_x,
            comp::DOCK_Y,
            GUIDE_WIDTH,
            tr("チュートリアル", "Tutorial"),
            Guide,
            true,
        );
        d.btn(
            bypass_x,
            comp::DOCK_Y,
            BYPASS_WIDTH,
            if v.bypass {
                tr("バイパス  ON", "Bypass  ON")
            } else {
                tr("バイパス  OFF", "Bypass  OFF")
            },
            Bypass,
            armed,
        );
        c.surface(
            c.area(
                EDGE,
                SETTINGS_TOP,
                w - 2 * EDGE,
                SETTINGS_BOTTOM - SETTINGS_TOP,
            ),
            t.card(),
            comp::CARD_RADIUS,
        );
        c.label(
            c.area(CONTENT, SETTINGS_HEADER, 96, CONTROL),
            tr("基本設定", "Settings"),
            fg,
            true,
            false,
        );

        let (upd, lbl, can, action) = update_state();
        let selection: std::collections::HashSet<_> =
            self.selected.iter().map(String::as_str).collect();
        let measure_notice = if self.tab != 2 && armed && !selection.is_empty() {
            let data =
                self.painted_rows_cache[self.tab].get_or_insert_with(|| entries(v, self.tab));
            let mut selected = data
                .iter()
                .filter(|row| selection.contains(row.key.as_str()));
            selected.next().and_then(|row| {
                let reason =
                    measure_block(v, &row.path, (self.tab == 0).then_some(row.key.as_str()))?;
                selected
                    .all(|row| !row_eligible(v, self.tab == 0, row, Measure))
                    .then_some(reason)
            })
        } else {
            None
        };
        let save_error = self.view.as_ref().and_then(|v| v.save_error.as_deref());
        let save_notice =
            save_error.map(|e| tf!("設定を保存できません: {e}", "Cannot save settings: {e}"));
        let (notice, highlighted) = display_notice(
            &self.notice,
            self.recovery_notice.as_deref(),
            measure_notice.unwrap_or(&upd),
            save_notice.as_deref(),
        );
        let banner = c.area(128, SETTINGS_HEADER, w - 320, CONTROL);
        let banner_style = t.banner(save_error.is_some());
        if highlighted {
            c.surface(banner, banner_style, comp::CONTROL_RADIUS);
        }
        c.label(
            inset(banner, scaled(sp::XS, c.dpi)),
            notice,
            if highlighted {
                banner_style.foreground
            } else {
                dim
            },
            false,
            false,
        );
        d.btn(w - 184, SETTINGS_HEADER, 152, &lbl, action, can);
        d.text(
            CONTENT,
            TARGET_Y,
            160,
            tr("目標音量 (LUFS)", "Target (LUFS)"),
            fg,
        );
        d.text(
            k - 120,
            TARGET_Y,
            96,
            &format!("{target:.1} LUFS"),
            t.accent,
        );
        d.slider(CONTENT, SLIDER_Y, slider_width, 0, target, true);
        let y = TARGET_Y + sp::L;
        d.text(
            k,
            y,
            HOTKEY_LABEL,
            tr("再計測ホットキー", "Remeasure key"),
            fg,
        );
        let active = self.capture.is_some();
        let input_x = k + HOTKEY_LABEL + sp::XS;
        let input = c.area(input_x, y, HOTKEY_INPUT, CONTROL);
        let field = t.input(active, d.hover == Some(Bind(0)));
        c.surface(input, field, comp::CONTROL_RADIUS);
        // 入力待ちの状態を示す下線は、装飾用の枠線と独立させる。
        let underline = if active { t.accent } else { t.strong_border };
        let mut line = input;
        line.left += scaled(comp::CONTROL_RADIUS, c.dpi);
        line.right -= scaled(comp::CONTROL_RADIUS, c.dpi);
        line.top = line.bottom - stroke::THIN;
        c.fill(line, underline, radius::NONE);
        d.text(
            input_x + comp::INPUT_PADDING,
            y,
            HOTKEY_INPUT - 2 * comp::INPUT_PADDING,
            if active {
                tr("キーを押してください", "Press keys")
            } else if self.spec.is_empty() {
                tr("なし", "None")
            } else {
                &self.spec
            },
            fg,
        );
        d.hits.push((input, Bind(0)));
        d.btn(k + HOTKEY_RESET, y, CONTROL, "↺", Reset(0), true);
        let (state, col) = if active {
            (tr("入力中", "Editing"), t.info.foreground)
        } else {
            let col = if self.spec.is_empty() || !armed {
                dim
            } else if self.key_registered {
                t.success.foreground
            } else {
                t.danger.foreground
            };
            (
                hotkey_registration(&self.spec, armed, self.key_registered),
                col,
            )
        };
        c.badge(
            k + HOTKEY_STATE,
            y,
            HOTKEY_WIDTH - HOTKEY_STATE,
            state,
            Surface {
                foreground: col,
                ..t.well()
            },
        );
        d.check(
            CONTENT,
            SETTINGS_OPTIONS_Y,
            164,
            tr("ミキサー設定を優先", "Prefer mixer levels"),
            PreferMixerVolume,
            cfg.prefer_existing_mixer_volume,
            true,
        );
        let duration_y = SETTINGS_OPTIONS_Y;
        let count = cfg.initial_sample_count;
        d.text(
            204,
            duration_y,
            120,
            tr("計測時間（有音）", "Audible time"),
            fg,
        );
        d.btn(
            328,
            duration_y,
            CONTROL,
            "−",
            InitialDuration(false),
            step_initial_sample_count(count, false) != count,
        );
        d.text(368, duration_y, 60, &initial_duration_text(count), t.accent);
        d.btn(
            432,
            duration_y,
            CONTROL,
            "＋",
            InitialDuration(true),
            step_initial_sample_count(count, true) != count,
        );
        c.text_with(
            c.area(
                CONTENT,
                SETTINGS_OPTIONS_Y + CONTROL,
                w - 2 * CONTENT,
                ty::CAPTION_1.line + sp::XS,
            ),
            tr(
                "変更は自動保存  ·  Backspace / Esc で再計測キー解除  ·  F1 キー操作",
                "Autosave on  ·  Backspace / Esc clears the shortcut  ·  F1 for keyboard help",
            ),
            t.muted,
            c.caption,
            false,
        );
        d.check(
            w - 472,
            SETTINGS_OPTIONS_Y,
            232,
            self.autostart
                .unavailable_label()
                .unwrap_or(tr("Windows 起動時に自動起動", "Start with Windows")),
            Startup,
            self.autostart.checked(),
            armed && self.autostart.editable(),
        );
        d.btn(
            w - 232,
            SETTINGS_OPTIONS_Y,
            200,
            tr("全ゲームへ適用（固定解除）", "Unlock & adjust all games"),
            All,
            armed,
        );
        d.text(CONTENT, LANGUAGE_Y, 80, tr("表示言語", "Language"), fg);
        let mut x = CONTENT + 84;
        for (pref, width) in [
            (LanguagePreference::Auto, 144),
            (LanguagePreference::Ja, 74),
            (LanguagePreference::En, 84),
        ] {
            let a = Language(pref);
            let r = c.area(x, LANGUAGE_Y, width, CONTROL);
            let hover = d.hover == Some(a);
            c.button(
                r,
                language_name(pref),
                t.button(
                    Button::Toggle(cfg.language == pref),
                    true,
                    hover,
                    hover && d.pressed == Some(a),
                ),
            );
            d.hits.push((r, a));
            x += width + sp::XS;
        }
        d.btn(
            w - CONTENT - 472,
            LANGUAGE_Y,
            320,
            tr(
                "開発を応援する（Ko-fi・任意 / 特典なし）",
                "Support on Ko-fi (voluntary, no extra features)",
            ),
            Link(WebLink::Support),
            true,
        );
        d.btn(
            w - CONTENT - 148,
            LANGUAGE_Y,
            148,
            tr("プライバシーポリシー", "Privacy Policy"),
            Link(WebLink::Privacy),
            true,
        );
        c.dock(TAB_TOP - comp::DOCK_Y, comp::DOCK_HEIGHT);
        let mut tab_x = EDGE + comp::TAB_INSET;
        for (i, width) in comp::TAB_WIDTHS.into_iter().enumerate() {
            let r = c.area(tab_x, TAB_TOP, width, TAB_HEIGHT);
            let selected = self.tab == i;
            let style = t.tab(selected, d.hover == Some(Tab(i)));
            c.surface(r, style, comp::CONTROL_RADIUS);
            c.label(
                r,
                crate::accessibility::label(i),
                style.foreground,
                false,
                true,
            );
            if selected {
                d.fill(
                    tab_x + sp::S,
                    TAB_TOP + TAB_HEIGHT - stroke::THICK,
                    width - 2 * sp::S,
                    stroke::THICK,
                    style.border,
                );
            }
            tab_x += width + comp::TAB_GAP;
            d.hits.push((r, Tab(i)));
            self.accessibility_tab_rects[i] = Some(r);
        }
        d.btn(
            w - EDGE - 224,
            TAB_TOP,
            224,
            tr("Windowsの音量ミキサーを開く", "Open Windows volume mixer"),
            OpenMixer,
            true,
        );
        let footer = if self.tab == 2 {
            comp::DOCK_HEIGHT
        } else {
            ACTION_BOTTOM + comp::DOCK_Y
        };
        c.dock(h - footer, footer);
        let mut details = Vec::new();
        self.rows = visible_rows(h);
        if self.tab == 2 {
            d.check(
                SCOPE_X,
                h - RULE_BUTTON_BOTTOM,
                SCOPE_WIDTH,
                scope_label(),
                AllAudio,
                cfg.apply_to_all_audio_apps,
                true,
            );
            for (i, items) in [&cfg.game_dirs, &cfg.exclude_exes].into_iter().enumerate() {
                let b = (w - 2 * EDGE - comp::ITEM_GAP) / 2;
                let x = EDGE + i as i32 * (b + comp::ITEM_GAP);
                c.surface(
                    inset(
                        c.area(x, RULE_HEADER, b, h - RULE_HEADER - RULE_BOTTOM_MARGIN),
                        -stroke::THIN,
                    ),
                    t.well(),
                    comp::CARD_RADIUS,
                );
                d.fill(x, RULE_HEADER, b, ROW, t.header().background);
                d.text(
                    x + sp::S,
                    RULE_HEADER,
                    if i == 0 { 184 } else { b - 2 * sp::S },
                    if i == 0 {
                        tr(
                            "自動検出するゲームフォルダ",
                            "Game folders for auto-detection",
                        )
                    } else {
                        tr(
                            "除外ルール（実行ファイル名またはフルパス）",
                            "Exclusions (file name or full path)",
                        )
                    },
                    fg,
                );

                let n = rule_visible_rows(h);
                self.rule_top[i] = self.rule_top[i].min(items.len().saturating_sub(n));
                self.displayed_rules[i].clear();
                for (j, s) in items.iter().enumerate().skip(self.rule_top[i]).take(n) {
                    let y = RULE_FIRST + (j - self.rule_top[i]) as i32 * ROW;
                    let r = c.area(x, y, b, ROW);
                    let style = c.row(
                        r,
                        self.rule[i].as_ref() == Some(s),
                        d.hover == Some(Rule(i, j)),
                    );
                    if !c.draw_text(
                        c.area(x + sp::S, y, b - 2 * sp::S, ROW),
                        s,
                        style.foreground,
                        c.body,
                        false,
                    ) && d.hover == Some(Rule(i, j))
                    {
                        details.push(s.as_str());
                    }

                    d.hits.push((r, Rule(i, j)));
                    self.displayed_rules[i].push(s.clone());
                }
                d.btn(
                    x,
                    h - RULE_BUTTON_BOTTOM,
                    ADD_RULE_WIDTH,
                    if i == 0 {
                        tr("フォルダ追加", "Add folder")
                    } else {
                        tr("除外追加", "Exclude file")
                    },
                    if i == 0 { AddDir } else { AddIgnore },
                    true,
                );
                d.btn(
                    x + ADD_RULE_WIDTH + ACTION_GAP,
                    h - RULE_BUTTON_BOTTOM,
                    60,
                    tr("削除", "Delete"),
                    if i == 0 { DelDir } else { DelIgnore },
                    visible_rule_selection(
                        self.rule[i].as_deref(),
                        &self.displayed_rules[i],
                        items,
                    )
                    .is_some(),
                );
                if i == 0 {
                    d.check(
                        x + 200,
                        RULE_HEADER,
                        b - 200,
                        tr("自動検出を有効", "Auto-detect"),
                        AutoDirs,
                        cfg.auto_detect_dirs,
                        true,
                    );
                }
            }
        } else {
            let live = self.tab == 0;
            let cols: &[(&str, i32)] = if live {
                &[
                    (tr("アプリ名", "App"), 150),
                    (tr("状態", "Status"), 145),
                    (tr("現在音量", "Current"), 70),
                    (tr("記憶音量", "Saved"), 70),
                    (tr("計測 LUFS", "LUFS"), 82),
                    (tr("調整理由", "Reason"), 185),
                    (tr("出力デバイス", "Output device"), 152),
                ]
            } else {
                &[
                    (tr("ゲーム名", "Game"), 145),
                    (tr("有効", "On"), 45),
                    (tr("記憶音量", "Saved"), 70),
                    (tr("計測 LUFS", "LUFS"), 82),
                    (tr("状態", "Status"), 105),
                    (tr("調整理由", "Reason"), 185),
                    (tr("非アクティブ消音", "Auto-mute"), 111),
                    (tr("最終検出", "Last seen"), 128),
                ]
            };
            let total: i32 = cols.iter().map(|(_, n)| n).sum();
            let data =
                self.painted_rows_cache[self.tab].get_or_insert_with(|| entries(v, self.tab));
            self.top = self.top.min(data.len().saturating_sub(self.rows));
            let b = w - 2 * EDGE - SCROLL_WIDTH;
            let header = t.header();
            let area = apps_list_area(w, h);
            let list = c.area(
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
            );
            c.surface(inset(list, -stroke::THIN), t.well(), comp::CARD_RADIUS);
            d.fill(EDGE, FIRST - ROW, b, ROW, header.background);

            for (idx, row) in data.iter().enumerate().skip(self.top).take(self.rows) {
                self.displayed_rows.push((idx, row.key.clone()));
                let y = FIRST + ROW * (idx - self.top) as i32;
                let r = c.area(EDGE, y, b, ROW);
                c.row(
                    r,
                    selection.contains(row.key.as_str()),
                    d.hover == Some(Row(idx)),
                );

                d.hits.push((r, Row(idx)));
            }
            let mut x = EDGE;
            for (i, (label, width)) in cols.iter().enumerate() {
                let width = b * width / total;
                c.text_with(
                    c.area(x, FIRST - ROW, width, ROW),
                    label,
                    header.foreground,
                    c.header,
                    true,
                );
                for (j, row) in data.iter().skip(self.top).take(self.rows).enumerate() {
                    let fits = c.draw_text(
                        c.area(x + sp::XS, FIRST + j as i32 * ROW, width - 2 * sp::XS, ROW),
                        &row.cells[i],
                        if selection.contains(row.key.as_str()) {
                            t.selected.foreground
                        } else {
                            fg
                        },
                        c.body,
                        if live {
                            ![0, 5, 6].contains(&i)
                        } else {
                            ![0, 5].contains(&i)
                        },
                    );
                    if !fits && d.hover == Some(Row(self.top + j)) {
                        details.push(row.cells[i].as_str());
                    }
                }
                x += width;
            }
            if data.is_empty() {
                let (message, next) = if live {
                    if !v.healthy {
                        (
                            tr(
                                "Windows の音声接続を確認しています。",
                                "Checking Windows audio connections.",
                            ),
                            None,
                        )
                    } else if cfg.hide_ignored && !v.sessions.is_empty() {
                        (
                            tr(
                                "表示できる音声アプリはありません。",
                                "No audio apps to show.",
                            ),
                            Some((152, tr("除外も表示", "Show excluded"), ShowExcluded)),
                        )
                    } else {
                        (
                            tr(
                                "ゲームやアプリで音を再生すると、ここに表示されます。",
                                "Play audio in a game or app to see it here.",
                            ),
                            None,
                        )
                    }
                } else {
                    (
                        tr(
                            "音量を記憶したゲームはまだありません。音声アプリから対象に追加できます。",
                            "No saved games yet. Add a game from Audio apps.",
                        ),
                        Some((
                            200,
                            tr("起動中の音声アプリへ", "Go to audio apps"),
                            JumpToLive,
                        )),
                    )
                };
                let area = c.area(EDGE, FIRST, b, ROW);
                c.label(area, message, dim, false, true);

                if let Some((width, label, action)) = next {
                    d.btn(
                        EDGE + (b - width) / 2,
                        FIRST + ROW,
                        width,
                        label,
                        action,
                        true,
                    );
                }
            }
            let sx = EDGE + b;
            let sy = FIRST - ROW;
            let sh = h - LIST_BOTTOM - sy;
            let track = sh - 2 * SCROLL_WIDTH;
            let span = data.len().max(self.rows) as i32;
            let thumb = (track * self.rows as i32 / span).max(SCROLL_WIDTH);
            let delta = (track - thumb) * self.top as i32 / (span - self.rows as i32).max(1);
            let thumb_y = sy + SCROLL_WIDTH + delta;
            c.fill(
                c.area(sx + sp::XS, thumb_y, SCROLL_WIDTH - 2 * sp::XS, thumb),
                t.neutral_stroke_accessible,
                comp::CONTROL_RADIUS,
            );
            self.scrollbar = Some(ScrollBar {
                track: c.area(sx, sy + SCROLL_WIDTH, SCROLL_WIDTH, track),
                thumb: c.area(sx, thumb_y, SCROLL_WIDTH, thumb),
                max_top: data.len().saturating_sub(self.rows),
            });
            for (y, l, a) in [(sy, "▲", Prev), (sy + sh - SCROLL_WIDTH, "▼", Next)] {
                let r = c.area(sx, y, SCROLL_WIDTH, SCROLL_WIDTH);
                c.text_with(r, l, dim, c.arrow, true);
                d.hits.push((r, a));
            }
            let mut x = EDGE;

            let ok = armed && !self.selected.is_empty();
            let selected = data.iter().filter(|row| {
                selection.contains(row.key.as_str()) && row.actionable && !row.path.is_empty()
            });
            let enable_label = if !ok {
                tr("有効/無効", "Toggle")
            } else if selection_target_state(v, self.tab == 0, Enable, selected.clone())
                == Some(true)
            {
                tr("有効にする", "Enable")
            } else {
                tr("無効にする", "Disable")
            };
            let mute_rows = selected.clone().filter(|r| row_eligible(v, live, r, Mute));
            let mute_label = if !ok || mute_rows.clone().next().is_none() {
                tr("非アクティブ消音", "Auto-mute")
            } else if selection_target_state(v, live, Mute, mute_rows) == Some(true) {
                tr("非アクティブ消音 ON", "Auto-mute ON")
            } else {
                tr("非アクティブ消音 OFF", "Auto-mute OFF")
            };
            let actions: &[(&str, Action, i32)] = if live {
                &[
                    (tr("再計測", "Remeasure"), Measure, MEASURE_WIDTH),
                    (tr("対象に追加", "Add app"), Enable, ADD_WIDTH),
                    (tr("除外", "Exclude"), Ignore, IGNORE_WIDTH),
                    (mute_label, Mute, MUTE_WIDTH),
                    (reference_label(), Reference, 120),
                ]
            } else {
                &[
                    (enable_label, Enable, 96),
                    (tr("再計測", "Remeasure"), Measure, MEASURE_WIDTH),
                    (tr("固定解除", "Unlock"), Unlock, 104),
                    (mute_label, Mute, MUTE_WIDTH),
                    (reference_label(), Reference, 120),
                ]
            };
            for &(s, a, b) in actions {
                let available = ok && selected.clone().any(|r| row_eligible(v, live, r, a));
                let label = if matches!(a, Measure | Unlock) {
                    let (n, total) = selection_eligibility(v, live, a, selected.clone());
                    partial_label(s, n, total)
                } else {
                    s.to_owned()
                };
                d.btn(x, h - ACTION_BOTTOM, b, &label, a, available);
                x += b + ACTION_GAP;
            }
            if live {
                d.check(
                    w - 256,
                    h - ACTION_BOTTOM,
                    116,
                    tr("除外を非表示", "Hide excluded"),
                    HideIgnored,
                    cfg.hide_ignored,
                    true,
                )
            } else {
                d.btn(
                    w - EDGE - 64,
                    h - ACTION_BOTTOM,
                    64,
                    tr("削除", "Delete"),
                    Remove,
                    ok,
                );
            }
            if let Some(label) = selection_label(&self.selected, &self.displayed_rows) {
                d.text(
                    if live { w - 132 } else { w - 208 },
                    h - ACTION_BOTTOM,
                    100,
                    &label,
                    dim,
                );
            }
            let offset = if live {
                let session = mute_session(v, self.tab, &self.selected);
                let target = !session.is_some_and(|s| s.muted);
                let label = match session {
                    Some(s) if s.auto_muted => tr("一時ミュート解除", "Unmute for now"),
                    Some(s) if s.muted => tr("ミュート解除", "Unmute"),
                    Some(_) => tr("ミュートする", "Mute"),
                    None => tr("ミュート", "Mute"),
                };
                d.btn(
                    EDGE,
                    h - VOLUME_BOTTOM,
                    128,
                    label,
                    SessionMute(target),
                    session.is_some_and(|s| can_mute_session(v, s, target)),
                );
                136
            } else {
                0
            };
            d.text(
                EDGE + offset,
                h - VOLUME_BOTTOM,
                72,
                tr("手動音量", "Volume"),
                fg,
            );
            let current = slider_value(1, f64::from(self.current)) as i32;
            let can_set = ok
                && (!live || v.healthy)
                && cfg.level_setup_completed
                && selected
                    .clone()
                    .any(|row| row_eligible(v, live, row, Slider(1)));
            let undo_x = w - EDGE - 108;
            let value_x = undo_x - ACTION_GAP - 52;
            let volume_x = EDGE + offset + 72;
            d.slider(
                volume_x,
                h - VOLUME_BOTTOM,
                value_x - ACTION_GAP - volume_x,
                1,
                f64::from(current),
                can_set,
            );
            d.text(value_x, h - VOLUME_BOTTOM, 52, &format!("{current}%"), fg);
            d.btn(
                undo_x,
                h - VOLUME_BOTTOM,
                108,
                tr("音量を戻す", "Restore"),
                Undo,
                ok && data
                    .iter()
                    .any(|r| selection.contains(r.key.as_str()) && row_eligible(v, live, r, Undo)),
            );
        }
        let tooltip = if self.tip_visible
            && cfg.show_tooltips
            && let Some(a) = d.hover
            && let Some((r, _)) = d.hits.iter().find(|(_, b)| *b == a)
        {
            let msg = tip(a, self.tab == 0);
            if !msg.is_empty() {
                details.push(msg);
            }
            (!details.is_empty()).then(|| (*r, details.join("\n")))
        } else {
            None
        };
        self.paint_focus(c);
        if let Some(step) = dialogs::guide_step() {
            for target in [Some(anchors[step]), guide_extra_target(step, w)]
                .into_iter()
                .flatten()
            {
                dialogs::highlight(c, target);
            }
            return;
        }
        if let Some((r, text)) = tooltip {
            c.tooltip(r, c.area(0, 0, w, h), &text);
        }
    }
    fn set_focus(&mut self, a: Option<Action>) {
        self.focus_row = a.and_then(|a| match a {
            Action::Row(i) => self
                .displayed_rows
                .iter()
                .find(|(j, _)| *j == i)
                .map(|(_, key)| key.clone()),
            _ => None,
        });
        self.focus = a;
    }

    fn visible_focus(&self) -> Option<Action> {
        match self.focus? {
            Action::Row(_) => self
                .focus_row
                .as_deref()
                .and_then(|key| painted_index(&self.displayed_rows, key))
                .map(Action::Row),
            a => Some(a),
        }
    }

    fn publish_tab_accessibility(&self) {
        use crate::accessibility::{self as a11y, Bounds, View};
        unsafe {
            let hwnd = self.hwnd;
            if !self.ready || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                a11y::publish(hwnd as usize, None);
                return;
            }
            let mut client = RECT::default();
            if GetClientRect(hwnd, &mut client) == 0 {
                a11y::publish(hwnd as usize, None);
                return;
            }
            let clip = |r: RECT| {
                let (x1, y1, x2, y2) = (
                    r.left.max(client.left),
                    r.top.max(client.top),
                    r.right.min(client.right),
                    r.bottom.min(client.bottom),
                );
                let mut a = POINT { x: x1, y: y1 };
                let mut b = POINT { x: x2, y: y2 };
                if x1 >= x2
                    || y1 >= y2
                    || ClientToScreen(hwnd, &mut a) == 0
                    || ClientToScreen(hwnd, &mut b) == 0
                {
                    return Bounds::default();
                }
                let screen = RECT {
                    left: a.x,
                    top: a.y,
                    right: b.x,
                    bottom: b.y,
                };
                if MonitorFromRect(&screen, MONITOR_DEFAULTTONULL).is_null() {
                    return Bounds::default();
                }
                Bounds {
                    x: a.x,
                    y: a.y,
                    width: b.x - a.x,
                    height: b.y - a.y,
                }
            };
            let mut areas = [Bounds::default(); 5];
            areas[0] = clip(client);
            let mut group: Option<RECT> = None;
            let mut found = 0;
            for (i, rect) in self.accessibility_tab_rects.into_iter().enumerate() {
                if let Some(r) = rect {
                    areas[2 + i] = clip(r);
                    found |= 1 << i;
                    group = Some(group.map_or(r, |g| RECT {
                        left: g.left.min(r.left),
                        top: g.top.min(r.top),
                        right: g.right.max(r.right),
                        bottom: g.bottom.max(r.bottom),
                    }));
                }
            }
            if found != 7 {
                a11y::publish(hwnd as usize, None);
                return;
            }
            areas[1] = group.map_or_else(Bounds::default, clip);
            let (enabled, tabs_enabled) = View::availability(
                IsWindowEnabled(hwnd) != 0,
                dialogs::active(),
                self.capture.is_some(),
            );
            let focus = match self.visible_focus() {
                Some(Action::Tab(i @ 0..=2))
                    if tabs_enabled
                        && GetFocus() == hwnd
                        && GetForegroundWindow() == hwnd
                        && areas[2 + i].width > 0 =>
                {
                    Some(i)
                }
                _ => None,
            };
            a11y::publish(
                hwnd as usize,
                Some(View {
                    bounds: areas,
                    selected: self.tab,
                    focus,
                    enabled,
                    tabs_enabled,
                }),
            );
        }
    }

    fn paint_focus(&self, c: &Canvas) {
        unsafe {
            if GetFocus() == self.hwnd
                && let Some((r, action)) = self
                    .hits
                    .iter()
                    .find(|(_, a)| Some(*a) == self.visible_focus())
            {
                let corner = match action {
                    Action::Row(_) | Action::Rule(..) => radius::NONE,
                    _ => comp::CONTROL_RADIUS,
                };
                c.focus(*r, corner);
            }
        }
    }

    fn invalidate(&self) {
        if self.hwnd.is_null() {
            return;
        }
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }
    fn show_interactive(&mut self) {
        self.background = false;
        self.show();
    }
    fn show(&mut self) {
        self.autostart = startup::status();
        unsafe {
            ShowWindow(self.hwnd, SW_RESTORE);
            SetForegroundWindow(self.hwnd);
            self.select_recent_audio(true);
            self.invalidate();
        }
    }

    fn select_recent_audio(&mut self, opening: bool) {
        let can_replace_selection = self.selected.is_empty() || (opening && self.auto_selected);
        if self.tab != 0
            || !can_replace_selection
            || self.pointer_drag_active()
            || dialogs::active()
            || ROW_MENU_MODAL.get()
            || self.capture.is_some()
        {
            return;
        }
        let Some(view) = self.view.as_ref().filter(|v| v.healthy && v.activated) else {
            return;
        };
        if view.audible_sessions.is_empty() {
            return;
        }
        let rows = self.painted_rows_cache[0].get_or_insert_with(|| entries(view, 0));
        let Some((index, row)) = view.audible_sessions.iter().find_map(|key| {
            rows.iter()
                .enumerate()
                .find(|(_, row)| row.actionable && row.key == *key)
        }) else {
            return;
        };
        self.current = row.volume;
        self.selected = vec![row.key.clone()];
        self.anchor = Some(row.key.clone());
        self.auto_selected = true;
        self.top = self
            .top
            .clamp(index.saturating_sub(self.rows.saturating_sub(1)), index);
        self.invalidate();
    }

    fn hit(&self, x: i32, y: i32) -> Option<(RECT, Action)> {
        self.hits.iter().find(|(r, _)| inside(r, x, y)).copied()
    }
    fn drag_at(&mut self, x: i32) {
        if let Some((i, r, n)) = &mut self.drag {
            let updated = drag_value(*i, *r, x);
            if *n != updated {
                *n = updated;
                if *i == 1 {
                    self.send_volume(updated as i32, false);
                }
                self.invalidate();
            }
        }
    }
    fn send_volume(&mut self, value: i32, commit: bool) {
        if !commit
            && self.preview_sent.is_some_and(|(at, previous)| {
                previous == value || at.elapsed() < Duration::from_millis(32)
            })
        {
            return;
        }
        let Some(original) = &self.volume_drag else {
            return;
        };
        if commit && self.volume_targets().as_ref() != Some(original) {
            self.cancel_drag();
            return;
        }
        let targets = original.targets.clone();
        let count = targets.len();
        let revision = commit.then(|| self.slider_display.next_revision());
        self.send(Command::SlideVolume {
            live: self.tab == 0,
            targets,
            volume: value.clamp(0, 100) as f32 / 100.,
            commit: revision,
        });
        if commit {
            self.current = value;
            self.preview_sent = None;
            self.volume_drag = None;
            let scope = if self.tab == 0 {
                tr("セッションに固定", "session lock")
            } else {
                tr("ゲームに保存", "saved per game")
            };
            self.notice = tf!(
                "手動音量 {value}% ・ {scope}（選択 {} 件中 {count} 件）",
                "Volume {value}% · {scope} ({count} of {} selected)",
                self.selected.len()
            );
        } else {
            self.preview_sent = Some((Instant::now(), value));
        }
    }

    fn set_slider(&mut self, value: f64) {
        let revision = self.slider_display.request(value);
        self.send(Command::SetGlobalTarget(value, revision));
        self.invalidate();
    }
    fn scroll_drag_at(&mut self, y: i32) {
        if let (Some(bar), Some(offset)) = (self.scrollbar, self.scroll_drag_offset) {
            let top = bar.top_for(y, offset);
            if top != self.top {
                self.top = top;
                self.invalidate();
            }
        }
    }

    fn volume_targets(&self) -> Option<VolumeTargets> {
        if self.tab > 1 || dialogs::active() {
            return None;
        }
        let view = self.view.as_ref()?;
        if !view.armed || (self.tab == 0 && !view.healthy) || !view.settings.level_setup_completed {
            return None;
        }
        let live = self.tab == 0;
        let mut targets: Vec<_> = entries(view, self.tab)
            .into_iter()
            .filter(|row| {
                self.selected.contains(&row.key) && row_eligible(view, live, row, Action::Slider(1))
            })
            .map(|row| (row.key, row.path))
            .collect();
        targets.sort_unstable();
        (!targets.is_empty()).then_some(VolumeTargets {
            tab: self.tab,
            targets,
        })
    }

    fn owned_button(action: Action) -> bool {
        matches!(
            action,
            Action::Undo
                | Action::Measure
                | Action::Unlock
                | Action::DelDir
                | Action::DelIgnore
                | Action::Enable
                | Action::Mute
                | Action::SessionMute(_)
                | Action::Ignore
                | Action::Reference
                | Action::Remove
                | Action::Startup
                | Action::OpenMixer
                | Action::Language(_)
                | Action::Link(_)
                | Action::Tips
                | Action::PreferMixerVolume
                | Action::InitialDuration(_)
                | Action::Bypass
                | Action::Reset(_)
                | Action::AllAudio
                | Action::AutoDirs
                | Action::HideIgnored
                | Action::ShowExcluded
        )
    }

    fn row_press(&self, action: Action) -> Option<RowPress> {
        if dialogs::active() {
            return None;
        }
        let view = self.view.as_ref()?;
        let cfg = &view.settings;
        if let Action::SessionMute(target) = action {
            let s = mute_session(view, self.tab, &self.selected)?;
            return can_mute_session(view, s, target).then(|| RowPress {
                action,
                tab: self.tab,
                identity: PressIdentity::Rows {
                    selected: self.selected.clone(),
                    targets: vec![(s.key.clone(), s.exe_path.clone())],
                    direction: Some(target),
                },
            });
        }
        let setting = match action {
            Action::Startup if view.armed && self.autostart.editable() => {
                Some(SettingPress::Startup(self.autostart))
            }
            Action::Startup => return None,
            Action::Tips => Some(SettingPress::Toggle(cfg.show_tooltips)),
            Action::PreferMixerVolume => {
                Some(SettingPress::Toggle(cfg.prefer_existing_mixer_volume))
            }
            Action::InitialDuration(increase) => {
                let count = cfg.initial_sample_count;
                (step_initial_sample_count(count, increase) != count)
                    .then_some(SettingPress::Request)
            }
            Action::Bypass if view.armed => Some(SettingPress::Toggle(view.bypass)),
            Action::Bypass => return None,
            Action::Reset(_) => Some(SettingPress::Hotkey {
                spec: self.spec.clone(),
                registered: self.key_registered,
            }),
            Action::AllAudio => Some(SettingPress::Toggle(cfg.apply_to_all_audio_apps)),
            Action::AutoDirs => Some(SettingPress::Toggle(cfg.auto_detect_dirs)),
            Action::OpenMixer | Action::Language(_) | Action::Link(_) => {
                Some(SettingPress::Request)
            }
            Action::HideIgnored | Action::ShowExcluded => {
                Some(SettingPress::Toggle(cfg.hide_ignored))
            }
            _ => None,
        };
        if let Some(setting) = setting {
            return Some(RowPress {
                action,
                tab: self.tab,
                identity: PressIdentity::Setting(setting),
            });
        }
        if self.tab == 2 {
            let (index, rules) = match action {
                Action::DelDir => (0, &view.settings.game_dirs),
                Action::DelIgnore => (1, &view.settings.exclude_exes),
                _ => return None,
            };
            let rule = visible_rule_selection(
                self.rule[index].as_deref(),
                &self.displayed_rules[index],
                rules,
            )?;
            return Some(RowPress {
                action,
                tab: self.tab,
                identity: PressIdentity::Rule(rule.to_owned()),
            });
        }
        let mut selected = self.selected.clone();
        selected.sort_unstable();
        let rows = entries(view, self.tab);
        let live = self.tab == 0;
        let eligible = rows.iter().filter(|row| {
            self.selected.contains(&row.key) && row_eligible(view, live, row, action)
        });
        let direction = selection_target_state(view, live, action, eligible.clone());
        let mut targets: Vec<_> = if action == Action::Reference {
            reference_row(eligible, self.focus_row.as_deref())
                .into_iter()
                .map(|row| (row.key.clone(), row.path.clone()))
                .collect()
        } else {
            eligible
                .map(|row| (row.key.clone(), row.path.clone()))
                .collect()
        };
        targets.sort_unstable();
        (!targets.is_empty()).then_some(RowPress {
            action,
            tab: self.tab,
            identity: PressIdentity::Rows {
                selected,
                targets,
                direction,
            },
        })
    }

    fn finish_drag(&mut self, x: i32, y: i32) {
        if let Some(action) = self.row_pressed.as_ref().map(|press| press.action) {
            let captured = unsafe { GetCapture() == self.hwnd };
            let hit = self.hit(x, y).map(|(_, action)| action);
            let current = self.row_press(action);
            let fire = release_row_press(&mut self.row_pressed, captured, hit, current);
            if captured {
                unsafe { ReleaseCapture() };
            }
            if let Some(action) = fire {
                self.action(action);
            }
            return;
        }
        if self.apply_all_pressed {
            let captured = unsafe { GetCapture() == self.hwnd };
            let hit = self.hit(x, y).map(|(_, a)| a);
            let fire = finish_apply_all_press(&mut self.apply_all_pressed, captured, hit);
            if captured {
                unsafe { ReleaseCapture() };
            }
            if fire && !dialogs::active() {
                self.action(Action::All);
            }
            return;
        }
        if self.scroll_drag_offset.is_some() {
            self.scroll_drag_at(y);
            self.scroll_drag_offset = None;
            unsafe { ReleaseCapture() };
            return;
        }
        if self.volume_drag.is_some() && unsafe { GetCapture() != self.hwnd } {
            self.cancel_drag();
            return;
        }
        if let Some((i, r, _)) = self.drag.take() {
            if i == 0 {
                self.set_slider(drag_value(i, r, x));
            } else {
                self.send_volume(drag_value(i, r, x) as i32, true);
            }
            unsafe {
                ReleaseCapture();
            }
            self.invalidate();
        }
    }
    fn prepare_close_dialog(&mut self) {
        // Disabling the owner sends a synchronous WM_CANCELMODE while STATE
        // is borrowed. Clear the interaction before that callback can be skipped.
        self.cancel_drag();
        unsafe {
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
        }
        self.cancel_hotkey_capture();
        self.notice.clear();
    }

    fn cancel_drag(&mut self) {
        let was_pressed =
            self.apply_all_pressed || self.volume_drag.is_some() || self.row_pressed.is_some();
        self.apply_all_pressed = false;
        if self.preview_sent.take().is_some() {
            let revision = self.slider_display.next_revision();
            self.send(Command::CancelVolumeSlide(revision));
        }
        self.volume_drag = None;
        self.row_pressed = None;
        let scroll = self.scroll_drag_offset.take().is_some();
        if self.drag.take().is_some() || scroll || was_pressed {
            self.invalidate();
        }
    }
    fn mouse(&mut self, x: i32, y: i32) {
        if self.scroll_drag_offset.is_some() {
            self.scroll_drag_at(y);
            return;
        }
        if self.drag.is_some() {
            self.drag_at(x);
            return;
        }
        let a = self.hit(x, y).map(|(_, a)| a);
        if a != self.hover.map(|h| h.0) {
            self.hover = a.map(|a| (a, Instant::now()));
            self.tip_visible = false;
            unsafe {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut t);
            }
            self.invalidate();
        }
    }
    fn click(&mut self, x: i32, y: i32) {
        if dialogs::active() {
            return;
        }
        self.notice.clear();
        self.tip_visible = false;
        self.cancel_hotkey_capture();
        if let Some(bar) = self.scrollbar.filter(|bar| inside(&bar.track, x, y)) {
            if bar.max_top > 0 {
                if inside(&bar.thumb, x, y) {
                    self.scroll_drag_offset = Some(y - bar.thumb.top);
                    unsafe { SetCapture(self.hwnd) };
                } else {
                    self.top = if y < bar.thumb.top {
                        self.top.saturating_sub(self.rows)
                    } else {
                        self.top.saturating_add(self.rows).min(bar.max_top)
                    };
                    self.invalidate();
                }
            }
            return;
        }
        self.set_focus(self.hit(x, y).map(|(_, a)| a));
        match self.hit(x, y) {
            Some((r, Action::Slider(i))) => {
                if i == 1 {
                    self.volume_drag = self.volume_targets();
                    if self.volume_drag.is_none() {
                        return;
                    }
                    self.auto_selected = false;
                }
                let value = drag_value(i, r, x);
                self.drag = Some((i, r, value));
                unsafe {
                    SetCapture(self.hwnd);
                    if GetCapture() != self.hwnd {
                        self.cancel_drag();
                        return;
                    }
                }
                if i == 1 {
                    self.send_volume(value as i32, false);
                }
            }
            Some((_, Action::All)) => unsafe {
                SetCapture(self.hwnd);
                self.apply_all_pressed = GetCapture() == self.hwnd;
            },
            Some((_, a)) if Self::owned_button(a) => {
                if let Some(press) = self.row_press(a) {
                    unsafe { SetCapture(self.hwnd) };
                    if unsafe { GetCapture() == self.hwnd } {
                        self.row_pressed = Some(press);
                    }
                }
            }
            Some((_, a)) => self.action(a),
            None => {
                self.selected.clear();
                self.anchor = None;
                self.rule = [None, None];
                self.invalidate();
            }
        }
    }
    fn cancel_hotkey_capture(&mut self) {
        if self.capture.take().is_some() {
            self.invalidate();
        }
    }
    fn register(&mut self) {
        let armed = self.view.as_ref().is_some_and(|v| v.armed);
        unsafe {
            if self.key_registered {
                UnregisterHotKey(self.hwnd, self.key_id);
            }
            self.key_registered = armed
                && shortcut(&self.spec)
                    .is_some_and(|(m, v)| RegisterHotKey(self.hwnd, self.key_id, m, v) != 0);
        }
        self.invalidate();
    }
    fn save_key(&mut self, spec: String) {
        self.capture = None;
        self.notice.clear();
        let armed = self.view.as_ref().is_some_and(|v| v.armed);
        let old_id = self.key_id;
        // Stage on a spare ID so a failed registration leaves the old one intact.
        let new_id = if old_id <= 2 { old_id + 2 } else { old_id - 2 };
        match plan_hotkey_change(
            &self.spec,
            &spec,
            armed,
            self.key_registered,
            |m, v| unsafe { RegisterHotKey(self.hwnd, new_id, m, v) != 0 },
        ) {
            Ok(binding) => {
                if let Some(registered) = binding {
                    if self.key_registered {
                        unsafe { UnregisterHotKey(self.hwnd, old_id) };
                    }
                    self.key_registered = registered;
                    if registered {
                        self.key_id = new_id;
                    }
                }
                self.spec = spec;
                self.send(Command::SetRemeasureHotkey(self.spec.clone()));
            }
            Err(message) => self.notice = message.into(),
        }
        self.invalidate();
    }

    fn tab_focus(&mut self) {
        let mut hits = self.hits.clone();
        hits.sort_by_key(|(r, _)| (r.top / 4, r.left));
        let mut groups = [false; 3];
        let controls: Vec<_> = hits
            .into_iter()
            .map(|(_, a)| a)
            .filter(|a| {
                let i = match a {
                    Action::Row(_) => 0,
                    Action::Rule(i, _) => i + 1,
                    _ => return true,
                };
                !std::mem::replace(&mut groups[i], true)
            })
            .collect();
        let same_group = |a, b| match (a, b) {
            (Action::Row(_), Action::Row(_)) => true,
            (Action::Rule(i, _), Action::Rule(j, _)) => i == j,
            _ => a == b,
        };
        let backwards = pressed(VK_SHIFT);
        let Some(last) = controls.len().checked_sub(1) else {
            return;
        };
        let i = self
            .focus
            .and_then(|f| controls.iter().position(|a| same_group(*a, f)));
        self.set_focus(Some(
            controls[match (i, backwards) {
                (Some(i), false) => (i + 1) % controls.len(),
                (Some(i), true) => (i + last) % controls.len(),
                (None, false) => 0,
                (None, true) => last,
            }],
        ));
        self.invalidate();
    }

    fn painted_rule_start(&self, group: usize) -> Option<usize> {
        self.hits.iter().find_map(|(_, action)| match action {
            Action::Rule(g, i) if *g == group => Some(*i),
            _ => None,
        })
    }

    fn current_painted_rule<'a>(
        &self,
        group: usize,
        index: usize,
        items: &'a [String],
    ) -> Option<&'a String> {
        let offset = index.checked_sub(self.painted_rule_start(group)?)?;
        let painted = self.displayed_rules.get(group)?.get(offset)?;
        items.get(index).filter(|item| *item == painted)
    }

    fn key_arrow(&mut self, vk: u16) {
        let forward = matches!(vk, VK_RIGHT | VK_DOWN | VK_NEXT | VK_END);
        let Some(v) = self.view.as_ref() else {
            return;
        };
        let advance = |i: usize, len: usize, page: usize| match vk {
            VK_HOME => 0,
            VK_END => len.saturating_sub(1),
            VK_PRIOR => i.saturating_sub(page),
            VK_NEXT => i.saturating_add(page).min(len.saturating_sub(1)),
            _ if forward => i.saturating_add(1).min(len.saturating_sub(1)),
            _ => i.saturating_sub(1),
        };
        match self.focus {
            Some(Action::Slider(i)) => {
                let value = match i {
                    0 => self.slider_display.value(v.settings.target_lufs),
                    _ => f64::from(self.current),
                };
                let (lo, hi) = range(i);
                let step = if i == 0 { 0.1 } else { 1.0 };
                let next = match (i, vk) {
                    (1, VK_PRIOR) => (value + 10.).min(hi),
                    (1, VK_NEXT) => (value - 10.).max(lo),
                    _ => slider_key_value(value, lo, hi, step, vk),
                };
                if next == value {
                    return;
                }
                let value = next;
                if i == 0 {
                    self.set_slider(value);
                } else {
                    self.volume_drag = self.volume_targets();
                    if self.volume_drag.is_some() {
                        self.auto_selected = false;
                    }
                    self.send_volume(value as i32, true);
                }
            }
            Some(Action::Tab(i)) => {
                let next = match vk {
                    VK_HOME => 0,
                    VK_END => 2,
                    _ => (i + if forward { 1 } else { 2 }) % 3,
                };
                self.set_focus(Some(Action::Tab(next)));
                self.action(Action::Tab(next));
            }
            Some(Action::Rule(group, i)) => {
                if self.tab != 2 {
                    return;
                }
                let items = if group == 0 {
                    &v.settings.game_dirs
                } else {
                    &v.settings.exclude_exes
                };
                let Some(start) = self.painted_rule_start(group) else {
                    return;
                };
                let painted = &self.displayed_rules[group];
                if items.get(start..start.saturating_add(painted.len())) != Some(painted.as_slice())
                {
                    return;
                }
                let mut visible = self.hits.iter().filter_map(|(_, action)| match action {
                    Action::Rule(g, j) if *g == group && *j < items.len() => Some(*j),
                    _ => None,
                });
                let Some(first) = visible.next() else { return };
                let (last, page) = visible.fold((first, 1), |(_, page), j| (j, page + 1));
                let mut next = advance(i, items.len(), page);
                // A wheel scroll does not change the selected rule. Resume relative
                // movement within the visible rows when its old focus is offscreen.
                if !(first..=last).contains(&i) && !matches!(vk, VK_HOME | VK_END) {
                    next = next.clamp(first, last);
                }
                let i = next;
                self.rule[group] = items.get(i).cloned();
                self.rule_top[group] = self.rule_top[group].clamp(i.saturating_sub(page - 1), i);
                self.focus = Some(Action::Rule(group, i));
            }
            Some(Action::Row(_)) => {
                let data = entries(v, self.tab);
                let Some(i) = self
                    .focus_row
                    .as_deref()
                    .and_then(|key| data.iter().position(|r| r.key == key))
                else {
                    return;
                };
                let from = i;
                let i = advance(from, data.len(), self.rows);
                let Some(row) = data.get(i) else {
                    return;
                };
                self.top = self
                    .top
                    .clamp(i.saturating_sub(self.rows.saturating_sub(1)), i);
                self.focus = Some(Action::Row(i));
                self.focus_row = Some(row.key.clone());
                if pressed(VK_SHIFT) {
                    let (j, span) = arrow_range(
                        from,
                        i,
                        data.iter()
                            .position(|r| Some(&r.key) == self.anchor.as_ref()),
                    );
                    self.anchor = Some(data[j].key.clone());
                    self.selected = data[span].iter().map(|r| r.key.clone()).collect();
                    self.auto_selected = false;
                    self.current = keyboard_selection_volume(&data, &self.selected, row, self.tab);
                } else if !pressed(VK_CONTROL) {
                    self.anchor = Some(row.key.clone());
                    self.selected = vec![row.key.clone()];
                    self.auto_selected = false;
                    self.current = keyboard_selection_volume(&data, &self.selected, row, self.tab);
                }
            }
            _ => return,
        }
        self.invalidate();
    }

    fn keyboard_help(&self) -> String {
        use Action::*;
        let detail = self
            .view
            .as_ref()
            .and_then(|v| {
                let a = self.visible_focus()?;
                let cfg = &v.settings;
                let on = |b| {
                    if b {
                        tr("オン", "On")
                    } else {
                        tr("オフ", "Off")
                    }
                };
                Some(match a {
                    Row(i) => {
                        let rows = entries(v, self.tab);
                        let row = &rows[rendered_row(&self.displayed_rows, &rows, i)?];
                        let headers: &[&str] = if self.tab == 0 {
                            &[
                                tr("アプリ名", "App"),
                                tr("状態", "Status"),
                                tr("現在音量", "Current"),
                                tr("記憶音量", "Saved"),
                                tr("計測 LUFS", "LUFS"),
                                tr("調整理由", "Reason"),
                                tr("出力デバイス", "Output device"),
                            ]
                        } else {
                            &[
                                tr("ゲーム名", "Game"),
                                tr("有効", "On"),
                                tr("記憶音量", "Saved"),
                                tr("計測 LUFS", "LUFS"),
                                tr("状態", "Status"),
                                tr("調整理由", "Reason"),
                                tr("非アクティブ消音", "Auto-mute"),
                                tr("最終検出", "Last seen"),
                            ]
                        };
                        std::iter::once(selection_help(
                            self.selected.len(),
                            Some(self.selected.contains(&row.key)),
                        ))
                        .chain(
                            headers
                                .iter()
                                .zip(&row.cells)
                                .map(|(label, value)| format!("{label}：{value}")),
                        )
                        .chain(std::iter::once(tf!(
                            "実行ファイル：{}",
                            "Executable: {}",
                            local_target_path(&row.path)
                        )))
                        .collect::<Vec<_>>()
                        .join("\n")
                    }
                    Enable | Mute => {
                        let live = self.tab == 0;
                        let rows = entries(v, self.tab);
                        let selected = rows.iter().filter(|row| self.selected.contains(&row.key));
                        let (count, total) = selection_eligibility(v, live, a, selected.clone());
                        let label = match (a, selection_target_state(v, live, a, selected)) {
                            (Enable, Some(true)) => {
                                tr("音量管理を有効にする", "Enable volume control")
                            }
                            (Enable, Some(false)) => {
                                tr("音量管理を無効にする", "Disable volume control")
                            }
                            (Mute, Some(true)) => {
                                tr("非アクティブ消音を ON にする", "Turn on background muting")
                            }
                            (Mute, Some(false)) => tr(
                                "非アクティブ消音を OFF にする",
                                "Turn off background muting",
                            ),
                            _ => tr("操作できる項目がありません", "No actions available"),
                        };
                        tf!(
                            "{label}（{total} 件選択中、{count} 件が対象）",
                            "{label} ({count} eligible out of {total} selected)"
                        )
                    }
                    Rule(group, i) => self
                        .current_painted_rule(
                            group,
                            i,
                            if group == 0 {
                                &cfg.game_dirs
                            } else {
                                &cfg.exclude_exes
                            },
                        )?
                        .clone(),
                    Slider(0) => tf!(
                        "目標音量：{:.1} LUFS",
                        "Target: {:.1} LUFS",
                        self.slider_display.value(cfg.target_lufs)
                    ),
                    Slider(_) => tf!(
                        "手動音量：{}%\n{}\n矢印で1%、PageUp / PageDown で10%ずつ調整します。",
                        "Volume: {}%\n{}\nUse arrows for 1% steps or Page Up / Page Down for 10%.",
                        self.current,
                        tip(a, self.tab == 0)
                    ),
                    Bind(_) => hotkey_help(&self.spec, v.armed, self.key_registered),
                    Tips => tf!("ヒント表示：{}", "Tooltips: {}", on(cfg.show_tooltips)),
                    Startup => self
                        .autostart
                        .unavailable_label()
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            tf!(
                                "Windows 起動時に自動起動：{}",
                                "Start with Windows: {}",
                                on(self.autostart.checked())
                            )
                        }),
                    PreferMixerVolume => tf!(
                        "ミキサー設定を優先：{}",
                        "Prefer mixer levels: {}",
                        on(cfg.prefer_existing_mixer_volume)
                    ),
                    InitialDuration(increase) => tf!(
                        "計測の有音時間：{}。{}",
                        "Audible time: {}. {}",
                        initial_duration_text(cfg.initial_sample_count),
                        if increase {
                            tr("延ばす", "Increase")
                        } else {
                            tr("短くする", "Decrease")
                        }
                    ),
                    HideIgnored => tf!(
                        "除外を非表示：{}",
                        "Hide excluded: {}",
                        on(cfg.hide_ignored)
                    ),
                    AllAudio => tf!(
                        "{}：{}",
                        "{}: {}",
                        scope_label(),
                        on(cfg.apply_to_all_audio_apps)
                    ),
                    AutoDirs => tf!(
                        "対象フォルダの自動検出：{}",
                        "Auto-detect game folders: {}",
                        on(cfg.auto_detect_dirs)
                    ),
                    Bypass => tf!("バイパス：{}", "Bypass: {}", on(v.bypass)),
                    Tab(i) => [
                        tr("起動中の音声アプリ", "Audio apps"),
                        tr("記憶済みゲーム一覧", "Saved games"),
                        tr("対象フォルダ・除外設定", "Folders & exclusions"),
                    ]
                    .get(i)?
                    .to_string(),
                    DelDir => {
                        removal_help(tr("対象フォルダ", "game folder"), self.rule[0].as_deref())
                    }
                    DelIgnore => {
                        removal_help(tr("除外ルール", "exclusion"), self.rule[1].as_deref())
                    }
                    _ => tip(a, self.tab == 0).into(),
                })
            })
            .filter(|s| !s.is_empty());
        let help = tr(
            "Tab / Shift+Tab：移動\n矢印：タブ・一覧・スライダーを操作\nEnter / Space：実行・選択\nShift+F10：ゲーム一覧のメニュー",
            "Tab / Shift+Tab: Move focus\nArrows: Navigate tabs and lists or adjust sliders\nEnter / Space: Activate or select\nShift+F10: Open the game menu",
        );
        let mut help = detail.map_or_else(|| help.to_string(), |d| format!("{d}\n\n{help}"));
        if let Some(error) = self.view.as_ref().and_then(|v| v.save_error.as_deref()) {
            help.push_str(tr(
                "\n\n設定を保存できません：",
                "\n\nCould not save settings: ",
            ));
            help.push_str(error);
            if !self.notice.is_empty() {
                help.push_str(tr("\n\n現在の通知：", "\n\nNotification: "));
                help.push_str(&self.notice);
            }
        }
        if let Some(recovery) = &self.recovery_notice {
            help.push_str(tr("\n\n更新からの復旧：", "\n\nUpdate recovery: "));
            help.push_str(recovery);
        }
        help
    }

    fn pointer_drag_active(&self) -> bool {
        self.drag.is_some()
            || self.scroll_drag_offset.is_some()
            || self.row_pressed.is_some()
            || self.volume_drag.is_some()
            || self.apply_all_pressed
    }

    fn key(&mut self, vk: u32, help: &mut Option<String>) {
        // Do not act on the pre-drag value or move selection while the pointer
        // owns the preview. Escape restores the uncommitted slider value.
        if self.pointer_drag_active() {
            if vk == u32::from(VK_ESCAPE) {
                self.cancel_drag();
                unsafe {
                    if GetCapture() == self.hwnd {
                        ReleaseCapture();
                    }
                }
            }
            return;
        }
        if dialogs::active() {
            return;
        }
        if self.capture.is_some() {
            if vk == u32::from(VK_TAB)
                && !pressed(VK_CONTROL)
                && !pressed(VK_MENU)
                && !pressed(VK_LWIN)
                && !pressed(VK_RWIN)
            {
                self.capture = None;
                self.tab_focus();
            } else if let Some(spec) = hotkey_name(vk) {
                if spec.is_empty() || shortcut(&spec).is_some() {
                    self.save_key(spec);
                } else {
                    self.notice = invalid_hotkey_hint(&spec).into();
                    self.invalidate();
                }
            }
            return;
        }
        match vk as u16 {
            VK_APPS => {
                self.context(-1);
                return;
            }
            VK_F10 if pressed(VK_SHIFT) => {
                self.context(-1);
                return;
            }
            VK_F1 => {
                *help = Some(self.keyboard_help());
                return;
            }
            VK_TAB => {
                self.tab_focus();
                return;
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT => {
                self.key_arrow(vk as u16);
                return;
            }
            VK_SPACE | VK_RETURN => {
                if let Some(a) = self
                    .visible_focus()
                    .filter(|a| self.hits.iter().any(|(_, b)| a == b))
                    && keyboard_activation_allowed(a, self.apply_all_pressed)
                    && !self
                        .row_pressed
                        .as_ref()
                        .is_some_and(|press| press.action == a)
                {
                    self.action(a);
                }
                return;
            }
            _ => {}
        }
        if vk == 65
            && pressed(VK_CONTROL)
            && !pressed(VK_SHIFT)
            && !pressed(VK_MENU)
            && !pressed(VK_LWIN)
            && !pressed(VK_RWIN)
        {
            self.select_all_rows();
        } else if vk == u32::from(VK_DELETE) {
            if !pressed(VK_CONTROL)
                && !pressed(VK_MENU)
                && delete_shortcut(
                    self.tab,
                    self.visible_focus(),
                    self.focus_row.as_deref(),
                    &self.selected,
                )
            {
                self.action(Action::Remove);
            }
        } else if vk == 27 {
            self.selected.clear();
            self.anchor = None;
            self.rule = [None, None];
            self.invalidate();
        }
    }
    fn select_all_rows(&mut self) {
        if dialogs::active() || self.pointer_drag_active() {
            return;
        }
        let Some(v) = &self.view else { return };
        let Some((selected, volume)) =
            all_rows_selection(v, self.tab, self.focus_row.as_deref().unwrap_or(""))
        else {
            return;
        };
        self.selected = selected;
        self.auto_selected = false;
        if let Some(volume) = volume {
            self.current = volume;
        }
        self.invalidate();
    }
    fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }
    fn startup(&mut self, on: bool) -> bool {
        self.startup_from(on, self.autostart)
    }
    fn startup_from(&mut self, on: bool, previous: startup::Status) -> bool {
        self.autostart = startup::status();
        if !self.view.as_ref().is_some_and(|v| v.armed) {
            return true;
        }
        if previous != self.autostart || !self.autostart.editable() {
            self.notice = self
                .autostart
                .unavailable_label()
                .unwrap_or(tr(
                    "自動起動の登録状態が変わりました。",
                    "Windows startup settings have changed.",
                ))
                .into();
            self.invalidate();
            return false;
        }
        if self.autostart.checked() == on {
            return true;
        }
        self.invalidate();
        match startup::set_enabled(on, true) {
            Ok(b) => {
                self.autostart = if b {
                    startup::Status::ThisInstallation
                } else {
                    startup::Status::Off
                };
                true
            }
            Err(e) => {
                self.notice = e;
                false
            }
        }
    }
    fn confirm_exclusion_scope(&self, paths: &[String], change: ExclusionChange) -> bool {
        let Some(v) = self.view.as_ref() else {
            return false;
        };
        let affected = other_exclusion_paths(v, paths, change);
        if affected.is_empty() {
            return true;
        }
        let change = if change != ExclusionChange::AddName {
            tr("除外ルールを解除します", "remove the exclusion for")
        } else {
            tr("除外します", "exclude")
        };
        let question = tf!(
            "同じ実行ファイル名のため、選択していない以下のパスも{change}。\n\n{}\n\n続けますか？",
            "This will also {change} the following unselected paths because they share the same executable name.\n\n{}\n\nContinue?",
            affected.join("\n")
        );
        unsafe {
            MessageBoxW(
                self.hwnd,
                wide(&question).as_ptr(),
                wide(tr("実行ファイル名による除外", "Exclusions by file name")).as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDYES
        }
    }

    fn action(&mut self, a: Action) {
        use Action::*;
        if a == Exit {
            self.interactive_exit = !self.suppress_exit_warning
                && (self.ready || !crate::update_install::is_validated_restart());
            unsafe { PostQuitMessage(0) }
            return;
        }
        if a == Hide {
            self.cancel_hotkey_capture();
            if !self.tray {
                self.tray_icon(true);
            }
            unsafe {
                if self.tray {
                    ShowWindow(self.hwnd, SW_HIDE);
                } else {
                    self.notice = tr("通知領域に登録できないため、最小化して動作を続けます。タスクバーから設定を開けます。", "Could not add the tray icon. Open settings from the taskbar.").into();
                    self.invalidate();
                    ShowWindow(self.hwnd, SW_MINIMIZE);
                }
            }
            return;
        }
        let Some(v) = self.view.as_ref() else { return };
        let cfg = &v.settings;
        match a {
            Startup => {
                if self.startup(!self.autostart.checked())
                    && std::mem::take(&mut self.offer_startup_default)
                {
                    self.send(Command::SaveStartupChoice);
                }
            }
            OpenMixer => OPEN_MIXER.set(Some(self.hwnd)),
            Link(link) => OPEN_LINK.set(Some((self.hwnd, link))),
            Language(pref) => {
                crate::i18n::apply(pref);
                self.notice.clear();
                self.tip_visible = false;
                self.painted_rows_cache = [None, None];
                if let Some(view) = &mut self.view {
                    view.settings.language = pref;
                }
                self.send(Command::SetLanguage(pref));
                if self.tray {
                    let mut icon = self.tray_data();
                    icon.uFlags = NIF_TIP;
                    unsafe {
                        Shell_NotifyIconW(NIM_MODIFY, &icon);
                    }
                }
                self.invalidate();
            }
            Tips => self.send(Command::ToggleTooltips),
            PreferMixerVolume => self.send(Command::TogglePreferMixerVolume),
            InitialDuration(increase) => self.send(Command::StepInitialSampleCount(increase)),
            Check => update::check_async(),
            Install => {
                if !self.ready || UPDATE_MODAL.with(Cell::get) || REMOVAL_MODAL.with(Cell::get) {
                    return;
                }
                let Some(offer) = update::offer() else { return };
                UPDATE_CONFIRM.with(|pending| {
                    let mut pending = pending.borrow_mut();
                    if pending.is_none() {
                        *pending = Some(UpdateConfirm {
                            owner: self.hwnd,
                            offer,
                        });
                    }
                });
            }
            Sample => dialogs::level_setup(
                self.hwnd,
                cfg.target_lufs,
                v.armed && !cfg.level_setup_completed,
            ),
            Guide => {
                dialogs::tutorial(self.hwnd, if self.key_registered { &self.spec } else { "" })
            }
            Tab(i) => {
                if i == self.tab {
                    return;
                }
                // UI Automation can switch tabs while the mouse owns the old page.
                // Leave the target slider and other common controls alone.
                if self.drag.is_some_and(|(id, _, _)| id == 1)
                    || self.scroll_drag_offset.is_some()
                    || self.row_pressed.is_some()
                    || self.volume_drag.is_some()
                {
                    self.cancel_drag();
                    unsafe {
                        if GetCapture() == self.hwnd {
                            ReleaseCapture();
                        }
                    }
                }
                self.hits.clear();
                self.displayed_rows.clear();
                self.displayed_rules.iter_mut().for_each(Vec::clear);
                self.tab = i;
                self.selected.clear();
                self.auto_selected = false;
                self.top = 0;
                self.anchor = None;
                let focus = tab_focus_after_switch(self.focus, i);
                if focus != self.focus {
                    self.set_focus(focus);
                }
                self.current = manual_default(i);
            }
            Bind(i) => {
                self.capture = Some(i);
                self.invalidate();
            }
            Reset(_) => self.save_key("Ctrl+Alt+F11".into()),
            JumpToLive => {
                self.set_focus(Some(Tab(0)));
                self.action(Tab(0));
            }
            ShowExcluded => self.send(Command::SetHideIgnored(false)),
            HideIgnored => self.send(Command::ToggleHideIgnored),
            AddDir => dialogs::pick_folder(self.hwnd),
            AddIgnore => dialogs::pick_exe(self.hwnd),
            DelDir => {
                if let Some(s) = visible_rule_selection(
                    self.rule[0].as_deref(),
                    &self.displayed_rules[0],
                    &cfg.game_dirs,
                ) {
                    self.send(Command::RemoveDir(s.to_owned()));
                    self.rule[0] = None;
                }
            }
            DelIgnore => {
                if let Some(s) = visible_rule_selection(
                    self.rule[1].as_deref(),
                    &self.displayed_rules[1],
                    &cfg.exclude_exes,
                )
                .map(str::to_owned)
                    && self.confirm_exclusion_scope(
                        std::slice::from_ref(&s),
                        ExclusionChange::RemoveRule,
                    )
                {
                    self.send(Command::RemoveIgnore(s));
                    self.rule[1] = None;
                }
            }
            AllAudio => self.send(Command::SetAudioScope(!cfg.apply_to_all_audio_apps)),
            AutoDirs => self.send(Command::ToggleAutoDetect),
            Rule(i, j) => {
                if let Some(item) = self.current_painted_rule(
                    i,
                    j,
                    if i == 0 {
                        &cfg.game_dirs
                    } else {
                        &cfg.exclude_exes
                    },
                ) {
                    self.rule[i] = Some(item.clone());
                }
            }
            Prev => self.top = self.top.saturating_sub(1),
            Next => self.top = self.top.saturating_add(1),
            Row(i) => {
                let data = entries(v, self.tab);
                if let Some(i) = rendered_row(&self.displayed_rows, &data, i) {
                    let row = &data[i];
                    self.auto_selected = false;
                    if pressed(VK_SHIFT)
                        && let Some(j) = data
                            .iter()
                            .position(|r| Some(&r.key) == self.anchor.as_ref())
                    {
                        self.selected = data[i.min(j)..=i.max(j)]
                            .iter()
                            .map(|r| r.key.clone())
                            .collect();
                    } else {
                        self.anchor = Some(row.key.clone());
                        if !pressed(VK_CONTROL) {
                            self.selected.clear();
                        }
                        if self.selected.contains(&row.key) {
                            self.selected.retain(|k| k != &row.key)
                        } else {
                            self.selected.push(row.key.clone());
                        }
                    }
                    self.current = selected_volume(&data, &self.selected, &row.key)
                        .unwrap_or_else(|| manual_default(self.tab));
                    if !self.selected.contains(&row.key) {
                        self.anchor = self.selected.last().cloned();
                    }
                }
            }
            _ if !v.armed => return,
            SessionMute(target) => {
                if let Some(s) = mute_session(v, self.tab, &self.selected)
                    && can_mute_session(v, s, target)
                {
                    self.send(Command::SetSessionMute(s.key.clone(), target));
                }
            }
            Bypass => self.send(Command::ToggleBypass),
            All => {
                if self.ready
                    && v.activated
                    && !UPDATE_MODAL.with(Cell::get)
                    && !REMOVAL_MODAL.with(Cell::get)
                    && !ROW_MENU_MODAL.with(Cell::get)
                {
                    APPLY_ALL.set(Some(self.hwnd));
                }
            }
            Remove if self.tab == 1 => {
                if UPDATE_MODAL.with(Cell::get) || REMOVAL_MODAL.with(Cell::get) {
                    return;
                }
                let data = entries(v, self.tab);
                let rows = remembered_removals(&data, &self.selected);
                if rows.is_empty() {
                    return;
                }
                REMOVAL.with(|pending| {
                    pending.borrow_mut().get_or_insert_with(|| Removal {
                        owner: self.hwnd,
                        paths: rows.iter().map(|row| row.path.clone()).collect(),
                        question: removal_question(&rows),
                    });
                });
            }
            _ => {
                let mut seen = std::collections::HashSet::new();
                let data = entries(v, self.tab);
                let live = self.tab == 0;
                if matches!(a, Measure | Undo | Reference) {
                    let selected = data
                        .iter()
                        .filter(|r| self.selected.contains(&r.key) && row_eligible(v, live, r, a));
                    if a == Reference {
                        if let Some(row) = reference_row(selected, self.focus_row.as_deref())
                            && let Some(command) = selected_row_command(v, live, row, a)
                        {
                            if !live
                                && cfg
                                    .games
                                    .get(&row.path)
                                    .is_some_and(|game| game.measured_lufs.is_none())
                            {
                                self.notice = tr(
                                    "先にゲーム音を計測してください",
                                    "Measure game audio first",
                                )
                                .into();
                            } else {
                                self.send(command);
                            }
                        }
                    } else {
                        for row in selected {
                            if let Some(command) = selected_row_command(v, live, row, a) {
                                self.send(command);
                            }
                        }
                    }
                    self.invalidate();
                    return;
                }
                let selected = data
                    .iter()
                    .filter(|r| self.selected.contains(&r.key) && row_eligible(v, live, r, a));
                let enable = a == Enable
                    && selection_target_state(v, live, a, selected.clone()) == Some(true);
                let mute =
                    a == Mute && selection_target_state(v, live, a, selected.clone()) == Some(true);
                if (a == Ignore || (a == Enable && enable))
                    && !self.confirm_exclusion_scope(
                        &selected.clone().map(|r| r.path.clone()).collect::<Vec<_>>(),
                        if a == Enable {
                            ExclusionChange::ReAdd
                        } else {
                            ExclusionChange::AddName
                        },
                    )
                {
                    return;
                }
                for row in selected.filter(|r| seen.insert(r.path.clone())) {
                    let p = row.path.clone();
                    self.send(match a {
                        Enable => Command::SetEnabled(p, enable),
                        Mute => Command::SetMuteWhenInactive(p, mute),
                        Ignore => Command::AddIgnore(p),
                        Unlock => Command::Unlock(p),
                        _ => return,
                    });
                }
            }
        }
        self.invalidate();
    }
    fn context(&mut self, lp: isize) {
        if ROW_MENU_MODAL.with(Cell::get) || self.pointer_drag_active() {
            return;
        }
        if dialogs::active() {
            return;
        }
        unsafe {
            let mut p = POINT {
                x: lp as i16 as i32,
                y: (lp >> 16) as i16 as i32,
            };
            let pt = if lp == -1 {
                let Some((r, _)) = self
                    .hits
                    .iter()
                    .find(|(_, a)| Some(*a) == self.visible_focus())
                else {
                    return;
                };
                p = POINT {
                    x: r.left + 1,
                    y: r.top + 1,
                };
                let mut screen = p;
                ClientToScreen(self.hwnd, &mut screen);
                screen
            } else {
                let screen = p;
                ScreenToClient(self.hwnd, &mut p);
                screen
            };
            let Some((_, a @ Action::Row(i))) = self.hit(p.x, p.y) else {
                return;
            };
            let Some(v) = self.view.as_ref().filter(|v| v.armed) else {
                return;
            };
            let rows = entries(v, self.tab);
            let Some((index, capture_cancelled)) =
                accept_row_context(&self.displayed_rows, &rows, i, &mut self.capture)
            else {
                return;
            };
            if capture_cancelled {
                self.invalidate();
            }
            self.set_focus(Some(a));
            self.auto_selected = false;
            if !self.selected.contains(&rows[index].key) {
                self.selected.clear();
                self.anchor = None;
                self.action(a);
            }
            self.invalidate();
            let Some(v) = self.view.as_ref() else { return };
            let request = RowMenu {
                owner: self.hwnd,
                point: pt,
                tab: self.tab,
                selected: self.selected.clone(),
                items: Self::row_menu_items(v, self.tab, &self.selected),
            };
            ROW_MENU.with(|pending| *pending.borrow_mut() = Some(request));
        }
    }

    fn row_menu_items(
        v: &View,
        tab: usize,
        selected_keys: &[String],
    ) -> Vec<(String, Action, Vec<String>)> {
        let rows = entries(v, tab);
        use Action::*;
        let selected = rows.iter().filter(|row| {
            selected_keys.contains(&row.key) && row.actionable && !row.path.is_empty()
        });

        let enable_label =
            if selection_target_state(v, tab == 0, Enable, selected.clone()) == Some(true) {
                tr("有効にする", "Enable")
            } else {
                tr("無効にする", "Disable")
            };
        let live = tab == 0;
        let mute_rows = selected.clone().filter(|r| row_eligible(v, live, r, Mute));
        let mute_label = if selection_target_state(v, live, Mute, mute_rows) == Some(true) {
            tr("非アクティブ消音を ON にする", "Turn on background muting")
        } else {
            tr(
                "非アクティブ消音を OFF にする",
                "Turn off background muting",
            )
        };
        let items: &[(&str, Action)] = if tab == 0 {
            &[
                (tr("再計測", "Remeasure"), Measure),
                (tr("対象に追加", "Add app"), Enable),
                (tr("除外", "Exclude"), Ignore),
                (reference_label(), Reference),
                (mute_label, Mute),
            ]
        } else {
            &[
                (enable_label, Enable),
                (tr("再計測", "Remeasure"), Measure),
                (tr("固定解除", "Unlock"), Unlock),
                (reference_label(), Reference),
                (mute_label, Mute),
                (tr("削除", "Delete"), Remove),
            ]
        };
        let selected = rows
            .iter()
            .filter(|r| selected_keys.contains(&r.key) && r.actionable);
        items
            .iter()
            .map(|(label, action)| {
                let keys: Vec<_> = selected
                    .clone()
                    .filter(|row| row_eligible(v, live, row, *action))
                    .map(|row| row.key.clone())
                    .collect();
                (
                    partial_label(label, keys.len(), selected.clone().count()),
                    *action,
                    keys,
                )
            })
            .collect()
    }
    fn tray_data(&self) -> NOTIFYICONDATAW {
        let mut icon = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY_MSG,
            hIcon: crate::branding::app_icon(16),
            ..Default::default()
        };
        let title = wide(tr(
            "SoundKeeper · 設定を開く",
            "SoundKeeper · Open settings",
        ));
        icon.szTip[..title.len()].copy_from_slice(&title);
        icon
    }

    fn tray_icon(&mut self, add: bool) {
        unsafe {
            let icon = self.tray_data();
            self.tray =
                Shell_NotifyIconW(if add { NIM_ADD } else { NIM_DELETE }, &icon) != 0 && add;
            if add && !self.tray {
                self.show();
            }
        }
    }
    fn menu(&mut self) {
        let foreground = foreground_pid();
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                self.show();
                return;
            }
            AppendMenuW(
                menu,
                MF_STRING,
                1,
                wide(tr("設定を開く", "Open settings")).as_ptr(),
            );
            if let Some(v) = self.view.as_ref().filter(|v| v.armed) {
                for (id, on, label) in [
                    (3, v.bypass, tr("バイパス（一時停止）", "Bypass (pause)")),
                    (
                        7,
                        false,
                        tr("アクティブゲームを再計測", "Remeasure active game"),
                    ),
                    (
                        8,
                        false,
                        tr(
                            "起動中の対象ゲームをすべて再計測",
                            "Remeasure all running games under control",
                        ),
                    ),
                ] {
                    AppendMenuW(
                        menu,
                        if on { MF_CHECKED } else { MF_STRING },
                        id,
                        wide(label).as_ptr(),
                    );
                }
            }
            let status = startup::status();
            self.autostart = status;
            AppendMenuW(
                menu,
                (if status.checked() {
                    MF_CHECKED
                } else {
                    MF_STRING
                }) | if status.editable() && self.view.as_ref().is_some_and(|v| v.armed) {
                    0
                } else {
                    MF_GRAYED
                },
                5,
                wide(
                    status
                        .unavailable_label()
                        .unwrap_or(tr("Windows 起動時に自動起動", "Start with Windows")),
                )
                .as_ptr(),
            );
            let snapshot = update::status();
            let menu_action = update_action(&snapshot);
            let label = match snapshot {
                update::Status::Store => update::store_label().into(),
                update::Status::Available(v) => tf!("アップデート (v{v} あり)", "Update to v{v}"),
                _ => tr("アップデートを確認", "Check for updates").to_string(),
            };
            AppendMenuW(
                menu,
                if update::is_packaged_msix() {
                    MF_GRAYED
                } else {
                    MF_STRING
                },
                6,
                wide(&label).as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, 4, wide(tr("終了", "Exit")).as_ptr());
            let mut p = POINT::default();
            GetCursorPos(&mut p);
            SetForegroundWindow(self.hwnd);
            let id = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                p.x,
                p.y,
                0,
                self.hwnd,
                null(),
            );
            DestroyMenu(menu);
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            match id {
                1 => self.show_interactive(),
                3 => self.action(Action::Bypass),
                4 => self.action(Action::Exit),
                5 => self.action(Action::Startup),
                6 => self.action(menu_action),
                7 => self.send(Command::RemeasureForeground(foreground)),
                8 => self.send(Command::RemeasureAll),
                _ => {}
            }
        }
    }
    fn tick(&mut self) {
        if let Some(message) = update::take_recovery_notice() {
            if unsafe { IsWindowVisible(self.hwnd) == 0 || IsIconic(self.hwnd) != 0 } {
                let mut icon = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.hwnd,
                    uID: 1,
                    uFlags: NIF_INFO,
                    dwInfoFlags: NIIF_WARNING,
                    ..Default::default()
                };
                for (dst, src) in icon
                    .szInfoTitle
                    .iter_mut()
                    .take(63)
                    .zip(TITLE.encode_utf16())
                {
                    *dst = src;
                }
                for (dst, src) in icon.szInfo.iter_mut().take(255).zip(message.encode_utf16()) {
                    *dst = src;
                }
                unsafe {
                    Shell_NotifyIconW(NIM_MODIFY, &icon);
                }
            }
            self.recovery_notice = Some(message);
            self.invalidate();
        }
        let Ok(next) = newest_view(&self.rx, self.initial_view.take()) else {
            unsafe { PostQuitMessage(1) };
            return;
        };

        if let Some(v) = next {
            if let Some((id, pid, message)) = &v.foreground_feedback
                && self
                    .foreground_feedback
                    .as_ref()
                    .is_none_or(|(old, _, _, _)| old != id)
            {
                self.foreground_feedback = Some((*id, *pid, message.clone(), Instant::now()));
            } else if v.foreground_feedback.is_none() {
                self.foreground_feedback = None;
            }
            let register = self.view.as_ref().is_none_or(|old| old.armed != v.armed);
            if self.view.as_ref().is_none_or(|old| old.status != v.status) && !v.status.is_empty() {
                self.notice = message(&v.status).into();
            }
            if register {
                self.spec = v.settings.remeasure_hotkey.clone();
            }
            if !self.ready && v.healthy {
                crate::update_install::mark_ready();
                self.ready = true;
            }
            self.painted_rows_cache = [None, None];
            if !self.selected.is_empty() || self.focus_row.is_some() {
                let rows = entries(&v, self.tab);
                let keys: std::collections::HashSet<_> =
                    rows.iter().map(|r| r.key.as_str()).collect();
                let count = self.selected.len();
                self.selected.retain(|k| keys.contains(k.as_str()));
                // 直前のドラッグや連続キー操作より古い通知で表示を巻き戻さない。
                if count == 1
                    && self.selected.len() == 1
                    && self.volume_drag.is_none()
                    && v.slider_revision >= self.slider_display.revision
                    && let Some(row) = rows
                        .iter()
                        .find(|r| r.key == self.selected[0] && r.actionable)
                {
                    self.current = row.volume;
                }
                if self.selected.len() != count {
                    self.current = selected_volume(
                        &rows,
                        &self.selected,
                        self.focus_row.as_deref().unwrap_or(""),
                    )
                    .unwrap_or_else(|| manual_default(self.tab));
                    if self.drag.is_some_and(|(id, _, _)| id == 1) {
                        self.cancel_drag();
                        unsafe {
                            if GetCapture() == self.hwnd {
                                ReleaseCapture();
                            }
                        }
                    }
                }
                if self
                    .anchor
                    .as_ref()
                    .is_none_or(|key| !self.selected.contains(key))
                {
                    self.anchor = self.selected.last().cloned();
                }
                if self
                    .focus_row
                    .as_ref()
                    .is_some_and(|key| !keys.contains(key.as_str()))
                {
                    self.set_focus(Some(Action::Tab(self.tab)));
                }
                if self.tab < 2 {
                    self.painted_rows_cache[self.tab] = Some(rows);
                }
            }
            self.slider_display.acknowledge(v.slider_revision);
            self.view = Some(v);
            if register {
                self.register();
            }
            self.invalidate();
        }
        if update::take_exit_request() {
            self.suppress_exit_warning = true;
            self.action(Action::Exit);
            return;
        }
        if let Some((1, _, value)) = self.drag {
            if self.volume_drag != self.volume_targets() {
                self.cancel_drag();
                unsafe {
                    if GetCapture() == self.hwnd {
                        ReleaseCapture();
                    }
                }
            } else {
                self.send_volume(value as i32, false);
            }
        }
        let text = update_state().0;
        if self.update_text != text {
            if !self.update_text.is_empty() {
                self.notice.clear();
            }
            self.update_text = text;
            self.invalidate();
        }
        if !self.tip_visible
            && self
                .hover
                .is_some_and(|(_, at)| at.elapsed() >= Duration::from_millis(480))
        {
            self.tip_visible = true;
            self.invalidate();
        }
        if let Some(index) = dialogs::tutorial_tab()
            && self.tab != index
        {
            self.action(Action::Tab(index));
        }
        if let Some(event) = dialogs::poll() {
            use dialogs::DialogResult::*;
            match event {
                AudioScope(choice) => {
                    if let Some(all) = choice {
                        self.send(Command::SetAudioScope(all));
                    }
                    if let Some(next) = self.view.as_ref().and_then(after_scope) {
                        self.open_setup(next);
                    }
                }
                Level(n) => {
                    if let Some(n) = n {
                        self.set_slider(n);
                        self.send(Command::CompleteLevelSetup);
                    }
                    if self
                        .view
                        .as_ref()
                        .is_some_and(|v| !v.settings.tutorial_completed)
                    {
                        self.action(Action::Guide);
                    }
                }
                Tutorial => {
                    self.send(Command::CompleteTutorial);
                }
                Close { exit, autostart } => {
                    let choice = close_startup_choice(
                        autostart,
                        self.view.as_ref().is_some_and(|v| v.armed),
                    );
                    let has_choice = choice.is_some();
                    let applied =
                        choice.is_none_or(|(previous, on)| self.startup_from(on, previous));
                    if !applied {
                        unsafe {
                            MessageBoxW(
                                self.hwnd,
                                wide(&self.notice).as_ptr(),
                                wide(tr("Windows 自動起動", "Windows startup")).as_ptr(),
                                MB_OK | MB_ICONWARNING,
                            );
                        }
                    }
                    if applied && has_choice && std::mem::take(&mut self.offer_startup_default) {
                        self.send(Command::SaveStartupChoice);
                    }
                    self.action(if exit { Action::Exit } else { Action::Hide });
                }
                Folder(p) => self.send(Command::AddDir(p)),
                Exe(p) => {
                    if self
                        .confirm_exclusion_scope(std::slice::from_ref(&p), ExclusionChange::AddName)
                    {
                        self.send(Command::AddIgnore(p));
                    }
                }
            }
            self.invalidate();
        }
        if self.first
            && self.ready
            && !dialogs::active()
            && let Some(v) = self.view.as_ref()
            && let Some(next) = interactive_setup(self.background, v, unsafe {
                IsWindowVisible(self.hwnd) != 0 && IsIconic(self.hwnd) == 0
            })
        {
            self.first = false;
            self.open_setup(next);
        }
        if unsafe { IsWindowVisible(self.hwnd) != 0 && IsIconic(self.hwnd) == 0 } {
            self.select_recent_audio(false);
        }
        self.meter();
    }
    fn open_setup(&mut self, setup: Setup) {
        match setup {
            Setup::Scope => dialogs::audio_scope(self.hwnd),
            Setup::Level => self.action(Action::Sample),
            Setup::Guide => self.action(Action::Guide),
        }
    }
    fn meter(&mut self) {
        unsafe {
            let fg = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(fg, &mut pid);
            let measurement = self
                .view
                .as_ref()
                .filter(|v| v.armed && !v.bypass && v.healthy && v.settings.level_setup_completed)
                .and_then(|v| v.overlay.as_ref())
                .filter(|m| m.pid == pid && pid != 0 && !m.exe_path.is_empty());
            let feedback = self
                .foreground_feedback
                .as_ref()
                .filter(|(_, target, _, at)| {
                    pid != 0 && *target == pid && at.elapsed() < Duration::from_millis(2600)
                });
            let measurement = measurement.filter(|_| feedback.is_none());
            if measurement.is_none()
                && feedback.is_none()
                && let Some(previous) = self.popup_trace.take()
            {
                overlay_log(
                    "hide",
                    &previous,
                    popup_hide_reason(self.view.as_ref(), &previous, pid),
                );
            }
            if measurement.is_none() && feedback.is_none() {
                if self.last_popup.take().is_some() {
                    ShowWindow(self.popup, SW_HIDE);
                }
                return;
            }
            let monitor = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return;
            }
            let mut dx = 96;
            let mut dy = 96;
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let (mw, mh) = dims(&info.rcMonitor);
            let w = scaled(comp::HUD_WIDTH, dx as i32).min(mw);
            let h = scaled(comp::HUD_HEIGHT, dy as i32);
            let x = info.rcMonitor.left + (mw - w) / 2;
            let y = info.rcMonitor.top + mh / 4 - h / 2;
            let measurement_message = measurement.map(hud_message);
            let message = feedback
                .map(|(_, _, text, _)| {
                    let message = message(text);
                    tf!(
                        "SoundKeeper  |  再計測\n{message}",
                        "SoundKeeper  |  Remeasure\n{message}"
                    )
                })
                .or(measurement_message)
                .unwrap_or_default();
            let state = (x, y, w, h, message);
            let popup = self.popup;
            let updated = update_popup_state(&mut self.last_popup, state, || {
                let d = scaled(2 * comp::HUD_RADIUS, dx as i32);
                let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
                if !region.is_null() && SetWindowRgn(popup, region, 0) == 0 {
                    DeleteObject(region);
                }
                SetWindowPos(
                    popup,
                    HWND_TOPMOST,
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                ) != 0
            });
            if self
                .last_popup
                .as_ref()
                .is_none_or(|old| (old.0, old.1, old.2, old.3) != (x, y, w, h))
            {
                return;
            }
            if feedback.is_some()
                && let Some(previous) = self.popup_trace.take()
            {
                overlay_log("hide", &previous, "feedback_displayed");
            }
            if let Some(m) = measurement {
                let phase = m.waiting.unwrap_or("measuring");
                let next = PopupTrace {
                    pid: m.pid,
                    path: normalize_path(&m.exe_path),
                    remeasuring: m.remeasuring,
                    state: phase,
                };
                if should_log_popup_trace(self.popup_trace.as_ref(), &next) {
                    if let Some(old) = self
                        .popup_trace
                        .as_ref()
                        .filter(|old| old.pid != next.pid || old.path != next.path)
                    {
                        overlay_log("hide", old, "target_changed");
                    }
                    overlay_log(
                        if self.popup_trace.is_some() {
                            "change"
                        } else {
                            "show"
                        },
                        &next,
                        phase,
                    );
                    self.popup_trace = Some(next);
                }
            }
            if !updated {
                return;
            }
            InvalidateRect(self.popup, null(), 0);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_QUERYENDSESSION {
            return 1;
        }
        if msg == WM_ENDSESSION {
            if wp != 0 {
                let shutdown = SESSION_END.with(|cell| {
                    let mut state = cell.borrow_mut();
                    if state.as_ref().is_some_and(|end| end.hwnd == hwnd) {
                        state.take()
                    } else {
                        None
                    }
                });
                if let Some(end) = shutdown {
                    STATE.with(|cell| {
                        if let Ok(mut state) = cell.try_borrow_mut()
                            && let Some(ui) = state.as_mut()
                        {
                            ui.suppress_exit_warning = true;
                        }
                    });
                    if end.tx.send(Command::Shutdown).is_ok() {
                        let _ = end.finished.recv_timeout(Duration::from_secs(2));
                    }
                    PostQuitMessage(2);
                }
            }
            return 0;
        }
        if msg == WM_ERASEBKGND {
            return 1;
        }
        if matches!(msg, WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED) {
            if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_LAYERED != 0 {
                SetLayeredWindowAttributes(hwnd, 0, hud_opacity(), LWA_ALPHA);
            } else {
                apply_window_theme(hwnd);
            }
            InvalidateRect(hwnd, null(), 0);
        }
        if msg == WM_GETMINMAXINFO && lp != 0 {
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let area = work_area(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST));
            let (w, h) = area.as_ref().map_or((i32::MAX, i32::MAX), dims);
            (*(lp as *mut MINMAXINFO)).ptMinTrackSize = POINT {
                x: scaled(960, dpi).min(w),
                y: scaled(580, dpi).min(h),
            };
            return 0;
        }
        if msg == WM_DPICHANGED
            && lp != 0
            && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE == 0
        {
            let r = *(lp as *const RECT);
            let monitor = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
            let r = work_area(monitor).map_or(r, |area| working_rect(r, area));
            let (w, h) = dims(&r);
            SetWindowPos(
                hwnd,
                null_mut(),
                r.left,
                r.top,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            return 0;
        }
        if msg == WM_KEYDOWN && dialogs::route_guide_key(hwnd, wp, lp) {
            return 0;
        }
        if msg == WM_HOTKEY && GetForegroundWindow() == hwnd && dialogs::guide_step().is_some() {
            if local_hotkey(lp) == Some(VK_F1) {
                dialogs::route_guide_key(hwnd, usize::from(VK_F1), 0);
            }
            return 0;
        }
        if msg == WM_HOTKEY
            && let Some(key) = local_hotkey(lp)
        {
            let fg = GetForegroundWindow();
            if !fg.is_null() && fg != hwnd && GetAncestor(fg, GA_ROOTOWNER) == hwnd {
                // Do not turn an owned dialog's keyboard commands into mixer changes.
                // A shell picker owns a separate STA: never wait on its message loop.
                if dialog_help_forward(
                    key,
                    GetWindowThreadProcessId(hwnd, null_mut()),
                    GetWindowThreadProcessId(fg, null_mut()),
                ) {
                    SendMessageW(fg, WM_KEYDOWN, usize::from(key), 0);
                }
                return 0;
            }
        }
        if msg == WM_GETOBJECT
            && let Some(result) = crate::accessibility::handle_getobject(hwnd as usize, wp, lp)
        {
            return result;
        }
        if msg == WM_NCDESTROY {
            crate::accessibility::close(hwnd as usize);
        }
        let dispatch = |help: &mut Option<String>| {
            STATE.with(|cell| -> Option<LRESULT> {
                let mut guard = cell.try_borrow_mut().ok()?;
                let ui = guard.as_mut()?;
                if hwnd == ui.popup {
                    return match msg {
                        WM_NCHITTEST => Some(HTTRANSPARENT as isize),
                        WM_MOUSEACTIVATE => Some(MA_NOACTIVATE as isize),
                        WM_PAINT => {
                            paint(hwnd, |c| {
                                if let Some((_, _, _, _, message)) = &ui.last_popup {
                                    draw_hud(c, message);
                                }
                            });
                            Some(0)
                        }
                        _ => None,
                    };
                }
                if hwnd != ui.hwnd {
                    return None;
                }
                match msg {
                    WM_PAINT => paint_layout(hwnd, canvas_dpi, |c| ui.draw(c)),
                    crate::accessibility::SELECT_MSG | crate::accessibility::FOCUS_MSG => {
                        ui.publish_tab_accessibility();
                        if let Ok(tab) = usize::try_from(lp)
                            && crate::accessibility::request_matches(hwnd as usize, wp, tab)
                        {
                            if msg == crate::accessibility::FOCUS_MSG {
                                if crate::accessibility::focus_request_matches(
                                    hwnd as usize,
                                    wp,
                                    tab,
                                    GetForegroundWindow() as usize,
                                    GetFocus() as usize,
                                ) {
                                    ui.set_focus(Some(Action::Tab(tab)));
                                }
                            } else {
                                ui.action(Action::Tab(tab));
                            }
                            ui.invalidate();
                        }
                    }
                    WM_TIMER => ui.tick(),
                    WM_MOVE => dialogs::follow_guide(),
                    WM_SHOWWINDOW | WM_WINDOWPOSCHANGED => {
                        ui.publish_tab_accessibility();
                        return None;
                    }
                    WM_SIZE => ui.invalidate(),
                    WM_MOUSEMOVE => ui.mouse(lp as i16 as i32, (lp >> 16) as i16 as i32),
                    0x02a3 => {
                        ui.hover = None;
                        ui.tip_visible = false;
                        ui.invalidate();
                    }
                    WM_LBUTTONDOWN | WM_LBUTTONUP => {
                        let (x, y) = (lp as i16 as i32, (lp >> 16) as i16 as i32);
                        if msg == WM_LBUTTONDOWN {
                            ui.click(x, y)
                        } else {
                            ui.finish_drag(x, y)
                        }
                        ui.invalidate();
                    }

                    WM_CAPTURECHANGED | WM_CANCELMODE => {
                        ui.cancel_drag();
                        if msg == WM_CANCELMODE && GetCapture() == hwnd {
                            ReleaseCapture();
                        }
                    }
                    WM_MOUSEWHEEL if !dialogs::active() => {
                        let delta = (wp >> 16) as i16;
                        if ui.tab == 2 {
                            let mut p = POINT {
                                x: lp as i16 as i32,
                                y: (lp >> 16) as i16 as i32,
                            };
                            ScreenToClient(hwnd, &mut p);
                            let mut r = RECT::default();
                            GetClientRect(hwnd, &mut r);
                            let i = usize::from(p.x >= r.right / 2);
                            let step = wheel_rows(&mut ui.wheel_remainder[2 + i], delta);
                            ui.rule_top[i] = ui.rule_top[i].saturating_add_signed(step);
                        } else {
                            let step = wheel_rows(&mut ui.wheel_remainder[ui.tab], delta);
                            ui.top = ui.top.saturating_add_signed(step);
                        }
                        ui.invalidate();
                    }
                    WM_CONTEXTMENU => ui.context(lp),
                    WM_KEYDOWN => {
                        if keydown_allowed(wp as u16, ui.capture.is_some(), lp & (1 << 30) != 0) {
                            ui.key(wp as u32, help);
                        }
                    }
                    WM_SYSKEYDOWN if ui.capture.is_some() && lp & (1 << 30) == 0 => {
                        let mods = [
                            (VK_MENU, MOD_ALT),
                            (VK_CONTROL, MOD_CONTROL),
                            (VK_SHIFT, MOD_SHIFT),
                        ]
                        .into_iter()
                        .filter(|(key, _)| pressed(*key))
                        .fold(0, |mods, (_, flag)| mods | flag)
                            | if pressed(VK_LWIN) || pressed(VK_RWIN) {
                                MOD_WIN
                            } else {
                                0
                            };
                        if native_close(mods, wp as u32) {
                            ui.cancel_hotkey_capture();
                            return None;
                        }
                        ui.key(wp as u32, help);
                    }
                    WM_SETFOCUS => ui.invalidate(),
                    WM_KILLFOCUS => {
                        ui.invalidate();
                        ui.cancel_hotkey_capture();
                    }
                    WM_CLOSE => {
                        if !dialogs::active() {
                            // Opening the dialog can send a reentrant WM_KILLFOCUS
                            // while STATE is already borrowed. Restore hotkeys first.
                            ui.prepare_close_dialog();
                            ui.autostart = startup::status();
                            let armed = ui.view.as_ref().is_some_and(|v| v.armed);
                            let can_autostart = armed && ui.autostart.editable();
                            dialogs::confirm_close(
                                ui.hwnd,
                                armed,
                                ui.autostart.checked()
                                    || (can_autostart
                                        && ui.autostart == startup::Status::Off
                                        && ui.offer_startup_default),
                                can_autostart,
                                ui.autostart,
                                ui.autostart.unavailable_label(),
                            );
                        }
                    }
                    WM_HOTKEY if ui.key_id == wp as i32 => {
                        if !ui.key_registered {
                            return Some(0);
                        }
                        let fg = GetForegroundWindow();
                        if ui.capture.is_some() && fg == hwnd {
                            ui.save_key(ui.spec.clone());
                            return Some(0);
                        }
                        if let Some(key) = local_hotkey(lp)
                            && fg == hwnd
                        {
                            match key {
                                VK_F1 => ui.key(u32::from(key), help),
                                65 => ui.select_all_rows(),
                                _ => ui.context(-1),
                            }
                        } else {
                            ui.send(Command::RemeasureForeground(foreground_pid()));
                        }
                    }
                    TRAY_MSG => match lp as u32 {
                        WM_LBUTTONUP => ui.show_interactive(),
                        WM_RBUTTONUP => ui.menu(),
                        _ => {}
                    },
                    SHOW_MSG => ui.show_interactive(),
                    _ if msg == ui.taskbar_created && msg != 0 => {
                        ui.tray_icon(true);
                        if !ui.tray && IsWindowVisible(ui.hwnd) == 0 {
                            ui.show();
                        }
                    }
                    _ => return None,
                }
                if matches!(
                    msg,
                    WM_PAINT
                        | WM_TIMER
                        | WM_MOVE
                        | WM_SIZE
                        | WM_SETFOCUS
                        | WM_KILLFOCUS
                        | WM_LBUTTONDOWN
                        | WM_KEYDOWN
                        | crate::accessibility::SELECT_MSG
                        | crate::accessibility::FOCUS_MSG
                ) {
                    ui.publish_tab_accessibility();
                }
                Some(0)
            })
        };
        let result = after_key_dispatch(dispatch, |message| {
            MessageBoxW(
                hwnd,
                wide(&message).as_ptr(),
                wide(tr(
                    "キーボード操作と現在の項目",
                    "Keyboard shortcuts and current item",
                ))
                .as_ptr(),
                MB_OK | MB_ICONINFORMATION,
            );
        });
        present_row_menu(
            |request| {
                UpdateWindow(request.owner);
                let menu = CreatePopupMenu();
                if menu.is_null() {
                    return None;
                }
                for (i, (label, _, keys)) in request.items.iter().enumerate() {
                    AppendMenuW(
                        menu,
                        if keys.is_empty() {
                            MF_GRAYED
                        } else {
                            MF_STRING
                        },
                        i + 1,
                        wide(label).as_ptr(),
                    );
                }
                let picked = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    request.point.x,
                    request.point.y,
                    0,
                    request.owner,
                    null(),
                );
                DestroyMenu(menu);
                (picked as usize).checked_sub(1)
            },
            |request, index| {
                let Some((_, action, keys)) = request.items.get(index) else {
                    return;
                };
                if keys.is_empty() || IsWindow(request.owner) == 0 {
                    return;
                }
                STATE.with(|cell| {
                    let Ok(mut state) = cell.try_borrow_mut() else {
                        return;
                    };
                    let Some(ui) = state.as_mut().filter(|ui| {
                        ui.hwnd == request.owner
                            && ui.ready
                            && !ui.interactive_exit
                            && !ui.suppress_exit_warning
                            && !dialogs::active()
                            && ui.tab == request.tab
                            && ui.selected == request.selected
                    }) else {
                        return;
                    };
                    let Ok(next) = newest_view(&ui.rx, ui.initial_view.take()) else {
                        return;
                    };
                    ui.initial_view = next;
                    let Some(view) = ui.view.as_ref().filter(|v| v.activated && v.armed) else {
                        return;
                    };
                    if Ui::row_menu_items(view, request.tab, &request.selected) != request.items {
                        return;
                    }
                    if let Some(latest) = ui.initial_view.as_ref()
                        && (!(latest.activated && latest.armed)
                            || Ui::row_menu_items(latest, request.tab, &request.selected)
                                != request.items)
                    {
                        return;
                    }
                    ui.action(*action);
                });
            },
        );
        present_update(
            |request| {
                let question = tf!(
                    "新しいバージョン v{} が公開されています（現在 v{}）。\n\n今すぐダウンロードして自動更新・再起動しますか？",
                    "Version v{} is available. You have v{}.\n\nDownload, install and restart now?",
                    request.offer.version(),
                    env!("CARGO_PKG_VERSION")
                );
                MessageBoxW(
                    request.owner,
                    wide(&question).as_ptr(),
                    wide(tr("アップデートがあります", "Update available")).as_ptr(),
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                ) == IDYES
            },
            |request| {
                if IsWindow(request.owner) == 0
                    || !SESSION_END.with(|end| {
                        end.borrow()
                            .as_ref()
                            .is_some_and(|end| end.hwnd == request.owner)
                    })
                {
                    return;
                }
                STATE.with(|cell| {
                    let Ok(state) = cell.try_borrow() else { return };
                    let Some(ui) = state.as_ref().filter(|ui| {
                        ui.hwnd == request.owner
                            && ui.ready
                            && !ui.interactive_exit
                            && !ui.suppress_exit_warning
                    }) else {
                        return;
                    };
                    let Some(view) = ui.view.as_ref().filter(|view| view.activated) else {
                        return;
                    };
                    let background = IsWindowVisible(ui.hwnd) == 0 || IsIconic(ui.hwnd) != 0;
                    update::install_async(&request.offer, view.armed, background);
                });
            },
        );
        present_apply_all(
            |owner| {
                MessageBoxW(
                    owner,
                    wide(apply_all_question()).as_ptr(),
                    wide(tr(
                        "全ゲームへ適用（固定解除）",
                        "Unlock & adjust all games",
                    ))
                    .as_ptr(),
                    APPLY_ALL_WARNING,
                ) == IDYES
            },
            |owner| {
                if IsWindow(owner) == 0
                    || !SESSION_END
                        .with(|end| end.borrow().as_ref().is_some_and(|end| end.hwnd == owner))
                {
                    return;
                }
                STATE.with(|cell| {
                    let Ok(mut state) = cell.try_borrow_mut() else {
                        return;
                    };
                    let Some(ui) = state.as_mut().filter(|ui| {
                        ui.hwnd == owner
                            && ui.ready
                            && !ui.interactive_exit
                            && !ui.suppress_exit_warning
                    }) else {
                        return;
                    };
                    let Ok(next) = newest_view(&ui.rx, ui.initial_view.take()) else {
                        return;
                    };
                    ui.initial_view = next;
                    if ui
                        .initial_view
                        .as_ref()
                        .or(ui.view.as_ref())
                        .is_some_and(|v| v.activated && v.armed)
                    {
                        ui.send(Command::ApplyAll);
                    }
                });
            },
        );
        present_removal(
            |request| {
                MessageBoxW(
                    request.owner,
                    wide(&request.question).as_ptr(),
                    wide(tr("記憶済みゲームの削除", "Forget saved games")).as_ptr(),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                ) == IDYES
            },
            |request| {
                if IsWindow(request.owner) == 0
                    || !SESSION_END.with(|end| {
                        end.borrow()
                            .as_ref()
                            .is_some_and(|end| end.hwnd == request.owner)
                    })
                {
                    return;
                }
                STATE.with(|cell| {
                    let Ok(mut state) = cell.try_borrow_mut() else {
                        return;
                    };
                    let Some(ui) = state.as_mut().filter(|ui| {
                        ui.hwnd == request.owner
                            && ui.ready
                            && !ui.interactive_exit
                            && !ui.suppress_exit_warning
                    }) else {
                        return;
                    };
                    let Ok(next) = newest_view(&ui.rx, ui.initial_view.take()) else {
                        return;
                    };
                    ui.initial_view = next;
                    let view = ui.initial_view.as_ref().or(ui.view.as_ref());
                    if view
                        .is_some_and(|v| removal_still_current(&request, v, ui.tab, &ui.selected))
                    {
                        for path in request.paths {
                            if ui.tx.send(Command::RemoveGame(path)).is_err() {
                                break;
                            }
                        }
                    }
                });
            },
        );
        if STATE.with(|cell| cell.try_borrow_mut().is_ok()) {
            if let Some(owner) = OPEN_MIXER.take() {
                open_volume_mixer(owner);
            }
            if let Some((owner, link)) = OPEN_LINK.take() {
                open_link(owner, link.url());
            }
            crate::accessibility::flush_events(hwnd as usize);
        }
        result.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
    }
}

fn language_name(pref: LanguagePreference) -> &'static str {
    match pref {
        LanguagePreference::Auto => tr("自動 (Windows)", "Auto (Windows)"),
        LanguagePreference::Ja => "日本語",
        LanguagePreference::En => "English",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WebLink {
    Support,
    Privacy,
}

impl WebLink {
    fn url(self) -> &'static str {
        match self {
            Self::Support => "https://ko-fi.com/warabin",
            Self::Privacy => {
                "https://github.com/warabin55/game-volume-keeper/blob/main/PRIVACY_POLICY.md"
            }
        }
    }
}

fn allowed_url(url: &str) -> bool {
    [WebLink::Support, WebLink::Privacy]
        .iter()
        .any(|link| link.url() == url)
}

fn open_link(owner: HWND, url: &str) {
    if !allowed_url(url) {
        return;
    }
    shell_open(
        owner,
        url,
        tr(
            "ブラウザーを開けませんでした。",
            "Could not open the browser.",
        ),
        TITLE,
    );
}

// Shell activation may pump messages, so never call it while borrowing STATE.
fn open_volume_mixer(owner: HWND) {
    shell_open(
        owner,
        "ms-settings:apps-volume",
        tr(
            "音量ミキサーを開けませんでした。タスクバーのスピーカーを右クリックして、音量ミキサーを開いてください。",
            "Could not open the volume mixer. Right-click the speaker on the taskbar and open the volume mixer.",
        ),
        tr("Windows の音量ミキサー", "Windows volume mixer"),
    );
}

fn shell_open(owner: HWND, url: &str, error: &str, title: &str) {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = ShellExecuteW(
            owner,
            wide("open").as_ptr(),
            wide(url).as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as isize;
        if initialized {
            CoUninitialize();
        }
        if result <= 32 && IsWindow(owner) != 0 {
            MessageBoxW(
                owner,
                wide(error).as_ptr(),
                wide(title).as_ptr(),
                MB_OK | MB_ICONWARNING,
            );
        }
    }
}

pub fn signal_existing_window() -> bool {
    unsafe {
        let w = FindWindowW(wide(MAIN_CLASS).as_ptr(), null());
        !w.is_null()
            && GetPropW(w, wide(PENDING_MODE_PROP).as_ptr()).is_null()
            && PostMessageW(w, SHOW_MSG, 0, 0) != 0
    }
}

pub fn existing_window_armed() -> Option<bool> {
    unsafe {
        let hwnd = FindWindowW(wide(MAIN_CLASS).as_ptr(), null());
        if hwnd.is_null() || !GetPropW(hwnd, wide(PENDING_MODE_PROP).as_ptr()).is_null() {
            return None;
        }
        match GetPropW(hwnd, wide(MODE_PROP).as_ptr()) as usize {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }
}

fn prepare_then_wait<T>(
    prepare: impl FnOnce() -> Result<(), String>,
    wait: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    prepare()?;
    wait()
}

pub(crate) struct LaunchUi {
    pub background: bool,
    pub armed: bool,
    pub offer_startup_default: bool,
}

pub fn run(
    rx: ViewReceiver,
    tx: Sender<Command>,
    finished: Receiver<()>,
    launch: LaunchUi,
    interactive_exit: &mut bool,
    suppress_exit_warning: &mut bool,
) -> Result<(), String> {
    let LaunchUi {
        background,
        armed,
        offer_startup_default,
    } = launch;
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(null());
        for name in [MAIN_CLASS, POP_CLASS] {
            let name = wide(name);
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance,
                lpszClassName: name.as_ptr(),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hIcon: crate::branding::app_icon(32),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(std::io::Error::last_os_error().to_string());
            }
        }
        let dpi = GetDpiForSystem().max(96) as i32;
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY);
        let mut dx = dpi as u32;
        let mut dy = dpi as u32;
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let (w, h) = (
            scaled(1016, dx as i32),
            scaled(716 + LANGUAGE_ROW, dy as i32),
        );
        let bounds = work_area(monitor).map_or_else(
            || rect(CW_USEDEFAULT, CW_USEDEFAULT, 0, 0),
            |a| {
                let (aw, ah) = dims(&a);
                working_rect(rect(a.left + (aw - w) / 2, a.top + (ah - h) / 2, w, h), a)
            },
        );
        let provisional = crate::update_install::is_provisional();
        let hwnd = CreateWindowExW(
            0,
            wide(MAIN_CLASS).as_ptr(),
            wide(TITLE).as_ptr(),
            WS_OVERLAPPEDWINDOW,
            bounds.left,
            bounds.top,
            if bounds.left == CW_USEDEFAULT {
                w
            } else {
                dims(&bounds).0
            },
            if bounds.top == CW_USEDEFAULT {
                h
            } else {
                dims(&bounds).1
            },
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        apply_window_theme(hwnd);

        let popup = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            wide(POP_CLASS).as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if popup.is_null()
            || SetLayeredWindowAttributes(popup, 0, hud_opacity(), LWA_ALPHA) == 0
            || SetTimer(hwnd, 1, 120, None) == 0
        {
            let err = std::io::Error::last_os_error().to_string();
            if !popup.is_null() {
                DestroyWindow(popup);
            }
            DestroyWindow(hwnd);
            return Err(err);
        }
        let initial_view = prepare_then_wait(
            || {
                if provisional && SetPropW(hwnd, wide(PENDING_MODE_PROP).as_ptr(), 1 as _) == 0 {
                    return Err(std::io::Error::last_os_error().to_string());
                }
                if SetPropW(
                    hwnd,
                    wide(MODE_PROP).as_ptr(),
                    if armed { 2 } else { 1 } as _,
                ) == 0
                {
                    return Err(std::io::Error::last_os_error().to_string());
                }
                Ok(())
            },
            || {
                if !provisional {
                    return Ok(None);
                }
                // The hidden window fails closed for instance handoffs.
                // No tray, hotkeys or message dispatch until worker activation.
                let mut ready = false;
                loop {
                    match rx.recv_timeout(std::time::Duration::from_millis(80)) {
                        Ok(view) => {
                            if observe_provisional_view(
                                &mut ready,
                                &view,
                                crate::update_install::mark_ready,
                            ) {
                                return Ok(Some(view));
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(crate::i18n::tr(
                                "音声処理が起動前に停止しました",
                                "Audio worker stopped before activation",
                            )
                            .into());
                        }
                        _ => {}
                    }
                    crate::update_install::activation_status()?;
                }
            },
        );
        let initial_view = match initial_view {
            Ok(view) => view,
            Err(e) => {
                RemovePropW(hwnd, wide(MODE_PROP).as_ptr());
                RemovePropW(hwnd, wide(PENDING_MODE_PROP).as_ptr());
                KillTimer(hwnd, 1);
                DestroyWindow(popup);
                DestroyWindow(hwnd);
                return Err(e);
            }
        };
        crate::update::check_async();
        let shutdown_tx = tx.clone();
        let mut ui = Ui {
            hwnd,
            popup,
            rx,
            tx,
            view: None,
            initial_view,
            apply_all_pressed: false,
            volume_drag: None,
            preview_sent: None,
            row_pressed: None,
            selected: vec![],
            auto_selected: false,
            anchor: None,
            tab: 0,
            rule: [None, None],
            rule_top: [0, 0],
            displayed_rules: [Vec::new(), Vec::new()],
            wheel_remainder: [0; 4],
            current: 100,
            drag: None,
            scrollbar: None,
            scroll_drag_offset: None,
            slider_display: SliderDisplay::default(),
            displayed_rows: Vec::new(),
            painted_rows_cache: [None, None],
            capture: None,
            hover: None,
            tip_visible: false,
            autostart: startup::status(),
            offer_startup_default,
            notice: String::new(),
            recovery_notice: None,
            update_text: String::new(),
            background,
            interactive_exit: false,
            suppress_exit_warning: false,
            ready: provisional,
            first: true,
            top: 0,
            rows: 1,
            hits: Vec::new(),
            accessibility_tab_rects: [None; 3],
            focus: None,
            focus_row: None,
            key_registered: false,
            key_id: 2,
            spec: String::new(),
            tray: false,
            taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            last_popup: None,
            foreground_feedback: None,
            popup_trace: None,
        };
        ui.tray_icon(true);
        let show_on_launch = !background || !ui.tray;
        STATE.with(|c| *c.borrow_mut() = Some(ui));
        SESSION_END.with(|cell| {
            *cell.borrow_mut() = Some(SessionEnd {
                hwnd,
                tx: shutdown_tx,
                finished,
            });
        });
        if provisional {
            RemovePropW(hwnd, wide(PENDING_MODE_PROP).as_ptr());
        }
        crate::accessibility::attach(hwnd as usize);
        if show_on_launch {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }
        let mut m = MSG::default();
        let result = loop {
            match GetMessageW(&mut m, null_mut(), 0, 0) {
                -1 => break Err(std::io::Error::last_os_error().to_string()),
                0 if m.wParam == 2 => {
                    *suppress_exit_warning = true;
                    break Ok(());
                }
                0 if m.wParam != 0 => {
                    break Err(tr(
                        "音量制御スレッドが終了しました。",
                        "The audio control thread stopped.",
                    )
                    .into());
                }
                0 => break Ok(()),
                _ => {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        };
        SESSION_END.with(|cell| cell.borrow_mut().take());
        KillTimer(hwnd, 1);
        if let Some(mut ui) = STATE.with(|c| c.borrow_mut().take()) {
            *interactive_exit = ui.interactive_exit;
            *suppress_exit_warning |= ui.suppress_exit_warning;
            if ui.tray {
                ui.tray_icon(false);
            }
            if ui.key_registered {
                UnregisterHotKey(hwnd, ui.key_id);
            }
        }
        RemovePropW(hwnd, wide(MODE_PROP).as_ptr());
        RemovePropW(hwnd, wide(PENDING_MODE_PROP).as_ptr());
        DestroyWindow(popup);
        DestroyWindow(hwnd);
        result
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn initial_duration_buttons_step_by_fifteen_seconds_and_stop_at_bounds() {
        assert_eq!(step_initial_sample_count(600, false), 450);
        assert_eq!(step_initial_sample_count(600, true), 750);
        assert_eq!(step_initial_sample_count(601, false), 600);
        assert_eq!(step_initial_sample_count(601, true), 750);
        assert_eq!(step_initial_sample_count(150, false), 150);
        assert_eq!(step_initial_sample_count(3000, true), 3000);
        assert_eq!(
            initial_duration_text(crate::config::DEFAULT_INITIAL_SAMPLE_COUNT),
            "30 秒"
        );
        assert_eq!(initial_duration_text(600), "60 秒");
        assert_eq!(initial_duration_text(601), "60.1 秒");
        assert_eq!(audible_progress(600, 3000), "有音 60 / 300 秒");
    }

    #[test]
    fn row_menu_waits_for_state_release_and_does_not_dispatch_cancel() {
        ROW_MENU.with(|p| {
            *p.borrow_mut() = Some(RowMenu {
                owner: null_mut(),
                point: POINT::default(),
                tab: 1,
                selected: vec!["game".into()],
                items: vec![],
            })
        });
        STATE.with(|cell| {
            let _borrow = cell.borrow_mut();
            present_row_menu(|_| panic!("shown under borrow"), |_, _| unreachable!());
        });
        present_row_menu(
            |request| {
                assert!(STATE.with(|cell| cell.try_borrow_mut().is_ok()));
                assert_eq!(request.tab, 1);
                present_row_menu(|_| panic!("nested menu"), |_, _| unreachable!());
                None
            },
            |_, _| panic!("cancel dispatched"),
        );
        assert!(ROW_MENU.with(|pending| pending.borrow().is_none()));
    }

    use super::*;

    fn test_ui(
        hwnd: HWND,
        action: Action,
        rx: ViewReceiver,
        tx: Sender<Command>,
        view: View,
    ) -> Ui {
        let rule = matches!(action, Action::DelDir | Action::DelIgnore);
        Ui {
            hwnd,
            popup: null_mut(),
            rx,
            tx,
            view: Some(view),
            initial_view: None,
            apply_all_pressed: false,
            volume_drag: None,
            preview_sent: None,
            row_pressed: None,
            selected: vec!["session".into()],
            auto_selected: false,
            anchor: None,
            tab: if rule { 2 } else { 0 },
            rule: [None, None],
            rule_top: [0, 0],
            displayed_rules: [Vec::new(), Vec::new()],
            wheel_remainder: [0; 4],
            current: 100,
            drag: None,
            scrollbar: None,
            scroll_drag_offset: None,
            slider_display: SliderDisplay::default(),
            displayed_rows: Vec::new(),
            painted_rows_cache: [None, None],
            capture: None,
            hover: None,
            tip_visible: false,
            autostart: startup::Status::Off,
            offer_startup_default: false,
            notice: String::new(),
            recovery_notice: None,
            update_text: String::new(),
            background: false,
            interactive_exit: false,
            suppress_exit_warning: false,
            ready: false,
            first: true,
            top: 0,
            rows: 1,
            hits: vec![(rect(0, 0, 50, 50), action)],
            accessibility_tab_rects: [None; 3],
            focus: None,
            focus_row: None,
            key_registered: false,
            key_id: 2,
            spec: String::new(),
            tray: false,
            taskbar_created: 0,
            last_popup: None,
            foreground_feedback: None,
            popup_trace: None,
        }
    }
    #[test]
    fn audible_selection_syncs_the_slider_scrolls_and_refreshes_on_open() {
        let (mut ui, rx) = sample_ui();
        ui.selected.clear();
        ui.view.as_mut().unwrap().audible_sessions = vec!["orbit".into(), "night".into()];
        ui.select_recent_audio(true);
        assert_eq!(ui.selected, ["orbit"]);
        assert_eq!(ui.current, 58);
        assert_eq!(ui.top, 2);
        assert!(ui.auto_selected);
        assert!(rx.try_recv().is_err());

        ui.view.as_mut().unwrap().audible_sessions.swap(0, 1);
        ui.select_recent_audio(false);
        assert_eq!(ui.selected, ["orbit"]);
        ui.select_recent_audio(true);
        assert_eq!(ui.selected, ["night"]);
        assert_eq!(ui.current, 65);
        ui.focus = Some(Action::Slider(1));
        ui.key_arrow(VK_RIGHT);
        assert!(matches!(
            rx.try_recv(),
            Ok(Command::SlideVolume { live: true, targets, volume, commit: Some(_) })
                if targets[0].0 == "night" && percentage(volume) == 66
        ));
    }

    #[test]
    fn audible_selection_skips_exited_and_hidden_rows() {
        let (mut ui, rx) = sample_ui();
        ui.selected.clear();
        let v = ui.view.as_mut().unwrap();
        v.settings.hide_ignored = true;
        v.settings.exclude_exes.push("orbit rally.exe".into());
        v.audible_sessions = vec!["exited".into(), "orbit".into(), "night".into()];
        ui.select_recent_audio(false);
        assert_eq!(ui.selected, ["night"]);
        assert_eq!(ui.current, 65);

        ui.selected.clear();
        ui.current = manual_default(0);
        ui.view.as_mut().unwrap().audible_sessions.pop();
        ui.select_recent_audio(false);
        assert!(ui.selected.is_empty());
        assert_eq!(ui.current, manual_default(0));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn audible_selection_preserves_manual_selection_and_slider_drag() {
        let (mut ui, rx) = sample_ui();
        ui.selected.clear();
        ui.view.as_mut().unwrap().audible_sessions = vec!["session".into(), "night".into()];
        ui.select_recent_audio(false);
        ui.view.as_mut().unwrap().audible_sessions.swap(0, 1);
        ui.drag = Some((1, RECT::default(), 27.));
        ui.select_recent_audio(true);
        assert_eq!(ui.selected, ["session"]);
        assert_eq!(ui.current, 42);
        assert_eq!(ui.drag.unwrap().2, 27.);
        ui.drag = None;

        ui.displayed_rows = vec![(2, "orbit".into())];
        ui.action(Action::Row(2));
        assert!(!ui.auto_selected);
        for opening in [false, true] {
            ui.select_recent_audio(opening);
            assert_eq!(ui.selected, ["orbit"]);
            assert_eq!(ui.current, 58);
        }
        ui.selected.clear();
        ui.drag = Some((1, RECT::default(), 35.));
        ui.select_recent_audio(false);
        assert!(ui.selected.is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn branding_and_interactive_scope_gating() {
        assert_eq!(TITLE, "SoundKeeper");
        assert_eq!(MAIN_CLASS, "GameVolumeKeeper Rust");
        assert_eq!(MODE_PROP, "GVK.Rust.LaunchMode");
        assert_eq!(PENDING_MODE_PROP, "GVK.Rust.PendingLaunchMode");
        let mut v = View {
            activated: true,
            armed: true,
            ..Default::default()
        };
        for existing in [false, true] {
            v.settings.level_setup_completed = existing;
            v.settings.tutorial_completed = existing;
            assert_eq!(interactive_setup(true, &v, true), None);
            assert_eq!(interactive_setup(false, &v, false), None);
            assert_eq!(interactive_setup(false, &v, true), Some(Setup::Scope));
        }
        v.settings.all_audio_apps_prompted = true;
        assert_eq!(interactive_setup(false, &v, true), None);
        v.settings.level_setup_completed = false;
        assert_eq!(interactive_setup(false, &v, true), Some(Setup::Level));
        v.armed = false;
        assert_eq!(interactive_setup(false, &v, true), None);
    }

    fn sample_ui() -> (Ui, Receiver<Command>) {
        let (_, rx) = crate::view_mailbox::mailbox();
        let (tx, commands) = std::sync::mpsc::channel();
        let mut v = View {
            armed: true,
            activated: true,
            healthy: true,
            ..Default::default()
        };
        v.settings.level_setup_completed = true;
        v.can_undo_sessions.push("session".into());
        v.can_undo.push(normalize_path(r"C:\Games\Sky Garden.exe"));
        v.settings.game_dirs = vec![
            r"C:\Games".into(),
            r"D:\SteamLibrary\steamapps\common".into(),
        ];
        for (name, key, volume) in [
            ("Sky Garden", "session", 0.42),
            (tr("夜の冒険", "Night Quest"), "night", 0.65),
            ("Orbit Rally", "orbit", 0.58),
        ] {
            let path = normalize_path(&format!(r"C:\Games\{name}.exe"));
            v.settings.games.insert(
                path.clone(),
                crate::config::GameSettings {
                    display_name: name.into(),
                    fixed_volume: Some(volume),
                    measured_lufs: Some(-24.8),
                    ..Default::default()
                },
            );
            v.sessions.push(crate::engine::SessionView {
                identity_verified: true,
                enabled: true,
                active: true,
                name: name.into(),
                volume,
                reference_lufs: Some(-24.8),
                key: key.into(),
                exe_path: path,
                device: tr("スピーカー", "Speakers").into(),
                ..Default::default()
            });
        }
        let mut ui = test_ui(null_mut(), Action::Measure, rx, tx, v);
        ui.current = 42;
        ui.spec = "Ctrl+Alt+F11".into();
        ui.key_registered = true;
        (ui, commands)
    }

    #[test]
    fn audio_scope_checkbox_supports_keyboard_and_owned_clicks() {
        let (mut ui, rx) = sample_ui();
        ui.tab = 2;
        ui.focus = Some(Action::AllAudio);
        ui.hits = vec![(rect(SCOPE_X, 0, SCOPE_WIDTH, CONTROL), Action::AllAudio)];
        for current in [false, true] {
            ui.view.as_mut().unwrap().settings.apply_to_all_audio_apps = current;
            assert!(ui.row_press(Action::AllAudio).is_some());
            assert!(ui.keyboard_help().contains(scope_label()));
            ui.key(u32::from(VK_SPACE), &mut None);
            assert!(matches!(rx.try_recv(),Ok(Command::SetAudioScope(all)) if all!=current));
        }
    }

    #[test]
    fn slider_preview_throttles_and_commits_only_the_original_targets() {
        let (mut ui, rx) = sample_ui();
        ui.volume_drag = ui.volume_targets();
        ui.drag = Some((1, rect(0, 0, 200, CONTROL), 42.));
        ui.drag_at(100);
        assert!(
            matches!(rx.try_recv(), Ok(Command::SlideVolume {commit:None,volume,..}) if volume == 0.5)
        );
        ui.drag_at(112);
        assert!(rx.try_recv().is_err());
        ui.finish_drag(200, 0);
        assert!(
            matches!(rx.try_recv(), Ok(Command::SlideVolume {commit:Some(_),live:true,volume,..}) if volume == 1.)
        );
        assert_eq!(ui.current, 100);
        ui.volume_drag = ui.volume_targets();
        ui.send_volume(44, false);
        ui.selected = vec!["night".into()];
        ui.send_volume(88, true);
        assert!(matches!(
            rx.try_recv(),
            Ok(Command::SlideVolume { commit: None, .. })
        ));
        assert!(matches!(rx.try_recv(), Ok(Command::CancelVolumeSlide(_))));
        assert!(rx.try_recv().is_err());
        ui.tab = 1;
        ui.selected = vec![normalize_path(r"C:\Games\Sky Garden.exe")];
        ui.focus = Some(Action::Slider(1));
        for (vk, expected) in [
            (VK_HOME, 0),
            (VK_RIGHT, 1),
            (VK_PRIOR, 11),
            (VK_NEXT, 1),
            (VK_END, 100),
            (VK_DOWN, 99),
        ] {
            ui.key_arrow(vk);
            assert_eq!(ui.current, expected);
            assert!(
                matches!(rx.try_recv(), Ok(Command::SlideVolume {commit:Some(_),live:false,volume,..}) if percentage(volume)==ui.current)
            );
        }
    }

    #[test]
    fn external_links_and_language_are_explicit_actions() {
        let (mut ui, rx) = sample_ui();
        assert!(OPEN_LINK.take().is_none());
        for link in [WebLink::Support, WebLink::Privacy] {
            assert!(allowed_url(link.url()));
            for suffix in ["/", "?q=1", "\0", "#x"] {
                assert!(!allowed_url(&format!("{}{suffix}", link.url())));
            }
            ui.action(Action::Link(link));
            assert_eq!(OPEN_LINK.take(), Some((ui.hwnd, link)));
        }
        assert!(!allowed_url("https://ko-fi.com.example/warabin"));
        ui.action(Action::Language(LanguagePreference::En));
        assert!(crate::i18n::english());
        assert!(matches!(
            rx.try_recv(),
            Ok(Command::SetLanguage(LanguagePreference::En))
        ));
        assert_eq!(crate::accessibility::label(0), "Audio apps");
        assert_eq!(message("手動で設定"), "Set manually");
    }

    #[test]
    fn empty_lists_and_partial_selection_fit_in_english() {
        crate::i18n::apply(LanguagePreference::En);
        update::TEST_PACKAGE.set(Some(false));
        for dpi in [96, 120, 144] {
            let (mut ui, _rx) = sample_ui();
            ui.selected = vec!["session".into(), "night".into()];
            ui.view.as_mut().unwrap().sessions[1].remeasure_block =
                Some("この再生セッションは終了しました");
            test_canvas(COMPACT_WIDTH, COMPACT_HEIGHT, dpi, |c| {
                ui.draw(c);
                assert!(ui.hits.iter().any(|(_, a)| *a == Action::Check));
                ui.view.as_mut().unwrap().sessions.clear();
                ui.view.as_mut().unwrap().settings.games.clear();
                ui.selected.clear();
                ui.painted_rows_cache = [None, None];
                for tab in 0..2 {
                    ui.tab = tab;
                    ui.draw(c);
                }
            });
        }
    }

    #[test]
    fn store_previews() {
        let save = |c: &Canvas, name: &str| {
            if c.dpi == 96 && std::env::var_os("SOUNDKEEPER_STORE_PREVIEW").is_some() {
                let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("target/store-i18n-preview");
                std::fs::create_dir_all(&dir).unwrap();
                save_png(c, &dir.join(format!("{name}.png")));
            }
        };
        update::TEST_PACKAGE.set(Some(true));
        for (lang, pref) in [
            ("ja", LanguagePreference::Ja),
            ("en", LanguagePreference::En),
        ] {
            crate::i18n::apply(pref);
            let (mut ui, _rx) = sample_ui();
            ui.view.as_mut().unwrap().settings.language = pref;
            ui.autostart = startup::status();
            assert!(!update_state().2);
            for dpi in [96, 120, 144] {
                for (tab, name) in ["main", "games", "rules"].into_iter().enumerate() {
                    ui.tab = tab;
                    ui.selected = match tab {
                        0 => vec!["session".into()],
                        1 => vec![normalize_path(r"C:\Games\Sky Garden.exe")],
                        _ => Vec::new(),
                    };
                    test_canvas(COMPACT_WIDTH, COMPACT_HEIGHT, dpi, |c| {
                        c.fill(
                            c.area(0, 0, c.width, c.height),
                            c.theme.neutral_background_2,
                            radius::NONE,
                        );
                        ui.draw(c);
                        let mut last = 0;
                        for (r, _) in ui
                            .hits
                            .iter()
                            .filter(|(_, a)| matches!(a, Action::Language(_) | Action::Link(_)))
                        {
                            assert!(r.left >= last && r.right <= scaled(c.width, dpi));
                            last = r.right;
                        }
                        assert!(last > 0);
                        assert!(
                            !ui.hits
                                .iter()
                                .any(|(_, a)| matches!(a, Action::Check | Action::Install))
                        );
                        save(c, &format!("{name}_{lang}"));
                        if tab == 0 {
                            dialogs::preview_guide(
                                c,
                                1,
                                guide_targets(c.width, c.height)[1],
                                guide_extra_target(1, c.width),
                            );
                            save(c, &format!("tutorial_{lang}"));
                        }
                    });
                }
                test_canvas(comp::HUD_WIDTH, comp::HUD_HEIGHT, dpi, |c| {
                    draw_hud(
                        c,
                        &hud_message(&crate::engine::OverlayView {
                            name: "Sky Garden".into(),
                            samples: 124,
                            total: 300,
                            target_lufs: -34.5,
                            remeasuring: true,
                            ..Default::default()
                        }),
                    );
                    save(c, &format!("overlay_{lang}"));
                });
            }
        }
    }

    #[test]
    fn soundkeeper_previews_and_guide_targets() {
        let (mut ui, _rx) = sample_ui();
        for (tab, name) in ["main", "games", "rules"].into_iter().enumerate() {
            ui.tab = tab;
            if tab == 1 {
                ui.selected = vec![normalize_path(r"C:\Games\Sky Garden.exe")];
            }
            if tab == 2 {
                ui.selected.clear();
            }
            test_canvas(COMPACT_WIDTH, COMPACT_HEIGHT, 96, |c| {
                c.fill(
                    c.area(0, 0, c.width, c.height),
                    c.theme.neutral_background_2,
                    radius::NONE,
                );
                ui.draw(c);
                let hit = |action| {
                    ui.hits
                        .iter()
                        .find(|(_, a)| *a == action)
                        .unwrap_or_else(|| panic!("{tab} {action:?}"))
                        .0
                };
                let targets = guide_targets(c.width, c.height);
                let check = |actual: RECT, expected: RECT| {
                    assert_eq!(
                        (actual.left, actual.top, actual.right, actual.bottom),
                        (expected.left, expected.top, expected.right, expected.bottom)
                    );
                };
                if tab != 2 {
                    assert_eq!(reference_label(), "目標基準に設定");
                    let items = Ui::row_menu_items(ui.view.as_ref().unwrap(), tab, &ui.selected);
                    assert!(items.iter().any(|(s, _, _)| s == reference_label()));
                    assert!(
                        !items
                            .iter()
                            .any(|(s, _, _)| s.contains("保存") || s == "固定")
                    );
                    assert_eq!(
                        hit(Action::Undo).left - hit(Action::Slider(1)).right,
                        52 + 2 * ACTION_GAP
                    );
                }
                if tab == 0 {
                    check(targets[1], hit(Action::Measure));
                    check(
                        guide_extra_target(1, c.width).unwrap(),
                        hit(Action::Bind(0)),
                    );
                    check(targets[2], hit(Action::Mute));
                } else if tab == 2 {
                    check(targets[4], hit(Action::AddDir));
                    check(targets[5], hit(Action::AllAudio));
                }
                save_preview(c, name);
                if tab != 1 {
                    let step = if tab == 0 { 1 } else { 5 };
                    dialogs::preview_guide(
                        c,
                        step,
                        targets[step],
                        guide_extra_target(step, c.width),
                    );
                }
            });
        }
        dialogs::preview_scope();
    }

    #[test]
    fn step_two_highlights_both_controls_at_each_dpi() {
        let (mut ui, _rx) = sample_ui();
        // 96 DPI は soundkeeper_previews_and_guide_targets で描画する。
        for dpi in [120, 144, 192] {
            test_canvas(COMPACT_WIDTH, COMPACT_HEIGHT, dpi, |c| {
                c.fill(
                    c.area(0, 0, c.width, c.height),
                    c.theme.neutral_background_2,
                    radius::NONE,
                );
                ui.draw(c);
                let primary = guide_targets(c.width, c.height)[1];
                let extra = guide_extra_target(1, c.width).unwrap();
                dialogs::preview_guide(c, 1, primary, Some(extra));
                if dpi == 192
                    && let Some(path) = std::env::var_os("SOUNDKEEPER_TUTORIAL_PNG")
                {
                    save_png(c, std::path::Path::new(&path));
                }
            });
        }
    }

    #[test]
    fn step_four_highlights_the_running_apps_list_at_each_dpi() {
        let (mut ui, _rx) = sample_ui();
        for dpi in [96, 120, 144, 192] {
            test_canvas(COMPACT_WIDTH, COMPACT_HEIGHT, dpi, |c| {
                c.fill(
                    c.area(0, 0, c.width, c.height),
                    c.theme.neutral_background_2,
                    radius::NONE,
                );
                ui.draw(c);
                let target = guide_targets(c.width, c.height)[dialogs::RUNNING_APPS_STEP];
                let rows: Vec<_> = ui
                    .hits
                    .iter()
                    .filter_map(|(r, action)| matches!(action, Action::Row(_)).then_some(*r))
                    .collect();
                assert_eq!(rows.len(), 3);
                assert_eq!(scaled(target.top + ROW, dpi), rows[0].top);
                assert!(rows.iter().all(|r| {
                    r.left == scaled(target.left, dpi)
                        && r.right == scaled(target.right - SCROLL_WIDTH, dpi)
                        && r.bottom <= scaled(target.bottom, dpi)
                }));
                dialogs::preview_guide(c, dialogs::RUNNING_APPS_STEP, target, None);
            });
        }
    }

    #[test]
    fn rtnc_gdi_dock_tab_well_and_selection_pixels_follow_tokens() {
        let (_, rx) = crate::view_mailbox::mailbox();
        let (tx, _) = std::sync::mpsc::channel();
        let mut view = View::default();
        view.settings.game_dirs = vec!["ゲーム".into()];
        let mut ui = test_ui(null_mut(), Action::DelDir, rx, tx, view);
        ui.rule[0] = Some("ゲーム".into());
        for dpi in [96, 120, 144, 192] {
            test_canvas(COMPACT_WIDTH, COMPACT_HEIGHT, dpi, |c| {
                let t = c.theme;
                c.fill(
                    c.area(0, 0, c.width, c.height),
                    t.neutral_background_2,
                    radius::NONE,
                );
                ui.draw(c);
                let pixel = |x, y| unsafe { GetPixel(c.dc, scaled(x, dpi), scaled(y, dpi)) };
                assert_eq!(pixel(sp::XS, sp::XS), t.card().background);
                assert_eq!(pixel(sp::XS, SETTINGS_HEADER), t.neutral_background_2);
                assert_eq!(pixel(EDGE, SETTINGS_HEADER), t.border);
                assert_eq!(pixel(EDGE + sp::XS, SETTINGS_HEADER), t.card().background);
                let track = c.area(
                    CONTENT + sp::XXL,
                    SLIDER_Y + (CONTROL - comp::TRACK) / 2,
                    sp::XS,
                    comp::TRACK,
                );
                for y in track.top - 1..=track.bottom {
                    let expected = if (track.top..track.bottom).contains(&y) {
                        t.accent
                    } else {
                        t.card().background
                    };
                    assert_eq!(
                        unsafe { GetPixel(c.dc, track.left, y) },
                        expected,
                        "{dpi} dpi のレール y={y}"
                    );
                }
                assert_eq!(pixel(EDGE + sp::S, TAB_TOP + sp::S), t.neutral_background_4);
                let active = ui.accessibility_tab_rects[2].unwrap();
                assert_eq!(
                    unsafe {
                        GetPixel(
                            c.dc,
                            active.left + scaled(sp::S, dpi),
                            active.top + scaled(sp::XS, dpi),
                        )
                    },
                    t.selected.background
                );
                assert_eq!(pixel(EDGE, RULE_FIRST + sp::S), t.selected.border);
                assert_eq!(
                    pixel(EDGE + sp::XS, RULE_FIRST + sp::S),
                    t.selected.background
                );
                assert_eq!(
                    pixel(EDGE + sp::XS, RULE_FIRST + ROW + sp::S),
                    t.well().background
                );
                assert_eq!(pixel(sp::XS, c.height - comp::DOCK_HEIGHT), t.border);
                assert_eq!(pixel(sp::XS, c.height - sp::XS), t.card().background);
                let primary = ui
                    .hits
                    .iter()
                    .find(|(_, a)| *a == Action::Sample)
                    .unwrap()
                    .0;
                let center = (primary.left + primary.right) / 2;
                let sample = |y| unsafe { GetPixel(c.dc, center, primary.top + y) };
                assert_eq!(sample(0), t.selected.border);
                assert_eq!(sample(stroke::THIN), t.selected.background);
                c.focus(primary, comp::CONTROL_RADIUS);
                assert_eq!(sample(0), t.focus_stroke_outer);
                assert_eq!(sample(scaled(stroke::THICK, dpi)), t.focus_stroke_inner);
            });
        }
    }
    #[test]
    fn fluent_layout_keeps_tabs_and_hit_targets_aligned_at_each_dpi() {
        let (_, rx) = crate::view_mailbox::mailbox();
        let (tx, _) = std::sync::mpsc::channel();
        let mut view = View {
            armed: true,
            healthy: true,
            ..Default::default()
        };
        view.settings.game_dirs.push("ゲームフォルダ".repeat(10));
        view.settings.show_tooltips = true;
        view.sessions.push(crate::engine::SessionView {
            identity_verified: true,
            enabled: true,
            active: true,
            key: "session".into(),
            exe_path: normalize_path(r"C:\Games\テスト.exe"),
            device: "長いデバイス名".repeat(4),
            ..Default::default()
        });
        view.settings.exclude_exes.push("除外ルール".into());
        let mut ui = test_ui(null_mut(), Action::Measure, rx, tx, view);
        ui.tip_visible = true;
        ui.autostart = startup::Status::Unavailable;
        for dpi in [96, 120, 144, 192] {
            test_canvas(COMPACT_WIDTH, COMPACT_HEIGHT, dpi, |c| {
                let face = resolved_face(c.dc, c.body);
                eprintln!("{dpi} dpi {face}");
                assert!(face == ty::FALLBACK || face.starts_with(ty::VARIABLE));
                for tab in 0..3 {
                    ui.tab = tab;
                    ui.hover = Some((
                        if tab == 2 {
                            Action::Rule(0, 0)
                        } else {
                            Action::Row(0)
                        },
                        Instant::now(),
                    ));
                    c.fill(
                        c.area(0, 0, c.width, c.height),
                        c.theme.neutral_background_2,
                        radius::NONE,
                    );
                    ui.draw(c);
                    for (i, (r, a)) in ui.hits.iter().enumerate() {
                        assert!(
                            r.left >= 0
                                && r.top >= 0
                                && r.right <= scaled(c.width, dpi)
                                && r.bottom <= scaled(c.height, dpi),
                            "{a:?}"
                        );
                        if !matches!(a, Action::Prev | Action::Next) {
                            assert!(r.bottom - r.top >= scaled(CONTROL, dpi), "{a:?}");
                        }
                        for (other, b) in &ui.hits[..i] {
                            assert!(
                                r.right <= other.left
                                    || r.left >= other.right
                                    || r.bottom <= other.top
                                    || r.top >= other.bottom,
                                "{a:?} / {b:?}"
                            );
                        }
                        if let Action::Tab(idx) = *a {
                            let bounds = ui.accessibility_tab_rects[idx].unwrap();
                            assert_eq!(
                                (r.left, r.top, dims(r)),
                                (bounds.left, bounds.top, dims(&bounds))
                            );
                            assert_eq!(ui.hit(r.left, r.top).unwrap().1, *a);
                        }
                    }
                    assert!(ui.accessibility_tab_rects.iter().all(Option::is_some));
                }
            });
        }
    }
    #[test]
    fn targeted_buttons_dispatch_only_after_owned_release() {
        for action in [
            Action::OpenMixer,
            Action::PreferMixerVolume,
            Action::SessionMute(true),
            Action::Enable,
            Action::Ignore,
            Action::Reference,
            Action::Unlock,
            Action::Undo,
            Action::Measure,
            Action::DelDir,
            Action::DelIgnore,
        ] {
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    wide("STATIC").as_ptr(),
                    null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            assert!(!hwnd.is_null(), "test-only message window");
            let (_view_tx, rx) = crate::view_mailbox::mailbox();
            let (tx, command_rx) = std::sync::mpsc::channel();
            let mut view = View {
                armed: true,
                healthy: true,
                ..Default::default()
            };
            view.settings.level_setup_completed = true;
            view.can_undo_sessions.push("session".into());
            view.sessions.push(crate::engine::SessionView {
                identity_verified: true,
                enabled: true,
                active: true,
                key: "session".into(),
                exe_path: normalize_path(r"C:\Games\test.exe"),
                ..Default::default()
            });
            let rule = matches!(action, Action::DelDir | Action::DelIgnore);
            let original = if action == Action::DelDir {
                r"C:\Games"
            } else {
                "excluded-fixture.exe"
            };
            let other = if action == Action::DelDir {
                r"C:\Other"
            } else {
                "other.exe"
            };
            view.settings.game_dirs = vec![original.into(), other.into()];
            view.settings.exclude_exes = vec![original.into(), other.into()];
            let group = usize::from(action == Action::DelIgnore);
            let mut ui = test_ui(hwnd, action, rx, tx, view);
            if action == Action::OpenMixer {
                ui.view.as_mut().unwrap().armed = false;
                assert!(!tip(action, true).is_empty());
                ui.click(20, 20);
                assert!(OPEN_MIXER.take().is_none());
                ui.finish_drag(80, 20);
                assert!(OPEN_MIXER.take().is_none());
                ui.click(20, 20);
                ui.finish_drag(20, 20);
                assert_eq!(OPEN_MIXER.take(), Some(hwnd));
                for key in [VK_RETURN, VK_SPACE] {
                    ui.key(u32::from(key), &mut None);
                    assert_eq!(OPEN_MIXER.take(), Some(hwnd));
                }
                assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                unsafe {
                    DestroyWindow(hwnd);
                }
                continue;
            }
            if action == Action::SessionMute(true) {
                ui.key(u32::from(VK_TAB), &mut None);
                assert_eq!(ui.focus, Some(action));
                assert!(ui.keyboard_help().contains("非アクティブ消音"));
                ui.click(20, 20);
                assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                ui.finish_drag(80, 80);
                ui.click(20, 20);
                ui.view.as_mut().unwrap().sessions[0].muted = true;
                ui.finish_drag(20, 20);
                ui.key(u32::from(VK_RETURN), &mut None);
                assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                ui.view.as_mut().unwrap().sessions[0].muted = false;
                ui.click(20, 20);
                ui.finish_drag(20, 20);
                assert!(
                    matches!(command_rx.try_recv(),Ok(Command::SetSessionMute(k,true)) if k=="session")
                );
                ui.view.as_mut().unwrap().sessions[0].muted = true;
                ui.view.as_mut().unwrap().sessions[0].auto_muted = true;
                ui.hits[0].1 = Action::SessionMute(false);
                ui.key(u32::from(VK_TAB), &mut None);
                ui.key(u32::from(VK_RETURN), &mut None);
                assert!(
                    matches!(command_rx.try_recv(),Ok(Command::SetSessionMute(k,false)) if k=="session")
                );
                assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                unsafe { DestroyWindow(hwnd) };
                continue;
            }
            if action == Action::PreferMixerVolume {
                for mode in 0..5 {
                    ui.click(20, 20);
                    assert!(
                        matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                        "toggle executed on button-down"
                    );
                    ui.key(u32::from(VK_RETURN), &mut None);
                    assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                    match mode {
                        1 => unsafe {
                            ReleaseCapture();
                        },
                        2 => ui.key(u32::from(VK_ESCAPE), &mut None),
                        3 => {
                            let settings = &mut ui.view.as_mut().unwrap().settings;
                            settings.prefer_existing_mixer_volume = true;
                        }
                        _ => (),
                    }
                    ui.finish_drag(if mode == 0 { 80 } else { 20 }, 20);
                    if mode == 4 {
                        assert!(matches!(
                            command_rx.try_recv(),
                            Ok(Command::TogglePreferMixerVolume)
                        ));
                    }
                    assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                }
                ui.key(u32::from(VK_RETURN), &mut None);
                assert!(matches!(
                    command_rx.try_recv(),
                    Ok(Command::TogglePreferMixerVolume)
                ));
                assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                unsafe {
                    DestroyWindow(hwnd);
                }
                continue;
            }
            if action == Action::Unlock {
                let path = normalize_path(r"C:\Games\test.exe");
                ui.view.as_mut().unwrap().settings.games.insert(
                    path.clone(),
                    crate::config::GameSettings {
                        enabled: true,
                        manual_volume: Some(0.0),
                        ..Default::default()
                    },
                );
                ui.tab = 1;
                ui.selected = vec![path.clone()];
                for mode in 0..4 {
                    ui.click(20, 20);
                    assert!(
                        matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                        "Unlock executed on button-down"
                    );
                    ui.key(u32::from(VK_RETURN), &mut None);
                    assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                    if mode == 1 {
                        ui.selected.clear();
                    } else if mode == 2 {
                        ui.cancel_drag();
                        unsafe { ReleaseCapture() };
                    }
                    let x = if mode == 0 { 80 } else { 20 };
                    ui.finish_drag(x, x);
                    if mode == 3 {
                        assert!(
                            matches!(command_rx.try_recv(), Ok(Command::Unlock(p)) if p == path)
                        );
                    }
                    ui.finish_drag(20, 20);
                    assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                    ui.selected = vec![path.clone()];
                }
                ui.key(u32::from(VK_RETURN), &mut None);
                assert!(matches!(command_rx.try_recv(), Ok(Command::Unlock(p)) if p == path));
                assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                unsafe { DestroyWindow(hwnd) };
                continue;
            }
            if action == Action::DelDir {
                for (from, key, expected) in [
                    (0, VK_HOME, 0),
                    (1, VK_HOME, 0),
                    (2, VK_HOME, 0),
                    (0, VK_END, 2),
                    (1, VK_END, 2),
                    (2, VK_END, 2),
                    (0, VK_LEFT, 2),
                    (2, VK_RIGHT, 0),
                ] {
                    ui.tab = from;
                    ui.selected = vec!["session".into()];
                    ui.top = 4;
                    ui.current = 37;
                    ui.set_focus(Some(Action::Tab(from)));
                    ui.key(u32::from(key), &mut None);
                    assert_eq!(ui.tab, expected, "from={from}, key={key}");
                    assert_eq!(ui.focus, Some(Action::Tab(expected)));
                    if from == expected {
                        assert_eq!(ui.selected, ["session"]);
                        assert_eq!(ui.top, 4);
                        assert_eq!(ui.current, 37);
                    } else {
                        assert!(ui.selected.is_empty());
                        assert_eq!(ui.top, 0);
                        assert_eq!(ui.current, manual_default(expected));
                    }
                }
                ui.tab = 2;
                ui.selected = vec!["session".into()];
                ui.top = 0;
                ui.current = 100;
                ui.hits = vec![(rect(0, 0, 50, 50), action)];
                ui.set_focus(None);
            }
            if action == Action::Undo {
                ui.tab = 0;
                ui.drag = Some((1, rect(0, 0, 100, 20), 10.));
                unsafe { SetCapture(hwnd) };
                ui.action(Action::Tab(1));
                assert!(!ui.pointer_drag_active(), "old tab drag remains active");
                assert_ne!(unsafe { GetCapture() }, hwnd);
                ui.finish_drag(0, 10);
                assert_eq!(ui.current, manual_default(1));
                ui.drag = Some((0, rect(0, 0, 100, 20), -40.));
                ui.action(Action::Tab(0));
                assert!(
                    ui.pointer_drag_active(),
                    "global target drag should stay active"
                );
                ui.cancel_drag();
                ui.tab = 2;
                ui.selected = vec!["session".into()];
                ui.top = 0;
                ui.current = 100;
                ui.hits = vec![(rect(0, 0, 50, 50), action)];
            }
            if action == Action::Undo {
                ui.drag = Some((0, rect(0, 0, 100, 20), -40.));
                ui.prepare_close_dialog();
                ui.mouse(100, 10);
                ui.finish_drag(100, 10);
                assert!(
                    matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                    "closing during a drag must not commit a changed target"
                );
                ui.drag = Some((1, rect(0, 0, 100, 20), 10.));
                ui.hits = vec![(rect(0, 0, 50, 50), Action::Slider(1))];
                ui.set_focus(Some(Action::Slider(1)));
                ui.key(u32::from(VK_RETURN), &mut None);
                assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                ui.hits = vec![(rect(0, 0, 50, 50), Action::Slider(0))];
                ui.set_focus(Some(Action::Slider(0)));
                ui.key(u32::from(VK_LEFT), &mut None);
                assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                ui.key(u32::from(VK_ESCAPE), &mut None);
                assert!(!ui.pointer_drag_active());
                ui.key(u32::from(VK_LEFT), &mut None);
                assert!(matches!(
                    command_rx.try_recv(),
                    Ok(Command::SetGlobalTarget(..))
                ));
                ui.hits = vec![(rect(0, 0, 50, 50), action)];
                ui.set_focus(None);
            }
            if rule {
                let items = vec![
                    "first".into(),
                    "second".into(),
                    "third".into(),
                    "fourth".into(),
                    "fifth".into(),
                ];
                let settings = &mut ui.view.as_mut().unwrap().settings;
                let saved_items = if group == 0 {
                    std::mem::replace(&mut settings.game_dirs, items)
                } else {
                    std::mem::replace(&mut settings.exclude_exes, items)
                };
                ui.displayed_rules[group] = vec!["second".into(), "third".into(), "fourth".into()];
                let saved_hits = std::mem::replace(
                    &mut ui.hits,
                    (1..=3)
                        .map(|i| (rect(0, 0, 50, 50), Action::Rule(group, i)))
                        .collect(),
                );
                for (key, expected) in [
                    (VK_DOWN, 1),
                    (VK_UP, 1),
                    (VK_HOME, 0),
                    (VK_END, 4),
                    (VK_NEXT, 3),
                    (VK_PRIOR, 1),
                ] {
                    ui.rule_top[group] = 1;
                    ui.set_focus(Some(Action::Rule(group, 0)));
                    ui.rule[group] = Some("first".into());
                    assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                    ui.key(u32::from(key), &mut None);
                    assert_eq!(
                        ui.focus,
                        Some(Action::Rule(group, expected)),
                        "group={group}, key={key}"
                    );
                    assert!(matches!(command_rx.try_recv(), Err(TryRecvError::Empty)));
                }
                let settings = &mut ui.view.as_mut().unwrap().settings;
                if group == 0 {
                    settings.game_dirs = saved_items;
                } else {
                    settings.exclude_exes = saved_items;
                }
                ui.displayed_rules[group] = vec!["first".into(), original.into(), other.into()];
                ui.hits = (0..3)
                    .map(|i| (rect(0, 0, 50, 50), Action::Rule(group, i)))
                    .collect();
                ui.set_focus(Some(Action::Rule(group, 2)));
                ui.rule[group] = Some(other.into());
                // The latest view no longer contains the leading painted row.
                ui.action(Action::Rule(group, 0));
                assert_eq!(ui.rule[group].as_deref(), Some(other), "stale painted row");
                ui.set_focus(Some(Action::Rule(group, 0)));
                let mut help = None;
                ui.key(u32::from(VK_F1), &mut help);
                assert!(!help.unwrap().contains(original));
                ui.key(u32::from(VK_RETURN), &mut None);
                assert_eq!(ui.rule[group].as_deref(), Some(other));
                ui.key(u32::from(VK_DOWN), &mut None);
                assert_eq!(ui.rule[group].as_deref(), Some(other));
                ui.displayed_rules[group] = vec![original.into(), other.into()];
                ui.key(u32::from(VK_RETURN), &mut None);
                assert_eq!(ui.rule[group].as_deref(), Some(original));
                ui.hits = saved_hits;
                ui.rule_top[group] = 0;
                ui.rule[group] = Some(original.into());
                ui.displayed_rules[group] = vec![original.into(), other.into()];
                ui.click(20, 20);
                assert!(
                    matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                    "deleted on button-down"
                );
                assert!(ui.row_pressed.is_some(), "test window did not capture");
                ui.key(u32::from(VK_RETURN), &mut None);
                assert!(
                    matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                    "entered during pointer hold"
                );
                ui.finish_drag(80, 80);
                assert!(
                    matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                    "deleted on outside release"
                );

                ui.click(20, 20);
                ui.rule[group] = Some(other.into());
                ui.finish_drag(20, 20);
                assert!(
                    matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                    "deleted changed target"
                );
                ui.rule[group] = Some(original.into());

                ui.click(20, 20);
                ui.cancel_drag(); // The capture-loss handler clears the pending press.
                unsafe { ReleaseCapture() };
                ui.finish_drag(20, 20);
                assert!(
                    matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                    "deleted after cancellation"
                );

                ui.click(20, 20);
                ui.finish_drag(20, 20);
                assert!(match command_rx.try_recv() {
                    Ok(Command::RemoveDir(path)) => group == 0 && path == original,
                    Ok(Command::RemoveIgnore(path)) => group == 1 && path == original,
                    _ => false,
                });
                ui.finish_drag(20, 20);
                assert!(
                    matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                    "duplicate dispatch"
                );
                unsafe { DestroyWindow(hwnd) };
                continue;
            }
            assert!(
                entries(ui.view.as_ref().unwrap(), 0)
                    .iter()
                    .any(|r| r.key == "session"
                        && row_eligible(ui.view.as_ref().unwrap(), true, r, action))
            );
            ui.click(20, 20);
            let down = command_rx.try_recv();
            ui.finish_drag(80, 80);
            let outside = command_rx.try_recv();
            if matches!(action, Action::Enable | Action::Ignore | Action::Reference) {
                ui.click(20, 20);
                ui.key(u32::from(VK_ESCAPE), &mut None);
                ui.finish_drag(20, 20);
                assert!(
                    matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                    "sent after Escape"
                );
                ui.click(20, 20);
                ui.finish_drag(20, 20);
                let sent = command_rx.try_recv();
                assert!(matches!(
                    (action, sent),
                    (Action::Enable, Ok(Command::SetEnabled(_, true)))
                        | (Action::Ignore, Ok(Command::AddIgnore(_)))
                        | (Action::Reference, Ok(Command::TargetFromSession(_)))
                ));
                ui.finish_drag(20, 20);
                assert!(
                    matches!(command_rx.try_recv(), Err(TryRecvError::Empty)),
                    "duplicate"
                );
            }
            unsafe {
                DestroyWindow(hwnd);
            }
            assert!(
                matches!(down, Err(TryRecvError::Empty)),
                "{action:?} sent on button-down: {down:?}"
            );
            assert!(
                matches!(outside, Err(TryRecvError::Empty)),
                "{action:?} sent after outside release: {outside:?}"
            );
        }
    }

    #[test]
    fn deferred_key_help_allows_reentrant_state_access() {
        use super::after_key_dispatch;

        let state = std::cell::RefCell::new(0);
        let result = after_key_dispatch(
            |help| {
                let mut borrowed = state.borrow_mut();
                *borrowed += 1;
                *help = Some("help".into());
                42
            },
            |message| {
                assert_eq!(message, "help");
                *state.borrow_mut() += 1;
            },
        );
        assert_eq!(result, 42);
        assert_eq!(*state.borrow(), 2);
        after_key_dispatch(|_| (), |_| panic!("unexpected help"));
    }
    #[test]
    fn apply_all_only_fires_once_on_captured_release_over_button() {
        for (mut pressed, captured, hit, expected) in [
            (true, true, None, false),
            (true, false, Some(Action::All), false),
            (false, true, Some(Action::All), false),
            (true, true, Some(Action::All), true),
        ] {
            assert_eq!(
                finish_apply_all_press(&mut pressed, captured, hit),
                expected
            );
            assert!(!finish_apply_all_press(
                &mut pressed,
                true,
                Some(Action::All)
            ));
        }
    }

    #[test]
    fn pointer_owned_actions_do_not_dispatch_twice() {
        for released_inside in [false, true] {
            let mut all = true;
            assert!(!keyboard_activation_allowed(Action::All, all));
            assert_eq!(
                finish_apply_all_press(&mut all, true, released_inside.then_some(Action::All)),
                released_inside
            );
            assert!(keyboard_activation_allowed(Action::All, all));
        }
        assert!(keyboard_activation_allowed(Action::Tab(1), true));
    }

    #[test]
    fn row_press_requires_same_button_tab_selection_and_eligible_targets() {
        for action in [Action::Undo, Action::Measure] {
            let press = || RowPress {
                action,
                tab: 0,
                identity: PressIdentity::Rows {
                    selected: vec!["session".into()],
                    targets: vec![("session".into(), "game".into())],
                    direction: None,
                },
            };
            let mut other_tab = press();
            other_tab.tab = 1;
            let mut other_selection = press();
            if let PressIdentity::Rows { selected, .. } = &mut other_selection.identity {
                selected.push("unverified".into());
            }
            let mut reverse = press();
            if let PressIdentity::Rows { direction, .. } = &mut reverse.identity {
                *direction = Some(false);
            }
            let mut other_target = press();
            if let PressIdentity::Rows { targets, .. } = &mut other_target.identity {
                targets[0].1 = "other".into();
            }
            for (capture, hit, current, expected) in [
                (false, Some(action), Some(press()), None),
                (true, Some(action), Some(reverse), None),
                (true, None, Some(press()), None),
                (true, Some(Action::Slider(1)), Some(press()), None),
                (true, Some(action), None, None),
                (true, Some(action), Some(other_tab), None),
                (true, Some(action), Some(other_selection), None),
                (true, Some(action), Some(other_target), None),
                (true, Some(action), Some(press()), Some(action)),
            ] {
                let mut pending = Some(press());
                assert_eq!(
                    release_row_press(&mut pending, capture, hit, current),
                    expected
                );
                assert_eq!(
                    release_row_press(&mut pending, true, Some(action), Some(press())),
                    None
                );
            }
        }
    }

    #[test]
    fn manual_mute_requires_one_verified_live_session() {
        let mut v = View {
            armed: true,
            healthy: true,
            ..Default::default()
        };
        v.settings.level_setup_completed = true;
        let key = ["one".to_owned()];
        v.sessions.push(crate::engine::SessionView {
            key: key[0].clone(),
            exe_path: r"C:\Games\test.exe".into(),
            identity_verified: true,
            ..Default::default()
        });
        let available =
            |v: &View| mute_session(v, 0, &key).is_some_and(|s| can_mute_session(v, s, true));
        assert!(available(&v));
        assert!(mute_session(&v, 0, &[]).is_none());
        assert!(mute_session(&v, 0, &["one".into(), "two".into()]).is_none());
        assert!(mute_session(&v, 1, &key).is_none());
        v.armed = false;
        assert!(!available(&v));
        v.armed = true;
        v.bypass = true;
        assert!(!available(&v));
        v.bypass = false;
        v.healthy = false;
        assert!(!available(&v));
        v.healthy = true;
        v.sessions[0].auto_muted = true;
        v.sessions[0].muted = true;
        assert!(!available(&v));
        assert!(mute_session(&v, 0, &key).is_some_and(|s| can_mute_session(&v, s, false)));
        v.sessions[0].auto_muted = false;
        v.sessions[0].muted = false;
        v.sessions[0].identity_verified = false;
        assert!(!available(&v));
        v.sessions[0].identity_verified = true;
        v.sessions.push(v.sessions[0].clone());
        assert!(!available(&v));
    }

    #[test]
    fn unverified_live_row_cannot_choose_action_or_volume() {
        let path = normalize_path(r"C:\Games\game.exe");
        let view = View {
            sessions: vec![
                crate::engine::SessionView {
                    key: "unverified".into(),
                    exe_path: path.clone(),
                    identity_verified: false,
                    volume: 1.0,
                    ..Default::default()
                },
                crate::engine::SessionView {
                    key: "verified".into(),
                    exe_path: path,
                    identity_verified: true,
                    volume: 0.25,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let rows = entries(&view, 0);
        let unverified = rows.iter().find(|r| r.key == "unverified").unwrap();
        let verified = rows.iter().find(|r| r.key == "verified").unwrap();
        assert_eq!(unverified.cells[1], "読み取り専用");
        for action in [
            Action::Enable,
            Action::Ignore,
            Action::Mute,
            Action::Measure,
            Action::Slider(1),
            Action::Undo,
            Action::Reference,
        ] {
            assert!(!row_eligible(&view, true, unverified, action));
        }
        assert!(row_eligible(&view, true, verified, Action::Enable));
        let mixed = ["verified".to_owned(), "unverified".to_owned()];
        assert_eq!(keyboard_selection_volume(&rows, &mixed, unverified, 0), 25);
        assert_eq!(
            keyboard_selection_volume(&rows, &mixed[..1], verified, 0),
            25
        );
        assert_eq!(
            keyboard_selection_volume(&rows, &mixed[1..], unverified, 0),
            manual_default(0)
        );
        assert_eq!(
            selected_volume(
                &rows,
                &["verified".into(), "unverified".into()],
                "unverified"
            ),
            Some(25)
        );
    }

    #[test]
    fn failed_property_preparation_cannot_enter_ready_wait() {
        let result = prepare_then_wait(
            || Err("mode property unavailable".to_owned()),
            || -> Result<(), String> { panic!("cannot signal READY after preparation failed") },
        );
        assert_eq!(result, Err("mode property unavailable".to_owned()));
    }

    #[test]
    fn provisional_ui_accepts_unhealthy_activation_after_healthy_ready() {
        let mut ready = false;
        let mut view = View::default();
        assert!(!observe_provisional_view(&mut ready, &view, || panic!(
            "unhealthy READY"
        )));
        assert!(!ready);
        view.healthy = true;
        let mut marked = false;
        assert!(!observe_provisional_view(&mut ready, &view, || marked = true));
        assert!(ready && marked);
        view.healthy = false;
        assert!(!observe_provisional_view(&mut ready, &view, || panic!(
            "repeated READY"
        )));
        view.activated = true;
        assert!(observe_provisional_view(&mut ready, &view, || panic!(
            "repeated READY"
        )));
    }

    #[test]
    fn update_confirmation_releases_ui_borrow_and_dispatches_once() {
        UPDATE_CONFIRM.with(|pending| {
            *pending.borrow_mut() = Some(UpdateConfirm {
                owner: null_mut(),
                offer: update::Offer::new("1.0.0"),
            });
        });
        STATE.with(|state| {
            let _borrow = state.borrow_mut();
            present_update(|_| panic!("modal under UI borrow"), |_| unreachable!());
        });
        let resolves = Cell::new(0);
        present_update(
            |_| {
                assert!(STATE.with(|state| state.try_borrow_mut().is_ok()));
                assert!(UPDATE_MODAL.with(Cell::get));
                present_update(|_| panic!("duplicate modal"), |_| unreachable!());
                true
            },
            |_| resolves.set(resolves.get() + 1),
        );
        present_update(|_| unreachable!(), |_| unreachable!());
        assert_eq!(resolves.get(), 1);
        assert!(!UPDATE_MODAL.with(Cell::get));
    }

    #[test]
    fn post_commit_keeps_healthy_view_without_duplicate_publication() {
        let (tx, rx) = crate::view_mailbox::mailbox();
        let view = View {
            healthy: true,
            armed: true,
            ..View::default()
        };
        assert_eq!(newest_view(&rx, Some(view.clone())), Ok(Some(view.clone())));
        let later = View {
            status: "new".into(),
            ..view.clone()
        };
        assert_eq!(tx.publish(&later), crate::view_mailbox::Publish::Published);
        assert_eq!(newest_view(&rx, Some(view)), Ok(Some(later)));
        assert_eq!(newest_view(&rx, None), Ok(None));
    }

    #[test]
    fn hotkey_changes_stage_registration_before_replacing_working_bindings() {
        let measure = "Ctrl+Alt+F11";
        let unexpected = |_, _| panic!("must not attempt registration");
        for candidate in ["F12", "f12"] {
            assert!(plan_hotkey_change(measure, candidate, true, true, unexpected).is_err());
            assert!(plan_hotkey_change(measure, candidate, false, false, unexpected).is_err());
        }
        assert!(plan_hotkey_change(measure, "F8", true, true, |_, _| false).is_err());
        assert_eq!(
            plan_hotkey_change(measure, "F8", true, true, |m, v| {
                (m, v) == (MOD_NOREPEAT, u32::from(VK_F8))
            }),
            Ok(Some(true))
        );
        assert_eq!(
            plan_hotkey_change(measure, "", true, true, unexpected),
            Ok(Some(false))
        );
        assert_eq!(
            plan_hotkey_change(measure, "Alt+Ctrl+F11", true, true, unexpected),
            Ok(None)
        );
        assert_eq!(
            plan_hotkey_change(measure, "F8", false, false, unexpected),
            Ok(None)
        );
    }

    #[test]
    fn high_precision_wheel_accumulates_per_list_and_cancels_opposite_deltas() {
        let mut lists = [0; 4];
        for _ in 0..3 {
            assert_eq!(wheel_rows(&mut lists[0], 30), 0);
        }
        assert_eq!(wheel_rows(&mut lists[2], -30), 0);
        assert_eq!(wheel_rows(&mut lists[0], 30), -3);
        assert_eq!(wheel_rows(&mut lists[2], 30), 0);
        assert_eq!(lists, [0; 4]);
        assert_eq!(wheel_rows(&mut lists[2], -240), 6);
    }

    #[test]
    fn capture_requires_fresh_keypress() {
        for key in [VK_RETURN, VK_SPACE] {
            assert!(keydown_allowed(key, false, false));
            assert!(!keydown_allowed(key, true, true));
            assert!(keydown_allowed(key, true, false));
        }
        assert!(keydown_allowed(VK_DOWN, false, true));
    }

    #[test]
    fn shift_arrow_range_starts_at_pre_move_focus_and_preserves_anchor() {
        assert_eq!(arrow_range(0, 1, None), (0, 0..=1));
        assert_eq!(arrow_range(1, 2, Some(0)), (0, 0..=2));
        assert_eq!(arrow_range(2, 1, Some(0)), (0, 0..=1));
        assert_eq!(arrow_range(3, 2, None), (3, 2..=3));
    }

    #[test]
    fn overlay_trace_logs_path_changes_without_logging_normalized_duplicates() {
        let trace = |path| PopupTrace {
            pid: 123,
            path: normalize_path(path),
            remeasuring: true,
            state: "measuring",
        };
        let first = trace("C:/Games/Game.exe");
        let equivalent = trace(r"c:\games\.\game.exe");
        let replacement = trace("C:/Other/Game.exe");
        assert!(should_log_popup_trace(None, &first));
        assert!(!should_log_popup_trace(Some(&first), &equivalent));
        assert!(should_log_popup_trace(Some(&first), &replacement));
    }

    #[test]
    fn overlay_hide_diagnostics_distinguish_focus_from_completion() {
        let trace = PopupTrace {
            pid: 123,
            path: "test.exe".into(),
            remeasuring: true,
            state: "measuring",
        };
        let mut v = View {
            armed: true,
            healthy: true,
            ..View::default()
        };
        v.reasons.insert(trace.path.clone(), "再計測完了".into());
        assert_eq!(
            popup_hide_reason(Some(&v), &trace, 42),
            "foreground_changed"
        );
        assert_eq!(
            popup_hide_reason(Some(&v), &trace, 123),
            "measurement_complete"
        );
        for (label, expected) in [
            (
                "再計測完了（この再生セッションのみ）",
                "measurement_complete",
            ),
            (
                "再計測完了（ゲームの記憶音量に保存）",
                "measurement_complete",
            ),
            ("計測完了・音量を反映中", "applying"),
            ("再計測を中止しました", "target_changed"),
        ] {
            v.reasons.insert(trace.path.clone(), label.into());
            assert_eq!(
                popup_hide_reason(Some(&v), &trace, 123),
                expected,
                "{label}"
            );
        }
        v.bypass = true;
        assert_eq!(popup_hide_reason(Some(&v), &trace, 123), "control_disabled");
    }
    #[test]
    fn update_click_uses_displayed_action() {
        use update::Status::*;
        for stale in [Idle, Checking, Current, Installing, Error("offline".into())] {
            let old_click = update_action(&stale);
            let new_click = update_action(&Available("1.0.1".into()));
            assert_eq!(old_click, Action::Check);
            assert_eq!(new_click, Action::Install);
        }
    }
    #[test]
    fn python_bindings() {
        assert_eq!(
            shortcut("Ctrl+Alt+F10"),
            Some((MOD_NOREPEAT | MOD_CONTROL | MOD_ALT, 0x79))
        );
        assert_eq!(shortcut("shift + A"), None);
        for s in ["", "None", "ctrl", "F25", "ctrl+f1+a"] {
            assert!(shortcut(s).is_none());
        }
    }
    #[test]
    fn target_slider_keeps_latest_position_until_matching_ack() {
        let mut display = SliderDisplay::default();
        let first = display.request(-40.);
        let second = display.request(-45.);
        display.acknowledge(first);
        assert_eq!(display.value(-40.), -45.);
        display.acknowledge(second);
        assert_eq!(display.value(-43.), -43.);
    }
    #[test]
    fn painted_row_keeps_its_identity_after_refresh() {
        let row = |key: &str| Entry {
            actionable: true,
            key: key.into(),
            path: key.into(),
            volume: 20,
            enabled: true,
            mute: false,
            cells: Vec::new(),
        };
        let displayed = vec![(0, "a".into()), (1, "b".into())];
        let updated = [row("new"), row("b"), row("a")];
        assert_eq!(rendered_row(&displayed, &updated, 0), Some(2));
        assert_eq!(rendered_row(&displayed, &updated[..2], 0), None);
        assert_eq!(rendered_row(&displayed, &updated, 1), Some(1));
    }
    #[test]
    fn moving_to_a_context_row_leaves_hotkey_capture() {
        let displayed = [(0, "stale".into()), (1, "current".into())];
        let rows = [Entry {
            actionable: true,
            key: "current".into(),
            path: "current.exe".into(),
            volume: 20,
            enabled: true,
            mute: false,
            cells: Vec::new(),
        }];
        let mut capture = Some(1);
        assert_eq!(accept_row_context(&displayed, &rows, 0, &mut capture), None);
        assert_eq!(capture, Some(1));
        assert_eq!(
            accept_row_context(&displayed, &rows, 1, &mut capture),
            Some((0, true))
        );
        assert_eq!(capture, None);
        assert_eq!(
            accept_row_context(&displayed, &rows, 1, &mut capture),
            Some((0, false))
        );
    }

    #[test]
    fn row_focus_and_slider_follow_stable_keys() {
        let rows = [
            Entry {
                actionable: true,
                key: "b".into(),
                path: "b".into(),
                volume: 100,
                enabled: true,
                mute: false,
                cells: Vec::new(),
            },
            Entry {
                actionable: true,
                key: "a".into(),
                path: "a".into(),
                volume: 20,
                enabled: true,
                mute: false,
                cells: Vec::new(),
            },
        ];
        let mut selection = vec!["a".into(), "b".into()];
        assert_eq!(selected_volume(&rows, &selection, "b"), Some(100));
        selection.pop();
        assert_eq!(selected_volume(&rows, &selection, "b"), Some(20));
        assert_eq!(selected_volume(&rows, &[], "b"), None);
        let painted = [(0, "b".into()), (1, "a".into())];
        assert_eq!(painted_index(&painted, "a"), Some(1));
        assert_eq!(painted_index(&painted[..1], "a"), None);
    }

    #[test]
    fn indexed_selection_matches_linear_reference() {
        for n in [0, 1, 1000] {
            let rows: Vec<_> = (0..n)
                .map(|i| Entry {
                    actionable: i % 7 == 0,
                    key: (i / 2).to_string(),
                    path: String::new(),
                    volume: i % 101,
                    enabled: true,
                    mute: false,
                    cells: Vec::new(),
                })
                .collect();
            let selection: Vec<_> = (0..n).rev().map(|i| i.to_string()).collect();
            for selected in [&selection[..], &selection[..selection.len().min(1)]] {
                for preferred in ["missing", "10", "0"] {
                    let volume = |key: &str| {
                        rows.iter()
                            .find(|r| r.actionable && r.key == key)
                            .map(|r| r.volume)
                    };
                    let before = selected
                        .iter()
                        .find(|key| *key == preferred)
                        .and_then(|key| volume(key))
                        .or_else(|| selected.iter().rev().find_map(|key| volume(key)));
                    assert_eq!(selected_volume(&rows, selected, preferred), before);
                }
            }
        }
    }

    #[test]
    fn single_offscreen_selection_stays_visible_in_footer() {
        let selected = vec!["first".to_string()];
        let included = [(0, "first".into()), (1, "second".into())];
        assert_eq!(selection_label(&selected, &included), None);
        assert_eq!(
            selection_label(&selected, &included[1..]).as_deref(),
            Some("画面外 1件")
        );
    }

    #[test]
    fn rule_removal_requires_a_current_painted_selection() {
        for entries in [["C:/Games", "D:/Games"], ["game.exe", "second.exe"]] {
            let current = entries.map(str::to_owned);
            let selected = Some(entries[0]);
            assert_eq!(
                visible_rule_selection(selected, &current[..1], &current),
                selected
            );
            assert_eq!(
                visible_rule_selection(selected, &current[1..], &current),
                None
            );
            assert_eq!(
                visible_rule_selection(selected, &current[..1], &current[1..]),
                None
            );
            assert_eq!(visible_rule_selection(None, &current, &current), None);
        }
    }

    #[test]
    fn rule_removal_help_names_the_action_and_selection() {
        assert_eq!(
            removal_help("対象フォルダ", Some(r"C:\Games")),
            r"対象フォルダを削除：C:\Games"
        );
        assert_eq!(removal_help("除外ルール", None), "除外ルールを削除：未選択");
    }

    #[test]
    fn exclusion_scope_lists_other_paths_once_and_respects_full_path_rules() {
        let a = normalize_path(r"C:\A\Foo.exe");
        let b = normalize_path(r"D:\B\Foo.exe");
        let mut v = View::default();
        for (i, path) in [&a, &a, &b, &b].iter().enumerate() {
            v.sessions.push(crate::engine::SessionView {
                identity_verified: true,
                key: i.to_string(),
                exe_path: path.to_string(),
                ..Default::default()
            });
        }
        assert_eq!(
            other_exclusion_paths(&v, std::slice::from_ref(&a), ExclusionChange::AddName),
            vec![b.clone()]
        );
        assert!(
            other_exclusion_paths(&v, &[a.clone(), b.clone()], ExclusionChange::AddName).is_empty()
        );
        assert!(
            other_exclusion_paths(&v, std::slice::from_ref(&a), ExclusionChange::ReAdd).is_empty()
        );
        v.settings.exclude_exes.push("foo.exe".into());
        assert_eq!(
            other_exclusion_paths(&v, std::slice::from_ref(&a), ExclusionChange::ReAdd),
            vec![b.clone()]
        );
        v.settings.exclude_exes.push(a.clone());
        assert!(
            other_exclusion_paths(&v, std::slice::from_ref(&a), ExclusionChange::RemoveRule)
                .is_empty()
        );
        assert_eq!(
            other_exclusion_paths(&v, &["foo.exe".into()], ExclusionChange::RemoveRule),
            vec![b.clone()]
        );
        v.settings.exclude_exes.push("FOO.EXE".into());
        assert!(
            other_exclusion_paths(&v, &["foo.exe".into()], ExclusionChange::RemoveRule).is_empty()
        );
        v.settings.exclude_exes.push(b);
        assert!(other_exclusion_paths(&v, &[a], ExclusionChange::ReAdd).is_empty());
    }

    #[test]
    fn reference_and_enable_help_describe_each_tab() {
        assert_eq!(
            tip(Action::Reference, true),
            "「目標基準に設定」は、選んだ再生セッションの計測値と現在音量を使います。複数選択時は操作可能なフォーカス行を優先し、なければ操作可能な先頭の 1 件を使います。"
        );
        assert_eq!(
            tip(Action::Reference, false),
            "「目標基準に設定」は、選んだゲームの計測値と記憶音量を使います。複数選択時は操作可能なフォーカス行を優先し、なければ操作可能な先頭の 1 件を使います。"
        );
        assert_eq!(
            tip(Action::Enable, true),
            "選択したアプリを音量管理の対象に追加し、有効にします。"
        );
        assert_eq!(
            tip(Action::Enable, false),
            "選択したゲームの音量管理を有効/無効に切り替えます。"
        );
    }

    #[test]
    fn live_operations_address_the_selected_device_session() {
        let path = normalize_path(r"C:\Games\Foo.exe");
        let mut v = View {
            armed: true,
            healthy: true,
            can_undo: vec![path.clone()],
            can_undo_sessions: vec!["second".into()],
            ..Default::default()
        };
        v.settings.level_setup_completed = true;
        v.sessions.push(crate::engine::SessionView {
            identity_verified: true,
            key: "first".into(),
            exe_path: path.clone(),
            active: true,
            enabled: true,
            ..Default::default()
        });
        v.sessions.push(crate::engine::SessionView {
            identity_verified: true,
            key: "second".into(),
            exe_path: path.clone(),
            active: true,
            enabled: true,
            ..Default::default()
        });
        let rows = entries(&v, 0);
        let second = rows
            .iter()
            .find(|row| row.key == "second")
            .expect("second device");
        let first = rows
            .iter()
            .find(|row| row.key == "first")
            .expect("first device");
        assert!(
            matches!(selected_row_command(&v, true, second, Action::Measure), Some(Command::RemeasureSession(key)) if key == "second")
        );
        assert!(
            matches!(selected_row_command(&v, true, second, Action::Reference), Some(Command::TargetFromSession(key)) if key == "second")
        );
        assert!(
            matches!(selected_row_command(&v, true, second, Action::Undo), Some(Command::UndoSession(key)) if key == "second")
        );
        assert!(selected_row_command(&v, true, first, Action::Undo).is_none());
        assert!(row_eligible(&v, true, second, Action::Slider(1)));
        assert!(
            matches!(selected_row_command(&v, false, second, Action::Measure), Some(Command::Remeasure(p)) if p == path)
        );
        v.sessions[1].active = false;
        v.sessions[1].remeasure_block = Some("再計測できる対象ゲームの音声がありません");
        assert!(selected_row_command(&v, true, second, Action::Measure).is_none());
        assert!(selected_row_command(&v, false, second, Action::Measure).is_some());
        v.sessions[0].enabled = false;
        let in_display_order = entries(&v, 0);
        let selected = ["first", "second"];
        let first_eligible = in_display_order
            .iter()
            .filter(|row| selected.contains(&row.key.as_str()))
            .find(|row| row_eligible(&v, true, row, Action::Reference));
        assert_eq!(first_eligible.map(|row| row.key.as_str()), Some("second"));
    }

    #[test]
    fn scrollbar_maps_all_rows_and_keeps_drag_offset() {
        let bar = ScrollBar {
            track: rect(100, 50, 15, 120),
            thumb: rect(100, 90, 15, 20),
            max_top: 40,
        };
        assert_eq!(bar.top_for(60, 10), 0);
        assert_eq!(bar.top_for(110, 10), 20);
        assert_eq!(bar.top_for(160, 10), 40);
        assert_eq!(bar.top_for(170, 10), 40);
    }

    #[test]
    fn dialog_help_is_forwarded_only_on_the_same_known_thread() {
        assert!(dialog_help_forward(VK_F1, 10, 10));
        assert!(!dialog_help_forward(VK_F1, 10, 20));
        assert!(!dialog_help_forward(VK_F1, 0, 0));
        assert!(!dialog_help_forward(VK_F10, 10, 10));
    }

    #[test]
    fn local_hotkey_recognizes_only_exact_help_and_context_bindings() {
        let payload = |mods: u32, vk: u16| ((u32::from(vk) << 16) | mods) as LPARAM;
        assert_eq!(local_hotkey(payload(0, VK_F1)), Some(VK_F1));
        assert_eq!(local_hotkey(payload(MOD_SHIFT, VK_F10)), Some(VK_F10));
        assert_eq!(local_hotkey(payload(MOD_CONTROL, VK_F1)), None);
        assert_eq!(local_hotkey(payload(MOD_CONTROL | MOD_SHIFT, VK_F10)), None);
        assert_eq!(local_hotkey(payload(MOD_CONTROL, 65)), Some(65));
        assert_eq!(
            local_hotkey(payload(MOD_CONTROL | MOD_NOREPEAT, 65)),
            Some(65)
        );
        assert_eq!(local_hotkey(payload(MOD_CONTROL | MOD_ALT, 65)), None);
        assert_eq!(local_hotkey(payload(MOD_CONTROL | MOD_SHIFT, 65)), None);
    }

    #[test]
    fn select_all_uses_session_keys_live_and_game_keys_when_remembered() {
        let mut v = View::default();
        let path = normalize_path(r"C:\Games\Example.exe");
        v.settings.games.insert(path.clone(), Default::default());
        for key in ["first-device", "second-device"] {
            v.sessions.push(crate::engine::SessionView {
                identity_verified: true,
                key: key.into(),
                exe_path: path.clone(),
                ..Default::default()
            });
        }
        let (live, _) = all_rows_selection(&v, 0, "").unwrap();
        assert_eq!(live.len(), 2);
        assert!(live.iter().any(|key| key == "first-device"));
        assert!(live.iter().any(|key| key == "second-device"));
        assert_eq!(all_rows_selection(&v, 1, "").unwrap().0, vec![path]);
        assert!(all_rows_selection(&v, 2, "").is_none());
    }

    #[test]
    fn global_hotkeys_do_not_consume_unmodified_typing_keys() {
        for key in ["Tab", "Enter", "Space", "A", "2", "Left", "Delete"] {
            assert!(shortcut(key).is_none(), "{key}");
        }
        for key in ["Shift+A", "Shift+1", "Shift+Space", "Shift+Tab"] {
            assert!(shortcut(key).is_none(), "{key}");
        }
        assert!(shortcut("Shift+F11").is_some());
        assert_eq!(shortcut("F11"), Some((MOD_NOREPEAT, 122)));
        assert!(shortcut("Ctrl+Alt+F11").is_some());
        assert_eq!(shortcut("F12"), None);
        assert_eq!(
            shortcut("Ctrl+F12"),
            Some((MOD_NOREPEAT | MOD_CONTROL, 123))
        );
        assert_eq!(shortcut("Shift+F12"), Some((MOD_NOREPEAT | MOD_SHIFT, 123)));
        assert!(shortcut("Ctrl+Tab").is_some());
        assert!(shortcut("Alt+F4").is_none());
        assert!(shortcut("Ctrl+Alt+F4").is_some());
    }

    #[test]
    fn selection_help_and_targets_distinguish_focus_from_actions() {
        let v = View::default();
        let enabled = sample_game("on.exe", true, true);
        let disabled = sample_game("off.exe", false, false);
        assert_eq!(
            selection_target_state(&v, true, Action::Enable, [&enabled].into_iter()),
            Some(true)
        );
        assert_eq!(
            selection_target_state(&v, false, Action::Enable, [&enabled].into_iter()),
            Some(false)
        );
        assert_eq!(
            selection_target_state(&v, false, Action::Enable, [&enabled, &disabled].into_iter()),
            Some(true)
        );
        assert_eq!(
            selection_target_state(&v, true, Action::Mute, [&enabled].into_iter()),
            None
        );
        assert_eq!(
            selection_target_state(&v, false, Action::Mute, [&enabled, &disabled].into_iter()),
            Some(true)
        );
        assert_eq!(
            selection_help(2, Some(false)),
            "フォーカス行：未選択（2 件選択中）"
        );
    }

    #[test]
    fn live_mute_direction_excludes_apps_not_registered_as_games() {
        let mut v = View::default();
        v.settings.level_setup_completed = true;
        let registered = sample_game("registered.exe", true, true);
        let unregistered = sample_game("unregistered.exe", false, false);
        v.settings
            .games
            .insert(registered.path.clone(), Default::default());
        let eligible = [&registered, &unregistered]
            .into_iter()
            .filter(|r| row_eligible(&v, true, r, Action::Mute));
        assert!(!toggle_on(eligible, |r| r.mute));
        assert!(!row_eligible(&v, true, &unregistered, Action::Mute));
        assert!(!row_eligible(&v, true, &unregistered, Action::Slider(1)));
        assert!(row_eligible(&v, true, &unregistered, Action::Enable));
    }

    #[test]
    fn slider_arrows_follow_the_level_setup_convention() {
        assert!(slider_up(VK_RIGHT));
        assert!(slider_up(VK_UP));
        assert!(!slider_up(VK_LEFT));
        assert!(!slider_up(VK_DOWN));
    }

    #[test]
    fn remembered_volume_save_only_dispatches_to_eligible_games() {
        let mut v = View::default();
        let enabled = sample_game("enabled.exe", true, false);
        let disabled = sample_game("disabled.exe", false, false);
        let excluded = sample_game("excluded.exe", true, false);
        v.settings.exclude_exes.push(excluded.path.clone());
        let rows = [&enabled, &disabled, &excluded];
        assert_eq!(
            selection_eligibility(&v, false, Action::Slider(1), rows.into_iter()),
            (1, 3)
        );
        assert_eq!(partial_label("save", 1, 3), "save 1/3");
        assert!(row_eligible(&v, false, &enabled, Action::Slider(1)));
        assert!(!row_eligible(&v, false, &disabled, Action::Slider(1)));
        assert!(!row_eligible(&v, false, &excluded, Action::Slider(1)));
        v.bypass = true;
        assert!(!row_eligible(&v, false, &enabled, Action::Slider(1)));
    }

    #[test]
    fn unlock_eligibility_preserves_excluded_profiles_and_explicit_disabled_unlock() {
        let mut v = View::default();
        let a = "a.exe";
        let b = "b.exe";
        v.settings.games.insert(a.into(), Default::default());
        v.settings.games.insert(
            b.into(),
            crate::config::GameSettings {
                enabled: false,
                ..Default::default()
            },
        );
        v.settings.exclude_exes.push(a.into());
        let rows = entries(&v, 1);
        let excluded = rows.iter().find(|r| r.path == a).unwrap();
        assert_eq!(
            selection_eligibility(&v, false, Action::Unlock, [excluded].into_iter()),
            (0, 1)
        );
        let eligible = rows
            .iter()
            .filter(|r| row_eligible(&v, false, r, Action::Unlock));
        assert_eq!(eligible.map(|r| r.path.as_str()).collect::<Vec<_>>(), [b]);
        let (n, total) = selection_eligibility(&v, false, Action::Unlock, rows.iter());
        assert_eq!(partial_label("固定解除", n, total), "固定解除 1/2");
        v.settings.exclude_exes.clear();
        assert_eq!(
            selection_eligibility(&v, false, Action::Unlock, entries(&v, 1).iter()),
            (2, 2)
        );
    }
    fn sample_game(key: &str, enabled: bool, mute: bool) -> Entry {
        Entry {
            actionable: true,
            key: key.into(),
            path: key.into(),
            enabled,
            mute,
            volume: 20,
            cells: vec![key.into()],
        }
    }

    #[test]
    fn delete_shortcut_requires_visible_selected_remembered_row() {
        let selected = vec!["first".to_string(), "second".to_string()];
        assert!(delete_shortcut(
            1,
            Some(Action::Row(0)),
            Some("first"),
            &selected
        ));
        assert!(!delete_shortcut(
            0,
            Some(Action::Row(0)),
            Some("first"),
            &selected
        ));
        assert!(!delete_shortcut(
            1,
            Some(Action::Slider(0)),
            Some("first"),
            &selected
        ));
        assert!(!delete_shortcut(1, None, Some("first"), &selected));
        assert!(!delete_shortcut(
            1,
            Some(Action::Row(0)),
            Some("unselected"),
            &selected
        ));
    }

    #[test]
    fn remembered_removal_names_targets_and_cancel_sends_nothing() {
        let rows = [
            sample_game("First", true, false),
            sample_game("Second", false, false),
            sample_game("Third", true, true),
        ];
        let selected = vec!["Second".into(), "Third".into(), "Missing".into()];
        let pending = remembered_removals(&rows, &selected);
        let question = removal_question(&pending);
        assert!(
            question.contains("2 件") && question.contains("Second") && question.contains("Third")
        );
        assert!(!question.contains("First") && !question.contains("Missing"));
    }

    #[test]
    fn same_name_removal_targets_show_the_full_selected_path() {
        let mut first = sample_game("Game.exe", true, false);
        let mut second = sample_game("Game.exe", true, false);
        first.path = r"c:\first\game.exe".into();
        second.path = r"c:\second\game.exe".into();
        second.key = second.path.clone();
        let selected = vec![second.key.clone()];
        let rows = [first, second];
        let pending = remembered_removals(&rows, &selected);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].path, rows[1].path);
        let question = removal_question(&pending);
        assert!(question.contains("Game.exe"));
        assert!(question.contains(&rows[1].path));
        assert!(!question.contains(&rows[0].path));
        let long = format!(r"c:\{}\game.exe", "長".repeat(130));
        assert_eq!(local_target_path(&long).replace("\n    ", ""), long);
        assert!(!local_target_path("a\nb").contains('\n'));
    }

    #[test]
    fn removal_prompt_releases_state_and_never_resolves_cancel() {
        REMOVAL.with(|pending| {
            *pending.borrow_mut() = Some(Removal {
                owner: null_mut(),
                paths: vec!["game.exe".into()],
                question: "test".into(),
            });
        });
        present_removal(
            |request| {
                assert_eq!(request.question, "test");
                STATE.with(|s| assert!(s.try_borrow_mut().is_ok()));
                assert!(REMOVAL_MODAL.with(Cell::get));
                present_removal(
                    |_| panic!("duplicate prompt"),
                    |_| panic!("duplicate resolve"),
                );
                false
            },
            |_| panic!("cancelled removal"),
        );
        assert!(!REMOVAL_MODAL.with(Cell::get));
    }

    #[test]
    fn nested_removal_dispatch_preserves_pending_request_until_state_is_released() {
        REMOVAL.with(|pending| {
            *pending.borrow_mut() = Some(Removal {
                owner: null_mut(),
                paths: vec!["game.exe".into()],
                question: "test".into(),
            });
        });
        STATE.with(|state| {
            let _outer = state.borrow_mut();
            present_removal(
                |_| panic!("presented while STATE was borrowed"),
                |_| panic!("resolved while STATE was borrowed"),
            );
            assert!(REMOVAL.with(|pending| pending.borrow().is_some()));
        });
        let shown = Cell::new(false);
        present_removal(
            |_| {
                shown.set(true);
                false
            },
            |_| panic!("cancelled removal"),
        );
        assert!(shown.get());
        assert!(REMOVAL.with(|pending| pending.borrow().is_none()));
    }

    #[test]
    fn accepted_removal_requires_original_paths_and_an_armed_view() {
        let request = Removal {
            owner: null_mut(),
            paths: vec!["a.exe".into()],
            question: String::new(),
        };
        let selection = ["a.exe".into()];
        let mut view = View {
            activated: true,
            armed: true,
            ..View::default()
        };
        view.settings
            .games
            .insert("a.exe".into(), Default::default());
        assert!(removal_still_current(&request, &view, 1, &selection));
        assert!(!removal_still_current(&request, &view, 0, &selection));
        assert!(!removal_still_current(
            &request,
            &view,
            1,
            &["b.exe".into()]
        ));
        view.armed = false;
        assert!(!removal_still_current(&request, &view, 1, &selection));
        view.armed = true;
        view.activated = false;
        assert!(!removal_still_current(&request, &view, 1, &selection));
        view.activated = true;
        view.settings.games.clear();
        assert!(!removal_still_current(&request, &view, 1, &selection));
    }

    #[test]
    fn mixed_toggles_do_not_depend_on_selection_order() {
        let a = sample_game("A", true, false);
        let b = sample_game("B", false, true);
        for rows in [[&a, &b], [&b, &a]] {
            assert!(toggle_on(rows.into_iter(), |r| r.enabled));
            assert!(toggle_on(rows.into_iter(), |r| r.mute));
        }
        assert!(!toggle_on([&a, &a].into_iter(), |r| r.enabled));
        assert!(toggle_on([&b, &b].into_iter(), |r| r.enabled));
        assert!(!toggle_on([&b, &b].into_iter(), |r| r.mute));
        assert!(toggle_on([&a, &a].into_iter(), |r| r.mute));
    }

    #[test]
    fn hit_boxes_share_edges_not_clicks() {
        assert!(!inside(&rect(5, 5, 10, 10), 15, 10));
        assert!(inside(&rect(15, 5, 10, 10), 15, 10));
    }
    #[test]
    fn tab_switch_drops_old_page_focus_but_keeps_common_and_explicit_tab_focus() {
        use Action::*;
        for old in [
            Rule(0, 0),
            Rule(1, 0),
            Row(0),
            Slider(1),
            DelIgnore,
            AllAudio,
        ] {
            assert_eq!(tab_focus_after_switch(Some(old), 0), Some(Tab(0)));
        }
        for old in [None, Some(Tips), Some(Slider(0)), Some(Tab(1))] {
            assert_eq!(tab_focus_after_switch(old, 2), old);
        }
    }

    #[test]
    fn tabs_preserve_game_defaults_and_exclusion() {
        let mut v = View::default();
        let path = normalize_path(r"C:\Games\Example.exe");
        v.settings.games.insert(
            path.clone(),
            crate::config::GameSettings {
                enabled: true,
                manual_volume: Some(0.2),
                measured_lufs: Some(-30.),
                ..Default::default()
            },
        );
        v.sessions.push(crate::engine::SessionView {
            identity_verified: true,
            key: "1".into(),
            exe_path: path.clone(),
            reference_lufs: Some(-30.),
            volume: 0.375,
            active: true,
            ..Default::default()
        });
        v.settings.hide_ignored = false;
        let rows = entries(&v, 0);
        assert_eq!(rows[0].cells[2], "38%");
        assert_eq!(rows[0].cells[3], "20%");
        assert_eq!(rows[0].cells[4], "-30.0");
        v.settings.exclude_exes.push("EXAMPLE.EXE".into());
        v.settings.hide_ignored = true;
        assert!(entries(&v, 0).is_empty());
        let remembered = entries(&v, 1);
        assert_eq!(remembered[0].key, path);
        assert_eq!(remembered[0].volume, 20);
        assert_eq!(remembered[0].cells.len(), 8);
    }

    #[test]
    fn live_rows_show_mixer_priority_without_changing_remembered_state() {
        let mut v = View::default();
        let path = normalize_path(r"C:\Games\Example.exe");
        v.settings.games.insert(
            path.clone(),
            crate::config::GameSettings {
                enabled: true,
                fixed_volume: Some(0.3),
                ..Default::default()
            },
        );
        for (key, mixer_priority, volume) in [("preferred", true, 0.8), ("normal", false, 1.)] {
            v.sessions.push(crate::engine::SessionView {
                identity_verified: true,
                enabled: true,
                active: true,
                key: key.into(),
                exe_path: path.clone(),
                mixer_priority,
                volume,
                ..Default::default()
            });
        }
        let states = |view: &View| {
            let rows = entries(view, 0);
            let preferred = rows.iter().find(|r| r.key == "preferred").unwrap();
            let normal = rows.iter().find(|r| r.key == "normal").unwrap();
            (preferred.cells[1].clone(), normal.cells[1].clone())
        };
        assert_eq!(states(&v), ("ミキサー優先".into(), "自動固定".into()));
        assert_eq!(entries(&v, 1)[0].cells[4], "自動固定");
        v.settings.games.get_mut(&path).unwrap().fixed_volume = None;
        assert_eq!(states(&v), ("ミキサー優先".into(), "待機中".into()));
        v.sessions[0].session_fixed = true;
        assert_eq!(states(&v).0, "個別固定");
        v.sessions[0].session_fixed = false;
        v.sessions[0].muted = true;
        assert_eq!(states(&v).0, "ミュート");
        v.sessions[0].muted = false;
        v.measurement_session_keys
            .insert(path.clone(), "preferred".into());
        v.overlay = Some(crate::engine::OverlayView {
            exe_path: path,
            samples: 12,
            total: 60,
            remeasuring: true,
            ..Default::default()
        });
        assert!(states(&v).0.starts_with("再計測中"));
    }

    #[test]
    fn live_rows_show_only_their_own_session_override_reason() {
        let mut v = View::default();
        let path = normalize_path(r"C:\Games\Example.exe");
        v.settings.games.insert(
            path.clone(),
            crate::config::GameSettings {
                enabled: true,
                fixed_volume: Some(0.2),
                ..Default::default()
            },
        );
        v.reasons.insert(path.clone(), "ゲームの記憶音量".into());
        for (key, session_fixed) in [("fixed", true), ("sibling", false)] {
            v.sessions.push(crate::engine::SessionView {
                identity_verified: true,
                key: key.into(),
                exe_path: path.clone(),
                active: true,
                enabled: true,
                session_fixed,
                session_reason: session_fixed.then(|| "選択したセッションだけ変更".into()),
                ..Default::default()
            });
        }
        let rows = entries(&v, 0);
        let fixed = rows.iter().find(|r| r.key == "fixed").unwrap();
        let sibling = rows.iter().find(|r| r.key == "sibling").unwrap();
        assert_eq!(fixed.cells[1], "個別固定");
        assert_eq!(fixed.cells[5], "選択したセッションだけ変更");
        assert_eq!(sibling.cells[1], "自動固定");
        assert!(sibling.cells[5].is_empty());
        assert_eq!(fixed.cells[3], "20%");
        assert_eq!(sibling.cells[3], "20%");
        assert_eq!(entries(&v, 1)[0].cells[5], "ゲームの記憶音量");

        v.measurement_session_keys
            .insert(path.clone(), "sibling".into());
        v.progress.insert(path.clone(), 12);
        v.calibration_total.insert(path.clone(), 750);
        v.overlay = Some(crate::engine::OverlayView {
            exe_path: path,
            samples: 12,
            total: 60,
            remeasuring: true,
            ..Default::default()
        });
        let rows = entries(&v, 0);
        assert_eq!(rows[0].cells[1], "個別固定");
        assert!(rows[1].cells[1].starts_with("再計測中"));
        assert!(entries(&v, 1)[0].cells[4].starts_with("再計測中"));
        v.overlay = None;
        let rows = entries(&v, 0);
        assert_eq!(rows[0].cells[1], "個別固定");
        assert!(rows[1].cells[1].contains("有音 1.2 / 75 秒"));
        assert!(entries(&v, 1)[0].cells[4].contains("有音 1.2 / 75 秒"));
    }

    #[test]
    fn compact_layout_fits_a_200_percent_work_area() {
        let bounds = working_rect(rect(40, 40, 2032, 1428), rect(0, 0, 1920, 1032));
        assert_eq!(dims(&bounds), (1920, 1032));
        let dpi = canvas_dpi(192, 1904, 975);
        assert!(dpi < 192);
        assert!(1904 * 96 / dpi >= COMPACT_WIDTH);
        assert!(975 * 96 / dpi >= COMPACT_HEIGHT);
        assert_eq!(canvas_dpi(96, 1000, 650), 96);
    }

    #[test]
    fn remeasure_rejects_paused_unconfigured_or_inactive_targets() {
        let mut v = View {
            armed: true,
            healthy: true,
            ..Default::default()
        };
        let path = normalize_path(r"C:\Games\Example.exe");
        v.settings.level_setup_completed = true;
        v.sessions.push(crate::engine::SessionView {
            identity_verified: true,
            enabled: true,
            active: true,
            exe_path: path.clone(),
            ..Default::default()
        });
        assert!(can_measure(&v, &path, None));
        v.bypass = true;
        assert!(!can_measure(&v, &path, None));
        v.bypass = false;
        v.settings.level_setup_completed = false;
        assert!(!can_measure(&v, &path, None));
        v.settings.level_setup_completed = true;
        v.game_remeasure_block
            .insert(path.clone(), "再計測できる対象ゲームの音声がありません");
        assert!(!can_measure(&v, &path, None));
    }

    #[test]
    fn active_lufs_does_not_borrow_game_value_for_unmeasured_session() {
        let mut view = View::default();
        let path = normalize_path(r"C:\Games\Example.exe");
        view.settings
            .games
            .entry(path.clone())
            .or_default()
            .measured_lufs = Some(-20.);
        view.sessions.push(crate::engine::SessionView {
            identity_verified: true,
            exe_path: path,
            ..Default::default()
        });
        assert_eq!(entries(&view, 0)[0].cells[4], "—");
        view.sessions[0].reference_lufs = Some(-30.);
        assert_eq!(entries(&view, 0)[0].cells[4], "-30.0");
        assert_eq!(entries(&view, 1)[0].cells[3], "-20.0");
    }

    #[test]
    fn whole_percentage_and_scaled_layout() {
        assert_eq!(percentage(0.259), 26);
        assert_eq!(percentage(1.02), 100);
        assert_eq!(scaled(520, 144), 780);
        assert_eq!(visible_rows(675 + LANGUAGE_ROW), 8);
    }
}
