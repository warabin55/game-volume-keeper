//! Native Windows UI. Only the message thread owns windows; all mixer work is
//! performed by the engine. Drawing and hit testing use the same DIP layout.
use crate::engine::{Command, View};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
};

const TITLE: &str = "GameVolumeKeeper Rust";
const POP_CLASS: &str = "GameVolumeKeeper Rust Meter";
const TRAY_MSG: u32 = 0x8000 + 42;
const SHOW_MSG: u32 = TRAY_MSG + 1;
const BG: u32 = 0x201a18;
const CARD: u32 = 0x2e2522;
const PANEL: u32 = 0x463732;
const FG: u32 = 0xf5f3f1;
const DIM: u32 = 0xb4a39b;
const BLUE: u32 = 0xff8d4c;
const LIGHT: u32 = 0xffb388;
const GREEN: u32 = 0x7cb93f;
const YELLOW: u32 = 0x0b9ef5;
const ROW: i32 = 32;
const FIRST: i32 = 347;
use crate::{config::normalize_path, dialogs, startup, update};
use std::time::{Duration, Instant};
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn visible_rows(height: i32) -> usize {
    ((height - FIRST - 109) / ROW).max(1) as usize
}
fn percentage(v: f32) -> i32 {
    (v.clamp(0.0, 1.0) * 100.0).round() as i32
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Row(usize),
    Rule(usize, usize),
    Tab(usize),
    Chat,
    Bypass,
    Enable,
    Mute,
    Measure,
    Undo,
    Remove,
    Ignore,
    Unlock,
    Reference,
    Set,
    Exit,
    Hide,
    Prev,
    Next,
    Check,
    Install,
    Sample,
    Guide,
    Tips,
    All,
    Startup,
    HideIgnored,
    Bind(usize),
    Reset(usize),
    Slider(usize),
    AutoDirs,
    AddDir,
    DelDir,
    Steam,
    AddIgnore,
    DelIgnore,
}
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
thread_local! { static STATE:RefCell<Option<Ui>>=const {RefCell::new(None)}; }

struct Ui {
    hwnd: HWND,
    popup: HWND,
    rx: Receiver<View>,
    tx: Sender<Command>,
    view: Option<View>,
    selected: Vec<String>,
    anchor: Option<String>,
    tab: usize,
    rule: [Option<String>; 2],
    rule_top: [usize; 2],
    current: i32,
    drag: Option<(usize, RECT, f64)>,
    slider_display: SliderDisplay,
    displayed_rows: Vec<(usize, String)>,
    capture: Option<usize>,
    hover: Option<(Action, Instant)>,
    tip_visible: bool,
    autostart: bool,
    notice: String,
    update_text: String,
    background: bool,
    ready: bool,
    first: bool,
    top: usize,
    rows: usize,
    hits: Vec<(RECT, Action)>,
    keys: [bool; 2],
    specs: [String; 2],
    tray: bool,
    taskbar_created: u32,
    last_popup: Option<(i32, i32, i32, i32, String)>,
}
#[derive(Default)]
struct SliderDisplay {
    pending: [Option<(u64, f64)>; 2],
    revision: u64,
}
impl SliderDisplay {
    fn request(&mut self, index: usize, value: f64) -> u64 {
        self.revision += 1;
        self.pending[index] = Some((self.revision, value));
        self.revision
    }
    fn acknowledge(&mut self, revision: u64) {
        for slot in &mut self.pending {
            if slot.is_some_and(|(sent, _)| sent <= revision) {
                *slot = None;
            }
        }
    }
    fn value(&self, index: usize, acknowledged: f64) -> f64 {
        self.pending
            .get(index)
            .and_then(|value| *value)
            .map_or(acknowledged, |(_, value)| value)
    }
}
fn rendered_row(displayed: &[(usize, String)], rows: &[Entry], index: usize) -> Option<usize> {
    let (_, key) = displayed.iter().find(|(i, _)| *i == index)?;
    rows.iter().position(|row| row.key == *key)
}
fn scaled(n: i32, dpi: i32) -> i32 {
    (n * dpi + 48) / 96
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
fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub(crate) struct Canvas {
    pub(crate) dc: HDC,
    pub(crate) dpi: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) body: HFONT,
    pub(crate) bold: HFONT,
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
                RoundRect(self.dc, r.left, r.top, r.right, r.bottom, d, d);
                SelectObject(self.dc, pen);
                SelectObject(self.dc, old);
            } else {
                FillRect(self.dc, &r, b);
            }
            DeleteObject(b);
        }
    }
    pub(crate) fn label(&self, mut r: RECT, s: &str, color: u32, bold: bool, center: bool) {
        unsafe {
            let old = SelectObject(self.dc, if bold { self.bold } else { self.body });
            SetTextColor(self.dc, color);
            DrawTextW(
                self.dc,
                wide(s).as_ptr(),
                -1,
                &mut r,
                DT_NOPREFIX
                    | DT_END_ELLIPSIS
                    | DT_SINGLELINE
                    | DT_VCENTER
                    | if center { DT_CENTER } else { DT_LEFT },
            );
            SelectObject(self.dc, old);
        }
    }
}
pub(crate) fn paint(hwnd: HWND, draw: impl FnOnce(&Canvas)) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let target = BeginPaint(hwnd, &mut ps);
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r);
        let (w, h) = dims(&r);
        if w > 0 && h > 0 && !target.is_null() {
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let dc = CreateCompatibleDC(target);
            let bm = CreateCompatibleBitmap(target, w, h);
            let prev = SelectObject(dc, bm);
            let font = |size, weight| {
                CreateFontW(
                    -scaled(size, dpi),
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    1,
                    0,
                    0,
                    5,
                    0,
                    wide("Yu Gothic UI").as_ptr(),
                )
            };
            let body = font(13, 400);
            let bold = font(16, 600);
            SetBkMode(dc, TRANSPARENT as i32);
            let c = Canvas {
                dc,
                dpi,
                width: w * 96 / dpi,
                height: h * 96 / dpi,
                body,
                bold,
            };
            c.fill(r, BG, 0);
            draw(&c);
            BitBlt(target, 0, 0, w, h, dc, 0, 0, SRCCOPY);
            SelectObject(dc, prev);
            DeleteObject(bm);
            DeleteObject(body);
            DeleteObject(bold);
            DeleteDC(dc);
        }
        EndPaint(hwnd, &ps);
    }
}

