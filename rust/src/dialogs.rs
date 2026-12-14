//! Owned, modeless onboarding windows. The main loop continues receiving
//! mixer snapshots and the controller commits changes only after confirmation.
use crate::{
    preview::Preview,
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
const FG: u32 = 0xfff8f4;
const DIM: u32 = 0xc2afaa;
const BLUE: u32 = 0xde6734;
const LIGHT: u32 = 0xffb388;
const PANEL: u32 = 0x453c36;
const TITLES: [&str; 6] = [
    "目標音量を決める",
    "会話中は雑談モードに",
    "ゲーム音を再計測する",
    "裏画面のゲームだけ消音する",
    "ゲームの対象フォルダを選ぶ",
    "× で閉じ方を選ぶ",
];

fn steps(chat: &str, remeasure: &str) -> [String; 6] {
    let chat = if chat.is_empty() {
        "（雑談ホットキーは無効）".into()
    } else {
        format!("または {chat}")
    };
    let remeasure = if remeasure.is_empty() {
        "再計測ホットキーは基本設定で指定できます。".into()
    } else {
        format!("{remeasure} なら起動中の対象ゲームをまとめて再計測できます。")
    };
    [
    "ゲームの音が鳴ると自動で計測し、目標音量を超えた分だけ下げます。小さな音はそのままです。調整した音量はゲームごとに記憶します。".into(),
    format!("「雑談モード」ボタン{chat}で、ゲーム音を一時的に下げます。もう一度押すと元の音量に戻ります。"),
    format!("ゲーム内の音量を変えたら、一覧からアプリを選んで「再計測」を押します。{remeasure}再計測すると手動固定も解除されます。"),
    "ゲームを選んで「非アクティブ消音切替」を押します。裏画面や最小化中だけ自動でミュートし、ゲームに戻るとすぐに解除します。".into(),
    "別ドライブの Steam ライブラリも自動検出します。移動や追加後は「Steam フォルダを再検出」を押します。ほかのゲームは「フォルダ追加」で登録できます。".into(),
    "「トレイに最小化」で音量調整を続けるか、「アプリを終了」で停止します。どちらの場合も、次回の Windows 起動時に自動起動するかを選べます。".into(),
    ]
}

pub enum DialogResult {
    Level(Option<f64>),
    Tutorial,
    Close { exit: bool, autostart: bool },
    Folder(String),
    Exe(String),
}
enum Page {
    Level {
        tenths: i32,
        preview: Preview,
        status: &'static str,
        drag: bool,
    },
    Guide {
        step: usize,
        text: [String; 6],
    },
    Close(bool),
}
struct Window {
    parent: HWND,
    hwnd: HWND,
    page: Page,
    focus: usize,
    pressed: Option<usize>,
}
type Picker = JoinHandle<Option<DialogResult>>;
thread_local! {
    static WINDOW:RefCell<Option<Window>>=const{RefCell::new(None)};
    static RESULT:Cell<Option<DialogResult>>=const{Cell::new(None)};
    static ANCHORS:Cell<[RECT;6]>=Cell::new([RECT::default();6]);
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
pub fn active() -> bool {
    WINDOW.with(|w| w.try_borrow().map_or(true, |v| v.is_some()))
        || PICKER.with_borrow(Option::is_some)
}
pub fn level_setup(parent: HWND, target: f64) {
    open(
        parent,
        "目標音量の初期設定",
        266,
        Page::Level {
            tenths: (target.clamp(-60., -15.) * 10.).round() as i32,
            preview: Preview::new(),
            status: "試聴はボタンを押したときだけ鳴ります。",
            drag: false,
        },
    );
}
pub fn tutorial(parent: HWND, chat: &str, remeasure: &str) {
    open(
        parent,
        "チュートリアル",
        202,
        Page::Guide {
            step: 0,
            text: steps(chat, remeasure),
        },
    );
}
pub fn confirm_close(parent: HWND, autostart: bool) {
    open(parent, "GameVolumeKeeper", 190, Page::Close(autostart));
}
pub fn tutorial_tab() -> Option<usize> {
    WINDOW.with(|w| match &w.try_borrow().ok()?.as_ref()?.page {
        Page::Guide { step, .. } => Some(if *step < 4 { 0 } else { 2 }),
        _ => None,
    })
}
pub fn anchors(areas: &[RECT; 6]) {
    ANCHORS.set(*areas);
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
fn work_area(hwnd: HWND) -> RECT {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) != 0 {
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
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let mut rect = RECT {
            right: scale(WIDTH, dpi as i32),
            bottom: scale(height, dpi as i32),
            ..Default::default()
        };
        AdjustWindowRectExForDpi(&mut rect, style, 0, 0, dpi);
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let mut r = RECT::default();
        GetWindowRect(parent, &mut r);
        let area = work_area(parent);
        let x = clamp_pos((r.left + r.right - w) / 2, area.left, area.right - w);
        let y = clamp_pos((r.top + r.bottom - h) / 2, area.top, area.bottom - h);
        let hwnd = CreateWindowExW(
            0,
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
        DwmSetWindowAttribute(hwnd, 20, (&1i32 as *const i32).cast(), 4);
        let window = Window {
            parent,
            hwnd,
            page,
            focus: 0,
            pressed: None,
        };
        window.move_guide();
        WINDOW.with_borrow_mut(|w| *w = Some(window));
        EnableWindow(parent, 0);
        ShowWindow(hwnd, SW_SHOW);
        SetFocus(hwnd);
    }
}

fn slider(x: i32) -> i32 {
    -600 + ((x - 28).clamp(0, WIDTH - 56) * 450 + (WIDTH - 56) / 2) / (WIDTH - 56)
}
fn caption(c: &Canvas, text: &str) {
    c.label(c.area(22, 14, WIDTH - 44, 28), text, FG, true, false);
}
fn body(c: &Canvas, text: &str) {
    unsafe {
        let mut rect = c.area(22, 51, WIDTH - 44, 94);
        let old = SelectObject(c.dc, c.body);
        SetTextColor(c.dc, DIM);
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
                    if preview.is_playing() {
                        "サンプルを停止"
                    } else {
                        "サンプルを再生"
                    },
                    PANEL,
                ),
                (242, 180, 88, "後で設定", PANEL),
                (340, 180, 106, "この値を使う", BLUE),
            ],
            Page::Guide { step, .. } => vec![
                (350, 151, 96, if *step == 5 { "完了" } else { "次へ" }, BLUE),
                (237, 151, 103, "スキップ", PANEL),
            ],
            Page::Close(_) => vec![
                (22, 132, 132, "トレイに最小化", BLUE),
                (164, 132, 118, "アプリを終了", 0x5244a7),
                (340, 132, 106, "キャンセル", PANEL),
            ],
        }
    }
    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        if matches!(self.page, Page::Close(_)) && (20..420).contains(&x) && (83..117).contains(&y) {
            return Some(3);
        }
        self.buttons().iter().position(|&(left, top, w, ..)| {
            (left..left + w).contains(&x) && (top..top + 32).contains(&y)
        })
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
            let mut r = RECT::default();
            GetWindowRect(self.hwnd, &mut r);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let bounds = work_area(self.parent);
            let mid = origin.x + scale((anchor.left + anchor.right) / 2, dpi);
            let top = origin.y + scale(anchor.top - 6, dpi);
            let bottom = origin.y + scale(anchor.bottom + 6, dpi);
            let y = if bounds.bottom - bottom >= h || bounds.bottom - bottom >= top - bounds.top {
                bottom
            } else {
                top - h
            };
            let x = clamp_pos(mid - w / 2, bounds.left, bounds.right - w);
            let y = clamp_pos(y, bounds.top, bounds.bottom - h);
            if r.left != x || r.top != y {
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                );
            }
        }
    }

    fn draw(&self, c: &Canvas) {
        match &self.page {
            Page::Level { tenths, status, .. } => {
                caption(c, "試聴して目標音量を決める");
                body(
                    c,
                    "普段使うヘッドホンやスピーカーで試聴してください。\nBGMと効果音のサンプルを聴いて、ちょうどよい音量を選べます。",
                );
                c.label(
                    c.area(22, 102, 390, 26),
                    &format!("{:.1} LUFS", *tenths as f64 / 10.),
                    LIGHT,
                    true,
                    false,
                );
                let x = 28 + ((*tenths + 600) * (WIDTH - 56) + 225) / 450;
                c.fill(c.area(28, 146, WIDTH - 56, 5), PANEL, 2);
                c.fill(c.area(28, 146, x - 28, 5), BLUE, 2);
                c.fill(c.area(x - 8, 140, 16, 16), LIGHT, 8);
                c.label(c.area(22, 219, WIDTH - 44, 28), status, DIM, false, false);
            }
            Page::Guide { step, text } => {
                caption(c, TITLES[*step]);
                body(c, &text[*step]);
                c.label(
                    c.area(22, 151, 100, 32),
                    &format!("{} / 6", step + 1),
                    LIGHT,
                    true,
                    false,
                );
            }
            Page::Close(auto) => {
                caption(c, "設定画面を閉じますか？");
                body(c, "トレイに最小化すると、ゲームの音量調整を続けます。");
                if self.focus == 3 {
                    c.fill(c.area(20, 89, 23, 23), LIGHT, 6);
                }
                c.fill(c.area(22, 91, 19, 19), if *auto { BLUE } else { PANEL }, 4);
                if *auto {
                    c.label(c.area(22, 91, 19, 19), "✓", FG, true, true);
                }
                c.label(
                    c.area(50, 83, 392, 34),
                    "Windows 起動時に自動起動（次回自動起動）",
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
    Finish(Option<DialogResult>),
}
impl Window {
    fn cancel(&self) -> Effect {
        Effect::Finish(match self.page {
            Page::Level { .. } => Some(DialogResult::Level(None)),
            Page::Guide { .. } => Some(DialogResult::Tutorial),
            Page::Close(_) => None,
        })
    }
    fn activate(&mut self, i: usize) -> Effect {
        match &mut self.page {
            Page::Level {
                tenths,
                preview,
                status,
                ..
            } => match i {
                0 => {
                    if preview.is_playing() {
                        preview.stop();
                        *status = "停止しました。";
                    } else if preview.play(*tenths as f32 / 10.).is_ok() {
                        *status = "ループ再生中。スライダーで音量を調整できます。";
                        unsafe {
                            SetTimer(self.hwnd, 1, 125, None);
                        }
                    } else {
                        *status = "再生できませんでした。Windowsの出力先を確認してください。";
                    }
                }
                1 => return self.cancel(),
                _ => return Effect::Finish(Some(DialogResult::Level(Some(*tenths as f64 / 10.)))),
            },
            Page::Guide { step, .. } => {
                if i == 1 || *step + 1 == TITLES.len() {
                    return self.cancel();
                }
                *step += 1;
                self.move_guide();
            }
            Page::Close(auto) => {
                if i == 3 {
                    *auto = !*auto;
                    return Effect::None;
                }
                if i == 2 {
                    return self.cancel();
                }
                return Effect::Finish(Some(DialogResult::Close {
                    exit: i == 1,
                    autostart: *auto,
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
                    if preview.is_playing() {
                        return Some(Effect::Idle);
                    }
                    unsafe {
                        KillTimer(self.hwnd, 1);
                    }
                    if status.starts_with("ループ") {
                        *status = "再生できませんでした。Windowsの出力先を確認してください。";
                    }
                }
            }
            WM_KEYDOWN => match wp as u16 {
                VK_ESCAPE => return Some(self.cancel()),
                VK_RETURN | VK_SPACE if lp & (1 << 30) == 0 => {
                    return Some(self.activate(self.focus));
                }
                VK_TAB => {
                    let n = self.buttons().len() + usize::from(matches!(self.page, Page::Close(_)));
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
                        tenths, preview, ..
                    } = &mut self.page
                    {
                        *tenths = (*tenths + delta).clamp(-600, -150);
                        preview.set_volume(*tenths as f32 / 10.);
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
                    tenths,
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
                    *tenths = slider(x);
                    preview.set_volume(*tenths as f32 / 10.);
                }
            }
            WM_MOUSEMOVE | WM_LBUTTONUP => {
                if let Page::Level {
                    drag: true,
                    tenths,
                    preview,
                    ..
                } = &mut self.page
                {
                    *tenths = slider(x);
                    preview.set_volume(*tenths as f32 / 10.);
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
            Some((parent, Effect::Finish(result))) => {
                WINDOW.with_borrow_mut(|w| w.take());
                RESULT.set(result);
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
    fn slider_bounds_and_steps() {
        assert_eq!(slider(-100), -600);
        assert_eq!(slider(WIDTH / 2), -375);
        assert_eq!(slider(999), -150);
        assert!((0..WIDTH).all(|x| slider(x) <= slider(x + 1)));
    }
    #[test]
    fn tutorial_hotkeys_and_monitor_bounds() {
        let text = steps("Ctrl+Alt+F10", "Ctrl+Alt+F11");
        assert!(text[1].contains("または Ctrl+Alt+F10"));
        assert!(text[2].contains("Ctrl+Alt+F11 なら"));
        assert!(steps("", "")[1].contains("雑談ホットキーは無効"));
        assert_eq!(clamp_pos(-2200, -1920, -480), -1920);
    }
    #[test]
    fn level_needs_explicit_confirmation() {
        let mut w = Window {
            parent: null_mut(),
            hwnd: null_mut(),
            focus: 0,
            pressed: None,
            page: Page::Level {
                tenths: -345,
                preview: Preview::new(),
                status: "",
                drag: false,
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
