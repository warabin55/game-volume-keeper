//! Owned, modeless onboarding windows. The main loop continues receiving
//! mixer snapshots and the controller commits changes only after confirmation.
use crate::{
    preview::{MAX_AUDITION_LUFS, Playback, Preview},
    ui::{Canvas, paint},
};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    thread::JoinHandle,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const WIDTH: i32 = 468;
const GUIDE_W: i32 = 400;
const GUIDE_H: i32 = 190;
const TAIL: i32 = 13;
const GUIDE_BLUE: u32 = 0xff8d4c;
const GUIDE_CARD: u32 = 0x2e2522;
const FG: u32 = 0xfff8f4;
const DIM: u32 = 0xc2afaa;
const BLUE: u32 = 0xde6734;
const LIGHT: u32 = 0xffb388;
const PANEL: u32 = 0x453c36;
const GUIDE_STEPS: usize = 4;
const TITLES: [&str; GUIDE_STEPS] = [
    "目標音量を決める",
    "ゲーム音を再計測する",
    "裏画面のゲームだけ消音する",
    "自動検出されないゲームを追加する",
];

fn steps(remeasure: &str) -> [String; GUIDE_STEPS] {
    let remeasure = if remeasure.is_empty() {
        String::new()
    } else {
        format!("{remeasure} なら操作中の対象ゲームを再計測できます。")
    };
    [
    "「目標音量 (LUFS)」で基準を選び、「初期音量設定」で試聴できます。初回は音が鳴っている時間を既定で60秒計測します。「基本設定」で変更できます。計測中は一時的に音量を下げることがあり、下げる前の音量が上限です。記憶後は音の大小に応じて調整し続けません。".into(),
    format!("一覧の「再計測」は音量を計算し直し、初回と同じ有音時間を使い、音量を少しずつ調整します。以前より上がることもあります。戦闘など大きな音が出る場面を再生してください。完了までは記憶音量や手動固定を維持します。{remeasure}"),
    "ゲームを選んで「非アクティブ消音」を ON にします。裏画面や最小化中だけ自動でミュートし、ゲームに戻るとすぐに解除します。".into(),
    "自動検出されないゲームは「フォルダ追加」でインストール先を選びます。そのフォルダ内のゲームが音声を再生すると候補になります。「自動検出を有効」はオンにしておきます。".into(),
    ]
}

pub enum DialogResult {
    // None means defer; only a confirmed value completes initial setup.
    Level(Option<f64>),
    Tutorial,
    Close {
        exit: bool,
        autostart: Option<(crate::startup::Status, bool)>,
    },
    Folder(String),
    Exe(String),
}
const MIN_TENTHS: i32 = -600;
const MAX_TENTHS: i32 = (MAX_AUDITION_LUFS * 10.) as i32;

struct LevelTarget {
    // Keep the exact saved target until the user actually moves the audition slider.
    desired: f64,
    audition_tenths: i32,
}
impl LevelTarget {
    fn new(desired: f64) -> Self {
        Self {
            desired,
            audition_tenths: ((desired * 10.).round() as i32).clamp(MIN_TENTHS, MAX_TENTHS),
        }
    }

    fn audition(&self) -> f32 {
        self.audition_tenths as f32 / 10.
    }

    fn adjust(&mut self, tenths: i32) {
        let tenths = tenths.clamp(MIN_TENTHS, MAX_TENTHS);
        if self.audition_tenths != tenths {
            self.audition_tenths = tenths;
            self.desired = tenths as f64 / 10.;
        }
    }

    fn label(&self) -> String {
        if self.desired > f64::from(MAX_AUDITION_LUFS) {
            format!(
                "目標 {:.1} LUFS（試聴は最大 {:.1} LUFS）",
                self.desired, MAX_AUDITION_LUFS
            )
        } else {
            format!("{:.1} LUFS", self.desired)
        }
    }
}

enum Page {
    Level {
        target: LevelTarget,
        preview: Preview,
        status: &'static str,
        drag: bool,
        awaiting_initial_setup: bool,
    },
    Guide {
        step: usize,
        text: [String; GUIDE_STEPS],
    },
    Close {
        armed: bool,
        autostart: bool,
        can_autostart: bool,
        startup_snapshot: crate::startup::Status,
        unavailable: Option<&'static str>,
    },
}
struct Window {
    parent: HWND,
    hwnd: HWND,
    page: Page,
    focus: usize,
    pressed: Option<usize>,
    balloon: Cell<Option<(i32, i32, bool)>>,
}
type Picker = JoinHandle<Option<DialogResult>>;
thread_local! {
    static WINDOW:RefCell<Option<Window>>=const{RefCell::new(None)};
    static RESULT:RefCell<Option<DialogResult>>=const{RefCell::new(None)};
    static ANCHORS:Cell<[RECT;GUIDE_STEPS]>=Cell::new([RECT::default();GUIDE_STEPS]);
    static PICKER:RefCell<Option<Picker>>=const{RefCell::new(None)};
}