struct Screen<'a> {
    c: &'a Canvas,
    hits: &'a mut Vec<(RECT, Action)>,
    hover: Option<Action>,
}
impl Screen<'_> {
    fn fill(&self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        self.c.fill(self.c.area(x, y, w, h), color, 0)
    }
    fn text(&self, x: i32, y: i32, w: i32, s: &str, col: u32) {
        self.c.label(self.c.area(x, y, w, 30), s, col, false, false)
    }
    fn btn(&mut self, x: i32, y: i32, w: i32, s: &str, a: Action, ok: bool) {
        let r = self.c.area(x, y, w, 30);
        let (bg, fg) = match a {
            _ if !ok => (0x39302c, DIM),
            Action::Remove | Action::DelDir | Action::DelIgnore => (0x332b50, 0xb2b2ff),
            Action::Chat if s.ends_with("ON") => (YELLOW, BG),
            _ if self.hover == Some(a) => (0x604b43, FG),
            _ => (PANEL, FG),
        };
        self.c.fill(r, bg, 6);
        self.c.label(r, s, fg, false, true);
        if ok {
            self.hits.push((r, a));
        }
    }
    #[allow(clippy::too_many_arguments)] // Same DIP geometry as btn, plus a separate checked state.
    fn check(&mut self, x: i32, y: i32, w: i32, s: &str, a: Action, on: bool, ok: bool) {
        self.fill(x, y + 8, 14, 14, if on { BLUE } else { BG });
        if on {
            self.c
                .label(self.c.area(x - 1, y + 6, 16, 17), "✓", FG, false, true);
        }
        self.text(x + 19, y, w - 19, s, if ok { FG } else { DIM });
        if ok {
            self.hits.push((self.c.area(x, y, w, 30), a));
        }
    }
    fn slider(&mut self, x: i32, y: i32, w: i32, id: usize, value: f64, ok: bool) {
        let (lo, hi) = range(id);
        let pos = (((value - lo) / (hi - lo)).clamp(0., 1.) * f64::from(w - 18)).round() as i32;
        self.fill(x, y + 7, w, 5, PANEL);
        self.fill(x + pos, y + 1, 18, 17, if ok { BLUE } else { DIM });
        if ok {
            self.hits
                .push((self.c.area(x, y, w, 20), Action::Slider(id)));
        }
    }
}
fn range(id: usize) -> (f64, f64) {
    match id {
        0 => (-60., -6.),
        1 => (-30., -3.),
        _ => (1., 100.),
    }
}
fn tip(a: Action) -> &'static str {
    use Action::*;
    match a {
        Reset(0) => "雑談ホットキーを初期値（Ctrl+Alt+F10）に戻します。",
        Reset(_) => "再計測ホットキーを初期値（Ctrl+Alt+F11）に戻します。",
        Bind(_) => {
            "枠を選び、設定するキーの組み合わせを押します。Backspace または Esc で解除できます。"
        }
        Slider(0) => "ゲーム音量をそろえる目標ラウドネスです。変更は自動保存されます。",
        Slider(1) => "雑談モード中の追加の減衰量です。変更は自動保存されます。",
        Sample => "サンプル音を試聴して、基準にする目標音量（LUFS）を決めます。",
        Guide => "使い方ガイドをもう一度表示します。",
        Chat => {
            "稼働中ゲームの音量を「雑談モード減衰量」だけ一時的に下げます。もう一度押すと元に戻ります。"
        }
        Bypass => "自動音量調整を一時停止します。もう一度押すと再開します。",
        Row(_) => "Shift / Ctrl + クリックで複数選択、Ctrl+A で全選択できます。",
        All => "全ゲームの手動固定を解除し、現在の目標音量で音量を再計算します。",
        Mute => "選択したゲームが背面にある間だけ自動ミュートする設定を切り替えます。",
        Undo => "直前の自動調整前の音量に戻します。",
        Measure => "選択したアプリの音量を測り直します。",
        Reference => "選択したアプリ（先頭の 1 件）の計測音量を新しい目標音量にします。",
        Check => "GitHub の最新版を確認します。",
        Install => "更新内容を確認し、同意した場合のみ更新します。",
        Tips => "ボタンなどにマウスを重ねたときの説明表示を ON/OFF します。",
        HideIgnored => "状態が「除外」のアプリを一覧に表示しません。",
        Remove => "選択したゲームの記憶を削除します（Delete キーでも可）。",
        Enable => "選択したゲームの音量管理を有効/無効に切り替えます。",
        Ignore => "選択したアプリを除外リストに追加し、音量管理の対象から外します。",
        Unlock => "手動固定を解除し、現在の目標音量で自動計算に戻します。",
        Set | Slider(_) => "スライダーの音量で、選択したアプリを手動固定します。",
        _ => "",
    }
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
        Idle => (version.into(), "アップデート確認".into(), true),
        Checking => ("確認中…".into(), "アップデート確認".into(), false),
        Current => (
            format!("{version}  最新版です"),
            "アップデート確認".into(),
            true,
        ),
        Available(v) => (
            format!("{version} → v{v} あり"),
            format!("v{v} へ更新"),
            true,
        ),
        Installing => ("更新中…".into(), "アップデート確認".into(), false),
        Error(e) => (e, "アップデート確認".into(), true),
    };
    (desc, name, ok, action)
}
struct Entry {
    key: String,
    path: String,
    volume: i32,
    enabled: bool,
    mute: bool,
    cells: Vec<String>,
}
fn entries(v: &View, tab: usize) -> Vec<Entry> {
    let cfg = &v.settings;
    let mut rows = Vec::new();
    let mut add = |path: &str, session: Option<&crate::engine::SessionView>| {
        let p = normalize_path(path);
        let g = cfg.games.get(&p);
        let exe = path.rsplit(['\\', '/']).next().unwrap_or(path);
        let ignored = cfg.exclude_exes.iter().any(|s| s.eq_ignore_ascii_case(exe));
        if session.is_some() && ignored && cfg.hide_ignored {
            return;
        }
        let name = session
            .map(|s| s.name.clone())
            .or_else(|| g.map(|g| g.display_name.clone()))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| exe.into());
        let enabled = g.is_some_and(|g| g.enabled) || session.is_some_and(|s| s.enabled);
        let mute = g.is_some_and(|g| g.mute_when_inactive);
        let vol = g
            .and_then(|g| g.manual_volume.or(g.fixed_volume))
            .map(percentage);
        let saved = vol.map_or("—".into(), |n| format!("{n}%"));
        let lufs = g
            .and_then(|g| g.measured_lufs)
            .map_or("—".into(), |n| format!("{n:.1}"));
        let mode = if ignored {
            "除外".into()
        } else if let Some(n) = v.progress.get(&p) {
            format!("計測中 {n}/{}", cfg.sample_count)
        } else if session.is_some_and(|s| s.muted) {
            "ミュート".into()
        } else if !enabled {
            "対象外".into()
        } else if g.is_some_and(|g| g.manual_volume.is_some()) {
            "手動固定".into()
        } else if vol.is_some() {
            "自動固定".into()
        } else {
            "待機中".into()
        };
        let reason = v.reasons.get(&p).cloned().unwrap_or_default();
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
    Some((mods, vk?))
}

