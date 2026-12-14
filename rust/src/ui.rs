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
const BG: u32 = 0x2e2522;
const PANEL: u32 = 0x3d332f;
const FG: u32 = 0xfff8f4;
const DIM: u32 = 0xc2afaa;
const BLUE: u32 = 0xde6734;
const ROW: i32 = 35;
const FIRST: i32 = 103;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn visible_rows(height: i32) -> usize {
    ((height - FIRST - 157) / ROW).max(1) as usize
}
fn percentage(v: f32) -> i32 {
    (v.clamp(0.0, 1.0) * 100.0).round() as i32
}
#[derive(Clone, Copy)]
enum Action {
    Row(usize),
    Chat,
    Bypass,
    Enable,
    Mute,
    Measure,
    Undo,
    Volume(i32),
    Target(i32),
    Exit,
    Sample,
    ApplySample,
    Hide,
    Prev,
    Next,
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
    selected: Option<String>,
    top: usize,
    rows: usize,
    hits: Vec<(RECT, Action)>,
    keys: [bool; 2],
    specs: [String; 2],
    preview: crate::preview::Preview,
    level: f32,
    sample_error: Option<String>,
    tray: bool,
    taskbar_created: u32,
    last_popup: Option<(i32, i32, i32, i32, String)>,
}
fn scaled(n: i32, dpi: i32) -> i32 {
    (n * dpi + 48) / 96
}
fn dims(r: &RECT) -> (i32, i32) {
    (r.right - r.left, r.bottom - r.top)
}
#[cfg(test)]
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

