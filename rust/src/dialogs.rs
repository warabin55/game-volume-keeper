//! Owned, modeless onboarding windows. The main loop continues receiving
//! mixer snapshots and the controller commits changes only after confirmation.
use crate::{
    design_tokens::{
        component::{self as comp, Button as Kind, CONTROL, dialog::*},
        global::{radius, space as sp},
    },
    preview::{MAX_AUDITION_LUFS, Playback, Preview},
    ui::{Canvas, apply_window_theme, apps_list_anchor, paint_at_dpi, scaled as scale},
};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    thread::JoinHandle,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const SLIDER_LEFT: i32 = PAD + comp::THUMB / 2;
const SLIDER_SPAN: i32 = WIDTH - 2 * SLIDER_LEFT;

const GUIDE_STEPS: usize = 6;
pub(crate) const RUNNING_APPS_STEP: usize = 3;
const LIST_GUIDE_GAP: i32 = sp::S;

fn guide_height(step: usize) -> i32 {
    if step == RUNNING_APPS_STEP {
        GUIDE_H - 2 * crate::design_tokens::global::typography::BODY_1.line
    } else {
        GUIDE_H
    }
}

fn guide_footer_y(step: usize) -> i32 {
    guide_height(step) - CONTROL - sp::L
}
const SCOPE_TITLE: &str = "音量を調整する対象を選択";
const SCOPE_BODY: &str = "ゲーム以外のアプリも自動で音量を調整しますか？\n除外設定が優先されます。\n「対象フォルダ・除外設定」でいつでも変更できます。";
const TITLES: [&str; GUIDE_STEPS] = [
    "目標音量を決める",
    "ゲーム音を再計測する",
    "裏画面のゲームだけ消音する",
    "起動中の音声アプリを操作する",
    "自動検出されないゲームを追加する",
    "ゲーム以外の音量も調整する",
];

fn steps(remeasure: &str) -> [String; GUIDE_STEPS] {
    let remeasure = if remeasure.is_empty() {
        "右上の再計測ホットキー欄でショートカットを登録できます。".into()
    } else {
        format!("右上の再計測ホットキー {remeasure} なら操作中の対象ゲームを再計測できます。")
    };
    [
    "「目標音量 (LUFS)」で基準を選び、「初期音量設定」で試聴できます。初回は音が鳴っている時間を既定で30秒計測します。「基本設定」で変更できます。計測中は一時的に音量を下げることがあり、下げる前の音量が上限です。記憶後は音の大小に応じて調整し続けません。".into(),
    format!("一覧の「再計測」は音量を計算し直し、初回と同じ有音時間を使い、音量を少しずつ調整します。以前より上がることもあります。戦闘など大きな音が出る場面を再生してください。完了までは記憶音量や手動固定を維持します。{remeasure}"),
    "ゲームを選んで「非アクティブ消音」を ON にします。裏画面や最小化中だけ自動でミュートし、ゲームに戻るとすぐに解除します。".into(),
    "「起動中の音声アプリ」でアプリを選びます。右クリックからも「再計測」や「目標基準に設定」を選べます。手動音量はスライダーで調整すると、選択中の再生セッションだけに反映されます。".into(),
    "自動検出されないゲームは「フォルダ追加」でインストール先を選びます。そのフォルダ内のゲームが音声を再生すると候補になります。「自動検出を有効」はオンにしておきます。".into(),
    "「すべての音声アプリにも適用」をオンにすると、フォルダの場所に関係なく音量を調整します。除外設定は常に優先されます。ゲームだけに戻すときはチェックを外します。".into(),
    ]
}

pub enum DialogResult {
    AudioScope(Option<bool>),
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
    AudioScope,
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
    hover: Option<usize>,
    balloon: Cell<Option<(i32, i32, i32, bool)>>,
}
type Picker = JoinHandle<Option<DialogResult>>;
thread_local! {
    static WINDOW:RefCell<Option<Window>>=const{RefCell::new(None)};
    static RESULT:RefCell<Option<DialogResult>>=const{RefCell::new(None)};
    static ANCHORS:Cell<[RECT;GUIDE_STEPS]>=Cell::new([RECT::default();GUIDE_STEPS]);
    static PICKER:RefCell<Option<Picker>>=const{RefCell::new(None)};
}

const GUIDE_TIMER: usize = 2;
#[derive(Clone, Copy)]
struct Motion {
    started: std::time::Instant,
    final_burst: bool,
}
impl Motion {
    fn elapsed(self) -> u32 {
        self.started.elapsed().as_millis().min(2000) as u32
    }
    fn finished(self) -> bool {
        self.elapsed() >= if self.final_burst { 720 } else { 1500 }
    }
}

thread_local! {
    static MOTION: Cell<Option<Motion>> = const { Cell::new(None) };
    static GUIDE_HELP: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static AUDITION_CALLS: Cell<usize> = const { Cell::new(0) };
}
fn completing() -> bool {
    MOTION.get().is_some_and(|m| m.final_burst)
}
fn stop_motion(hwnd: HWND) {
    if MOTION.take().is_some() && !hwnd.is_null() {
        unsafe {
            KillTimer(hwnd, GUIDE_TIMER);
        }
    }
}

fn start_motion(hwnd: HWND, parent: HWND, final_burst: bool) -> bool {
    stop_motion(hwnd);
    GUIDE_HELP.set(false);
    if hwnd.is_null() {
        return false;
    }
    unsafe {
        InvalidateRect(parent, null(), 0);
    }
    if crate::accessibility::high_contrast()
        || unsafe { SetTimer(hwnd, GUIDE_TIMER, 32, None) } == 0
    {
        return false;
    }
    MOTION.set(Some(Motion {
        started: std::time::Instant::now(),
        final_burst,
    }));
    true
}

fn blend(a: u32, b: u32, fraction: f32) -> u32 {
    let channel = |n| {
        ((a >> n & 255u32) as f32 * (1. - fraction) + (b >> n & 255u32) as f32 * fraction).round()
            as u32
    };
    channel(0) | channel(8) << 8 | channel(16) << 16
}

fn rainbow(turn: f32) -> u32 {
    let index = turn.rem_euclid(1.) * SPECTRUM.len() as f32;
    let color = |i: usize| SPECTRUM[i % SPECTRUM.len()];
    blend(
        color(index as usize),
        color(index as usize + 1),
        index.fract(),
    )
}