impl Ui {
    fn draw(&mut self, c: &Canvas) {
        use Action::*;
        self.hits.clear();
        self.displayed_rows.clear();
        let (w, h) = (c.width, c.height);
        dialogs::anchors(&[
            rect(35, 129, w - 480, 24),
            rect(w - 258, 14, 122, 30),
            rect(30, h - 95, 73, 30),
            rect(279, h - 95, 152, 30),
            rect(214, h - 68, 177, 30),
            rect(w - 45, -32, 45, 32),
        ]);
        let mut d = Screen {
            c,
            hits: &mut self.hits,
            hover: self.hover.map(|v| v.0),
        };
        unsafe {
            let font = CreateFontW(
                -scaled(20, c.dpi),
                0,
                0,
                0,
                700,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Segoe UI").as_ptr(),
            );
            let old = SelectObject(c.dc, font);
            SetTextColor(c.dc, FG);
            DrawTextW(
                c.dc,
                wide("GameVolumeKeeper").as_ptr(),
                -1,
                &mut c.area(18, 11, 199, 36),
                DT_SINGLELINE | DT_VCENTER,
            );
            SelectObject(c.dc, old);
            DeleteObject(font);
        }
        let Some(v) = self.view.as_ref() else {
            d.text(224, 14, w - 240, "オーディオセッションを確認中…", DIM);
            return;
        };
        let cfg = &v.settings;
        let armed = v.armed;
        let slider_value = |i, n| {
            self.drag
                .filter(|(k, _, _)| *k == i)
                .map_or_else(|| self.slider_display.value(i, n), |(_, _, v)| v)
        };
        let target = slider_value(0, cfg.target_lufs);
        let duck = slider_value(1, 20. * f64::from(cfg.chat_factor).log10());
        let (status, color) = if !armed {
            ("プレビュー".into(), YELLOW)
        } else if v.bypass {
            ("バイパス中".into(), DIM)
        } else if v.chat {
            (format!("雑談モード  {duck:+.0} dB"), YELLOW)
        } else if !v.progress.is_empty() {
            (format!("計測中  {} 件", v.progress.len()), BLUE)
        } else {
            (
                format!(
                    "稼働中  ·  対象 {} 件",
                    v.sessions.iter().filter(|s| s.enabled).count()
                ),
                GREEN,
            )
        };
        let x = w - 585;
        d.fill(220, 14, x - 228, 30, CARD);
        c.label(
            c.area(221, 14, x - 230, 30),
            &format!("●  {status}"),
            color,
            false,
            true,
        );
        d.btn(x, 14, 104, "初期音量設定", Sample, true);
        d.check(x + 112, 14, 92, "ヒント表示", Tips, cfg.show_tooltips, true);
        d.btn(x + 207, 14, 112, "チュートリアル", Guide, true);
        d.btn(
            w - 258,
            14,
            122,
            if v.chat {
                "雑談モード  ON"
            } else {
                "雑談モード  OFF"
            },
            Chat,
            armed,
        );
        d.btn(
            w - 132,
            14,
            114,
            if v.bypass {
                "バイパス  ON"
            } else {
                "バイパス  OFF"
            },
            Bypass,
            armed,
        );
        d.fill(18, 58, w - 36, 194, PANEL);
        d.fill(19, 59, w - 38, 192, CARD);
        c.label(c.area(35, 69, 108, 30), "基本設定", FG, true, false);
        let (upd, lbl, can, action) = update_state();
        d.text(
            145,
            69,
            w - 330,
            if self.notice.is_empty() {
                &upd
            } else {
                &self.notice
            },
            DIM,
        );
        d.btn(w - 178, 69, 143, &lbl, action, can);
        let k = w - 415;
        for (i, y, label, value) in [
            (0, 102, "目標音量 (LUFS)", format!("{target:.1} LUFS")),
            (1, 151, "雑談モード減衰量", format!("{duck:+.0} dB")),
        ] {
            d.text(35, y, 160, label, FG);
            d.text(k - 111, y, 98, &value, LIGHT);
            d.slider(
                35,
                y + 27,
                k - 65,
                i,
                if i == 0 { target } else { duck },
                true,
            );
            d.text(
                k,
                y + 11,
                118,
                if i == 0 {
                    "雑談ホットキー"
                } else {
                    "再計測ホットキー"
                },
                FG,
            );
            let active = self.capture == Some(i);
            d.fill(k + 125, y + 10, 151, 31, if active { BLUE } else { PANEL });
            d.fill(k + 126, y + 11, 149, 29, BG);
            d.text(
                k + 132,
                y + 11,
                140,
                if active {
                    "キーを押してください"
                } else if self.specs[i].is_empty() {
                    "なし"
                } else {
                    &self.specs[i]
                },
                FG,
            );
            d.hits.push((c.area(k + 125, y + 10, 151, 31), Bind(i)));
            d.btn(k + 281, y + 10, 30, "↺", Reset(i), true);
            let (state, col) = if active {
                ("入力中", BLUE)
            } else if self.specs[i].is_empty() || !armed {
                ("無効", DIM)
            } else if self.capture.is_some() {
                ("入力待ち", DIM)
            } else if self.keys[i] {
                ("登録済み", GREEN)
            } else {
                ("登録失敗", 0x4444ef)
            };
            d.text(k + 320, y + 10, 65, state, col);
        }
        d.text(
            35,
            207,
            w - 470,
            "変更は自動保存  ·  Backspace / Esc でホットキー解除",
            DIM,
        );
        d.check(
            w - 438,
            207,
            202,
            "Windows 起動時に自動起動",
            Startup,
            self.autostart,
            armed,
        );
        d.btn(w - 231, 207, 196, "全ゲームへ適用（固定解除）", All, armed);
        for (i, x, b, t) in [
            (0, 18, 158, "起動中の音声アプリ"),
            (1, 176, 158, "記憶済みゲーム一覧"),
            (2, 334, 188, "対象フォルダ・除外設定"),
        ] {
            let r = c.area(x, 266, b, 36);
            c.fill(
                r,
                if self.tab == i {
                    CARD
                } else if d.hover == Some(Tab(i)) {
                    PANEL
                } else {
                    BG
                },
                0,
            );
            c.label(r, t, if self.tab == i { LIGHT } else { DIM }, false, true);
            d.hits.push((r, Tab(i)));
        }
        d.fill(18, 302, w - 36, h - 318, CARD);
        self.rows = visible_rows(h);
        if self.tab == 2 {
            for (i, items) in [&cfg.game_dirs, &cfg.exclude_exes].into_iter().enumerate() {
                let b = (w - 74) / 2;
                let x = 30 + i as i32 * (b + 14);
                d.text(
                    x + 6,
                    309,
                    b - 12,
                    if i == 0 {
                        "自動検出するゲームフォルダ"
                    } else {
                        "除外する実行ファイル（exe名）"
                    },
                    FG,
                );
                d.fill(x, 340, b, h - 420, BG);
                let n = ((h - 420) / ROW).max(1) as usize;
                self.rule_top[i] = self.rule_top[i].min(items.len().saturating_sub(n));
                for (j, s) in items.iter().enumerate().skip(self.rule_top[i]).take(n) {
                    let y = 340 + (j - self.rule_top[i]) as i32 * ROW;
                    let r = c.area(x, y, b, ROW);
                    if self.rule[i].as_ref() == Some(s) {
                        c.fill(r, 0x834d28, 0)
                    }
                    d.text(x + 6, y, b - 12, s, FG);
                    d.hits.push((r, Rule(i, j)));
                }
                d.btn(
                    x,
                    h - 68,
                    112,
                    if i == 0 {
                        "フォルダ追加"
                    } else {
                        "除外追加"
                    },
                    if i == 0 { AddDir } else { AddIgnore },
                    true,
                );
                d.btn(
                    x + 118,
                    h - 68,
                    60,
                    "削除",
                    if i == 0 { DelDir } else { DelIgnore },
                    self.rule[i].is_some(),
                );
                if i == 0 {
                    d.check(
                        x + 170,
                        309,
                        b - 173,
                        "Steam 自動検出",
                        AutoDirs,
                        cfg.auto_detect_dirs,
                        true,
                    );
                    d.btn(x + 184, h - 68, 177, "Steam フォルダを再検出", Steam, true);
                }
            }
        } else {
            let live = self.tab == 0;
            let cols: &[(&str, i32)] = if live {
                &[
                    ("アプリ名", 150),
                    ("状態", 145),
                    ("現在音量", 70),
                    ("記憶音量", 70),
                    ("計測 LUFS", 82),
                    ("調整理由", 185),
                    ("出力デバイス", 152),
                ]
            } else {
                &[
                    ("ゲーム名", 145),
                    ("有効", 45),
                    ("記憶音量", 70),
                    ("計測 LUFS", 82),
                    ("状態", 105),
                    ("調整理由", 185),
                    ("非アクティブ消音", 111),
                    ("最終検出", 128),
                ]
            };
            let total: i32 = cols.iter().map(|(_, n)| n).sum();
            let data = entries(v, self.tab);
            self.top = self.top.min(data.len().saturating_sub(self.rows));
            let b = w - 76;
            d.fill(30, FIRST - 32, b, 32, PANEL);
            d.fill(30, FIRST, b, h - FIRST - 106, BG);
            for (idx, row) in data.iter().enumerate().skip(self.top).take(self.rows) {
                self.displayed_rows.push((idx, row.key.clone()));
                let y = FIRST + ROW * (idx - self.top) as i32;
                let r = c.area(30, y, b, ROW);
                if self.selected.contains(&row.key) {
                    c.fill(r, 0x834d28, 0);
                }
                d.hits.push((r, Row(idx)));
            }
            let mut x = 30;
            for (i, (label, width)) in cols.iter().enumerate() {
                let width = b * width / total;
                c.label(c.area(x, FIRST - 32, width, 32), label, FG, false, true);
                for (j, row) in data.iter().skip(self.top).take(self.rows).enumerate() {
                    c.label(
                        c.area(x + 4, FIRST + j as i32 * ROW, width - 8, ROW),
                        &row.cells[i],
                        FG,
                        false,
                        if live {
                            ![0, 5, 6].contains(&i)
                        } else {
                            ![0, 5].contains(&i)
                        },
                    );
                }
                x += width;
            }
            let sy = FIRST - 32;
            let sh = h - 106 - sy;
            d.fill(w - 45, sy, 15, sh, BG);
            let track = sh - 32;
            let span = data.len().max(self.rows) as i32;
            let thumb = (track * self.rows as i32 / span).max(15);
            let delta = (track - thumb) * self.top as i32 / (span - self.rows as i32).max(1);
            d.fill(w - 45, sy + 16 + delta, 15, thumb, PANEL);
            for (y, l, a) in [(sy, "▲", Prev), (sy + sh - 16, "▼", Next)] {
                c.label(c.area(w - 45, y, 15, 16), l, DIM, false, true);
                d.hits.push((c.area(w - 45, y, 15, 16), a));
            }
            let mut x = 30;
            let ok = armed && !self.selected.is_empty();
            let actions: &[(&str, Action, i32)] = if live {
                &[
                    ("再計測", Measure, 73),
                    ("対象に追加", Enable, 98),
                    ("除外", Ignore, 60),
                    ("非アクティブ消音切替", Mute, 152),
                    ("この音量を目標基準にする", Reference, 178),
                ]
            } else {
                &[
                    ("有効/無効", Enable, 94),
                    ("再計測", Measure, 73),
                    ("固定解除", Unlock, 88),
                    ("非アクティブ消音", Mute, 132),
                    ("目標基準にする", Reference, 121),
                ]
            };
            for &(s, a, b) in actions {
                d.btn(x, h - 95, b, s, a, ok);
                x += b + 6;
            }
            if live {
                d.check(
                    w - 254,
                    h - 95,
                    133,
                    "除外を非表示",
                    HideIgnored,
                    cfg.hide_ignored,
                    true,
                )
            } else {
                d.btn(w - 94, h - 95, 64, "削除", Remove, ok);
            }
            if self.selected.len() > 1 {
                d.text(
                    if live { w - 118 } else { w - 190 },
                    h - 95,
                    88,
                    &format!("{} 件選択中", self.selected.len()),
                    DIM,
                );
            }
            d.text(30, h - 57, 70, "手動音量", FG);
            let current = slider_value(2, f64::from(self.current)) as i32;
            d.slider(103, h - 52, w - 376, 2, f64::from(current), ok);
            d.text(w - 267, h - 57, 52, &format!("{current}%"), FG);
            d.btn(
                w - 209,
                h - 57,
                65,
                if live { "固定" } else { "保存" },
                Set,
                ok,
            );
            d.btn(
                w - 138,
                h - 57,
                108,
                "音量を戻す",
                Undo,
                ok && data
                    .iter()
                    .any(|r| self.selected.contains(&r.key) && v.can_undo.contains(&r.path)),
            );
        }
        if self.tip_visible
            && cfg.show_tooltips
            && let Some(a) = d.hover
            && let Some((r, _)) = d.hits.iter().find(|(_, b)| *b == a)
        {
            let msg = tip(a);
            if !msg.is_empty() {
                let n = (msg.chars().count() as i32 * 13 + 22).min(w - 24);
                let x = (r.left * 96 / c.dpi).min(w - n - 12);
                let y = if r.bottom * 96 / c.dpi + 43 < h {
                    r.bottom * 96 / c.dpi + 4
                } else {
                    r.top * 96 / c.dpi - 37
                };
                c.fill(c.area(x, y, n, 33), PANEL, 5);
                d.text(x + 9, y + 1, n - 16, msg, FG);
            }
        }
    }
    fn invalidate(&self) {
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }
    fn show(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_RESTORE);
            SetForegroundWindow(self.hwnd);
            self.invalidate();
        }
    }

    fn hit(&self, x: i32, y: i32) -> Option<(RECT, Action)> {
        self.hits.iter().find(|(r, _)| inside(r, x, y)).copied()
    }
    fn drag_at(&mut self, x: i32) {
        if let Some((i, r, n)) = &mut self.drag {
            let (lo, hi) = range(*i);
            let knob = (r.bottom - r.top) * 9 / 20;
            let pct =
                f64::from(x - r.left - knob) / f64::from((r.right - r.left - 2 * knob).max(1));
            let raw = lo + (hi - lo) * pct.clamp(0., 1.);
            *n = if *i == 0 {
                (raw * 10.).round() / 10.
            } else {
                raw.round()
            };
            self.invalidate();
        }
    }
    fn set_slider(&mut self, i: usize, value: f64) {
        let revision = self.slider_display.request(i, value);
        self.send(if i == 0 {
            Command::SetGlobalTarget(value, revision)
        } else {
            Command::SetChatDb(value, revision)
        });
        self.invalidate();
    }
    fn finish_drag(&mut self, x: i32) {
        self.drag_at(x);
        if let Some((i, _, v)) = self.drag.take() {
            if i < 2 {
                self.set_slider(i, v);
            } else {
                self.current = v as i32;
            }
            unsafe {
                ReleaseCapture();
            }
            self.invalidate();
        }
    }
    fn cancel_drag(&mut self) {
        if self.drag.take().is_some() {
            self.invalidate();
        }
    }
    fn mouse(&mut self, x: i32, y: i32) {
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
        if self.capture.take().is_some() {
            self.register();
        }
        match self.hit(x, y) {
            Some((r, Action::Slider(i))) => {
                self.drag = Some((i, r, 0.));
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.drag_at(x);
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
    fn register(&mut self) {
        let armed = self.view.as_ref().is_some_and(|v| v.armed);
        for (i, spec) in self.specs.iter().enumerate() {
            unsafe {
                if self.keys[i] {
                    UnregisterHotKey(self.hwnd, i as i32 + 1);
                }
                self.keys[i] = armed
                    && self.capture.is_none()
                    && shortcut(spec)
                        .is_some_and(|(m, v)| RegisterHotKey(self.hwnd, i as i32 + 1, m, v) != 0);
            }
        }
        self.invalidate();
    }
    fn save_key(&mut self, i: usize, spec: String) {
        self.capture = None;
        self.specs[i] = spec;
        self.send(Command::SetHotkeys(
            self.specs[0].clone(),
            self.specs[1].clone(),
        ));
        self.register();
    }
    fn key(&mut self, vk: u32) {
        if let Some(i) = self.capture {
            if let Some(spec) = hotkey_name(vk) {
                self.save_key(i, spec);
            }
            return;
        }
        if vk == 65
            && pressed(VK_CONTROL)
            && let Some(v) = &self.view
        {
            self.selected = entries(v, self.tab).into_iter().map(|r| r.key).collect();
            self.invalidate();
        } else if vk == 46 && self.tab == 1 {
            self.action(Action::Remove)
        } else if vk == 27 {
            self.selected.clear();
            self.anchor = None;
            self.rule = [None, None];
            self.invalidate();
        }
    }
    fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }
    fn startup(&mut self, on: bool) -> bool {
        if !self.view.as_ref().is_some_and(|v| v.armed) || self.autostart == on {
            return true;
        }
        self.invalidate();
        match startup::set_enabled(on, true) {
            Ok(b) => {
                self.autostart = b;
                true
            }
            Err(e) => {
                self.notice = e;
                false
            }
        }
    }
    fn action(&mut self, a: Action) {
        use Action::*;
        if a == Exit {
            unsafe { PostQuitMessage(0) }
            return;
        }
        if a == Hide {
            unsafe {
                if self.tray {
                    ShowWindow(self.hwnd, SW_HIDE);
                } else {
                    PostQuitMessage(0);
                }
            }
            return;
        }
        let Some(v) = self.view.as_ref() else { return };
        let cfg = &v.settings;
        match a {
            Startup => {
                self.startup(!self.autostart);
            }
            Tips => self.send(Command::SetTooltips(!cfg.show_tooltips)),
            Check => update::check_async(),
            Install => {
                let update::Status::Available(latest) = update::status() else {
                    return;
                };
                let question = format!(
                    "新しいバージョン v{latest} が公開されています（現在 v{}）。\n\n今すぐダウンロードして自動更新・再起動しますか？",
                    env!("CARGO_PKG_VERSION")
                );
                let reply = unsafe {
                    MessageBoxW(
                        self.hwnd,
                        wide(&question).as_ptr(),
                        wide("アップデートがあります").as_ptr(),
                        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                    )
                };
                if reply == IDYES && update::status() == update::Status::Available(latest) {
                    update::install_async(v.armed, self.background);
                }
            }
            Sample => dialogs::level_setup(self.hwnd, cfg.target_lufs),
            Guide => dialogs::tutorial(self.hwnd, &self.specs[0], &self.specs[1]),
            Tab(i) => {
                if i == self.tab {
                    return;
                }
                self.hits.clear();
                self.displayed_rows.clear();
                self.tab = i;
                self.selected.clear();
                self.top = 0;
                self.anchor = None;
                self.current = if i == 1 { 5 } else { 100 };
            }
            Bind(i) => {
                self.capture = Some(i);
                self.register();
            }
            Reset(i) => self.save_key(i, format!("Ctrl+Alt+F{}", 10 + i)),
            HideIgnored => self.send(Command::SetHideIgnored(!cfg.hide_ignored)),
            AddDir => dialogs::pick_folder(self.hwnd),
            AddIgnore => dialogs::pick_exe(self.hwnd),
            DelDir => {
                if let Some(s) = self.rule[0].take() {
                    self.send(Command::RemoveDir(s))
                }
            }
            DelIgnore => {
                if let Some(s) = self.rule[1].take() {
                    self.send(Command::RemoveIgnore(s))
                }
            }
            AutoDirs => self.send(Command::SetAutoDetect(!cfg.auto_detect_dirs)),
            Steam => self.send(Command::DiscoverSteam),
            Rule(i, j) => {
                self.rule[i] = if i == 0 {
                    cfg.game_dirs.get(j)
                } else {
                    cfg.exclude_exes.get(j)
                }
                .cloned()
            }
            Prev => self.top = self.top.saturating_sub(1),
            Next => self.top = self.top.saturating_add(1),
            Row(i) => {
                let data = entries(v, self.tab);
                if let Some(i) = rendered_row(&self.displayed_rows, &data, i) {
                    let row = &data[i];
                    self.current = row.volume;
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
                    if self.selected.is_empty() {
                        self.anchor = None;
                    }
                }
            }
            _ if !v.armed => return,
            Chat => self.send(Command::ToggleChat),
            Bypass => self.send(Command::ToggleBypass),
            All => self.send(Command::ApplyAll),
            _ => {
                let mut seen = std::collections::HashSet::new();
                let data = entries(v, self.tab);
                let mut sel = data
                    .iter()
                    .filter(|r| {
                        self.selected.contains(&r.key)
                            && !r.path.is_empty()
                            && seen.insert(r.path.clone())
                    })
                    .peekable();
                let Some(first) = sel.peek().copied() else {
                    return;
                };
                let enable = self.tab == 0 || !first.enabled;
                let mute = !first.mute;
                for row in sel {
                    let p = row.path.clone();
                    self.send(match a {
                        Enable => Command::SetEnabled(p, enable),
                        Mute => Command::SetMuteWhenInactive(p, mute),
                        Measure => Command::Remeasure(p),
                        Undo => Command::Undo(p),
                        Remove => Command::RemoveGame(p),
                        Ignore => Command::AddIgnore(p),
                        Unlock => Command::Unlock(p),
                        Reference => Command::TargetFromGame(p),
                        Set => Command::SetVolume(p, self.current.clamp(1, 100) as f32 / 100.),
                        _ => return,
                    });
                    if a == Reference {
                        break;
                    }
                }
            }
        }
        self.invalidate();
    }
    fn context(&mut self, lp: isize) {
        unsafe {
            let mut p = POINT {
                x: lp as i16 as i32,
                y: (lp >> 16) as i16 as i32,
            };
            let pt = p;
            ScreenToClient(self.hwnd, &mut p);
            let Some((_, a @ Action::Row(i))) = self.hit(p.x, p.y) else {
                return;
            };
            let Some(v) = self.view.as_ref().filter(|v| v.armed) else {
                return;
            };
            let rows = entries(v, self.tab);
            let Some(index) = rendered_row(&self.displayed_rows, &rows, i) else {
                return;
            };
            if !self.selected.contains(&rows[index].key) {
                self.selected.clear();
                self.anchor = None;
                self.action(a);
            }
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            use Action::*;
            let items: &[(&str, Action)] = if self.tab == 0 {
                &[
                    ("再計測", Measure),
                    ("対象に追加", Enable),
                    ("除外", Ignore),
                    ("非アクティブ消音切替", Mute),
                ]
            } else {
                &[
                    ("有効/無効", Enable),
                    ("再計測", Measure),
                    ("固定解除", Unlock),
                    ("非アクティブ消音", Mute),
                    ("削除", Remove),
                ]
            };
            for (i, (label, _)) in items.iter().enumerate() {
                AppendMenuW(menu, MF_STRING, i + 1, wide(label).as_ptr());
            }
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                null(),
            );
            DestroyMenu(menu);
            if picked > 0
                && let Some((_, a)) = items.get(picked as usize - 1)
            {
                self.action(*a);
            }
        }
    }
    fn tray_icon(&mut self, add: bool) {
        unsafe {
            let mut icon = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY_MSG,
                hIcon: crate::branding::app_icon(16),
                ..Default::default()
            };
            let title = wide(TITLE);
            icon.szTip[..title.len()].copy_from_slice(&title);
            self.tray =
                Shell_NotifyIconW(if add { NIM_ADD } else { NIM_DELETE }, &icon) != 0 && add;
            if add && !self.tray {
                self.show();
            }
        }
    }
    fn menu(&mut self) {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                self.show();
                return;
            }
            AppendMenuW(menu, MF_STRING, 1, wide("設定を開く").as_ptr());
            if let Some(v) = self.view.as_ref().filter(|v| v.armed) {
                let chat_label = format!(
                    "雑談モード ({:+.0} dB)",
                    20. * v.settings.chat_factor.log10()
                );
                for (id, on, label) in [
                    (2, v.chat, chat_label.as_str()),
                    (3, v.bypass, "バイパス（一時停止）"),
                    (7, false, "アクティブゲームを再計測"),
                    (5, self.autostart, "Windows 起動時に自動起動"),
                ] {
                    AppendMenuW(
                        menu,
                        if on { MF_CHECKED } else { MF_STRING },
                        id,
                        wide(label).as_ptr(),
                    );
                }
            }
            let snapshot = update::status();
            let menu_action = update_action(&snapshot);
            let label = match snapshot {
                update::Status::Available(v) => format!("アップデート (v{v} あり)"),
                _ => "アップデートを確認".to_string(),
            };
            AppendMenuW(menu, MF_STRING, 6, wide(&label).as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, 4, wide("終了").as_ptr());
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
                1 => self.show(),
                2 => self.action(Action::Chat),
                3 => self.action(Action::Bypass),
                4 => self.action(Action::Exit),
                5 => self.action(Action::Startup),
                6 => self.action(menu_action),
                7 => self.send(Command::RemeasureAll),
                _ => {}
            }
        }
    }
    fn tick(&mut self) {
        let mut next = None;
        loop {
            match self.rx.try_recv() {
                Ok(v) => next = Some(v),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    unsafe {
                        PostQuitMessage(1);
                    }
                    return;
                }
            }
        }

        if let Some(v) = next {
            let register = self.view.as_ref().is_none_or(|old| old.armed != v.armed);
            if self.view.as_ref().is_none_or(|old| old.status != v.status) && !v.status.is_empty() {
                self.notice = v.status.clone();
            }
            if register {
                self.specs = [
                    v.settings.chat_mode_hotkey.clone(),
                    v.settings.remeasure_hotkey.clone(),
                ];
            }
            if !self.ready && v.healthy {
                crate::update_install::mark_ready();
                self.ready = true;
            }
            if !self.selected.is_empty() {
                let rows = entries(&v, self.tab);
                self.selected.retain(|k| rows.iter().any(|r| &r.key == k));
                if self.selected.is_empty()
                    || self
                        .anchor
                        .as_ref()
                        .is_some_and(|k| !rows.iter().any(|r| &r.key == k))
                {
                    self.anchor = None;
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
            self.action(Action::Exit);
            return;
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
                Level(n) => {
                    if let Some(n) = n {
                        self.set_slider(0, n);
                    }
                    self.send(Command::CompleteLevelSetup);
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
                    if self.startup(autostart) || exit {
                        self.action(if exit { Action::Exit } else { Action::Hide });
                    }
                }
                Folder(p) => self.send(Command::AddDir(p)),
                Exe(p) => self.send(Command::AddIgnore(p)),
            }
            self.invalidate();
        }
        if self.first
            && self.ready
            && !dialogs::active()
            && let Some(v) = self.view.as_ref()
        {
            self.first = false;
            if !self.background && v.armed {
                if !v.settings.level_setup_completed {
                    self.action(Action::Sample);
                } else if !v.settings.tutorial_completed {
                    self.action(Action::Guide);
                }
            }
        }
        self.meter();
    }
    fn meter(&mut self) {
        unsafe {
            let fg = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(fg, &mut pid);
            let Some(m) = self
                .view
                .as_ref()
                .filter(|v| v.armed && !v.bypass)
                .and_then(|v| v.overlay.as_ref())
                .filter(|m| m.pid == pid && pid != 0 && !m.exe_path.is_empty())
            else {
                if self.last_popup.take().is_some() {
                    ShowWindow(self.popup, SW_HIDE);
                }
                return;
            };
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
            let w = scaled(520, dx as i32).min(mw);
            let h = scaled(64, dy as i32);
            let x = info.rcMonitor.left + (mw - w) / 2;
            let y = info.rcMonitor.top + mh / 4 - h / 2;
            let title = if m.remeasuring {
                "ゲーム音量を再計測中"
            } else {
                "ゲーム音量を計測中"
            };
            let message = format!(
                "GameVolumeKeeper  |  {title}\n{}    {}/{}    目標 {:.1} LUFS",
                m.name, m.samples, m.total, m.target_lufs
            );
            let state = (x, y, w, h, message);
            if self.last_popup.as_ref() == Some(&state) {
                return;
            }
            let moved = self
                .last_popup
                .as_ref()
                .is_none_or(|old| (old.0, old.1, old.2, old.3) != (x, y, w, h));
            self.last_popup = Some(state);
            if moved {
                let d = scaled(24, dx as i32);
                let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
                if !region.is_null() && SetWindowRgn(self.popup, region, 0) == 0 {
                    DeleteObject(region);
                }
                SetWindowPos(
                    self.popup,
                    HWND_TOPMOST,
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            InvalidateRect(self.popup, null(), 0);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_ERASEBKGND {
            return 1;
        }
        if msg == WM_GETMINMAXINFO && lp != 0 {
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            (*(lp as *mut MINMAXINFO)).ptMinTrackSize = POINT {
                x: scaled(960, dpi),
                y: scaled(580, dpi),
            };
            return 0;
        }
        if msg == WM_DPICHANGED
            && lp != 0
            && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE == 0
        {
            let r = *(lp as *const RECT);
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
        let result = STATE.with(|cell| -> Option<LRESULT> {
            let mut guard = cell.try_borrow_mut().ok()?;
            let ui = guard.as_mut()?;
            if hwnd == ui.popup {
                return match msg {
                    WM_NCHITTEST => Some(HTTRANSPARENT as isize),
                    WM_MOUSEACTIVATE => Some(MA_NOACTIVATE as isize),
                    WM_PAINT => {
                        paint(hwnd, |c| {
                            if let Some((_, _, _, _, message)) = &ui.last_popup {
                                let (first, second) =
                                    message.split_once('\n').unwrap_or((message, ""));
                                c.label(
                                    c.area(10, 3, c.width - 20, 30),
                                    first,
                                    0xffffff,
                                    true,
                                    true,
                                );
                                c.label(
                                    c.area(10, 31, c.width - 20, 28),
                                    second,
                                    0xffffff,
                                    false,
                                    true,
                                );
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
                WM_PAINT => paint(hwnd, |c| ui.draw(c)),
                WM_TIMER => ui.tick(),
                WM_MOVE => dialogs::follow_guide(),
                WM_SIZE => ui.invalidate(),
                WM_MOUSEMOVE => ui.mouse(lp as i16 as i32, (lp >> 16) as i16 as i32),
                0x02a3 => {
                    ui.hover = None;
                    ui.tip_visible = false;
                    ui.invalidate();
                }
                WM_LBUTTONDOWN => ui.click(lp as i16 as i32, (lp >> 16) as i16 as i32),
                WM_LBUTTONUP => ui.finish_drag(lp as i16 as i32),
                WM_CAPTURECHANGED | WM_CANCELMODE => {
                    ui.cancel_drag();
                    if msg == WM_CANCELMODE && GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                }
                WM_MOUSEWHEEL => {
                    let step = -3 * ((wp >> 16) as i16 as isize / 120);
                    if ui.tab == 2 {
                        let mut p = POINT {
                            x: lp as i16 as i32,
                            y: (lp >> 16) as i16 as i32,
                        };
                        ScreenToClient(hwnd, &mut p);
                        let mut r = RECT::default();
                        GetClientRect(hwnd, &mut r);
                        let i = usize::from(p.x >= r.right / 2);
                        ui.rule_top[i] = ui.rule_top[i].saturating_add_signed(step);
                    } else {
                        ui.top = ui.top.saturating_add_signed(step);
                    }
                    ui.invalidate();
                }
                WM_CONTEXTMENU => ui.context(lp),
                WM_KEYDOWN => ui.key(wp as u32),
                WM_SYSKEYDOWN if ui.capture.is_some() => ui.key(wp as u32),
                WM_KILLFOCUS => {
                    if ui.capture.take().is_some() {
                        ui.register();
                    }
                }
                WM_CLOSE => {
                    if !dialogs::active() {
                        ui.notice.clear();
                        dialogs::confirm_close(ui.hwnd, ui.autostart);
                    }
                }
                WM_HOTKEY if wp == 1 && ui.keys[0] => ui.action(Action::Chat),
                WM_HOTKEY if wp == 2 && ui.keys[1] => {
                    let _ = ui.tx.send(Command::RemeasureAll);
                }
                TRAY_MSG => match lp as u32 {
                    WM_LBUTTONUP => ui.show(),
                    WM_RBUTTONUP => ui.menu(),
                    _ => {}
                },
                SHOW_MSG => ui.show(),
                _ if msg == ui.taskbar_created && msg != 0 => ui.tray_icon(true),
                _ => return None,
            }
            Some(0)
        });
        result.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
    }
}

pub fn signal_existing_window() -> bool {
    unsafe {
        let w = FindWindowW(wide(TITLE).as_ptr(), null());
        !w.is_null() && PostMessageW(w, SHOW_MSG, 0, 0) != 0
    }
}

pub fn run(rx: Receiver<View>, tx: Sender<Command>, background: bool) -> Result<(), String> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(null());
        for name in [TITLE, POP_CLASS] {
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
        let title = wide(TITLE);
        let hwnd = CreateWindowExW(
            0,
            title.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            scaled(1016, dpi),
            scaled(714, dpi),
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let dark = 1i32;
        DwmSetWindowAttribute(hwnd, 20, (&dark as *const i32).cast(), 4);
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
            || SetLayeredWindowAttributes(popup, 0, 205, LWA_ALPHA) == 0
            || SetTimer(hwnd, 1, 120, None) == 0
        {
            let err = std::io::Error::last_os_error().to_string();
            if !popup.is_null() {
                DestroyWindow(popup);
            }
            DestroyWindow(hwnd);
            return Err(err);
        }
        let mut ui = Ui {
            hwnd,
            popup,
            rx,
            tx,
            view: None,
            selected: vec![],
            anchor: None,
            tab: 0,
            rule: [None, None],
            rule_top: [0, 0],
            current: 100,
            drag: None,
            slider_display: SliderDisplay::default(),
            displayed_rows: Vec::new(),
            capture: None,
            hover: None,
            tip_visible: false,
            autostart: startup::enabled().unwrap_or(false),
            notice: String::new(),
            update_text: String::new(),
            background,
            ready: false,
            first: true,
            top: 0,
            rows: 1,
            hits: Vec::new(),
            keys: [false; 2],
            specs: Default::default(),
            tray: false,
            taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            last_popup: None,
        };
        ui.tray_icon(true);
        let show_on_launch = !background || !ui.tray;
        STATE.with(|c| *c.borrow_mut() = Some(ui));
        if show_on_launch {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }
        let mut m = MSG::default();
        let result = loop {
            match GetMessageW(&mut m, null_mut(), 0, 0) {
                -1 => break Err(std::io::Error::last_os_error().to_string()),
                0 if m.wParam != 0 => break Err("音量制御スレッドが終了しました。".into()),
                0 => break Ok(()),
                _ => {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        };
        KillTimer(hwnd, 1);
        if let Some(mut ui) = STATE.with(|c| c.borrow_mut().take()) {
            if ui.tray {
                ui.tray_icon(false);
            }
            for (i, active) in ui.keys.iter().enumerate() {
                if *active {
                    UnregisterHotKey(hwnd, i as i32 + 1);
                }
            }
        }
        DestroyWindow(popup);
        DestroyWindow(hwnd);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(shortcut("shift + A"), Some((MOD_NOREPEAT | MOD_SHIFT, 65)));
        for s in ["", "None", "ctrl", "F25", "ctrl+f1+a"] {
            assert!(shortcut(s).is_none());
        }
    }
    #[test]
    fn sliders_keep_latest_position_until_matching_ack() {
        let mut display = SliderDisplay::default();
        let first = display.request(0, -40.);
        let second = display.request(0, -45.);
        let duck = display.request(1, -20.);
        display.acknowledge(first);
        assert_eq!(display.value(0, -40.), -45.);
        assert_eq!(display.value(1, -12.), -20.);
        display.acknowledge(second);
        assert_eq!(display.value(0, -43.), -43.);
        assert_eq!(display.value(1, -12.), -20.);
        display.acknowledge(duck);
        assert_eq!(display.value(1, -18.), -18.);
    }
    #[test]
    fn painted_row_keeps_its_identity_after_refresh() {
        let row = |key: &str| Entry {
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
    fn hit_boxes_share_edges_not_clicks() {
        assert!(!inside(&rect(5, 5, 10, 10), 15, 10));
        assert!(inside(&rect(15, 5, 10, 10), 15, 10));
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
            key: "1".into(),
            exe_path: path.clone(),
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
    fn whole_percentage_and_scaled_layout() {
        assert_eq!(percentage(0.259), 26);
        assert_eq!(percentage(1.02), 100);
        assert_eq!(scaled(520, 144), 780);
        assert_eq!(visible_rows(675), 6);
    }
}