struct Canvas {
    dc: HDC,
    dpi: i32,
    width: i32,
    height: i32,
    body: HFONT,
    bold: HFONT,
}
impl Canvas {
    fn area(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        let s = |n| scaled(n, self.dpi);
        RECT {
            left: s(x),
            top: s(y),
            right: s(x + w),
            bottom: s(y + h),
        }
    }
    fn fill(&self, r: RECT, color: u32, radius: i32) {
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
    fn label(&self, mut r: RECT, s: &str, color: u32, bold: bool, center: bool) {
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
fn paint(hwnd: HWND, draw: impl FnOnce(&Canvas)) {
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
            let body = font(14, 400);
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
fn button(
    c: &Canvas,
    hits: &mut Vec<(RECT, Action)>,
    r: RECT,
    label: &str,
    a: Action,
    enabled: bool,
    accent: bool,
) {
    c.fill(r, if enabled && accent { BLUE } else { PANEL }, 6);
    c.label(r, label, if enabled { FG } else { 0x897e76 }, false, true);
    if enabled {
        hits.push((r, a));
    }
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
        self.hits.clear();
        let hits = &mut self.hits;
        let w = c.width;
        let h = c.height;
        let r = |x, y, a, b| c.area(x, y, a, b);
        let text = |x, y, a, s: &str, color| c.label(r(x, y, a, ROW), s, color, false, false);
        c.label(r(18, 10, 232, 34), TITLE, FG, true, false);
        let Some(v) = self.view.as_ref() else {
            text(18, 52, w - 36, "オーディオセッションを確認中…", DIM);
            return;
        };
        let armed = v.armed;
        text(
            249,
            10,
            w - 555,
            if !armed {
                "プレビュー（読み取り専用）"
            } else if v.bypass {
                "一時停止中"
            } else {
                "動作中"
            },
            if armed { 0xc9da72 } else { 0x75c3ff },
        );
        button(
            c,
            hits,
            r(w - 288, 13, 136, 30),
            if v.chat {
                "雑談モード  ON"
            } else {
                "雑談モード  OFF"
            },
            Action::Chat,
            armed,
            v.chat,
        );
        button(
            c,
            hits,
            r(w - 144, 13, 126, 30),
            if v.bypass {
                "バイパス  ON"
            } else {
                "バイパス  OFF"
            },
            Action::Bypass,
            armed,
            v.bypass,
        );
        text(18, 41, w - 36, &v.status, DIM);
        let a = w * 33 / 100;
        let b = w - 345;
        text(28, 71, a - 32, "アプリ", DIM);
        text(a, 71, b - a - 8, "出力デバイス", DIM);
        for (x, t) in [
            (b, "状態"),
            (b + 103, "音量"),
            (b + 172, "目標 LUFS"),
            (b + 265, "対象"),
        ] {
            text(x, 71, 94, t, DIM);
        }
        self.rows = visible_rows(h);
        self.top = self.top.min(v.sessions.len().saturating_sub(self.rows));
        if v.sessions.is_empty() {
            text(
                28,
                FIRST,
                w - 56,
                "音声を再生しているアプリがありません。",
                DIM,
            );
        }
        for (slot, s) in v.sessions.iter().enumerate().skip(self.top).take(self.rows) {
            let y = FIRST + (slot - self.top) as i32 * ROW;
            let row = r(18, y, w - 36, ROW - 1);
            let selected = self.selected.as_ref() == Some(&s.key);
            c.fill(
                row,
                if selected {
                    0x884227
                } else if slot % 2 == 0 {
                    0x372e29
                } else {
                    BG
                },
                4,
            );
            hits.push((row, Action::Row(slot)));
            text(28, y, a - 36, &s.name, FG);
            text(a, y, b - a - 12, &s.device, DIM);
            text(
                b,
                y,
                99,
                if s.muted {
                    "ミュート"
                } else if s.active {
                    "再生中"
                } else {
                    "待機中"
                },
                if s.muted { 0x75c3ff } else { FG },
            );
            text(b + 103, y, 67, &format!("{}%", percentage(s.volume)), FG);
            text(b + 172, y, 89, &format!("{:.1}", s.target_lufs), FG);
            text(
                b + 265,
                y,
                52,
                if s.enabled { "ON" } else { "OFF" },
                if s.enabled { 0xc9da72 } else { DIM },
            );
        }
        let s = self
            .selected
            .as_ref()
            .and_then(|k| v.sessions.iter().find(|s| s.key == *k));
        let y = h - 147;
        text(
            18,
            y,
            w - 226,
            s.map_or("リストからアプリを選択してください", |s| {
                s.exe_path.as_str()
            }),
            DIM,
        );
        let end = (self.top + self.rows).min(v.sessions.len());
        text(
            w - 208,
            y,
            103,
            &format!("{}–{} / {}", (self.top + 1).min(end), end, v.sessions.len()),
            DIM,
        );
        button(
            c,
            hits,
            r(w - 101, y + 3, 38, 28),
            "▲",
            Action::Prev,
            self.top != 0,
            false,
        );
        button(
            c,
            hits,
            r(w - 57, y + 3, 38, 28),
            "▼",
            Action::Next,
            end < v.sessions.len(),
            false,
        );
        let playing = self.preview.is_playing();
        let ok = armed && s.is_some_and(|s| !s.exe_path.is_empty());
        let on = s.is_some_and(|s| s.enabled);
        let mute = s.is_some_and(|s| s.mute_when_inactive);
        let y = y + 38;
        button(
            c,
            hits,
            r(18, y, 117, 30),
            if on {
                "対象から外す"
            } else {
                "対象に追加"
            },
            Action::Enable,
            ok,
            false,
        );
        button(
            c,
            hits,
            r(143, y, 193, 30),
            if mute {
                "非アクティブミュート  ON"
            } else {
                "非アクティブミュート  OFF"
            },
            Action::Mute,
            ok && on,
            mute,
        );
        button(
            c,
            hits,
            r(344, y, 98, 30),
            "再計測",
            Action::Measure,
            ok && on,
            !v.bypass,
        );
        button(
            c,
            hits,
            r(450, y, 124, 30),
            "音量を戻す",
            Action::Undo,
            ok && on,
            false,
        );
        button(
            c,
            hits,
            r(582, y, 156, 30),
            if playing {
                "サンプルを停止"
            } else {
                "サンプルを再生"
            },
            Action::Sample,
            playing || (ok && on && !v.bypass),
            playing,
        );
        let y = y + 38;
        if playing {
            button(
                c,
                hits,
                r(614, y, 124, 30),
                "この値を使う",
                Action::ApplySample,
                ok && on,
                true,
            );
        }
        text(
            18,
            y,
            134,
            &s.map_or("固定音量  —".into(), |s| {
                format!("固定音量  {}%", percentage(s.volume))
            }),
            FG,
        );
        text(
            308,
            y,
            140,
            &s.map_or("目標  — LUFS".into(), |s| {
                format!(
                    "{}  {:.1} LUFS",
                    if playing { "試聴" } else { "目標" },
                    if playing {
                        self.level as f64
                    } else {
                        s.target_lufs
                    }
                )
            }),
            FG,
        );
        for (x, d, t) in [
            (143, -5, "−5"),
            (182, -1, "−1"),
            (221, 1, "+1"),
            (260, 5, "+5"),
        ] {
            button(
                c,
                hits,
                r(x, y, 35, 30),
                t,
                Action::Volume(d),
                ok && on,
                false,
            );
            button(
                c,
                hits,
                r(x + 307, y, 35, 30),
                t,
                Action::Target(d),
                ok && on,
                false,
            );
        }
        let describe = |i: usize| {
            if self.keys[i] {
                self.specs[i].as_str()
            } else if self.specs[i].is_empty() {
                "なし"
            } else {
                "登録不可"
            }
        };
        let help = format!(
            "雑談モード  {}     手前のゲームを再計測  {}",
            describe(0),
            describe(1)
        );
        let hint = if let Some(err) = &self.sample_error {
            err.as_str()
        } else if playing {
            "試聴中：目標の ± ボタンで音量変更。「この値を使う」で選択中の対象に適用。"
        } else if !armed {
            "プレビュー中は音量・設定を変更しません。"
        } else {
            &help
        };
        text(18, h - 37, w - 265, hint, DIM);
        button(
            c,
            hits,
            r(w - 232, h - 36, 136, 28),
            "トレイに格納",
            Action::Hide,
            self.tray,
            false,
        );
        button(
            c,
            hits,
            r(w - 88, h - 36, 70, 28),
            "終了",
            Action::Exit,
            true,
            false,
        );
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
    fn click(&mut self, x: i32, y: i32) {
        if let Some(a) = self
            .hits
            .iter()
            .find(|(r, _)| inside(r, x, y))
            .map(|(_, a)| *a)
        {
            self.action(a)
        } else {
            self.preview.stop();
            self.selected = None;
            self.invalidate();
        }
    }
    fn action(&mut self, a: Action) {
        match a {
            Action::Exit => {
                self.preview.stop();
                unsafe { PostQuitMessage(0) };
                return;
            }
            Action::Sample => {
                self.sample_error = None;
                if self.preview.is_playing() {
                    self.preview.stop();
                } else if let Some(s) = self
                    .view
                    .as_ref()
                    .filter(|v| v.armed && !v.bypass)
                    .and_then(|v| {
                        v.sessions
                            .iter()
                            .find(|s| s.enabled && Some(&s.key) == self.selected.as_ref())
                    })
                {
                    self.level = (s.target_lufs as f32).clamp(-60.0, -15.0);
                    self.sample_error = self.preview.play(self.level).err();
                }
            }
            Action::Target(d) if self.preview.is_playing() => {
                self.level = (self.level + d as f32).clamp(-60.0, -15.0);
                self.preview.set_volume(self.level);
            }
            Action::Hide => {
                self.preview.stop();
                if self.tray {
                    unsafe {
                        ShowWindow(self.hwnd, SW_HIDE);
                    }
                } else {
                    unsafe {
                        PostQuitMessage(0);
                    }
                }
                return;
            }
            Action::Prev => self.top = self.top.saturating_sub(self.rows),
            Action::Next => self.top = self.top.saturating_add(self.rows),
            Action::Row(i) => {
                self.preview.stop();
                self.selected = self
                    .view
                    .as_ref()
                    .and_then(|v| v.sessions.get(i))
                    .map(|s| s.key.clone())
            }
            _ => {
                let Some(v) = self.view.as_ref().filter(|v| v.armed) else {
                    return;
                };
                self.preview.stop();
                let cmd = match a {
                    Action::Bypass => Command::ToggleBypass,
                    Action::Chat => Command::ToggleChat,
                    _ => {
                        let Some(s) = v
                            .sessions
                            .iter()
                            .find(|s| Some(&s.key) == self.selected.as_ref())
                        else {
                            return;
                        };
                        let p = s.exe_path.clone();
                        if p.is_empty() {
                            return;
                        }
                        match a {
                            Action::ApplySample => Command::SetTarget(p, self.level as f64),
                            Action::Enable => Command::SetEnabled(p, !s.enabled),
                            Action::Mute => Command::SetMuteWhenInactive(p, !s.mute_when_inactive),
                            Action::Measure => Command::Remeasure(p),
                            Action::Undo => Command::Undo(p),
                            Action::Volume(d) => Command::SetVolume(
                                p,
                                (percentage(s.volume) + d).clamp(1, 100) as f32 / 100.0,
                            ),
                            Action::Target(d) => Command::SetTarget(
                                p,
                                (s.target_lufs + f64::from(d)).clamp(-60.0, -1.0),
                            ),
                            _ => return,
                        }
                    }
                };
                let _ = self.tx.send(cmd);
            }
        }
        self.invalidate();
    }
    fn tray_icon(&mut self, add: bool) {
        unsafe {
            let mut icon = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY_MSG,
                hIcon: LoadIconW(null_mut(), IDI_APPLICATION),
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
                for (id, on, label) in [(2, v.chat, "雑談モード"), (3, v.bypass, "バイパス")]
                {
                    AppendMenuW(
                        menu,
                        if on { MF_CHECKED } else { MF_STRING },
                        id,
                        wide(label).as_ptr(),
                    );
                }
            }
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
            if v.armed != self.view.as_ref().is_some_and(|v| v.armed) {
                for (i, spec) in self.specs.iter().enumerate() {
                    unsafe {
                        if self.keys[i] {
                            UnregisterHotKey(self.hwnd, 1 + i as i32);
                        }
                        self.keys[i] = v.armed
                            && shortcut(spec).is_some_and(|(mods, vk)| {
                                RegisterHotKey(self.hwnd, 1 + i as i32, mods, vk) != 0
                            });
                    }
                }
            }
            if self
                .selected
                .as_ref()
                .is_some_and(|key| !v.sessions.iter().any(|s| &s.key == key))
            {
                self.preview.stop();
                self.selected = None;
            }
            if self.view.as_ref() != Some(&v) {
                self.view = Some(v);
                self.invalidate();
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
                x: scaled(810, dpi),
                y: scaled(460, dpi),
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
                WM_SIZE => {
                    if wp == SIZE_MINIMIZED as usize {
                        ui.preview.stop();
                    }
                    ui.invalidate()
                }
                WM_LBUTTONUP => ui.click(lp as i16 as i32, (lp >> 16) as i16 as i32),
                WM_MOUSEWHEEL => {
                    let lines = (wp >> 16) as i16 as i32 / 120;
                    ui.top = ui.top.saturating_add_signed((-3 * lines) as isize);
                    ui.invalidate();
                }
                WM_CLOSE => ui.action(Action::Hide),
                WM_HOTKEY if wp == 1 && ui.keys[0] => ui.action(Action::Chat),
                WM_HOTKEY if wp == 2 && ui.keys[1] => {
                    ui.preview.stop();
                    let _ = ui.tx.send(Command::RemeasureForeground);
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
                hIcon: LoadIconW(null_mut(), IDI_APPLICATION),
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
            scaled(970, dpi),
            scaled(628, dpi),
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
            selected: None,
            top: 0,
            rows: 1,
            hits: Vec::new(),
            keys: [false; 2],
            preview: crate::preview::Preview::new(),
            level: -36.0,
            sample_error: None,
            specs: crate::config::load(&crate::config::default_path())
                .map(|s| [s.chat_mode_hotkey, s.remeasure_hotkey])
                .unwrap_or_default(),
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
            ui.preview.stop();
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
    fn hit_boxes_share_edges_not_clicks() {
        assert!(!inside(&rect(5, 5, 10, 10), 15, 10));
        assert!(inside(&rect(15, 5, 10, 10), 15, 10));
    }
    #[test]
    fn whole_percentage_and_scaled_layout() {
        assert_eq!(percentage(0.259), 26);
        assert_eq!(percentage(1.02), 100);
        assert_eq!(scaled(520, 144), 780);
        assert_eq!(visible_rows(400), 4);
    }
}
