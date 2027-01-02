//! Owned, modeless onboarding windows. The main loop continues receiving
//! mixer snapshots and the controller commits changes only after confirmation.
use crate::i18n::{tf, tr};
use crate::{
    design_tokens::{
        component::{self as comp, Button as Kind, CONTROL, dialog::*},
        global::{radius, space as sp},
    },
    preview::{MAX_AUDITION_LUFS, Playback, Preview},
    ui::{Canvas, GuideBitmap, apply_window_theme, guide_anchor, paint_at_dpi, scaled as scale},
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
fn scope_title() -> &'static str {
    tr("音量を調整する対象を選択", "Choose which apps to adjust")
}
fn scope_body() -> &'static str {
    tr(
        "ゲーム以外のアプリも自動で音量を調整しますか？\n除外設定が優先されます。\n「対象フォルダ・除外設定」でいつでも変更できます。",
        "Adjust the volume of non-game apps too?\nExclusions always take priority.\nYou can change this in Folders & exclusions.",
    )
}
fn titles() -> [&'static str; GUIDE_STEPS] {
    [
        tr("目標音量を決める", "Choose a target level"),
        tr("ゲーム音を再計測する", "Remeasure game audio"),
        tr("裏画面のゲームだけ消音する", "Mute games in the background"),
        tr("起動中の音声アプリを操作する", "Control running audio apps"),
        tr("自動検出されないゲームを追加する", "Add a game manually"),
        tr("ゲーム以外の音量も調整する", "Adjust other apps too"),
    ]
}