pub fn poll() -> Option<DialogResult> {
    if let Some(r) = RESULT.take() {
        return Some(r);
    }
    PICKER.with_borrow_mut(|p| {
        if p.as_ref().is_some_and(|w| w.is_finished()) {
            return p.take()?.join().ok().flatten();
        }
        None
    })
}
#[test]
fn pending_result_blocks_new_dialog_until_consumed_once() {
    assert!(!active());
    RESULT.with_borrow_mut(|result| *result = Some(DialogResult::Level(Some(-42.0))));
    assert!(
        active(),
        "do not open and cancel a new dialog before polling"
    );
    assert!(matches!(poll(), Some(DialogResult::Level(Some(-42.0)))));
    assert!(poll().is_none());
    assert!(!active());
}

pub fn active() -> bool {
    RESULT.with_borrow(Option::is_some)
        || WINDOW.with(|w| w.try_borrow().map_or(true, |v| v.is_some()))
        || PICKER.with_borrow(Option::is_some)
}
pub fn route_guide_key(parent: HWND, key: WPARAM, flags: LPARAM) -> bool {
    if !matches!(
        key as u16,
        VK_TAB | VK_RETURN | VK_SPACE | VK_ESCAPE | VK_F1
    ) {
        return false;
    }
    let guide = WINDOW.with(|w| {
        let state = w.try_borrow().ok()?;
        let window = state.as_ref()?;
        (window.parent == parent && matches!(window.page, Page::Guide { .. }))
            .then_some(window.hwnd)
    });
    if let Some(guide) = guide {
        unsafe {
            SetFocus(guide);
            SendMessageW(guide, WM_KEYDOWN, key, flags);
        }
        true
    } else {
        false
    }
}
pub fn level_setup(parent: HWND, target: f64, awaiting_initial_setup: bool) {
    open(
        parent,
        "目標音量の初期設定",
        266,
        Page::Level {
            target: LevelTarget::new(target),
            preview: Preview::new(),
            status: "試聴はボタンを押したときだけ鳴ります。",
            drag: false,
            awaiting_initial_setup,
        },
    );
}
pub fn tutorial(parent: HWND, remeasure: &str) {
    open(
        parent,
        "チュートリアル",
        GUIDE_H + TAIL,
        Page::Guide {
            step: 0,
            text: steps(remeasure),
        },
    );
}
pub fn confirm_close(
    parent: HWND,
    armed: bool,
    autostart: bool,
    can_autostart: bool,
    startup_snapshot: crate::startup::Status,
    unavailable: Option<&'static str>,
) {
    open(
        parent,
        "GameVolumeKeeper",
        190,
        Page::Close {
            armed,
            autostart,
            can_autostart,
            startup_snapshot,
            unavailable,
        },
    );
}
fn close_behavior(armed: bool) -> &'static str {
    if armed {
        "トレイに最小化すると、ゲームの音量調整を続けます。"
    } else {
        "プレビューではゲームの音量を変更しません。"
    }
}

fn guide_tab(step: usize) -> Option<usize> {
    match step {
        0..=2 => Some(0),
        3 => Some(2),
        _ => None,
    }
}

pub fn tutorial_tab() -> Option<usize> {
    WINDOW.with(|w| match &w.try_borrow().ok()?.as_ref()?.page {
        Page::Guide { step, .. } => guide_tab(*step),
        _ => None,
    })
}
pub fn anchors(areas: &[RECT; GUIDE_STEPS]) {
    ANCHORS.set(*areas);
    follow_guide();
}
pub fn follow_guide() {
    WINDOW.with(|state| {
        if let Ok(cell) = state.try_borrow()
            && let Some(window) = cell.as_ref()
        {
            window.move_guide();
        }
    });
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
fn scale(x: i32, dpi: i32) -> i32 {
    (x * dpi + 48) / 96
}
fn clamp_pos(p: i32, min: i32, max: i32) -> i32 {
    p.min(max).max(min)
}
fn placement(target: RECT, bounds: RECT, w: i32, h: i32, edge: i32) -> (i32, i32, i32, bool) {
    let mid = target.left + (target.right - target.left) / 2;
    let x = clamp_pos(mid - w / 2, bounds.left, bounds.right - w);
    let below = bounds.bottom - target.bottom >= h
        || bounds.bottom - target.bottom >= target.top - bounds.top;
    let y = clamp_pos(
        if below { target.bottom } else { target.top - h },
        bounds.top,
        bounds.bottom - h,
    );
    (x, y, clamp_pos(mid - x, edge, w - edge), below)
}
fn work_area(monitor: HMONITOR) -> RECT {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info) != 0 {
            return info.rcWork;
        }
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}