// 画面遷移の直後だけ弾ませる。隣接する操作領域や吹き出しまでの余白は 8 DIP。
fn spring(ms: u32) -> i32 {
    let t = ms as f32 / 1000.;
    (4. * (-5. * t).exp() * (26. * t).sin()).round() as i32
}

fn guide_frame(c: &Canvas, y: i32, height: i32, elapsed: u32) {
    let layer = |n, color| {
        c.fill(
            c.area(n, y + n, GUIDE_W - 2 * n, height - 2 * n),
            color,
            comp::CARD_RADIUS,
        );
    };
    let flash = (1. - elapsed as f32 / 130.).max(0.);
    let turn = elapsed as f32 / 1500.;
    let pulse = (1. - (turn * std::f32::consts::TAU * 2.).cos()) * 0.5;
    // 金縁に沿って虹色を一周させる。閃光は縁に限定する。
    layer(0, blend(GOLD, LIGHT_GOLD, pulse));
    let perimeter = 2 * (GUIDE_W + height);
    let mut distance = 0;
    for side in 0..4 {
        let len = if side % 2 == 0 { GUIDE_W } else { height };
        for i in (6..len - 6).step_by(4) {
            let pos = (distance + i) as f32 / perimeter as f32;
            let color = blend(rainbow(pos - turn), LIGHT_GOLD, flash);
            let end = (i + 4).min(len - 6);
            let (x, top, w, h) = match side {
                0 => (i, y + 2, end - i, 5),
                1 => (GUIDE_W - 7, y + i, 5, end - i),
                2 => (GUIDE_W - end, y + height - 7, end - i, 5),
                _ => (2, y + height - end, 5, end - i),
            };
            unsafe {
                let old = SetDCBrushColor(c.dc, color);
                FillRect(c.dc, &c.area(x, top, w, h), GetStockObject(DC_BRUSH));
                SetDCBrushColor(c.dc, old);
            }
        }
        distance += len;
    }
    layer(6, LIGHT_GOLD);
    layer(7, blend(GLOW, RAY, pulse));
    layer(9, blend(HEADLINE, GLOW, pulse * 0.6));
    layer(11, INK);
    for x in [7, GUIDE_W - 7] {
        for top in [y + 7, y + height - 7] {
            star::<8>(c, x as f32, top as f32, 6., 0., LIGHT_GOLD);
        }
    }
}

fn star<const N: usize>(c: &Canvas, x: f32, y: f32, r: f32, turn: f32, color: u32) {
    let points: [_; N] = std::array::from_fn(|i| {
        let angle = turn + i as f32 * std::f32::consts::TAU / N as f32;
        let radius = if i % 2 == 0 { r } else { r * 0.38 };
        (x + radius * angle.sin(), y - radius * angle.cos())
    });
    c.polygon(points, color);
}

fn festive_header(c: &Canvas, y: i32, elapsed: u32, step: usize) {
    let area = c.area(sp::M, y + sp::M, GUIDE_W - 2 * sp::M, 72);
    c.fill(area, HEADLINE, radius::MEDIUM);
    // 放射線の中心を右側のリボンの裏に置く。見出しの下地は常に暗色。
    let center = (364., (y + 39) as f32);
    let t = elapsed as f32 / 1000.;
    unsafe {
        let saved = SaveDC(c.dc);
        if saved != 0 {
            IntersectClipRect(c.dc, area.left, area.top, area.right, area.bottom);
            for i in 0..40 {
                let angle = (i as f32 + t * 2.) * std::f32::consts::TAU / 40.;
                let tip = |a: f32| (center.0 + a.cos() * 400., center.1 + a.sin() * 150.);
                c.polygon(
                    [center, tip(angle), tip(angle + 0.068)],
                    if i % 2 == 0 { RAY } else { GLOW },
                );
            }
            RestoreDC(c.dc, saved);
        }
    }
    if elapsed >= 1000 {
        return;
    }
    let x = center.0;
    let top = center.1 - 6. - spring(elapsed) as f32;
    let ribbon = |w: f32, h: f32, color| {
        c.polygon(
            [
                (x - w, top - h + 4.),
                (x + w, top - h - 4.),
                (x + w - 8., top - 1.),
                (x + w, top + h - 4.),
                (x - w, top + h + 4.),
                (x - w + 8., top + 1.),
            ],
            color,
        );
    };
    let pop = spring(elapsed) as f32;
    ribbon(67. + pop, 17., GOLD);
    ribbon(64. + pop, 15., LIGHT_GOLD);
    ribbon(62. + pop, 13., CRIMSON);
    let stamp = if completing() {
        "CLEAR!"
    } else if step == 0 {
        "START!"
    } else {
        "激アツ！"
    };
    c.text_with(
        c.area(x as i32 - 48, top as i32 - 14, 96, 28),
        stamp,
        LIGHT_GOLD,
        c.title,
        true,
    );
    for side in [-1., 1.] {
        star::<10>(c, x + side * 56., top - side * 4., 8., t * 3., GOLD);
        star::<8>(c, x + side * 56., top - side * 4., 5., 0., LIGHT_GOLD);
    }
}

// 本文や操作ボタンに重ならない余白だけを使う。
fn confetti(c: &Canvas, y: i32, elapsed: u32, text_end: i32, footer: i32) {
    if elapsed >= 1200 {
        return;
    }
    for i in 0..if completing() { 180 } else { 124 } {
        let age = elapsed as i32 - i * 47 % 160;
        if age < 0 {
            continue;
        }
        let t = age as f32 / 1000.;
        let turn = t * 8. + i as f32;
        let (x, top, size) = if i % 3 == 0 {
            let x = 16. + 2. * turn.sin();
            (
                if i % 2 == 0 { x } else { GUIDE_W as f32 - x },
                62. + ((i * 43) as f32 + t * 187.) % (footer - 40) as f32,
                4.,
            )
        } else {
            let speed = (i % 11 + 4) as f32 * 30.;
            let x = ((i * 103) as f32 + turn.sin() * 16.).rem_euclid((GUIDE_W - 56) as f32) + 28.;
            let h = footer as f32 - 12. - speed * t + 410. * t * t;
            if h < (text_end + 9) as f32 || h > (footer - 10) as f32 {
                continue;
            }
            (x, h, 4. + (i % 5) as f32)
        };
        let top = y as f32 + top;
        let r = size * ((1.2 - t) * 3.).clamp(0., 1.);
        let color = if i % 4 == 0 {
            GOLD
        } else {
            NEON[(i / 2) as usize % NEON.len()]
        };
        match i % 5 {
            0 => star::<10>(c, x, top, r, turn, color),
            1 => star::<8>(c, x, top, r, 0., LIGHT_GOLD),
            2 => c.polygon(
                [
                    (x, top - r),
                    (x + r * 0.6, top),
                    (x, top + r),
                    (x - r * 0.6, top),
                ],
                color,
            ),
            _ => {
                let dx = turn.sin() * r * 0.6;
                let dy = turn.cos() * r;
                c.polygon(
                    [
                        (x - dx - 1.5, top - dy),
                        (x - dx + 1.5, top - dy),
                        (x + dx + 1.5, top + dy),
                        (x + dx - 1.5, top + dy),
                    ],
                    color,
                );
            }
        }
    }
}