fn steps(remeasure: &str) -> [String; GUIDE_STEPS] {
    let remeasure = if remeasure.is_empty() {
        tr(
            "右上の再計測ホットキー欄でショートカットを登録できます。",
            "Set a shortcut in the Remeasure key box.",
        )
        .into()
    } else {
        tf!(
            "右上の再計測ホットキー {remeasure} なら操作中の対象ゲームを再計測できます。",
            "Press {remeasure} to remeasure the active game."
        )
    };
    [
    tr("「目標音量 (LUFS)」で基準を選び、「初期音量設定」で試聴できます。初回は音が鳴っている時間を既定で30秒計測します。「基本設定」で変更できます。計測中は一時的に音量を下げることがあり、下げる前の音量が上限です。記憶後は音の大小に応じて調整し続けません。", "Choose a target in LUFS. Use Set level to hear a sample. The first measurement counts 30 seconds of audio by default (change this in Settings). Volume may drop but won't exceed its starting level. Once saved, it stays steady as scenes change.").into(),
    tf!("一覧の「再計測」は音量を計算し直し、初回と同じ有音時間を使い、音量を少しずつ調整します。以前より上がることもあります。戦闘など大きな音が出る場面を再生してください。完了までは記憶音量や手動固定を維持します。{remeasure}", "Remeasure uses the same audible time and adjusts gradually. Volume may rise. Play a loud scene, such as a battle. Saved levels and manual locks stay in place until it finishes. {remeasure}"),
    tr("ゲームを選んで「非アクティブ消音」を ON にします。裏画面や最小化中だけ自動でミュートし、ゲームに戻るとすぐに解除します。", "Select a game and turn on Auto-mute. It mutes the game when you switch away or minimize it and restores sound when you return.").into(),
    tr("「起動中の音声アプリ」でアプリを選びます。右クリックからも「再計測」や「目標基準に設定」を選べます。手動音量はスライダーで調整すると、選択中の再生セッションだけに反映されます。", "Select a session in Audio apps. Right-click for Remeasure or Set as target. The volume slider affects only the selected audio sessions.").into(),
    tr("自動検出されないゲームは「フォルダ追加」でインストール先を選びます。そのフォルダ内のゲームが音声を再生すると候補になります。「自動検出を有効」はオンにしておきます。", "If a game isn't detected, select Add folder and choose its install folder. Keep Auto-detect on. The game becomes a candidate when it plays audio.").into(),
    tr("「すべての音声アプリにも適用」をオンにすると、フォルダの場所に関係なく音量を調整します。除外設定は常に優先されます。ゲームだけに戻すときはチェックを外します。", "Turn on Include all audio apps to adjust apps in any folder. Exclusions still take priority. Clear the box to switch back to games only.").into(),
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
            tf!(
                "目標 {:.1} LUFS（試聴は最大 {:.1} LUFS）",
                "Target {:.1} LUFS (sample capped at {:.1} LUFS)",
                self.desired,
                MAX_AUDITION_LUFS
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
    static PICKER:RefCell<Option<Picker>>=const{RefCell::new(None)};
}

const GUIDE_TIMER: usize = 2;
const SWEEP_MS: u32 = 760;
const ORBIT_MS: u32 = 12_000;
const BLEED: f32 = 5.;
const BADGE_WIDTH: i32 = 96;

#[derive(Clone, Copy)]
struct Motion {
    started: std::time::Instant,
    transition: bool,
}

#[derive(Clone, Copy, Default)]
struct Frame {
    turn: f32,
    sweep: Option<f32>,
}

impl Frame {
    fn at(ms: u32, transition: bool) -> Self {
        Self {
            turn: (ms % ORBIT_MS) as f32 / ORBIT_MS as f32,
            sweep: (transition && ms < SWEEP_MS).then_some(ms as f32 / SWEEP_MS as f32),
        }
    }
    fn current() -> Self {
        MOTION.get().map_or_else(Self::default, |m| {
            Self::at(m.started.elapsed().as_millis() as u32, m.transition)
        })
    }
    fn breath(self) -> f32 {
        0.91 - 0.09 * (self.turn * 4. * std::f32::consts::TAU).cos()
    }
}

thread_local! {
    static MOTION: Cell<Option<Motion>> = const { Cell::new(None) };
    static GUIDE_HELP: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static AUDITION_CALLS: Cell<usize> = const { Cell::new(0) };
}
fn stop_motion(hwnd: HWND) {
    if MOTION.take().is_some() && !hwnd.is_null() {
        unsafe {
            KillTimer(hwnd, GUIDE_TIMER);
        }
    }
}

fn start_motion(hwnd: HWND, parent: HWND, transition: bool) {
    stop_motion(hwnd);
    GUIDE_HELP.set(false);
    if hwnd.is_null() {
        return;
    }
    unsafe {
        InvalidateRect(parent, null(), 0);
        InvalidateRect(hwnd, null(), 0);
    }
    if !crate::accessibility::high_contrast()
        && unsafe { SetTimer(hwnd, GUIDE_TIMER, 32, None) } != 0
    {
        MOTION.set(Some(Motion {
            started: std::time::Instant::now(),
            transition,
        }));
    }
}

fn blend(a: u32, b: u32, fraction: f32) -> u32 {
    let channel = |n| {
        let start = (a >> n & 255u32) as f32;
        (start + ((b >> n & 255u32) as f32 - start) * fraction + 0.5) as u32
    };
    channel(0) | channel(8) << 8 | channel(16) << 16
}

// COLORREF から乗算済み BGRA に変換する。
fn pixel(color: u32, opacity: f32) -> u32 {
    let alpha = (opacity * 255. + 0.5) as u32;
    let rgb = if alpha == 255 {
        color
    } else {
        blend(0, color, opacity)
    };
    (alpha << 24) | (rgb.swap_bytes() >> 8)
}

fn orbit(position: f32) -> u32 {
    let p = position.rem_euclid(1.);
    let stops = [
        (0., CYAN),
        (0.38, ICE),
        (0.60, CHAMPAGNE),
        (0.84, ICE),
        (1., CYAN),
    ];
    for pair in stops.windows(2) {
        let (a, left) = pair[0];
        let (b, right) = pair[1];
        if p <= b {
            return blend(left, right, (p - a) / (b - a));
        }
    }
    CYAN
}

// 符号付き距離。負が内側で、境界の 1 物理ピクセルだけを線形補間する。
fn rounded_distance(x: f32, y: f32, w: f32, h: f32, radius: f32) -> f32 {
    let dx = radius - x.min(w - x);
    let dy = radius - y.min(h - y);
    if dx > 0. && dy > 0. {
        (dx * dx + dy * dy).sqrt() - radius
    } else {
        dx.max(dy) - radius
    }
}

fn tail_distance(dx: f32, outward: f32) -> f32 {
    let length = TAIL as f32;
    let u = ((dx + length - outward) * 0.5).clamp(0., length);
    if dx >= length && u == length {
        return outward;
    }
    let v = outward + u - length;
    ((dx - u).powi(2) + v * v)
        .sqrt()
        .copysign(dx + outward - length)
}

fn perimeter(x: f32, y: f32, w: f32, h: f32) -> f32 {
    let pos = if x.min(w - x) < y.min(h - y) {
        if x < w / 2. { 2. * (w + h) - y } else { w + y }
    } else if y < h / 2. {
        x
    } else {
        2. * w + h - x
    };
    pos / (2. * (w + h))
}

fn surface(
    c: &mut GuideBitmap,
    dpi: i32,
    step: usize,
    tip: i32,
    below: bool,
    frame: Frame,
    hc: Option<(u32, u32)>,
) {
    let scale_px = dpi as f32 / 96.;
    let width = scale(GUIDE_W, dpi) as usize;
    let w = GUIDE_W as f32;
    let h = guide_height(step) as f32;
    let offset = if below { TAIL as f32 } else { 0. };
    let tip = tip as f32 / scale_px;
    let edge = |distance: f32| (0.5 - distance * scale_px).clamp(0., 1.);
    for (j, row) in c.pixels().chunks_exact_mut(width).enumerate() {
        let y = (j as f32 + 0.5) / scale_px - offset;
        let base = blend(SLATE_TOP, SLATE_BOTTOM, (y / h).clamp(0., 1.));
        let wash = (1. - y.max(0.) / 82.).max(0.).powi(2);
        let outward = if below { BLEED - y } else { y - h + BLEED };
        let sweep = frame.sweep.map(|p| {
            (
                p * (w + 136.) - 56. - 0.48 * y,
                (p * std::f32::consts::PI).sin(),
            )
        });
        let flat = pixel(hc.map_or(base, |t| t.0), 1.);
        for (i, out) in row.iter_mut().enumerate() {
            let x = (i as f32 + 0.5) / scale_px;
            if y >= 82. && y < h - 18. && x >= 18. && x < w - 18. {
                *out = flat;
                continue;
            }
            let dx = (x - tip).abs();
            let d = if dx < 26. && outward >= -14. {
                tail_distance(dx, outward)
            } else {
                rounded_distance(x - BLEED, y - BLEED, w - 2. * BLEED, h - 2. * BLEED, 12.)
            };
            let mut fill = base;
            if wash > 0. && hc.is_none() {
                fill = blend(base, CYAN, wash * (0.035 + 0.105 * (1. - x / w)));
                if let Some((center, intensity)) = sweep {
                    let u = (x - center).abs();
                    let shine =
                        0.12 * (1. - u / 4.).max(0.) + 0.16 * (1. - u / 44.).max(0.).powi(2);
                    fill = blend(
                        fill,
                        crate::design_tokens::global::color::WHITE,
                        shine * intensity * wash,
                    );
                }
            }
            *out = if let Some((bg, fg)) = hc {
                if d > 0. {
                    0
                } else {
                    pixel(if d < -1.5 { bg } else { fg }, 1.)
                }
            } else if d < -2. {
                pixel(fill, 1.)
            } else {
                let tint = orbit(perimeter(x, y, w, h) - frame.turn);
                let glow = 0.16 * (1. - d.max(0.) / BLEED).max(0.).powi(2);
                pixel(blend(fill, tint, edge(-d - 1.25)), edge(d).max(glow))
            };
        }
    }
    // 徽章と進捗は同じ DIB 内で描き、狭い曲線にもアンチエイリアスを適用する。
    let mut pill = |x: f32, top: f32, w: f32, h: f32, badge: bool, active: bool, done: bool| {
        let top = top + offset;
        let bits = c.pixels();
        for j in ((top - 4.) * scale_px) as usize..((top + h + 4.) * scale_px).ceil() as usize {
            for i in ((x - 4.) * scale_px) as usize..((x + w + 4.) * scale_px).ceil() as usize {
                let u = (i as f32 + 0.5) / scale_px - x;
                let v = (j as f32 + 0.5) / scale_px - top;
                let d = rounded_distance(u, v, w, h, h * 0.5);
                let p = &mut bits[j * width + i];
                let bg = p.swap_bytes() >> 8;
                let f = (u / w).clamp(0., 1.);
                let color = if let Some((base, fg)) = hc {
                    if (badge || !done && !active) && d < -1. {
                        base
                    } else {
                        fg
                    }
                } else if badge {
                    blend(BADGE, CYAN, edge(-d - 1.))
                } else if active {
                    let glint = (1. - (f - 0.86).abs() / 0.18).max(0.);
                    blend(blend(CYAN, ICE, f), CHAMPAGNE, glint * 0.8)
                } else if done {
                    ICE
                } else {
                    DOT
                };
                let glow = if active && hc.is_none() {
                    0.23 * (1. - d.max(0.) / 4.).max(0.).powi(2)
                } else {
                    0.
                };
                *p = pixel(blend(bg, color, edge(d).max(glow)), 1.);
            }
        }
    };
    pill(PAD as f32, 20., BADGE_WIDTH as f32, 24., true, false, false);
    let growth = frame
        .sweep
        .map_or(1., |p| 1. - (1. - 2. * p).max(0.).powi(3));
    let mut x = w - PAD as f32;
    for i in (0..GUIDE_STEPS).rev() {
        let active = i == step;
        let length = if active { 7. + 23. * growth } else { 7. };
        x -= length;
        pill(x, 28.5, length, 7., false, active, i < step);
        x -= 9.;
    }
}

pub fn highlight(c: &Canvas, r: RECT) {
    let width = r.right - r.left;
    let height = r.bottom - r.top;
    if crate::accessibility::high_contrast() {
        c.focus(
            c.area(r.left - 4, r.top - 4, width + 8, height + 8),
            comp::CONTROL_RADIUS,
        );
        return;
    }
    let area = c.area(r.left - 8, r.top - 8, width + 16, height + 16);
    let (pw, ph) = (area.right - area.left, area.bottom - area.top);
    let Some(mut bitmap) = GuideBitmap::new(pw, ph) else {
        return;
    };
    let frame = Frame::current();
    let pulse = frame.breath();
    let dpi = c.dpi as f32 / 96.;
    let w = width as f32 + 8.;
    let h = height as f32 + 8.;
    for (j, row) in bitmap.pixels().chunks_exact_mut(pw as usize).enumerate() {
        let y = (j as f32 + 0.5) / dpi - 4.;
        for (i, out) in row.iter_mut().enumerate() {
            let x = (i as f32 + 0.5) / dpi - 4.;
            let d = rounded_distance(x, y, w, h, 7.);
            if !(-2. ..4.).contains(&d) {
                *out = 0;
                continue;
            }
            let hairline = (0.5 + (0.65 - d.abs()) * dpi).clamp(0., 1.);
            let bloom = 0.23 * (1. - d.abs() / 4.).max(0.).powi(2);
            *out = pixel(
                orbit(perimeter(x, y, w, h) - frame.turn),
                pulse * hairline.max(bloom),
            );
        }
    }
    bitmap.composite(c, area.left, area.top);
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
        tr("目標音量の初期設定", "Set initial volume"),
        LEVEL_HEIGHT,
        Page::Level {
            target: LevelTarget::new(target),
            preview: Preview::new(),
            status: tr(
                "試聴はボタンを押したときだけ鳴ります。",
                "Audio plays only when you press Play sample.",
            ),
            drag: false,
            awaiting_initial_setup,
        },
    );
}
pub fn tutorial(parent: HWND, remeasure: &str) {
    open(
        parent,
        tr("チュートリアル", "Tutorial"),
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
        tr(
            "トレイに最小化すると、ゲームの音量調整を続けます。",
            "Minimize to the tray to keep adjusting game volume.",
        )
    } else {
        tr(
            "プレビューではゲームの音量を変更しません。",
            "Preview leaves game volume unchanged.",
        )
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
    let gap = scale(LIST_GUIDE_GAP, dpi);
    let mut expanded = target;
    expanded.top -= gap;
    expanded.bottom += gap;
    let mut inner = bounds;
    inner.left += gap;
    inner.right -= gap;
    placement(expanded, inner, w, h, edge)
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
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED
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
                        Playback::Starting | Playback::Playing => {
                            tr("サンプルを停止", "Stop sample")
                        }
                        Playback::Stopping => tr("停止処理中", "Stopping"),
                        Playback::Idle => tr("サンプルを再生", "Play sample"),
                    },
                    Kind::Secondary,
                ),
                (
                    WIDTH - PAD - 112 - BUTTON_GAP - 96,
                    LEVEL_Y,
                    96,
                    tr("後で設定", "Later"),
                    Kind::Secondary,
                ),
                (
                    WIDTH - PAD - 112,
                    LEVEL_Y,
                    112,
                    tr("この値を使う", "Use this level"),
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
                            tr("完了", "Finish")
                        } else {
                            tr("次へ", "Next")
                        },
                        Kind::Primary,
                    ),
                    (skip, y, width, tr("スキップ", "Skip"), Kind::Subtle),
                ];
                if *step > 0 {
                    buttons.push((
                        skip - BUTTON_GAP - width,
                        y,
                        width,
                        tr("戻る", "Back"),
                        Kind::Secondary,
                    ));
                }
                buttons
            }
            Page::AudioScope => vec![
                (
                    PAD,
                    CLOSE_Y,
                    196,
                    tr("ゲームのみ（このまま）", "Games only (default)"),
                    Kind::Primary,
                ),
                (
                    PAD + 196 + BUTTON_GAP,
                    CLOSE_Y,
                    BODY_WIDTH - 196 - BUTTON_GAP,
                    tr("すべての音声アプリにも適用", "Include all audio apps"),
                    Kind::Secondary,
                ),
            ],
            Page::Close { .. } => vec![
                (
                    PAD,
                    CLOSE_Y,
                    136,
                    tr("トレイに最小化", "Minimize to tray"),
                    Kind::Primary,
                ),
                (
                    PAD + 136 + BUTTON_GAP,
                    CLOSE_Y,
                    120,
                    tr("アプリを終了", "Exit app"),
                    Kind::Danger,
                ),
                (
                    WIDTH - PAD - 112,
                    CLOSE_Y,
                    112,
                    tr("キャンセル", "Cancel"),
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
        if self.parent.is_null() {
            return;
        }
        unsafe {
            let mut client = RECT::default();
            if IsIconic(self.parent) != 0
                || GetClientRect(self.parent, &mut client) == 0
                || client.right <= 0
                || client.bottom <= 0
            {
                return;
            }
            let (target, dpi) = guide_anchor(
                *step,
                client.right,
                client.bottom,
                GetDpiForWindow(self.parent).max(96) as i32,
            );
            let (x, y, tip, below) = guide_placement(*step, target, client, dpi);
            let mut origin = POINT { x, y };
            if ClientToScreen(self.parent, &mut origin) == 0 {
                return;
            }
            let w = scale(GUIDE_W, dpi);
            let h = scale(guide_height(*step) + TAIL, dpi);
            let mut r = RECT::default();
            GetWindowRect(self.hwnd, &mut r);
            if r.left != origin.x
                || r.top != origin.y
                || r.right - r.left != w
                || r.bottom - r.top != h
            {
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    origin.x,
                    origin.y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            if self.balloon.get() != Some((h, dpi, tip, below)) {
                self.balloon.set(Some((h, dpi, tip, below)));
                InvalidateRect(self.hwnd, null(), 0);
            }
        }
    }

    fn guide_bitmap(&self, dpi: i32, step: usize, frame: Frame) -> Option<GuideBitmap> {
        let width = scale(GUIDE_W, dpi);
        let h = guide_height(step);
        let mut bitmap = GuideBitmap::new(width, scale(h + TAIL, dpi))?;
        let (_, _, tip, below) = self.balloon.get().unwrap_or((0, dpi, width / 2, false));
        let hc = crate::accessibility::high_contrast().then(|| {
            let t = crate::accessibility::theme();
            (t.neutral_background_1, t.text)
        });
        surface(&mut bitmap, dpi, step, tip, below, frame, hc);
        bitmap.draw(dpi, |c| self.draw(c));
        // GDI の文字とボタン描画で消えたアルファを、不透明な内側だけ復元する。
        let y = self.guide_offset();
        let top = scale(y + 12, dpi) as usize;
        let bottom = scale(y + h - 10, dpi) as usize;
        let margin = scale(16, dpi) as usize;
        for row in bitmap
            .pixels()
            .chunks_exact_mut(width as usize)
            .take(bottom)
            .skip(top)
        {
            for p in &mut row[margin..width as usize - margin] {
                *p |= 0xff000000;
            }
        }
        Some(bitmap)
    }

    fn draw_guide(&self, c: &Canvas, step: usize, body: &str) {
        let y = self.guide_offset();
        let w = GUIDE_W - 2 * PAD;
        let footer = guide_footer_y(step);
        let hc = crate::accessibility::high_contrast();
        let foreground = |color| if hc { c.theme.text } else { color };
        c.label(
            c.area(PAD, y + sp::XL, BADGE_WIDTH, sp::XXL),
            &format!("STEP {} / {GUIDE_STEPS}", step + 1),
            foreground(ICE),
            true,
            true,
        );
        c.text_with(
            c.area(PAD, y + 52, w, CONTROL),
            titles()[step],
            foreground(crate::design_tokens::global::color::WHITE),
            c.title,
            false,
        );
        let help = tf!(
            "{}\nTab / Shift+Tab で項目を移動、Enter / Space で実行します。Esc で終了、F1 で説明に戻ります。\n現在の項目　{}",
            "{}\nTab / Shift+Tab moves focus. Enter / Space activates a button. Esc exits. Press F1 to return.\nCurrent item: {}",
            titles()[step],
            self.buttons()[self.focus].3
        );
        description(
            c,
            if GUIDE_HELP.get() { &help } else { body },
            c.area(PAD, y + 92, w, footer - 108),
            foreground(GUIDE_TEXT),
        );
        c.fill(
            c.area(PAD, y + footer - sp::M, w, 1),
            foreground(GUIDE_RULE),
            radius::NONE,
        );
        c.label(
            c.area(PAD, y + footer, 120, CONTROL),
            tr("F1  操作方法", "F1  Controls"),
            foreground(GUIDE_HINT),
            false,
            false,
        );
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
                caption(
                    c,
                    tr(
                        "試聴して目標音量を決める",
                        "Play a sample and choose a target",
                    ),
                );
                body(
                    c,
                    if *awaiting_initial_setup {
                        tr(
                            "サンプルは Windows の既定の出力で鳴ります。\n値を確定するまではゲーム音量を自動調整しません。",
                            "The sample uses your default Windows audio output.\nAutomatic adjustments start once you confirm a level.",
                        )
                    } else {
                        tr(
                            "サンプルは Windows の既定の出力で鳴ります。\n普段使うヘッドホンやスピーカーを既定にして試聴してください。",
                            "The sample uses your default Windows audio output.\nSet your usual headphones or speakers as the default first.",
                        )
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
                caption(c, scope_title());
                description(
                    c,
                    scope_body(),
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
                caption(c, tr("設定画面を閉じますか？", "Close settings?"));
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
                        tr(
                            "Windows 起動時に自動起動（次回自動起動）",
                            "Start with Windows at next sign-in",
                        )
                    } else {
                        tr(
                            "Windows 起動時に自動起動（制御モードで変更可能）",
                            "Start with Windows (change in control mode)",
                        )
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
                tf!(
                    "目標音量の初期設定\n目標：{}\n{status}",
                    "Set initial volume\nTarget: {}\n{status}",
                    target.label()
                ),
                tr("\n矢印キー：目標音量を調整", "\nArrow keys: Adjust target"),
            ),
            Page::AudioScope => (format!("{}\n{}", scope_title(), scope_body()), ""),
            Page::Guide { step, text } => (
                tf!(
                    "チュートリアル {} / {GUIDE_STEPS}\n{}\n{}",
                    "Tutorial {} / {GUIDE_STEPS}\n{}\n{}",
                    step + 1,
                    titles()[*step],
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
                let value = if *autostart {
                    tr("オン", "On")
                } else {
                    tr("オフ", "Off")
                };
                (
                    tf!(
                        "設定画面を閉じますか？\n{}\n{}",
                        "Close settings?\n{}\n{}",
                        close_behavior(*armed),
                        unavailable.map(str::to_owned).unwrap_or_else(|| tf!(
                            "Windows 起動時に自動起動：{value}",
                            "Start with Windows: {value}"
                        ))
                    ),
                    "",
                )
            }
        };
        let selected = self.buttons().get(self.focus).map_or(
            tr("Windows 起動時に自動起動", "Start with Windows"),
            |button| button.3,
        );
        tf!(
            "{detail}\n\n現在の項目：{selected}\nTab / Shift+Tab：移動\nEnter / Space：実行\nEsc：閉じる{extra}",
            "{detail}\n\nCurrent item: {selected}\nTab / Shift+Tab: Move focus\nEnter / Space: Activate\nEsc: Close{extra}"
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
                        *status = tr("停止処理中…", "Stopping…");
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
                start_motion(self.hwnd, self.parent, true);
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
        let dpi = self.balloon.get().map_or_else(
            || unsafe { GetDpiForWindow(self.hwnd) }.max(96) as i32,
            |(_, dpi, ..)| dpi,
        );
        let x = (lp as i16 as i32) * 96 / dpi;
        let y = ((lp >> 16) as i16 as i32) * 96 / dpi;
        match msg {
            WM_CLOSE => return Some(self.cancel()),
            WM_PAINT => {
                if let Page::Guide { step, .. } = self.page {
                    let mut ps = PAINTSTRUCT::default();
                    unsafe {
                        BeginPaint(self.hwnd, &mut ps);
                    }
                    let painted = self
                        .guide_bitmap(dpi, step, Frame::current())
                        .is_some_and(|b| b.present(self.hwnd));
                    unsafe {
                        EndPaint(self.hwnd, &ps);
                    }
                    if !painted {
                        return Some(self.cancel());
                    }
                } else {
                    paint_at_dpi(self.hwnd, dpi, |c| self.draw(c));
                }
                return Some(Effect::None);
            }
            WM_TIMER if wp == GUIDE_TIMER && matches!(self.page, Page::Guide { .. }) => {
                if MOTION.get().is_none() || unsafe { IsIconic(self.parent) } != 0 {
                    return Some(Effect::Idle);
                }
                if crate::accessibility::high_contrast() {
                    stop_motion(self.hwnd);
                }
                unsafe { InvalidateRect(self.parent, null(), 0) };
            }
            WM_TIMER => {
                if let Page::Level {
                    preview, status, ..
                } = &mut self.page
                {
                    match preview.playback() {
                        Playback::Starting | Playback::Stopping => return Some(Effect::Idle),
                        Playback::Playing => {
                            let playing = tr(
                                "ループ再生中。スライダーで音量を調整できます。",
                                "Looping. Use the slider to adjust the volume.",
                            );
                            if *status == playing {
                                return Some(Effect::Idle);
                            }
                            *status = playing;
                        }
                        Playback::Idle => {
                            unsafe { KillTimer(self.hwnd, 1) };
                            *status = if *status == tr("停止処理中…", "Stopping…") {
                                tr("停止しました。", "Stopped.")
                            } else {
                                tr(
                                    "再生できませんでした。Windowsの出力先を確認してください。",
                                    "Playback failed. Check your Windows audio output.",
                                )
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
                    wide(tr(
                        "キーボード操作と現在の項目",
                        "Keyboard shortcuts and current item",
                    ))
                    .as_ptr(),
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
    assert!(x >= bounds.left && y >= bounds.top);
    assert!(x + w <= bounds.right && y + h <= bounds.bottom);
    let frame = Frame::at(SWEEP_MS / 2, true);
    for r in [Some(target), extra].into_iter().flatten() {
        let px = pixels(r);
        assert!(px.bottom <= y || px.top >= y + h || px.left >= x + w || px.right <= x);
        let x = px.left + scale(sp::XXL, c.dpi);
        let y = px.top - scale(4, c.dpi);
        let before = unsafe { GetPixel(c.dc, x, y) };
        let inside = unsafe { GetPixel(c.dc, x, px.top + 1) };
        highlight(c, r);
        assert_eq!(unsafe { GetPixel(c.dc, x, px.top + 1) }, inside);
        if !crate::accessibility::high_contrast() {
            assert_ne!(unsafe { GetPixel(c.dc, x, y) }, before);
        }
    }
    let mut card = window.guide_bitmap(c.dpi, step, frame).unwrap();
    let arrow_y = if below {
        scale(7, c.dpi)
    } else {
        h - scale(7, c.dpi)
    };
    let center = (arrow_y * w + tip) as usize;
    assert_eq!(card.pixels()[center] >> 24, 255);
    assert_eq!(card.pixels()[center + scale(TAIL, c.dpi) as usize] >> 24, 0);
    card.composite(c, x, y);
    if c.dpi == 96 {
        crate::ui::save_preview(c, &format!("tutorial_step{}", step + 1));
    }
}

#[test]
fn running_apps_guide_fits_when_parent_uses_compact_scaling() {
    let width = 1500;
    let height = 800;
    let (mut target, dpi) = guide_anchor(RUNNING_APPS_STEP, width, height, 192);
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
fn guide_sweep_is_single_and_breath_is_restrained() {
    assert_eq!(Frame::at(0, false).sweep, None);
    assert_eq!(Frame::at(0, true).sweep, Some(0.));
    assert_eq!(Frame::at(SWEEP_MS / 2, true).sweep, Some(0.5));
    for ms in [SWEEP_MS, ORBIT_MS, ORBIT_MS + 1] {
        assert_eq!(Frame::at(ms, true).sweep, None);
    }
    for ms in 0..=ORBIT_MS {
        assert!((0.82..=1.).contains(&Frame::at(ms, true).breath()));
    }
    assert_eq!(orbit(0.), orbit(1.));
    assert_eq!(orbit(0.38), ICE);
    assert_eq!(orbit(0.60), CHAMPAGNE);
}

#[test]
fn guide_shimmer_progresses_once_and_settles_without_residue() {
    for dpi in [96, 120, 144, 192] {
        let w = preview_window(Page::Guide {
            step: 1,
            text: steps("Ctrl+Alt+F11"),
        });
        let width = scale(GUIDE_W, dpi);
        w.balloon.set(Some((
            scale(guide_height(1) + TAIL, dpi),
            dpi,
            width / 2,
            false,
        )));
        let top = |frame: Frame| {
            let mut card = w.guide_bitmap(dpi, 1, frame).unwrap();
            card.pixels()[..scale(sp::XL, dpi) as usize * width as usize].to_vec()
        };
        // 光沢は上部だけを横切り、進行に応じて位置が変わる。
        let early = top(Frame::at(SWEEP_MS / 4, true));
        let late = top(Frame::at(SWEEP_MS * 3 / 4, true));
        assert_ne!(early, late);
        // 収束後は遷移の有無にかかわらず同じ画素になり、残像を残さない。
        let settled = SWEEP_MS + 40;
        assert_eq!(
            top(Frame::at(settled, true)),
            top(Frame::at(settled, false))
        );
    }
}

#[test]
fn guide_motion_preserves_text_and_button_pixels() {
    let plays = AUDITION_CALLS.get();
    for dpi in [96, 120, 144, 192] {
        for step in 0..GUIDE_STEPS {
            let w = preview_window(Page::Guide {
                step,
                text: steps("Ctrl+Alt+Shift+Win+F11"),
            });
            let height = guide_height(step) + TAIL;
            let below = step == 0;
            let width = scale(GUIDE_W, dpi);
            w.balloon
                .set(Some((scale(height, dpi), dpi, width / 2, below)));
            let mut a = w.guide_bitmap(dpi, step, Frame::default()).unwrap();
            let mut b = w
                .guide_bitmap(dpi, step, Frame::at(SWEEP_MS / 2, true))
                .unwrap();
            let y = w.guide_offset();
            let first = scale(y + 86, dpi) as usize;
            let last = scale(y + guide_height(step) - 12, dpi) as usize;
            let margin = scale(PAD - 2, dpi) as usize;
            for (a, b) in a
                .pixels()
                .chunks_exact(width as usize)
                .zip(b.pixels().chunks_exact(width as usize))
                .take(last)
                .skip(first)
            {
                let inner = margin..width as usize - margin;
                assert_eq!(a[inner.clone()], b[inner.clone()]);
                assert!(a[inner].iter().all(|p| p >> 24 == 255));
            }
            for (i, (x, y, b, ..)) in w.buttons().into_iter().enumerate() {
                for px in [scale(x, dpi), scale(x + b, dpi) - 1] {
                    for py in [scale(y, dpi), scale(y + CONTROL, dpi) - 1] {
                        assert_eq!(w.hit(px * 96 / dpi, py * 96 / dpi), Some(i));
                    }
                }
            }
        }
    }
    assert_eq!(AUDITION_CALLS.get(), plays);
}

#[test]
fn silent_motion_cleans_up() {
    let plays = AUDITION_CALLS.get();
    MOTION.set(Some(Motion {
        started: std::time::Instant::now(),
        transition: true,
    }));
    stop_motion(null_mut());
    assert!(MOTION.get().is_none());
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
            dialog.SetTitle(if crate::i18n::english() {
                w!("Add folder")
            } else {
                w!("フォルダ追加")
            })?;
            dialog.SetOptions(flags | FOS_PICKFOLDERS)?;
        } else {
            dialog.SetTitle(if crate::i18n::english() {
                w!("Exclude executable")
            } else {
                w!("除外する exe 名")
            })?;
            dialog.SetOptions(flags | FOS_FILEMUSTEXIST)?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: if crate::i18n::english() {
                    w!("Executables (*.exe)")
                } else {
                    w!("実行ファイル (*.exe)")
                },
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
    fn fluent_dialog_button_bounds_and_english_text_fit() {
        crate::i18n::apply(crate::i18n::LanguagePreference::En);
        fluent_dialog_button_bounds_and_japanese_text_fit();
    }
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
                status: tr(
                    "試聴はボタンを押したときだけ鳴ります。",
                    "Audio plays only when you press Play sample.",
                ),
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