fn open(parent: HWND, title: &str, height: i32, page: Page) {
    if active() {
        return;
    }
    unsafe {
        let module = GetModuleHandleW(null());
        let class = wide("GameVolumeKeeper Rust Dialog");
        let wc = WNDCLASSW {
            hInstance: module,
            lpszClassName: class.as_ptr(),
            lpfnWndProc: Some(proc),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let dpi = GetDpiForWindow(parent).max(96);
        let guide = matches!(page, Page::Guide { .. });
        let style = if guide {
            WS_POPUP
        } else {
            WS_POPUP | WS_CAPTION | WS_SYSMENU
        };
        let ex = if guide { WS_EX_TOOLWINDOW } else { 0 };
        let mut rect = RECT {
            right: scale(if guide { GUIDE_W } else { WIDTH }, dpi as i32),
            bottom: scale(height, dpi as i32),
            ..Default::default()
        };
        AdjustWindowRectExForDpi(&mut rect, style, 0, ex, dpi);
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let mut r = RECT::default();
        GetWindowRect(parent, &mut r);
        let area = work_area(MonitorFromWindow(parent, MONITOR_DEFAULTTONEAREST));
        let x = clamp_pos((r.left + r.right - w) / 2, area.left, area.right - w);
        let y = clamp_pos((r.top + r.bottom - h) / 2, area.top, area.bottom - h);
        let hwnd = CreateWindowExW(
            ex,
            class.as_ptr(),
            wide(title).as_ptr(),
            style,
            x,
            y,
            w,
            h,
            parent,
            null_mut(),
            module,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        if !guide {
            DwmSetWindowAttribute(hwnd, 20, (&1i32 as *const i32).cast(), 4);
        }
        let window = Window {
            parent,
            hwnd,
            page,
            focus: 0,
            pressed: None,
            balloon: Cell::new(None),
        };
        window.move_guide();
        WINDOW.with_borrow_mut(|w| *w = Some(window));
        if !guide {
            EnableWindow(parent, 0);
        }
        ShowWindow(hwnd, SW_SHOW);
        SetFocus(hwnd);
    }
}

fn slider(x: i32) -> i32 {
    MIN_TENTHS
        + ((x - 28).clamp(0, WIDTH - 56) * (MAX_TENTHS - MIN_TENTHS) + (WIDTH - 56) / 2)
            / (WIDTH - 56)
}
fn caption(c: &Canvas, text: &str) {
    c.label(c.area(22, 14, WIDTH - 44, 28), text, FG, true, false);
}
fn body(c: &Canvas, text: &str) {
    description(c, text, c.area(22, 51, WIDTH - 44, 94), DIM);
}
fn description(c: &Canvas, text: &str, mut rect: RECT, color: u32) {
    unsafe {
        let old = SelectObject(c.dc, c.body);
        SetTextColor(c.dc, color);
        DrawTextW(
            c.dc,
            wide(text).as_ptr(),
            -1,
            &mut rect,
            DT_NOPREFIX | DT_WORDBREAK | DT_LEFT,
        );
        SelectObject(c.dc, old);
    }
}

// Client DIPs for action buttons; keyboard focus and mouse use the same order.
type Button = (i32, i32, i32, &'static str, u32);
impl Window {
    fn buttons(&self) -> Vec<Button> {
        match &self.page {
            Page::Level { preview, .. } => vec![
                (
                    22,
                    180,
                    125,
                    match preview.playback() {
                        Playback::Starting | Playback::Playing => "サンプルを停止",
                        Playback::Stopping => "停止処理中",
                        Playback::Idle => "サンプルを再生",
                    },
                    PANEL,
                ),
                (242, 180, 88, "後で設定", PANEL),
                (340, 180, 106, "この値を使う", BLUE),
            ],
            Page::Guide { step, .. } => {
                let mut buttons = vec![
                    (
                        300,
                        145 + self.guide_offset(),
                        78,
                        if *step + 1 == GUIDE_STEPS {
                            "完了"
                        } else {
                            "次へ"
                        },
                        GUIDE_BLUE,
                    ),
                    (211, 145 + self.guide_offset(), 79, "スキップ", PANEL),
                ];
                if *step > 0 {
                    buttons.push((122, 145 + self.guide_offset(), 79, "戻る", PANEL));
                }
                buttons
            }
            Page::Close { .. } => vec![
                (22, 132, 132, "トレイに最小化", BLUE),
                (164, 132, 118, "アプリを終了", 0x5244a7),
                (340, 132, 106, "キャンセル", PANEL),
            ],
        }
    }
    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        if matches!(
            self.page,
            Page::Close {
                can_autostart: true,
                ..
            }
        ) && (20..420).contains(&x)
            && (83..117).contains(&y)
        {
            return Some(3);
        }
        self.buttons().iter().position(|&(left, top, w, ..)| {
            (left..left + w).contains(&x) && (top..top + 32).contains(&y)
        })
    }
    fn guide_offset(&self) -> i32 {
        if self.balloon.get().is_some_and(|(_, _, below)| below) {
            TAIL
        } else {
            0
        }
    }

    fn move_guide(&self) {
        let Page::Guide { step, .. } = &self.page else {
            return;
        };
        let anchor = ANCHORS.get()[*step];
        if anchor.right <= anchor.left {
            return;
        }
        unsafe {
            let dpi = GetDpiForWindow(self.parent).max(96) as i32;
            let mut origin = POINT::default();
            ClientToScreen(self.parent, &mut origin);
            if IsIconic(self.parent) != 0 {
                return;
            }
            let s = |n: i32| scale(n.abs(), dpi) * n.signum();
            let target = RECT {
                left: origin.x + s(anchor.left),
                right: origin.x + s(anchor.right),
                top: origin.y + s(anchor.top),
                bottom: origin.y + s(anchor.bottom),
            };
            let w = s(GUIDE_W);
            let h = s(GUIDE_H + TAIL);
            let tail = s(TAIL);
            let mut bounds = work_area(MonitorFromRect(&target, MONITOR_DEFAULTTONEAREST));
            let mut owner = RECT::default();
            if GetWindowRect(self.parent, &mut owner) != 0 {
                let top = bounds.top.max(owner.top);
                let bottom = bounds.bottom.min(owner.bottom);
                if (target.top - top).max(bottom - target.bottom) >= h {
                    bounds.top = top;
                    bounds.bottom = bottom;
                }
            }
            let (x, y, tip, below) = placement(target, bounds, w, h, tail + 1);
            let mut r = RECT::default();
            GetWindowRect(self.hwnd, &mut r);
            if r.left != x || r.top != y || r.right - r.left != w || r.bottom - r.top != h {
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            if self.balloon.get() != Some((dpi, tip, below)) {
                let (body_top, body_bottom, base, point) = if below {
                    (tail, h, tail + 1, 0)
                } else {
                    (0, h - tail, h - tail - 1, h)
                };
                let region = CreateRectRgn(0, body_top, w, body_bottom);
                let corners = [
                    POINT {
                        x: tip - tail,
                        y: base,
                    },
                    POINT { x: tip, y: point },
                    POINT {
                        x: tip + tail,
                        y: base,
                    },
                ];
                let arrow = CreatePolygonRgn(corners.as_ptr(), 3, WINDING);
                let applied = !region.is_null()
                    && !arrow.is_null()
                    && CombineRgn(region, region, arrow, RGN_OR) != 0
                    && SetWindowRgn(self.hwnd, region, 1) != 0;
                if !arrow.is_null() {
                    DeleteObject(arrow);
                }
                if applied {
                    self.balloon.set(Some((dpi, tip, below)));
                    InvalidateRect(self.hwnd, null(), 0);
                } else if !region.is_null() {
                    DeleteObject(region);
                }
            }
        }
    }

    fn draw(&self, c: &Canvas) {
        match &self.page {
            Page::Level {
                target,
                status,
                awaiting_initial_setup,
                ..
            } => {
                caption(c, "試聴して目標音量を決める");
                body(
                    c,
                    if *awaiting_initial_setup {
                        "サンプルは Windows の既定の出力で鳴ります。\n値を確定するまではゲーム音量を自動調整しません。"
                    } else {
                        "サンプルは Windows の既定の出力で鳴ります。\n普段使うヘッドホンやスピーカーを既定にして試聴してください。"
                    },
                );
                c.label(
                    c.area(22, 102, 390, 26),
                    &target.label(),
                    LIGHT,
                    true,
                    false,
                );
                let span = MAX_TENTHS - MIN_TENTHS;
                let x =
                    28 + ((target.audition_tenths - MIN_TENTHS) * (WIDTH - 56) + span / 2) / span;
                c.fill(c.area(28, 146, WIDTH - 56, 5), PANEL, 2);
                c.fill(c.area(28, 146, x - 28, 5), BLUE, 2);
                c.fill(c.area(x - 8, 140, 16, 16), LIGHT, 8);
                c.label(c.area(22, 219, WIDTH - 44, 28), status, DIM, false, false);
            }
            Page::Guide { step, text } => {
                let offset = self.guide_offset();
                c.fill(c.area(0, 0, GUIDE_W, GUIDE_H + TAIL), GUIDE_BLUE, 0);
                c.fill(
                    c.area(2, offset + 2, GUIDE_W - 4, GUIDE_H - 4),
                    GUIDE_CARD,
                    0,
                );
                c.label(
                    c.area(20, offset + 12, GUIDE_W - 40, 29),
                    TITLES[*step],
                    FG,
                    true,
                    false,
                );
                description(
                    c,
                    &text[*step],
                    c.area(20, offset + 49, GUIDE_W - 40, 86),
                    FG,
                );
                c.label(
                    c.area(22, offset + 145, 100, 32),
                    &format!("{} / {GUIDE_STEPS}", step + 1),
                    LIGHT,
                    true,
                    false,
                );
            }
            Page::Close {
                armed,
                autostart: auto,
                can_autostart,
                unavailable,
                ..
            } => {
                caption(c, "設定画面を閉じますか？");
                body(c, close_behavior(*armed));
                if self.focus == 3 {
                    c.fill(c.area(20, 89, 23, 23), LIGHT, 6);
                }
                c.fill(
                    c.area(22, 91, 19, 19),
                    if *auto && *can_autostart { BLUE } else { PANEL },
                    4,
                );
                if *auto {
                    c.label(c.area(22, 91, 19, 19), "✓", FG, true, true);
                }
                c.label(
                    c.area(50, 83, 392, 34),
                    unavailable.unwrap_or(if *can_autostart {
                        "Windows 起動時に自動起動（次回自動起動）"
                    } else {
                        "Windows 起動時に自動起動（制御モードで変更可能）"
                    }),
                    FG,
                    false,
                    false,
                );
            }
        }
        for (i, (x, y, w, label, color)) in self.buttons().into_iter().enumerate() {
            if i == self.focus {
                c.fill(c.area(x - 2, y - 2, w + 4, 36), LIGHT, 8);
            }
            c.fill(c.area(x, y, w, 32), color, 6);
            c.label(c.area(x, y, w, 32), label, FG, false, true);
        }
    }
}

enum Effect {
    None,
    Idle,
    Help(String),
    Finish(Option<DialogResult>),
}
impl Window {
    fn help_text(&self) -> String {
        let (detail, extra) = match &self.page {
            Page::Level { target, status, .. } => (
                format!("目標音量の初期設定\n目標：{}\n{status}", target.label()),
                "\n矢印キー：目標音量を調整",
            ),
            Page::Guide { step, text } => (
                format!(
                    "チュートリアル {} / {GUIDE_STEPS}\n{}\n{}",
                    step + 1,
                    TITLES[*step],
                    text[*step]
                ),
                "",
            ),
            Page::Close {
                armed,
                autostart,
                unavailable,
                ..
            } => {
                let value = if *autostart { "オン" } else { "オフ" };
                (
                    format!(
                        "設定画面を閉じますか？\n{}\n{}",
                        close_behavior(*armed),
                        unavailable
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("Windows 起動時に自動起動：{value}"))
                    ),
                    "",
                )
            }
        };
        let selected = self
            .buttons()
            .get(self.focus)
            .map_or("Windows 起動時に自動起動", |button| button.3);
        format!(
            "{detail}\n\n現在の項目：{selected}\nTab / Shift+Tab：移動\nEnter / Space：実行\nEsc：閉じる{extra}"
        )
    }

    fn cancel(&self) -> Effect {
        Effect::Finish(match self.page {
            Page::Level { .. } => Some(DialogResult::Level(None)),
            Page::Guide { .. } => Some(DialogResult::Tutorial),
            Page::Close { .. } => None,
        })
    }
    fn activate(&mut self, i: usize) -> Effect {
        match &mut self.page {
            Page::Level {
                target,
                preview,
                status,
                ..
            } => match i {
                0 => match preview.playback() {
                    Playback::Starting | Playback::Playing => {
                        preview.stop();
                        *status = "停止処理中…";
                    }
                    Playback::Stopping => {}
                    Playback::Idle => {
                        let hwnd = self.hwnd;
                        *status = start_audition(
                            || unsafe { SetTimer(hwnd, 1, 125, None) != 0 },
                            || preview.play(target.audition()).is_ok(),
                            || unsafe {
                                KillTimer(hwnd, 1);
                            },
                        );
                    }
                },
                1 => return self.cancel(),
                _ => return Effect::Finish(Some(DialogResult::Level(Some(target.desired)))),
            },
            Page::Guide { step, .. } => {
                match i {
                    0 if *step + 1 < GUIDE_STEPS => *step += 1,
                    0 | 1 => return self.cancel(),
                    2 if *step > 0 => {
                        *step -= 1;
                        if *step == 0 {
                            // Back is not focusable on the first step.
                            self.focus = 0;
                        }
                    }
                    _ => return Effect::None,
                }
                self.move_guide();
            }
            Page::Close {
                autostart: auto,
                can_autostart,
                startup_snapshot,
                ..
            } => {
                if i == 3 {
                    if !*can_autostart {
                        return Effect::None;
                    }
                    *auto = !*auto;
                    return Effect::None;
                }
                if i == 2 {
                    return self.cancel();
                }
                return Effect::Finish(Some(DialogResult::Close {
                    exit: i == 1,
                    autostart: can_autostart.then_some((*startup_snapshot, *auto)),
                }));
            }
        }
        Effect::None
    }
    fn message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<Effect> {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96) as i32;
        let x = (lp as i16 as i32) * 96 / dpi;
        let y = ((lp >> 16) as i16 as i32) * 96 / dpi;
        match msg {
            WM_CLOSE => return Some(self.cancel()),
            WM_PAINT => {
                paint(self.hwnd, |c| self.draw(c));
                return Some(Effect::None);
            }
            WM_TIMER => {
                if let Page::Level {
                    preview, status, ..
                } = &mut self.page
                {
                    match preview.playback() {
                        Playback::Starting | Playback::Stopping => return Some(Effect::Idle),
                        Playback::Playing => {
                            let playing = "ループ再生中。スライダーで音量を調整できます。";
                            if *status == playing {
                                return Some(Effect::Idle);
                            }
                            *status = playing;
                        }
                        Playback::Idle => {
                            unsafe { KillTimer(self.hwnd, 1) };
                            *status = if *status == "停止処理中…" {
                                "停止しました。"
                            } else {
                                "再生できませんでした。Windowsの出力先を確認してください。"
                            };
                        }
                    }
                }
            }
            WM_KEYDOWN => match wp as u16 {
                VK_ESCAPE => return Some(self.cancel()),
                VK_F1 if lp & (1 << 30) == 0 => return Some(Effect::Help(self.help_text())),
                VK_RETURN | VK_SPACE if lp & (1 << 30) == 0 => {
                    // A pending click owns this button until release or capture loss.
                    if self.pressed != Some(self.focus) {
                        return Some(self.activate(self.focus));
                    }
                }
                VK_TAB => {
                    let n = self.buttons().len()
                        + usize::from(matches!(
                            self.page,
                            Page::Close {
                                can_autostart: true,
                                ..
                            }
                        ));
                    let back = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
                    self.focus = (self.focus + if back { n - 1 } else { 1 }) % n;
                }
                VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => {
                    let delta = if matches!(wp as u16, VK_LEFT | VK_DOWN) {
                        -1
                    } else {
                        1
                    };
                    if let Page::Level {
                        target, preview, ..
                    } = &mut self.page
                    {
                        target.adjust(target.audition_tenths + delta);
                        preview.set_volume(target.audition());
                    }
                }
                _ => return None,
            },
            WM_LBUTTONDOWN => {
                self.pressed = self.hit(x, y);
                if let Some(i) = self.pressed {
                    self.focus = i;
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                }
                if let Page::Level {
                    drag,
                    target,
                    preview,
                    ..
                } = &mut self.page
                    && (132..=166).contains(&y)
                    && (20..WIDTH - 19).contains(&x)
                {
                    *drag = true;
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                    target.adjust(slider(x));
                    preview.set_volume(target.audition());
                }
            }
            WM_MOUSEMOVE | WM_LBUTTONUP => {
                if let Page::Level {
                    drag: true,
                    target,
                    preview,
                    ..
                } = &mut self.page
                {
                    target.adjust(slider(x));
                    preview.set_volume(target.audition());
                    if msg == WM_LBUTTONUP {
                        if let Page::Level { drag, .. } = &mut self.page {
                            *drag = false;
                        }
                        unsafe {
                            ReleaseCapture();
                        }
                    }
                } else if msg == WM_LBUTTONUP {
                    if let Some(i) = self.pressed.take() {
                        unsafe {
                            ReleaseCapture();
                        }
                        if self.hit(x, y) == Some(i) {
                            return Some(self.activate(i));
                        }
                    }
                } else {
                    return Some(Effect::Idle);
                }
            }
            WM_CAPTURECHANGED => {
                self.pressed = None;
                if let Page::Level { drag, .. } = &mut self.page {
                    *drag = false;
                }
            }
            _ => return None,
        }
        Some(Effect::None)
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_ERASEBKGND {
            return 1;
        }
        if msg == WM_NCDESTROY {
            WINDOW.with(|state| {
                if let Ok(mut w) = state.try_borrow_mut()
                    && w.as_ref().is_some_and(|w| w.hwnd == hwnd)
                {
                    w.take();
                }
            });
        }
        if msg == WM_DPICHANGED && lp != 0 {
            let r = *(lp as *const RECT);
            SetWindowPos(
                hwnd,
                null_mut(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            return 0;
        }
        let effect = WINDOW.with(|state| {
            let mut slot = state.try_borrow_mut().ok()?;
            let window = slot.as_mut().filter(|w| w.hwnd == hwnd)?;
            let effect = window.message(msg, wp, lp)?;
            Some((window.parent, effect))
        });
        match effect {
            Some((_, Effect::Help(message))) => {
                MessageBoxW(
                    hwnd,
                    wide(&message).as_ptr(),
                    wide("キーボード操作と現在の項目").as_ptr(),
                    MB_OK | MB_ICONINFORMATION,
                );
                0
            }
            Some((parent, Effect::Finish(result))) => {
                WINDOW.with_borrow_mut(|w| w.take());
                RESULT.with_borrow_mut(|pending| *pending = result);
                EnableWindow(parent, 1);
                DestroyWindow(hwnd);
                SetActiveWindow(parent);
                0
            }
            Some((_, Effect::None)) => {
                if msg != WM_PAINT {
                    InvalidateRect(hwnd, null(), 0);
                }
                0
            }
            Some((_, Effect::Idle)) => 0,
            None => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

pub fn pick_folder(parent: HWND) {
    pick(parent, true);
}
pub fn pick_exe(parent: HWND) {
    pick(parent, false);
}
fn pick(parent: HWND, folder: bool) {
    if active() {
        return;
    }
    // Shell dialogs require a single-threaded COM apartment. Keep the UI's
    // event loop live and never borrow its state through a nested message pump.
    let handle = parent as usize;
    let worker = std::thread::Builder::new()
        .name("gvk-picker".into())
        .spawn(move || {
            use windows::Win32::System::Com::*;
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
                let result = choose(handle, folder);
                CoUninitialize();
                result.ok()
            }
        });
    PICKER.with_borrow_mut(|w| *w = worker.ok());
}
fn choose(parent: usize, folder: bool) -> windows::core::Result<DialogResult> {
    use windows::{
        Win32::{
            Foundation::HWND,
            System::Com::*,
            UI::Shell::{Common::COMDLG_FILTERSPEC, *},
        },
        core::w,
    };
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let flags =
            dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_PATHMUSTEXIST;
        if folder {
            dialog.SetTitle(w!("フォルダ追加"))?;
            dialog.SetOptions(flags | FOS_PICKFOLDERS)?;
        } else {
            dialog.SetTitle(w!("除外する exe 名"))?;
            dialog.SetOptions(flags | FOS_FILEMUSTEXIST)?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: w!("実行ファイル (*.exe)"),
                pszSpec: w!("*.exe"),
            }])?;
        }
        dialog.Show(Some(HWND(parent as _)))?;
        let ptr = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = ptr.to_string();
        CoTaskMemFree(Some(ptr.as_ptr().cast()));
        let path = path?;
        if folder {
            return Ok(DialogResult::Folder(path));
        }
        let exe = std::path::Path::new(&path)
            .file_name()
            .and_then(|x| x.to_str())
            .filter(|s| s.to_ascii_lowercase().ends_with(".exe"))
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))?;
        Ok(DialogResult::Exe(exe.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_checkbox_is_editable_only_in_control_mode() {
        for can_autostart in [false, true] {
            let mut window = Window {
                parent: null_mut(),
                hwnd: null_mut(),
                focus: 0,
                pressed: None,
                balloon: Cell::new(None),
                page: Page::Close {
                    armed: true,
                    autostart: true,
                    can_autostart,
                    startup_snapshot: crate::startup::Status::Off,
                    unavailable: None,
                },
            };
            assert_eq!(window.hit(30, 95), can_autostart.then_some(3));
            assert!(matches!(window.activate(3), Effect::None));
            assert!(matches!(
                window.activate(0),
                Effect::Finish(Some(DialogResult::Close { exit: false, autostart }))
                    if autostart == can_autostart.then_some((crate::startup::Status::Off, false))
            ));
        }
    }

    #[test]
    fn dialog_pointer_owns_same_button_until_release() {
        for key in [VK_RETURN, VK_SPACE] {
            for (pressed, mouse_message, point, expected) in [
                (None, WM_LBUTTONUP, (30, 95), true),
                (Some(3), WM_LBUTTONUP, (30, 95), true),
                (Some(3), WM_LBUTTONUP, (10, 10), false),
                (Some(3), WM_CAPTURECHANGED, (0, 0), false),
                (Some(0), WM_CAPTURECHANGED, (0, 0), true),
            ] {
                let mut window = Window {
                    parent: null_mut(),
                    hwnd: null_mut(),
                    focus: 3,
                    pressed,
                    balloon: Cell::new(None),
                    page: Page::Close {
                        armed: true,
                        autostart: false,
                        can_autostart: true,
                        startup_snapshot: crate::startup::Status::Off,
                        unavailable: None,
                    },
                };
                window.message(WM_KEYDOWN, usize::from(key), 0);
                window.message(mouse_message, 0, point.0 | (point.1 << 16));
                if mouse_message == WM_CAPTURECHANGED {
                    window.message(WM_LBUTTONUP, 0, 30 | (95 << 16));
                }
                assert!(
                    matches!(window.page, Page::Close { autostart, .. } if autostart == expected),
                    "pressed={pressed:?}, mouse message={mouse_message:#x}, key={key:#x}"
                );
                if pressed == Some(3) {
                    window.pressed = pressed;
                    assert!(matches!(
                        window.message(WM_KEYDOWN, usize::from(VK_ESCAPE), 0),
                        Some(Effect::Finish(None))
                    ));
                }
            }
        }
    }

    #[test]
    fn slider_bounds_and_steps() {
        assert_eq!(slider(-100), -600);
        assert_eq!(slider(WIDTH / 2), -375);
        assert_eq!(slider(999), -150);
        assert!((0..WIDTH).all(|x| slider(x) <= slider(x + 1)));
    }
    #[test]
    fn tutorial_hotkeys_and_monitor_bounds() {
        let text = steps("Ctrl+Alt+F11");
        assert!(text[1].contains("Ctrl+Alt+F11 なら"));
        let unavailable = steps("");
        assert!(!unavailable[1].contains("ホットキー"));
        assert_eq!(clamp_pos(-2200, -1920, -480), -1920);
    }
    #[test]
    fn tutorial_distinguishes_monitoring_from_explicit_remeasurement() {
        let text = steps("");
        assert_eq!(text.len(), 4);
        assert!(text[0].contains("既定で60秒"));
        assert!(text[0].contains("「基本設定」で変更"));
        assert!(text[0].contains("記憶後は音の大小に応じて調整し続けません"));
        assert!(text.iter().all(|s| !s.contains("音量アップを許可")));
        assert!(text[0].contains("下げる前の音量が上限"));
        assert!(text[1].contains("初回と同じ有音時間"));
        assert!(text[1].contains("完了までは記憶音量や手動固定を維持"));
        assert_eq!(
            (0..GUIDE_STEPS).map(guide_tab).collect::<Vec<_>>(),
            [Some(0), Some(0), Some(0), Some(2)],
        );
    }

    #[test]
    fn close_help_reports_autostart_and_focus() {
        let mut w = Window {
            parent: null_mut(),
            hwnd: null_mut(),
            focus: 3,
            pressed: None,
            balloon: Cell::new(None),
            page: Page::Close {
                armed: true,
                autostart: false,
                can_autostart: true,
                startup_snapshot: crate::startup::Status::Off,
                unavailable: None,
            },
        };
        assert!(
            w.help_text()
                .contains("現在の項目：Windows 起動時に自動起動")
        );
        assert!(w.help_text().contains("自動起動：オフ"));
        assert!(matches!(w.activate(3), Effect::None));
        w.focus = 1;
        assert!(w.help_text().contains("現在の項目：アプリを終了"));
        assert!(w.help_text().contains("自動起動：オン"));
    }

    #[test]
    fn close_help_does_not_report_unavailable_startup_as_off() {
        for unavailable in [
            "自動起動：別の配置で登録済み",
            "自動起動：状態を確認できません",
        ] {
            let window = Window {
                parent: null_mut(),
                hwnd: null_mut(),
                focus: 0,
                pressed: None,
                balloon: Cell::new(None),
                page: Page::Close {
                    armed: true,
                    autostart: false,
                    can_autostart: false,
                    startup_snapshot: crate::startup::Status::Off,
                    unavailable: Some(unavailable),
                },
            };
            assert!(window.help_text().contains(unavailable));
            assert!(window.help_text().contains("ゲームの音量調整を続けます"));
            assert!(!window.help_text().contains("自動起動：オフ"));
        }
    }

    #[test]
    fn guide_can_go_back_without_finishing() {
        let mut w = Window {
            parent: null_mut(),
            hwnd: null_mut(),
            focus: 0,
            pressed: None,
            balloon: Cell::new(None),
            page: Page::Guide {
                step: 0,
                text: steps(""),
            },
        };
        assert_eq!(w.buttons().len(), 2);
        assert!(matches!(w.activate(2), Effect::None));
        assert!(matches!(w.activate(0), Effect::None));
        assert_eq!(w.buttons()[2].3, "戻る");
        w.focus = 2;
        assert!(matches!(w.activate(2), Effect::None));
        assert!(matches!(w.page, Page::Guide { step: 0, .. }));
        assert_eq!(w.focus, 0);
        if let Page::Guide { step, .. } = &mut w.page {
            *step = GUIDE_STEPS - 1;
        }
        assert_eq!(w.buttons()[0].3, "完了");
        assert!(w.help_text().contains("チュートリアル 4 / 4"));
        assert!(w.help_text().contains("フォルダ追加"));
        assert!(!w.help_text().contains("トレイに最小化"));
        assert!(w.help_text().contains("現在の項目：完了"));
        assert!(matches!(w.activate(2), Effect::None));
        assert!(matches!(w.page, Page::Guide { step, .. } if step == GUIDE_STEPS - 2));
    }
    #[test]
    fn guide_points_toward_target_on_either_side() {
        let area = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let top = RECT {
            left: -1900,
            right: -1860,
            top: 40,
            bottom: 72,
        };
        assert_eq!(placement(top, area, 400, 203, 14), (-1920, 72, 40, true));
        let bottom = RECT {
            left: -38,
            right: -6,
            top: 1020,
            bottom: 1050,
        };
        assert_eq!(
            placement(bottom, area, 400, 203, 14),
            (-400, 817, 378, false)
        );
        let edge = RECT {
            left: -10,
            right: 0,
            top: 0,
            bottom: 12,
        };
        assert_eq!(placement(edge, area, 400, 203, 14), (-400, 12, 386, true));
    }
    #[test]
    fn audition_ceiling_does_not_change_confirmed_target_without_adjustment() {
        let mut target = LevelTarget::new(-10.125);
        assert_eq!(target.audition(), -15.);
        assert!(target.label().contains("試聴は最大 -15.0"));
        target.adjust(MAX_TENTHS); // No movement at the right edge.
        assert_eq!(target.desired, -10.125);
        let mut w = Window {
            parent: null_mut(),
            hwnd: null_mut(),
            focus: 2,
            pressed: None,
            balloon: Cell::new(None),
            page: Page::Level {
                target,
                preview: Preview::new(),
                status: "",
                drag: false,
                awaiting_initial_setup: false,
            },
        };
        assert!(matches!(
            w.activate(2),
            Effect::Finish(Some(DialogResult::Level(Some(v)))) if v == -10.125
        ));
        if let Page::Level { target, .. } = &mut w.page {
            target.adjust(-205);
            assert_eq!(target.audition(), -20.5);
        }
        assert!(w.help_text().contains("-20.5 LUFS"));
        assert!(w.help_text().contains("現在の項目：この値を使う"));
        assert!(matches!(
            w.activate(2),
            Effect::Finish(Some(DialogResult::Level(Some(v)))) if v == -20.5
        ));
    }
    #[test]
    fn level_needs_explicit_confirmation() {
        let mut w = Window {
            parent: null_mut(),
            hwnd: null_mut(),
            focus: 0,
            pressed: None,
            balloon: Cell::new(None),
            page: Page::Level {
                target: LevelTarget::new(-345. / 10.),
                preview: Preview::new(),
                status: "",
                drag: false,
                awaiting_initial_setup: true,
            },
        };
        assert_eq!(w.hit(40, 190), Some(0));
        assert_eq!(w.hit(40, 145), None);
        assert!(matches!(
            w.activate(1),
            Effect::Finish(Some(DialogResult::Level(None)))
        ));
        assert!(matches!(
            w.activate(2),
            Effect::Finish(Some(DialogResult::Level(Some(-34.5))))
        ));
    }
}

fn start_audition(
    start_timer: impl FnOnce() -> bool,
    play: impl FnOnce() -> bool,
    stop_timer: impl FnOnce(),
) -> &'static str {
    if !start_timer() {
        return "再生状態を確認できないため、試聴を開始できませんでした。";
    }
    if !play() {
        stop_timer();
        return "再生を開始できませんでした。少し待ってから再試行してください。";
    }
    "再生を準備中…"
}

#[test]
fn audition_does_not_play_when_timer_is_unavailable() {
    assert_eq!(
        start_audition(
            || false,
            || panic!("started without timer"),
            || panic!("no timer")
        ),
        "再生状態を確認できないため、試聴を開始できませんでした。"
    );
    let stopped = std::cell::Cell::new(false);
    start_audition(|| true, || false, || stopped.set(true));
    assert!(stopped.get());
}