// 親画面のバックバッファに直接描き、入力を遮る別ウィンドウは作らない。
pub fn highlight(c: &Canvas, r: RECT) {
    let frame = |n| {
        c.area(
            r.left - n,
            r.top - n,
            r.right - r.left + n * 2,
            r.bottom - r.top + n * 2,
        )
    };
    if crate::accessibility::high_contrast() {
        c.focus(frame(sp::XS), comp::CONTROL_RADIUS);
        return;
    }
    let elapsed = MOTION.get().map_or(1500, Motion::elapsed);
    let outer = (5 + spring(elapsed)).clamp(3, sp::S);
    let rim = rainbow(elapsed as f32 / 750.);
    unsafe {
        let old = SelectObject(c.dc, GetStockObject(DC_BRUSH));
        let color = GetDCBrushColor(c.dc);
        let mut bounds = frame(0);
        for n in 1..=scale(outer, c.dpi) {
            bounds.left -= 1;
            bounds.right += 1;
            bounds.top -= 1;
            bounds.bottom += 1;
            let brush = GetStockObject(DC_BRUSH);
            SetDCBrushColor(
                c.dc,
                match (n * 96 + c.dpi - 1) / c.dpi {
                    1 => LIGHT_GOLD,
                    2 => NEON[0],
                    3 | 4 => rim,
                    _ => GLOW,
                },
            );
            FrameRect(c.dc, &bounds, brush);
        }
        SetDCBrushColor(c.dc, color);
        SelectObject(c.dc, old);
    }
    for x in [r.left - outer, r.right + outer - sp::L] {
        for y in [r.top - outer, r.bottom + outer - sp::XXS] {
            c.fill(c.area(x, y, sp::L, sp::XXS), GOLD, radius::SMALL);
            let left = if x < r.left { x } else { x + sp::L - sp::XXS };
            let top = if y < r.top { y } else { y - sp::S };
            c.fill(c.area(left, top, sp::XXS, sp::M_NUDGE), GOLD, radius::SMALL);
        }
    }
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
            SendMessageW(guide, WM_KEYDOWN, key, flags);
        }
        true
    } else {
        false
    }
}
pub fn audio_scope(parent: HWND) {
    open(parent, crate::ui::TITLE, CLOSE_HEIGHT, Page::AudioScope);
}

pub fn level_setup(parent: HWND, target: f64, awaiting_initial_setup: bool) {
    open(
        parent,
        "目標音量の初期設定",
        LEVEL_HEIGHT,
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
        crate::ui::TITLE,
        CLOSE_HEIGHT,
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
        0..=3 => Some(0),
        4..=5 => Some(2),
        _ => None,
    }
}

pub fn tutorial_tab() -> Option<usize> {
    guide_step().and_then(guide_tab)
}
pub fn guide_step() -> Option<usize> {
    WINDOW.with(|w| match &w.try_borrow().ok()?.as_ref()?.page {
        Page::Guide { step, .. } => Some(*step),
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

fn guide_placement(step: usize, target: RECT, bounds: RECT, dpi: i32) -> (i32, i32, i32, bool) {
    let w = scale(GUIDE_W, dpi);
    let h = scale(guide_height(step) + TAIL, dpi);
    let edge = scale(TAIL, dpi) + scale(comp::CARD_RADIUS, dpi);
    if step == RUNNING_APPS_STEP {
        // 一覧の上に収め、下向きの矢印と発光枠の間に余白を取る。
        let mid = target.left + (target.right - target.left) / 2;
        let x = clamp_pos(mid - w / 2, bounds.left, bounds.right - w);
        let y = clamp_pos(
            target.top - scale(LIST_GUIDE_GAP, dpi) - h,
            bounds.top,
            bounds.bottom - h,
        );
        (x, y, clamp_pos(mid - x, edge, w - edge), false)
    } else {
        placement(target, bounds, w, h, edge)
    }
}

// 呼び出し元が所有権をウィンドウに渡すか、描画後に解放する。
fn guide_region(step: usize, dpi: i32, tip: i32, below: bool) -> HRGN {
    let w = scale(GUIDE_W, dpi);
    let h = scale(guide_height(step) + TAIL, dpi);
    let tail = scale(TAIL, dpi);
    let (top, bottom, base, point) = if below {
        (tail, h, tail + 1, 0)
    } else {
        (0, h - tail, h - tail - 1, h)
    };
    let diameter = scale(2 * comp::CARD_RADIUS, dpi);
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
    unsafe {
        let region = CreateRoundRectRgn(0, top, w + 1, bottom + 1, diameter, diameter);
        if region.is_null() {
            return region;
        }
        let arrow = CreatePolygonRgn(corners.as_ptr(), 3, WINDING);
        if !arrow.is_null() {
            CombineRgn(region, region, arrow, RGN_OR);
            DeleteObject(arrow);
        }
        region
    }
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
        let ex = if guide {
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
        } else {
            0
        };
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
            apply_window_theme(hwnd);
        }
        let window = Window {
            parent,
            hwnd,
            page,
            focus: 0,
            pressed: None,
            hover: None,
            balloon: Cell::new(None),
        };
        window.move_guide();
        WINDOW.with_borrow_mut(|w| *w = Some(window));
        if guide {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            start_motion(hwnd, parent, false);
        } else {
            EnableWindow(parent, 0);
            ShowWindow(hwnd, SW_SHOW);
            SetFocus(hwnd);
        }
    }
}

fn slider(x: i32) -> i32 {
    MIN_TENTHS
        + ((x - SLIDER_LEFT).clamp(0, SLIDER_SPAN) * (MAX_TENTHS - MIN_TENTHS) + SLIDER_SPAN / 2)
            / SLIDER_SPAN
}
fn caption(c: &Canvas, text: &str) {
    c.text_with(
        c.area(PAD, HEADER_Y, BODY_WIDTH, CONTROL),
        text,
        c.theme.text,
        c.title,
        false,
    );
}
fn body(c: &Canvas, text: &str) {
    description(
        c,
        text,
        c.area(PAD, BODY_Y, BODY_WIDTH, VALUE_Y - BODY_Y),
        c.theme.muted,
    );
}

fn description(c: &Canvas, text: &str, mut rect: RECT, color: u32) -> i32 {
    unsafe {
        let old = SelectObject(c.dc, c.body);
        let text = wide(text);
        let flags = DT_NOPREFIX | DT_WORDBREAK | DT_LEFT;
        let fits = || {
            let mut measured = rect;
            DrawTextW(c.dc, text.as_ptr(), -1, &mut measured, flags | DT_CALCRECT);
            measured.bottom <= rect.bottom && measured.right <= rect.right
        };
        if !fits() {
            SelectObject(c.dc, c.caption);
            #[cfg(test)]
            assert!(fits(), "{} dpi で本文が収まりません", c.dpi);
        }
        SetTextColor(c.dc, color);
        let height = DrawTextW(c.dc, text.as_ptr(), -1, &mut rect, flags);
        SelectObject(c.dc, old);
        (height * 96 + c.dpi - 1) / c.dpi
    }
}

// マウスとキーボードが同じボタン順序・座標を参照する。
type Button = (i32, i32, i32, &'static str, Kind);

impl Window {
    fn buttons(&self) -> Vec<Button> {
        match &self.page {
            Page::Level { preview, .. } => vec![
                (
                    PAD,
                    LEVEL_Y,
                    136,
                    match preview.playback() {
                        Playback::Starting | Playback::Playing => "サンプルを停止",
                        Playback::Stopping => "停止処理中",
                        Playback::Idle => "サンプルを再生",
                    },
                    Kind::Secondary,
                ),
                (
                    WIDTH - PAD - 112 - BUTTON_GAP - 96,
                    LEVEL_Y,
                    96,
                    "後で設定",
                    Kind::Secondary,
                ),
                (
                    WIDTH - PAD - 112,
                    LEVEL_Y,
                    112,
                    "この値を使う",
                    Kind::Primary,
                ),
            ],
            Page::Guide { step, .. } => {
                let y = guide_footer_y(*step) + self.guide_offset();
                let width = 80;
                let next = GUIDE_W - PAD - width;
                let skip = next - BUTTON_GAP - width;
                let mut buttons = vec![
                    (
                        next,
                        y,
                        width,
                        if *step + 1 == GUIDE_STEPS {
                            "完了"
                        } else {
                            "次へ"
                        },
                        Kind::Primary,
                    ),
                    (skip, y, width, "スキップ", Kind::Subtle),
                ];
                if *step > 0 {
                    buttons.push((skip - BUTTON_GAP - width, y, width, "戻る", Kind::Secondary));
                }
                buttons
            }
            Page::AudioScope => vec![
                (PAD, CLOSE_Y, 196, "ゲームのみ（このまま）", Kind::Primary),
                (
                    PAD + 196 + BUTTON_GAP,
                    CLOSE_Y,
                    BODY_WIDTH - 196 - BUTTON_GAP,
                    "すべての音声アプリにも適用",
                    Kind::Secondary,
                ),
            ],
            Page::Close { .. } => vec![
                (PAD, CLOSE_Y, 136, "トレイに最小化", Kind::Primary),
                (
                    PAD + 136 + BUTTON_GAP,
                    CLOSE_Y,
                    120,
                    "アプリを終了",
                    Kind::Danger,
                ),
                (
                    WIDTH - PAD - 112,
                    CLOSE_Y,
                    112,
                    "キャンセル",
                    Kind::Secondary,
                ),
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
        ) && (PAD..WIDTH - PAD).contains(&x)
            && (CHECK_Y..CHECK_Y + CONTROL).contains(&y)
        {
            return Some(3);
        }
        self.buttons().iter().position(|&(left, top, w, ..)| {
            (left..left + w).contains(&x) && (top..top + CONTROL).contains(&y)
        })
    }
    fn guide_offset(&self) -> i32 {
        if self.balloon.get().is_some_and(|(_, _, _, below)| below) {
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
            let monitor_dpi = GetDpiForWindow(self.parent).max(96) as i32;
            let mut origin = POINT::default();
            ClientToScreen(self.parent, &mut origin);
            if IsIconic(self.parent) != 0 {
                return;
            }
            let mut client = RECT::default();
            let (mut target, dpi) = if *step == RUNNING_APPS_STEP {
                if GetClientRect(self.parent, &mut client) == 0 {
                    return;
                }
                apps_list_anchor(client.right, client.bottom, monitor_dpi)
            } else {
                let s = |n: i32| scale(n.abs(), monitor_dpi) * n.signum();
                (
                    RECT {
                        left: s(anchor.left),
                        right: s(anchor.right),
                        top: s(anchor.top),
                        bottom: s(anchor.bottom),
                    },
                    monitor_dpi,
                )
            };
            OffsetRect(&mut target, origin.x, origin.y);
            let w = scale(GUIDE_W, dpi);
            let h = scale(guide_height(*step) + TAIL, dpi);
            let mut owner = RECT::default();
            let bounds = if *step == RUNNING_APPS_STEP {
                OffsetRect(&mut client, origin.x, origin.y);
                client
            } else {
                let mut bounds = work_area(MonitorFromRect(&target, MONITOR_DEFAULTTONEAREST));
                if GetWindowRect(self.parent, &mut owner) != 0 {
                    let top = bounds.top.max(owner.top);
                    let bottom = bounds.bottom.min(owner.bottom);
                    if (target.top - top).max(bottom - target.bottom) >= h {
                        bounds.top = top;
                        bounds.bottom = bottom;
                    }
                }
                bounds
            };
            let (x, y, tip, below) = guide_placement(*step, target, bounds, dpi);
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
            if self.balloon.get() != Some((h, dpi, tip, below)) {
                let region = guide_region(*step, dpi, tip, below);
                let applied = !region.is_null() && SetWindowRgn(self.hwnd, region, 1) != 0;
                if applied {
                    self.balloon.set(Some((h, dpi, tip, below)));
                    InvalidateRect(self.hwnd, null(), 0);
                } else if !region.is_null() {
                    DeleteObject(region);
                }
            }
        }
    }

    fn draw_guide(&self, c: &Canvas, step: usize, body: &str) {
        let y = self.guide_offset();
        let w = GUIDE_W - 2 * PAD;
        let footer = guide_footer_y(step);
        let height = guide_height(step);
        let hc = crate::accessibility::high_contrast();
        let t = c.theme;
        let elapsed = MOTION.get().map_or(1500, Motion::elapsed).min(1500);
        let (bg, text, accent, track) = if hc {
            (t.neutral_background_1, t.text, t.text, t.border)
        } else {
            (
                INK,
                crate::design_tokens::global::color::WHITE,
                NEON[step],
                GLOW,
            )
        };
        c.fill(
            c.area(0, 0, GUIDE_W, height + TAIL),
            if hc { text } else { GOLD },
            radius::NONE,
        );
        if hc {
            c.fill(
                c.area(
                    sp::XXS,
                    y + sp::XXS,
                    GUIDE_W - 2 * sp::XXS,
                    height - 2 * sp::XXS,
                ),
                bg,
                comp::CARD_RADIUS,
            );
        } else {
            guide_frame(c, y, height, elapsed);
            festive_header(c, y, elapsed, step);
            c.fill(
                c.area(PAD + 110, y + sp::L, 162, sp::XXL),
                INK,
                radius::pill(sp::XXL),
            );
        }
        c.fill(
            c.area(PAD, y + sp::L, 104, sp::XXL),
            accent,
            radius::pill(sp::XXL),
        );
        c.label(
            c.area(PAD, y + sp::L, 104, sp::XXL),
            &format!("STEP {} / {GUIDE_STEPS}", step + 1),
            bg,
            true,
            true,
        );
        for (i, color) in NEON.iter().enumerate() {
            let x = PAD + 116 + i as i32 * 26;
            c.fill(c.area(x, y + sp::XXL, 20, sp::S), track, radius::MEDIUM);
            if i <= step {
                let extent = if i == step && !hc && !completing() {
                    (elapsed / 16).clamp(2, 20) as i32
                } else {
                    20
                };
                c.fill(
                    c.area(x, y + sp::XXL, extent, sp::S),
                    if hc { text } else { *color },
                    radius::MEDIUM,
                );
            }
        }
        c.text_with(
            c.area(PAD, y + 50, w, CONTROL),
            TITLES[step],
            text,
            c.title,
            false,
        );
        let help = format!(
            "{}\nTab / Shift+Tab で項目を移動、Enter / Space で実行します。Esc で終了、F1 で説明に戻ります。\n現在の項目　{}",
            TITLES[step],
            self.buttons()[self.focus].3
        );
        let description_text = if GUIDE_HELP.get() { &help } else { body };
        let text_end = 96
            + description(
                c,
                description_text,
                c.area(PAD, y + 96, w, footer - 108),
                text,
            );
        c.label(
            c.area(PAD, y + footer, 108, CONTROL),
            if completing() {
                "設定ガイド完了！"
            } else {
                "F1  操作方法"
            },
            accent,
            true,
            false,
        );
        if !hc {
            confetti(c, y, elapsed, text_end, footer);
        }
    }

    fn draw(&self, c: &Canvas) {
        let t = c.theme;
        if !matches!(self.page, Page::Guide { .. }) {
            let footer = if matches!(self.page, Page::Level { .. }) {
                LEVEL_Y
            } else {
                CLOSE_Y
            } - comp::DOCK_Y;
            let edge = comp::CARD_PADDING;
            c.surface(
                c.area(edge, sp::S, WIDTH - 2 * edge, footer - 2 * sp::S),
                t.card(),
                comp::CARD_RADIUS,
            );
            c.dock(footer, c.height - footer);
        }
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
                c.surface(
                    c.area(PAD - sp::XS, VALUE_Y, BODY_WIDTH + 2 * sp::XS, 2 * CONTROL),
                    t.well(),
                    comp::CONTROL_RADIUS,
                );
                c.label(
                    c.area(PAD, VALUE_Y, BODY_WIDTH, CONTROL),
                    &target.label(),
                    t.accent,
                    true,
                    false,
                );
                let fraction = f64::from(target.audition_tenths - MIN_TENTHS)
                    / f64::from(MAX_TENTHS - MIN_TENTHS);
                c.slider(PAD, SLIDER_Y, BODY_WIDTH, fraction, true);
                c.text_with(
                    c.area(PAD, STATUS_Y, BODY_WIDTH, sp::XXL),
                    status,
                    t.muted,
                    c.caption,
                    false,
                );
            }
            Page::AudioScope => {
                caption(c, SCOPE_TITLE);
                description(
                    c,
                    SCOPE_BODY,
                    c.area(
                        PAD,
                        BODY_Y,
                        BODY_WIDTH,
                        CLOSE_Y - BODY_Y - FOOTER_GAP - comp::DOCK_Y,
                    ),
                    t.text,
                );
            }
            Page::Guide { step, text } => self.draw_guide(c, *step, &text[*step]),
            Page::Close {
                armed,
                autostart: auto,
                can_autostart,
                unavailable,
                ..
            } => {
                caption(c, "設定画面を閉じますか？");
                body(c, close_behavior(*armed));
                c.check_mark(PAD, CHECK_Y, *auto, *can_autostart);
                if self.focus == 3 {
                    c.focus(
                        c.area(PAD - sp::XS, CHECK_Y, BODY_WIDTH + 2 * sp::XS, CONTROL),
                        comp::CONTROL_RADIUS,
                    );
                }
                c.label(
                    c.area(
                        PAD + comp::CHECK_LABEL,
                        CHECK_Y,
                        BODY_WIDTH - comp::CHECK_LABEL,
                        CONTROL,
                    ),
                    unavailable.unwrap_or(if *can_autostart {
                        "Windows 起動時に自動起動（次回自動起動）"
                    } else {
                        "Windows 起動時に自動起動（制御モードで変更可能）"
                    }),
                    if *can_autostart { t.text } else { t.disabled },
                    false,
                    false,
                );
            }
        }
        for (i, (x, y, w, label, kind)) in self.buttons().into_iter().enumerate() {
            let hover = self.hover == Some(i);
            let r = c.area(x, y, w, CONTROL);
            c.button(
                r,
                label,
                t.button(kind, true, hover, hover && self.pressed == Some(i)),
            );
            if i == self.focus {
                c.focus(r, comp::CONTROL_RADIUS);
            }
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
            Page::AudioScope => (format!("{SCOPE_TITLE}\n{SCOPE_BODY}"), ""),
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
            Page::AudioScope => Some(DialogResult::AudioScope(None)),
            Page::Level { .. } => Some(DialogResult::Level(None)),
            Page::Guide { .. } => Some(DialogResult::Tutorial),
            Page::Close { .. } => None,
        })
    }
    fn activate(&mut self, i: usize) -> Effect {
        if completing() {
            return Effect::Idle;
        }
        match &mut self.page {
            Page::AudioScope => {
                return Effect::Finish(Some(DialogResult::AudioScope(Some(i == 1))));
            }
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
                    0 if start_motion(self.hwnd, self.parent, true) => return Effect::None,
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
                start_motion(self.hwnd, self.parent, false);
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
        let dpi = if matches!(
            self.page,
            Page::Guide {
                step: RUNNING_APPS_STEP,
                ..
            }
        ) && let Some((_, dpi, _, _)) = self.balloon.get()
        {
            dpi
        } else {
            unsafe { GetDpiForWindow(self.hwnd) }.max(96) as i32
        };
        let x = (lp as i16 as i32) * 96 / dpi;
        let y = ((lp >> 16) as i16 as i32) * 96 / dpi;
        match msg {
            WM_CLOSE => return Some(self.cancel()),
            WM_PAINT => {
                paint_at_dpi(self.hwnd, dpi, |c| self.draw(c));
                return Some(Effect::None);
            }
            WM_TIMER if wp == GUIDE_TIMER && matches!(self.page, Page::Guide { .. }) => {
                if let Some(motion) = MOTION.get() {
                    if motion.finished() || crate::accessibility::high_contrast() {
                        stop_motion(self.hwnd);
                        if motion.final_burst {
                            return Some(self.cancel());
                        }
                    }
                    unsafe { InvalidateRect(self.parent, null(), 0) };
                }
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
                VK_F1 if matches!(self.page, Page::Guide { .. }) => {
                    if lp & (1 << 30) == 0 {
                        GUIDE_HELP.set(!GUIDE_HELP.get());
                    }
                }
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
                self.hover = self.pressed;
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
                    && (SLIDER_Y..SLIDER_Y + CONTROL).contains(&y)
                    && (PAD..WIDTH - PAD).contains(&x)
                {
                    *drag = true;
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                    target.adjust(slider(x));
                    preview.set_volume(target.audition());
                }
            }
            0x02a3 => self.hover = None,
            WM_MOUSEMOVE | WM_LBUTTONUP => {
                let hit = self.hit(x, y);
                let changed = self.hover != hit;
                self.hover = hit;
                if changed && hit.is_some() {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        TrackMouseEvent(&mut track);
                    }
                }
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
                } else if !changed {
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
        if msg == WM_MOUSEACTIVATE
            && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE != 0
        {
            return MA_NOACTIVATE as isize;
        }
        if msg == WM_NCDESTROY {
            stop_motion(hwnd);
            WINDOW.with(|state| {
                if let Ok(mut w) = state.try_borrow_mut()
                    && w.as_ref().is_some_and(|w| w.hwnd == hwnd)
                {
                    w.take();
                }
            });
        }
        if matches!(msg, WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE) {
            apply_window_theme(hwnd);
            InvalidateRect(hwnd, null(), 0);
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
                let guide = WINDOW
                    .with_borrow_mut(|w| w.take())
                    .is_some_and(|w| matches!(w.page, Page::Guide { .. }));
                RESULT.with_borrow_mut(|pending| *pending = result);
                if !guide {
                    EnableWindow(parent, 1);
                }
                DestroyWindow(hwnd);
                if guide {
                    InvalidateRect(parent, null(), 0);
                } else {
                    SetActiveWindow(parent);
                }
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

#[cfg(test)]
fn preview_window(page: Page) -> Window {
    Window {
        parent: null_mut(),
        hwnd: null_mut(),
        page,
        focus: 0,
        pressed: None,
        hover: None,
        balloon: Cell::new(None),
    }
}

#[cfg(test)]
pub(crate) fn preview_scope() {
    let mut window = preview_window(Page::AudioScope);
    assert_eq!(window.buttons()[window.focus].3, "ゲームのみ（このまま）");
    for i in 0..2 {
        assert!(
            matches!(window.activate(i), Effect::Finish(Some(DialogResult::AudioScope(Some(all)))) if all == (i == 1))
        );
    }
    crate::ui::test_canvas(WIDTH, CLOSE_HEIGHT, 96, |c| {
        c.fill(
            c.area(0, 0, WIDTH, CLOSE_HEIGHT),
            c.theme.neutral_background_2,
            radius::NONE,
        );
        window.draw(c);
        crate::ui::save_preview(c, "all_apps_prompt");
    });
}

#[cfg(test)]
pub(crate) fn preview_guide(c: &Canvas, step: usize, target: RECT, extra: Option<RECT>) {
    let window = preview_window(Page::Guide {
        step,
        text: steps("Ctrl+Alt+F11"),
    });
    let bounds = c.area(0, 0, c.width, c.height);
    let pixels = |r: RECT| c.area(r.left, r.top, r.right - r.left, r.bottom - r.top);
    let (x, y, tip, below) = guide_placement(step, pixels(target), bounds, c.dpi);
    let w = scale(GUIDE_W, c.dpi);
    let h = scale(guide_height(step) + TAIL, c.dpi);
    window.balloon.set(Some((h, c.dpi, tip, below)));
    if step == RUNNING_APPS_STEP {
        let list = pixels(target);
        assert!(!below);
        assert!(x >= bounds.left && y >= bounds.top);
        assert!(x + w <= bounds.right && y + h <= bounds.bottom);
        assert_eq!(y + h + scale(LIST_GUIDE_GAP, c.dpi), list.top);
        assert_eq!(x + tip, list.left + (list.right - list.left) / 2);
    }
    MOTION.set(Some(Motion {
        started: std::time::Instant::now() - std::time::Duration::from_millis(240),
        final_burst: false,
    }));
    for r in [Some(target), extra].into_iter().flatten() {
        let px = pixels(r);
        assert!(px.bottom <= y || px.top >= y + h || px.left >= x + w || px.right <= x);
        highlight(c, r);
    }
    unsafe {
        let saved = SaveDC(c.dc);
        SetViewportOrgEx(c.dc, x, y, null_mut());
        let region = guide_region(step, c.dpi, tip, below);
        assert!(!region.is_null());
        if step == RUNNING_APPS_STEP {
            assert_ne!(PtInRegion(region, tip, h - 2), 0);
            assert_eq!(PtInRegion(region, tip + scale(TAIL, c.dpi), h - 2), 0);
        }
        OffsetRgn(region, x, y);
        SelectClipRgn(c.dc, region);
        window.draw(c);
        RestoreDC(c.dc, saved);
        DeleteObject(region);
    }
    stop_motion(null_mut());
    if !crate::accessibility::high_contrast() {
        for r in [Some(target), extra].into_iter().flatten() {
            let x = scale(r.left + sp::XXL, c.dpi);
            let y = scale(r.top, c.dpi) - 1;
            assert_eq!(unsafe { GetPixel(c.dc, x, y) }, LIGHT_GOLD);
        }
    }
    if c.dpi == 96 {
        crate::ui::save_preview(c, &format!("tutorial_step{}", step + 1));
    }
}

#[test]
fn running_apps_guide_fits_when_parent_uses_compact_scaling() {
    let width = 1500;
    let height = 800;
    let (mut target, dpi) = apps_list_anchor(width, height, 192);
    assert!(dpi < 192);
    let bounds = RECT {
        left: -width,
        top: -height,
        right: 0,
        bottom: 0,
    };
    unsafe { OffsetRect(&mut target, bounds.left, bounds.top) };
    let (x, y, tip, below) = guide_placement(RUNNING_APPS_STEP, target, bounds, dpi);
    assert!(!below);
    assert!(x >= bounds.left && x + scale(GUIDE_W, dpi) <= bounds.right);
    assert!(y >= bounds.top);
    assert_eq!(
        y + scale(guide_height(RUNNING_APPS_STEP) + TAIL, dpi) + scale(LIST_GUIDE_GAP, dpi),
        target.top
    );
    assert_eq!(x + tip, target.left + (target.right - target.left) / 2);
}

#[test]
fn guide_effects_bounce_then_settle_without_covering_text_or_controls() {
    assert!(spring(64) > 0 && spring(160) < 0);
    assert_eq!(spring(1500), 0);
    assert_ne!(rainbow(0.), rainbow(0.5));
    assert_eq!(rainbow(0.), rainbow(1.));
    let plays = AUDITION_CALLS.get();
    for dpi in [96, 120, 144, 192] {
        for step in [1, RUNNING_APPS_STEP, GUIDE_STEPS - 1] {
            let w = preview_window(Page::Guide {
                step,
                text: steps("Ctrl+Alt+Shift+Win+F11"),
            });
            let height = guide_height(step) + TAIL;
            w.balloon.set(Some((scale(height, dpi), dpi, 0, true)));
            crate::ui::test_canvas(GUIDE_W, height, dpi, |c| {
                let sample =
                    |x: i32, y: i32| unsafe { GetPixel(c.dc, scale(x, dpi), scale(y, dpi)) };
                let draw = || {
                    w.draw(c);
                    let mut pixels = Vec::new();
                    for y in (96..144).step_by(8) {
                        for x in (PAD..GUIDE_W - PAD).step_by(12) {
                            pixels.push(sample(x, y + TAIL));
                        }
                    }
                    for (i, (x, y, width, ..)) in w.buttons().into_iter().enumerate() {
                        let r = c.area(x, y, width, CONTROL);
                        for px in [r.left, (r.left + r.right) / 2, r.right - 1] {
                            for py in [r.top, (r.top + r.bottom) / 2, r.bottom - 1] {
                                assert_eq!(w.hit(px * 96 / dpi, py * 96 / dpi), Some(i));
                                pixels.push(unsafe { GetPixel(c.dc, px, py) });
                            }
                        }
                    }
                    pixels
                };
                let steady = draw();
                MOTION.set(Some(Motion {
                    started: std::time::Instant::now() - std::time::Duration::from_millis(240),
                    final_burst: step == GUIDE_STEPS - 1,
                }));
                assert_eq!(steady, draw());
                stop_motion(null_mut());
            });
        }
    }
    assert_eq!(AUDITION_CALLS.get(), plays);
}

#[test]
fn silent_motion_settles_and_cleans_up() {
    let plays = AUDITION_CALLS.get();
    for final_burst in [false, true] {
        let mut motion = Motion {
            started: std::time::Instant::now(),
            final_burst,
        };
        assert!(!motion.finished());
        MOTION.set(Some(motion));
        assert_eq!(completing(), final_burst);
        motion.started -= std::time::Duration::from_millis(800);
        assert_eq!(motion.finished(), final_burst);
        motion.started -= std::time::Duration::from_secs(1);
        assert!(motion.finished());
        stop_motion(null_mut());
        assert!(MOTION.get().is_none());
    }
    let mut w = preview_window(Page::Guide {
        step: 0,
        text: steps(""),
    });
    assert!(matches!(
        w.message(WM_KEYDOWN, VK_F1 as usize, 0),
        Some(Effect::None)
    ));
    assert!(GUIDE_HELP.get());
    for _ in 1..GUIDE_STEPS {
        assert!(matches!(w.activate(0), Effect::None));
    }
    assert!(matches!(
        w.activate(0),
        Effect::Finish(Some(DialogResult::Tutorial))
    ));
    MOTION.set(Some(Motion {
        started: std::time::Instant::now() - std::time::Duration::from_secs(1),
        final_burst: true,
    }));
    assert!(matches!(
        w.message(WM_TIMER, GUIDE_TIMER, 0),
        Some(Effect::Finish(Some(DialogResult::Tutorial)))
    ));
    assert!(MOTION.get().is_none());
    assert_eq!(AUDITION_CALLS.get(), plays);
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
    fn fluent_dialog_button_bounds_and_japanese_text_fit() {
        for dpi in [96, 120, 144, 192] {
            let mut window = Window {
                parent: null_mut(),
                hwnd: null_mut(),
                focus: 0,
                pressed: None,
                hover: None,
                balloon: Cell::new(None),
                page: Page::Close {
                    armed: true,
                    autostart: true,
                    can_autostart: true,
                    startup_snapshot: crate::startup::Status::Off,
                    unavailable: None,
                },
            };
            let check = |w: &Window, width, height| {
                crate::ui::test_canvas(width, height, dpi, |c| {
                    c.fill(
                        c.area(0, 0, c.width, c.height),
                        c.theme.neutral_background_2,
                        radius::NONE,
                    );
                    w.draw(c);
                    let buttons = w.buttons();
                    let bar = buttons[0].1 - comp::DOCK_Y;
                    let pixel = |x, y| unsafe { GetPixel(c.dc, scale(x, dpi), scale(y, dpi)) };
                    if !matches!(w.page, Page::Guide { .. }) {
                        assert_eq!(pixel(width / 2, bar), c.theme.border);
                        assert_eq!(pixel(sp::M, bar + sp::S), c.theme.card().background);
                    }
                    if matches!(w.page, Page::Level { .. }) {
                        assert_eq!(
                            pixel(WIDTH / 2, VALUE_Y + sp::XS),
                            c.theme.well().background
                        );
                        assert_eq!(pixel(PAD + sp::XXL, SLIDER_Y + CONTROL / 2), c.theme.accent);
                    }
                    for (i, &(x, y, b, ..)) in buttons.iter().enumerate() {
                        assert!(x >= PAD && x + b <= width - PAD && y + CONTROL <= height);
                        assert_eq!(w.hit(x + b / 2, y + CONTROL / 2), Some(i));
                        assert_eq!(w.hit(x, y + CONTROL), None);
                        for &(other, _, bw, ..) in &buttons[..i] {
                            assert!(x + b + BUTTON_GAP <= other || other + bw + BUTTON_GAP <= x);
                        }
                    }
                });
            };
            check(&window, WIDTH, CLOSE_HEIGHT);
            window.page = Page::AudioScope;
            check(&window, WIDTH, CLOSE_HEIGHT);
            window.page = Page::Level {
                target: LevelTarget::new(-34.5),
                preview: Preview::new(),
                status: "試聴はボタンを押したときだけ鳴ります。",
                drag: false,
                awaiting_initial_setup: false,
            };
            check(&window, WIDTH, LEVEL_HEIGHT);
            for step in 0..GUIDE_STEPS {
                window.page = Page::Guide {
                    step,
                    text: steps("Ctrl+Alt+Shift+Win+F11"),
                };
                for below in [true, false] {
                    let h = guide_height(step) + TAIL;
                    window.balloon.set(Some((scale(h, dpi), dpi, 0, below)));
                    check(&window, GUIDE_W, h);
                    if step == RUNNING_APPS_STEP {
                        GUIDE_HELP.set(true);
                        check(&window, GUIDE_W, h);
                        GUIDE_HELP.set(false);
                    }
                }
            }
        }
    }
    #[test]
    fn startup_checkbox_is_editable_only_in_control_mode() {
        for can_autostart in [false, true] {
            let mut window = Window {
                parent: null_mut(),
                hwnd: null_mut(),
                focus: 0,
                pressed: None,
                hover: None,
                balloon: Cell::new(None),
                page: Page::Close {
                    armed: true,
                    autostart: true,
                    can_autostart,
                    startup_snapshot: crate::startup::Status::Off,
                    unavailable: None,
                },
            };
            assert_eq!(
                window.hit(PAD + sp::S, CHECK_Y + CONTROL / 2),
                can_autostart.then_some(3)
            );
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
                    hover: None,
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
        assert!(unavailable[1].contains("ホットキー欄"));
        assert_eq!(clamp_pos(-2200, -1920, -480), -1920);
    }
    #[test]
    fn tutorial_distinguishes_monitoring_from_explicit_remeasurement() {
        let text = steps("");
        assert_eq!(text.len(), 6);
        assert!(text[2].contains("非アクティブ消音"));
        assert!(text[3].contains("右クリック") && text[3].contains("目標基準に設定"));
        assert!(text[4].contains("フォルダ追加"));
        assert!(text[5].contains("すべての音声アプリにも適用"));
        assert!(text[0].contains("既定で30秒"));
        assert!(text[0].contains("「基本設定」で変更"));
        assert!(text[0].contains("記憶後は音の大小に応じて調整し続けません"));
        assert!(text.iter().all(|s| !s.contains("音量アップを許可")));
        assert!(text[0].contains("下げる前の音量が上限"));
        assert!(text[1].contains("初回と同じ有音時間"));
        assert!(text[1].contains("完了までは記憶音量や手動固定を維持"));
        assert_eq!(
            (0..GUIDE_STEPS).map(guide_tab).collect::<Vec<_>>(),
            [Some(0), Some(0), Some(0), Some(0), Some(2), Some(2)],
        );
    }

    #[test]
    fn close_help_reports_autostart_and_focus() {
        let mut w = Window {
            parent: null_mut(),
            hwnd: null_mut(),
            focus: 3,
            pressed: None,
            hover: None,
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
                hover: None,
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
            hover: None,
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
        assert!(w.help_text().contains("チュートリアル 6 / 6"));
        assert!(w.help_text().contains("すべての音声アプリにも適用"));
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
            hover: None,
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
            hover: None,
            balloon: Cell::new(None),
            page: Page::Level {
                target: LevelTarget::new(-345. / 10.),
                preview: Preview::new(),
                status: "",
                drag: false,
                awaiting_initial_setup: true,
            },
        };
        assert_eq!(w.hit(PAD + sp::S, LEVEL_Y + CONTROL / 2), Some(0));
        assert_eq!(w.hit(PAD + sp::S, SLIDER_Y + CONTROL / 2), None);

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
    #[cfg(test)]
    AUDITION_CALLS.set(AUDITION_CALLS.get() + 1);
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
