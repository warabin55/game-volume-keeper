//! タブの UI Automation とシステムの高コントラスト設定。
#![allow(non_snake_case, non_upper_case_globals)]
use std::{ffi::c_void, ptr::null_mut, sync::Mutex};
use windows::Win32::{
    Foundation::{E_OUTOFMEMORY, E_POINTER, HWND, LPARAM, LRESULT, S_OK, WPARAM},
    System::{Com::SAFEARRAY, Ole::*, Variant::*},
    UI::{Accessibility::*, WindowsAndMessaging::*},
};
use windows_core::{
    self, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Result, implement, interface,
};

pub(crate) fn high_contrast() -> bool {
    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some(std::ptr::addr_of_mut!(contrast).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
        )
        .is_ok()
            && contrast.dwFlags.contains(HCF_HIGHCONTRASTON)
    }
}

// 非クライアント領域とクライアント領域のどちらも、同じ条件でシステム色に戻す。
pub(crate) fn custom_theme() -> Option<crate::design_tokens::ThemeTokens> {
    (!high_contrast()).then(crate::design_tokens::ThemeTokens::dark)
}

pub(crate) fn theme() -> crate::design_tokens::ThemeTokens {
    use crate::design_tokens::ThemeTokens;
    use windows_sys::Win32::Graphics::Gdi::*;
    custom_theme().unwrap_or_else(|| unsafe {
        ThemeTokens::high_contrast(
            GetSysColor(COLOR_WINDOW),
            GetSysColor(COLOR_WINDOWTEXT),
            GetSysColor(COLOR_HIGHLIGHT),
            GetSysColor(COLOR_HIGHLIGHTTEXT),
        )
    })
}

const LABELS: [&str; 3] = [
    "起動中の音声アプリ",
    "記憶済みゲーム一覧",
    "対象フォルダ・除外設定",
];
pub(crate) fn label(tab: usize) -> &'static str {
    crate::i18n::tr(
        LABELS[tab],
        ["Audio apps", "Saved games", "Folders & exclusions"][tab],
    )
}
const IDS: [&str; 5] = [
    "SettingsWindow",
    "SettingsTabs",
    "LiveAudio",
    "RememberedGames",
    "FoldersAndExclusions",
];
pub(crate) const SELECT_MSG: u32 = WM_APP + 61;
pub(crate) const FOCUS_MSG: u32 = WM_APP + 62;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}
impl Bounds {
    fn includes(self, x: f64, y: f64) -> bool {
        self.width > 0
            && self.height > 0
            && x >= f64::from(self.x)
            && y >= f64::from(self.y)
            && x < f64::from(self.x) + f64::from(self.width)
            && y < f64::from(self.y) + f64::from(self.height)
    }
    fn empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }
    fn uia(self) -> UiaRect {
        UiaRect {
            left: self.x.into(),
            top: self.y.into(),
            width: self.width.into(),
            height: self.height.into(),
        }
    }
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct View {
    pub bounds: [Bounds; 5],
    pub selected: usize,
    pub focus: Option<usize>,
    pub enabled: bool,
    pub tabs_enabled: bool,
}
impl View {
    pub(crate) fn availability(window: bool, dialog: bool, capture: bool) -> (bool, bool) {
        // Capturing a shortcut gates tab commands, not the window receiving the shortcut.
        let enabled = window && !dialog;
        (enabled, enabled && !capture)
    }
    fn element_enabled(self, id: usize) -> bool {
        self.enabled && (id == 0 || self.tabs_enabled)
    }
}
#[derive(Copy, Clone)]
struct State {
    hwnd: usize,
    instance: usize,
    revision: usize,
    action_tickets: [usize; 3],
    view: Option<View>,
    announced: Option<View>,
}
impl State {
    fn action_ticket(self, tab: usize) -> usize {
        self.action_tickets[tab]
    }
}
static LIVE: Mutex<Option<State>> = Mutex::new(None);
static TICKET: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
fn ticket() -> usize {
    TICKET.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
pub(crate) fn attach(hwnd: usize) {
    *LIVE.lock().unwrap() = Some(State {
        hwnd,
        instance: ticket(),
        revision: 0,
        action_tickets: std::array::from_fn(|_| ticket()),
        view: None,
        announced: None,
    });
}
pub(crate) fn close(hwnd: usize) {
    let mut lock = LIVE.lock().unwrap();
    if lock.is_some_and(|s| s.hwnd == hwnd) {
        *lock = None;
    }
}
pub(crate) fn publish(hwnd: usize, view: Option<View>) {
    let mut lock = LIVE.lock().unwrap();
    if let Some(state) = lock.as_mut().filter(|s| s.hwnd == hwnd)
        && state.view != view
    {
        // Selection, focus and geometry can change without invalidating queued actions.
        // Crossing a tab's availability boundary does invalidate them, including a
        // disable/re-enable or hide/show before the queued request is dispatched.
        for tab in 0..3 {
            if available(state.view, tab) != available(view, tab) {
                state.action_tickets[tab] = ticket();
            }
        }
        state.view = view;
        state.revision = ticket();
    }
}
fn available(view: Option<View>, tab: usize) -> bool {
    tab < 3 && view.is_some_and(|v| v.element_enabled(tab + 2) && !v.bounds[tab + 2].empty())
}
fn can_select(s: State, tab: usize) -> bool {
    available(s.view, tab)
}
fn focus_target(id: usize, view: View) -> Option<usize> {
    let tab = match id {
        1 => view.selected,
        2..=4 => id - 2,
        _ => return None,
    };
    (tab < 3 && view.element_enabled(tab + 2) && !view.bounds[tab + 2].empty()).then_some(tab)
}
pub(crate) fn focus_request_matches(
    hwnd: usize,
    revision: usize,
    tab: usize,
    foreground: usize,
    focused: usize,
) -> bool {
    hwnd != 0 && hwnd == foreground && hwnd == focused && request_matches(hwnd, revision, tab)
}
pub(crate) fn request_matches(hwnd: usize, revision: usize, tab: usize) -> bool {
    let state = *LIVE.lock().unwrap();
    state.is_some_and(|s| s.hwnd == hwnd && can_select(s, tab) && s.action_ticket(tab) == revision)
}
#[derive(Debug, PartialEq, Eq, Default)]
struct Changes {
    selection: Option<usize>,
    focus: Option<usize>,
    enabled: [Option<(bool, bool)>; 5],
    offscreen: [Option<(bool, bool)>; 4],
    rectangles: [Option<(Bounds, Bounds)>; 4],
}

fn changes(previous: Option<View>, current: Option<View>) -> Changes {
    let Some(new) = current else {
        return Changes::default();
    };
    Changes {
        rectangles: std::array::from_fn(|i| {
            let visible = |b: Bounds| if b.empty() { Bounds::default() } else { b };
            let old = visible(previous?.bounds[i + 1]);
            let new = visible(new.bounds[i + 1]);
            (old != new).then_some((old, new))
        }),
        offscreen: std::array::from_fn(|i| {
            let old = previous?.bounds[i + 1].empty();
            let new = new.bounds[i + 1].empty();
            (old != new).then_some((old, new))
        }),
        enabled: std::array::from_fn(|id| {
            let old = previous?.element_enabled(id);
            let new = new.element_enabled(id);
            (old != new).then_some((old, new))
        }),
        selection: previous
            .filter(|old| old.selected != new.selected)
            .and_then(|_| (!new.bounds[new.selected + 2].empty()).then_some(new.selected)),
        focus: new.focus.filter(|&i| {
            new.element_enabled(i + 2)
                && Some(i) != previous.and_then(|v| v.focus)
                && i < 3
                && !new.bounds[i + 2].empty()
        }),
    }
}

// Called only on the owner thread, after the Ui borrow is dropped. UIA may
// synchronously cause provider callbacks; never hold LIVE while calling it.
pub(crate) fn flush_events(hwnd: usize) {
    let (state, dirty) = {
        let mut guard = LIVE.lock().unwrap();
        let Some(s) = guard.as_mut().filter(|s| s.hwnd == hwnd) else {
            return;
        };
        let dirty = changes(s.announced, s.view);
        s.announced = s.view;
        (*s, dirty)
    };
    if dirty == Changes::default() || !unsafe { UiaClientsAreListening() }.as_bool() {
        return;
    }
    for (tab, id) in [
        (dirty.selection, UIA_SelectionItem_ElementSelectedEventId),
        (dirty.focus, UIA_AutomationFocusChangedEventId),
    ] {
        let Some(tab) = tab else {
            continue;
        };
        let node = Node {
            hwnd,
            instance: state.instance,
            id: tab + 2,
        };
        if !node.state().is_ok_and(|s| s.revision == state.revision) {
            break;
        }
        if let Ok(provider) = node.simple().cast::<IRawElementProviderSimple>() {
            let _ = unsafe { UiaRaiseAutomationEvent(&provider, id) };
        }
    }
    for (i, transition) in dirty.offscreen.into_iter().enumerate() {
        let Some((old, new)) = transition else {
            continue;
        };
        let node = Node {
            hwnd,
            instance: state.instance,
            id: i + 1,
        };
        if !node.state().is_ok_and(|s| s.revision == state.revision) {
            break;
        }
        if let Ok(provider) = node.simple().cast::<IRawElementProviderSimple>() {
            let _ = unsafe {
                UiaRaiseAutomationPropertyChangedEvent(
                    &provider,
                    UIA_IsOffscreenPropertyId,
                    &VARIANT::from(old),
                    &VARIANT::from(new),
                )
            };
        }
    }
    for (i, transition) in dirty.rectangles.into_iter().enumerate() {
        let Some((old, new)) = transition else {
            continue;
        };
        let node = Node {
            hwnd,
            instance: state.instance,
            id: i + 1,
        };
        if !node.state().is_ok_and(|s| s.revision == state.revision) {
            break;
        }
        if let (Ok(provider), Ok(old), Ok(new)) = (
            node.simple().cast::<IRawElementProviderSimple>(),
            rectangle_variant(old),
            rectangle_variant(new),
        ) {
            let _ = unsafe {
                UiaRaiseAutomationPropertyChangedEvent(
                    &provider,
                    UIA_BoundingRectanglePropertyId,
                    &old,
                    &new,
                )
            };
        }
    }
    for (id, change) in dirty.enabled.into_iter().enumerate() {
        if let Some((old, new)) = change {
            let old = VARIANT::from(old);
            let new = VARIANT::from(new);
            let node = Node {
                hwnd,
                instance: state.instance,
                id,
            };
            if !node.state().is_ok_and(|s| s.revision == state.revision) {
                break;
            }
            if let Ok(provider) = node.simple().cast::<IRawElementProviderSimple>() {
                let _ = unsafe {
                    UiaRaiseAutomationPropertyChangedEvent(
                        &provider,
                        UIA_IsEnabledPropertyId,
                        &old,
                        &new,
                    )
                };
            }
        }
    }
}

#[interface("d6dd68d1-86fd-4332-8666-9abedea2d24c")]
unsafe trait Simple: IUnknown {
    fn Options(&self, out: *mut ProviderOptions) -> HRESULT;
    fn Pattern(&self, id: UIA_PATTERN_ID, out: *mut *mut c_void) -> HRESULT;
    fn Property(&self, id: UIA_PROPERTY_ID, out: *mut VARIANT) -> HRESULT;
    fn Host(&self, out: *mut *mut c_void) -> HRESULT;
}
#[interface("f7063da8-8359-439c-9297-bbc5299a7d87")]
unsafe trait Fragment: IUnknown {
    fn Navigate(&self, d: NavigateDirection, out: *mut *mut c_void) -> HRESULT;
    fn Runtime(&self, out: *mut *mut SAFEARRAY) -> HRESULT;
    fn Rect(&self, out: *mut UiaRect) -> HRESULT;
    fn Embedded(&self, out: *mut *mut SAFEARRAY) -> HRESULT;
    fn Focus(&self) -> HRESULT;
    fn Root(&self, out: *mut *mut c_void) -> HRESULT;
}
#[interface("620ce2a5-ab8f-40a9-86cb-de3c75599b58")]
unsafe trait Root: IUnknown {
    fn Point(&self, x: f64, y: f64, out: *mut *mut c_void) -> HRESULT;
    fn GetFocus(&self, out: *mut *mut c_void) -> HRESULT;
}
#[derive(Clone, Copy)]
struct Node {
    hwnd: usize,
    instance: usize,
    id: usize,
}
#[implement(Simple, Fragment, Root)]
struct WindowNode(Node);
#[implement(Simple, Fragment, ISelectionProvider)]
struct GroupNode(Node);
#[implement(Simple, Fragment, ISelectionItemProvider)]
struct ItemNode(Node);
fn status(code: u32) -> HRESULT {
    HRESULT(code as i32)
}
fn write_out<T>(out: *mut T, value: T) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // All callers receive this out pointer from COM.
    unsafe { out.write(value) };
    S_OK
}
fn object<T: Interface>(out: *mut *mut c_void, value: Option<T>) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    write_out(out, value.map_or(null_mut(), Interface::into_raw))
}
fn safe_array(vt: VARENUM, data: &[*const c_void]) -> Result<*mut SAFEARRAY> {
    let sa = unsafe { SafeArrayCreateVector(vt, 0, data.len() as u32) };
    if sa.is_null() {
        return Err(E_OUTOFMEMORY.into());
    }
    for (i, value) in data.iter().enumerate() {
        if let Err(e) = unsafe { SafeArrayPutElement(sa, &(i as i32), *value) } {
            let _ = unsafe { SafeArrayDestroy(sa) };
            return Err(e);
        }
    }
    Ok(sa)
}
fn rectangle_variant(bounds: Bounds) -> Result<VARIANT> {
    let r = bounds.uia();
    let values = [r.left, r.top, r.width, r.height];
    let sa = safe_array(VT_R8, &values.each_ref().map(|v| (v as *const f64).cast()))?;
    let mut value = VARIANT::default();
    // Transfer the SAFEARRAY to VARIANT; its Drop calls VariantClear.
    unsafe {
        let inner = &mut *value.Anonymous.Anonymous;
        inner.vt = VARENUM(VT_ARRAY.0 | VT_R8.0);
        inner.Anonymous.parray = sa;
    }
    Ok(value)
}
impl Node {
    fn related(self, id: usize) -> Self {
        Self { id, ..self }
    }
    fn state(self) -> Result<State> {
        (*LIVE.lock().unwrap())
            .filter(|s| s.instance == self.instance && s.hwnd == self.hwnd && s.view.is_some())
            .ok_or_else(|| status(UIA_E_ELEMENTNOTAVAILABLE).into())
    }
    fn fragment(self) -> Fragment {
        match self.id {
            0 => WindowNode(self).into(),
            1 => GroupNode(self).into(),
            _ => ItemNode(self).into(),
        }
    }
    fn simple(self) -> Simple {
        match self.id {
            0 => WindowNode(self).into(),
            1 => GroupNode(self).into(),
            _ => ItemNode(self).into(),
        }
    }
    fn pattern(self, id: UIA_PATTERN_ID, out: *mut *mut c_void) -> HRESULT {
        if let Err(e) = self.state() {
            return e.code();
        }
        match (self.id, id) {
            (1, UIA_SelectionPatternId) => object(
                out,
                Into::<ISelectionProvider>::into(GroupNode(self))
                    .cast::<IUnknown>()
                    .ok(),
            ),
            (2..=4, UIA_SelectionItemPatternId) => object(
                out,
                Into::<ISelectionItemProvider>::into(ItemNode(self))
                    .cast::<IUnknown>()
                    .ok(),
            ),
            _ => object::<IUnknown>(out, None),
        }
    }
    fn property(self, p: UIA_PROPERTY_ID, out: *mut VARIANT) -> HRESULT {
        let v = match self.state() {
            Ok(s) => s.view.unwrap(),
            Err(e) => return e.code(),
        };
        let value = match p {
            UIA_NamePropertyId => VARIANT::from(match self.id {
                0 => crate::ui::TITLE,
                1 => crate::i18n::tr("設定タブ", "Settings tabs"),
                i => label(i - 2),
            }),
            UIA_AutomationIdPropertyId => VARIANT::from(IDS[self.id]),
            UIA_ControlTypePropertyId => VARIANT::from(match self.id {
                0 => UIA_WindowControlTypeId.0,
                1 => UIA_TabControlTypeId.0,
                _ => UIA_TabItemControlTypeId.0,
            }),
            UIA_OrientationPropertyId if self.id == 1 => {
                VARIANT::from(OrientationType_Horizontal.0)
            }
            UIA_HasKeyboardFocusPropertyId => {
                VARIANT::from(self.id >= 2 && v.focus == Some(self.id - 2))
            }
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(focus_target(self.id, v).is_some()),
            UIA_IsContentElementPropertyId | UIA_IsControlElementPropertyId => VARIANT::from(true),
            UIA_IsOffscreenPropertyId => VARIANT::from(v.bounds[self.id].empty()),
            UIA_IsEnabledPropertyId => VARIANT::from(v.element_enabled(self.id)),
            _ => VARIANT::default(),
        };
        write_out(out, value)
    }
    fn host(self, out: *mut *mut c_void) -> HRESULT {
        if let Err(e) = self.state() {
            return e.code();
        }
        if self.id != 0 {
            return object::<IUnknown>(out, None);
        }
        match unsafe { UiaHostProviderFromHwnd(HWND(self.hwnd as _)) } {
            Ok(v) => object(out, Some(v)),
            Err(e) => e.code(),
        }
    }
    fn navigate(self, d: NavigateDirection, out: *mut *mut c_void) -> HRESULT {
        if let Err(e) = self.state() {
            return e.code();
        }
        let id = match (self.id, d) {
            (0, NavigateDirection_FirstChild | NavigateDirection_LastChild) => Some(1),
            (1, NavigateDirection_Parent) => Some(0),
            (1, NavigateDirection_FirstChild) => Some(2),
            (1, NavigateDirection_LastChild) => Some(4),
            (2..=4, NavigateDirection_Parent) => Some(1),
            (2..=3, NavigateDirection_NextSibling) => Some(self.id + 1),
            (3..=4, NavigateDirection_PreviousSibling) => Some(self.id - 1),
            _ => None,
        };
        object(out, id.map(|id| self.related(id).fragment()))
    }
    fn runtime(self, out: *mut *mut SAFEARRAY) -> HRESULT {
        if let Err(e) = self.state() {
            return e.code();
        }
        if out.is_null() {
            return E_POINTER;
        }
        if self.id == 0 {
            return write_out(out, null_mut());
        }
        let ids = [UiaAppendRuntimeId as i32, self.id as i32];
        let ptrs = ids
            .iter()
            .map(|v| (v as *const i32).cast())
            .collect::<Vec<_>>();
        match safe_array(VT_I4, &ptrs) {
            Ok(sa) => write_out(out, sa),
            Err(e) => e.code(),
        }
    }
    fn rect(self, out: *mut UiaRect) -> HRESULT {
        match self.state() {
            Ok(s) => write_out(out, s.view.unwrap().bounds[self.id].uia()),
            Err(e) => e.code(),
        }
    }
    fn request(self, msg: u32) -> Result<()> {
        let state = LIVE.lock().unwrap();
        let s = state
            .filter(|s| s.instance == self.instance && s.hwnd == self.hwnd)
            .ok_or_else(|| windows_core::Error::from(status(UIA_E_ELEMENTNOTAVAILABLE)))?;
        let tab = if msg == FOCUS_MSG {
            s.view
                .and_then(|view| focus_target(self.id, view))
                .ok_or_else(|| windows_core::Error::from(status(UIA_E_ELEMENTNOTENABLED)))?
        } else {
            self.id - 2
        };
        if !can_select(s, tab) {
            return Err(status(UIA_E_ELEMENTNOTENABLED).into());
        }
        unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as _)),
                msg,
                WPARAM(s.action_ticket(tab)),
                LPARAM(tab as isize),
            )
        }
    }
}
macro_rules! support {
    ($ty:ident) => {
        impl Simple_Impl for $ty {
            unsafe fn Options(&self, out: *mut ProviderOptions) -> HRESULT {
                write_out(out, ProviderOptions_ServerSideProvider)
            }
            unsafe fn Pattern(&self, id: UIA_PATTERN_ID, out: *mut *mut c_void) -> HRESULT {
                self.0.pattern(id, out)
            }
            unsafe fn Property(&self, p: UIA_PROPERTY_ID, out: *mut VARIANT) -> HRESULT {
                self.0.property(p, out)
            }
            unsafe fn Host(&self, out: *mut *mut c_void) -> HRESULT {
                self.0.host(out)
            }
        }
        impl Fragment_Impl for $ty {
            unsafe fn Navigate(&self, d: NavigateDirection, out: *mut *mut c_void) -> HRESULT {
                self.0.navigate(d, out)
            }
            unsafe fn Runtime(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
                self.0.runtime(out)
            }
            unsafe fn Rect(&self, out: *mut UiaRect) -> HRESULT {
                self.0.rect(out)
            }
            unsafe fn Embedded(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
                write_out(out, null_mut())
            }
            unsafe fn Focus(&self) -> HRESULT {
                if self.0.id == 0 {
                    return status(UIA_E_NOTSUPPORTED);
                }
                self.0
                    .request(FOCUS_MSG)
                    .map_or_else(|e| e.code(), |_| S_OK)
            }
            unsafe fn Root(&self, out: *mut *mut c_void) -> HRESULT {
                object(out, Some(Into::<Root>::into(WindowNode(self.0.related(0)))))
            }
        }
    };
}
support!(WindowNode_Impl);
support!(GroupNode_Impl);
support!(ItemNode_Impl);
impl Root_Impl for WindowNode_Impl {
    unsafe fn Point(&self, x: f64, y: f64, out: *mut *mut c_void) -> HRESULT {
        let v = match self.0.state() {
            Ok(s) => s.view.unwrap(),
            Err(e) => return e.code(),
        };
        object(
            out,
            (0..5)
                .rev()
                .find(|i| v.bounds[*i].includes(x, y))
                .map(|i| self.0.related(i).fragment()),
        )
    }
    unsafe fn GetFocus(&self, out: *mut *mut c_void) -> HRESULT {
        let v = match self.0.state() {
            Ok(s) => s.view.unwrap(),
            Err(e) => return e.code(),
        };
        object(out, v.focus.map(|i| self.0.related(i + 2).fragment()))
    }
}
impl ISelectionProvider_Impl for GroupNode_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let selected = self.0.state()?.view.unwrap().selected;
        let provider = self.0.related(selected + 2).simple();
        safe_array(VT_UNKNOWN, &[provider.as_raw().cast_const()])
    }
    fn CanSelectMultiple(&self) -> Result<windows_core::BOOL> {
        Ok(false.into())
    }
    fn IsSelectionRequired(&self) -> Result<windows_core::BOOL> {
        Ok(true.into())
    }
}
impl ISelectionItemProvider_Impl for ItemNode_Impl {
    fn Select(&self) -> Result<()> {
        self.0.request(SELECT_MSG)
    }
    fn AddToSelection(&self) -> Result<()> {
        if self.IsSelected()?.as_bool() {
            Ok(())
        } else {
            Err(status(UIA_E_INVALIDOPERATION).into())
        }
    }
    fn RemoveFromSelection(&self) -> Result<()> {
        if self.IsSelected()?.as_bool() {
            Err(status(UIA_E_INVALIDOPERATION).into())
        } else {
            Ok(())
        }
    }
    fn IsSelected(&self) -> Result<windows_core::BOOL> {
        Ok((self.0.state()?.view.unwrap().selected == self.0.id - 2).into())
    }
    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        self.0.state()?;
        self.0.related(1).simple().cast()
    }
}
pub(crate) fn handle_getobject(hwnd: usize, wp: usize, lp: isize) -> Option<isize> {
    if lp as i32 != UiaRootObjectId {
        return None;
    }
    let s = LIVE
        .lock()
        .unwrap()
        .filter(|s| s.hwnd == hwnd && s.view.is_some())?;
    let node = Node {
        hwnd,
        instance: s.instance,
        id: 0,
    };
    let p = node.simple().cast::<IRawElementProviderSimple>().ok()?;
    let LRESULT(result) =
        unsafe { UiaReturnRawElementProvider(HWND(hwnd as _), WPARAM(wp), LPARAM(lp), &p) };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    static LIVE_TEST: Mutex<()> = Mutex::new(());
    static FOCUS_DISPATCHED: AtomicUsize = AtomicUsize::new(0);
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::System::Com::*;
    use windows_sys::Win32::{
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{RegisterClassW, WNDCLASSW},
    };

    fn sample(selected: usize) -> View {
        View {
            bounds: [Bounds {
                x: 10,
                y: 10,
                width: 60,
                height: 20,
            }; 5],
            selected,
            focus: None,
            enabled: true,
            tabs_enabled: true,
        }
    }
    unsafe extern "system" fn wnd_sys(
        hwnd: windows_sys::Win32::Foundation::HWND,
        msg: u32,
        w: usize,
        l: isize,
    ) -> isize {
        unsafe { wnd(HWND(hwnd), msg, WPARAM(w), LPARAM(l)).0 }
    }
    unsafe extern "system" fn wnd(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if msg == WM_GETOBJECT
            && let Some(r) = handle_getobject(hwnd.0 as usize, w.0, l.0)
        {
            return LRESULT(r);
        }
        if msg == FOCUS_MSG {
            assert!(!focus_request_matches(
                hwnd.0 as usize,
                w.0,
                l.0 as usize,
                unsafe { GetForegroundWindow() }.0 as usize,
                0,
            ));
            let tab = l.0 as usize;
            let valid = request_matches(hwnd.0 as usize, w.0, tab)
                && !request_matches(hwnd.0 as usize, w.0.wrapping_sub(1), tab);
            FOCUS_DISPATCHED.store(if valid { tab + 1 } else { usize::MAX }, Ordering::Release);
            return LRESULT(0);
        }
        if msg == SELECT_MSG {
            let tab = l.0 as usize;
            if request_matches(hwnd.0 as usize, w.0, tab) {
                publish(hwnd.0 as usize, Some(sample(tab)));
            }
            return LRESULT(0);
        }
        if msg == WM_NCDESTROY {
            close(hwnd.0 as usize);
        }
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }

    #[test]
    fn adjacent_accessibility_requests_survive_focus_and_selection_changes() {
        let _guard = LIVE_TEST.lock().unwrap();
        let hwnd = 42;
        for focus_first in [true, false] {
            attach(hwnd);
            publish(hwnd, Some(sample(0)));
            let token = LIVE.lock().unwrap().unwrap().action_ticket(1);
            let mut next = sample(0);
            if focus_first {
                assert!(focus_request_matches(hwnd, token, 1, hwnd, hwnd));
                next.focus = Some(1);
            } else {
                assert!(request_matches(hwnd, token, 1));
                next.selected = 1;
            }
            publish(hwnd, Some(next));
            if focus_first {
                assert!(request_matches(hwnd, token, 1));
            } else {
                assert!(focus_request_matches(hwnd, token, 1, hwnd, hwnd));
            }
            assert!(!focus_request_matches(hwnd, token, 1, 0, 0));
            let mut moved = next;
            moved.bounds[3].x += 20;
            publish(hwnd, Some(moved));
            assert!(request_matches(hwnd, token, 1));
            for invalid in [
                None,
                Some(View {
                    enabled: false,
                    ..next
                }),
                Some({
                    let mut hidden = next;
                    hidden.bounds[3] = Bounds::default();
                    hidden
                }),
            ] {
                let valid = LIVE.lock().unwrap().unwrap().action_ticket(1);
                publish(hwnd, invalid);
                assert!(!request_matches(hwnd, valid, 1));
                publish(hwnd, Some(next));
                assert!(!request_matches(hwnd, valid, 1));
            }
            let valid = LIVE.lock().unwrap().unwrap().action_ticket(1);
            close(hwnd);
            attach(hwnd);
            publish(hwnd, Some(next));
            assert!(!request_matches(hwnd, valid, 1));
            close(hwnd);
        }
    }

    #[test]
    fn accessibility_event_transitions() {
        let previous = sample(0);
        let mut next = sample(1);
        next.focus = Some(1);
        assert_eq!(
            changes(Some(previous), Some(next)),
            Changes {
                selection: Some(1),
                focus: Some(1),
                enabled: [None; 5],
                offscreen: [None; 4],
                rectangles: [None; 4],
            }
        );
        assert_eq!(changes(Some(next), Some(next)), Changes::default());
        assert_eq!(changes(Some(next), None), Changes::default());
        assert_eq!(changes(None, Some(previous)), Changes::default());
        let mut focus_only = previous;
        focus_only.focus = Some(2);
        assert_eq!(
            changes(Some(previous), Some(focus_only)),
            Changes {
                selection: None,
                focus: Some(2),
                enabled: [None; 5],
                offscreen: [None; 4],
                rectangles: [None; 4],
            }
        );
        let mut unchanged = next;
        unchanged.focus = None;
        assert_eq!(changes(Some(next), Some(unchanged)), Changes::default());
        next.bounds[3] = Bounds::default();
        assert_eq!(
            changes(Some(previous), Some(next)),
            Changes {
                offscreen: [None, None, Some((false, true)), None],
                rectangles: [
                    None,
                    None,
                    Some((previous.bounds[3], Bounds::default())),
                    None
                ],
                ..Changes::default()
            }
        );
        assert_eq!(changes(Some(next), Some(next)), Changes::default());
        assert_eq!(
            changes(Some(next), Some(previous)).offscreen,
            [None, None, Some((true, false)), None]
        );
    }
    #[test]
    fn tab_rectangle_change_does_not_change_selection() {
        let previous = sample(0);
        let mut next = previous;
        next.bounds[3].x -= 30;
        next.bounds[3].width += 15;
        assert_eq!(
            changes(Some(previous), Some(next)),
            Changes {
                rectangles: [None, None, Some((previous.bounds[3], next.bounds[3])), None],
                ..Changes::default()
            }
        );
        assert_eq!(changes(Some(next), Some(next)), Changes::default());
    }

    #[test]
    fn tab_group_geometry_changes_are_announced() {
        let previous = sample(0);
        let mut moved = previous;
        moved.bounds[1].x += 10;
        assert_ne!(changes(Some(previous), Some(moved)), Changes::default());
        let mut hidden = previous;
        hidden.bounds[1] = Bounds::default();
        assert_ne!(changes(Some(previous), Some(hidden)), Changes::default());
        assert_ne!(changes(Some(hidden), Some(previous)), Changes::default());
        assert_eq!(changes(Some(hidden), Some(hidden)), Changes::default());
        assert_eq!(changes(Some(previous), None), Changes::default());
    }

    #[test]
    fn rectangle_variant_has_four_owned_doubles() {
        for bounds in [
            Bounds {
                x: -20,
                y: 31,
                width: 200,
                height: 40,
            },
            Bounds::default(),
        ] {
            let mut value = rectangle_variant(bounds).unwrap();
            assert_eq!(value.vt().0, VT_R8.0 | VT_ARRAY.0);
            unsafe {
                let sa = value.Anonymous.Anonymous.Anonymous.parray;
                assert_eq!(SafeArrayGetDim(sa), 1);
                assert_eq!(SafeArrayGetLBound(sa, 1).unwrap(), 0);
                assert_eq!(SafeArrayGetUBound(sa, 1).unwrap(), 3);
                let r = bounds.uia();
                for (i, expected) in [r.left, r.top, r.width, r.height].into_iter().enumerate() {
                    let mut actual = f64::NAN;
                    SafeArrayGetElement(sa, &(i as i32), (&mut actual as *mut f64).cast()).unwrap();
                    assert_eq!(actual, expected);
                }
                VariantClear(&mut value).unwrap();
            }
            assert!(value.is_empty());
        }
    }

    #[test]
    fn group_focus_uses_selected_tab_and_enabled_changes_deduplicate() {
        let initial = sample(1);
        let selected = sample(2);
        assert_eq!(focus_target(1, initial), Some(1));
        assert_eq!(focus_target(1, selected), Some(2));
        assert_eq!(focus_target(3, selected), Some(1));
        assert_eq!(focus_target(0, selected), None);
        let mut disabled = selected;
        disabled.enabled = false;
        assert_eq!(focus_target(1, disabled), None);
        assert_eq!(
            changes(Some(selected), Some(disabled)).enabled,
            [Some((true, false)); 5]
        );
        assert_eq!(
            changes(Some(disabled), Some(selected)).enabled,
            [Some((false, true)); 5]
        );
        assert_eq!(changes(Some(disabled), Some(disabled)), Changes::default());
        assert_eq!(changes(None, Some(disabled)), Changes::default());
        let mut offscreen = selected;
        offscreen.bounds[4] = Bounds::default();
        assert_eq!(focus_target(1, offscreen), None);
    }
    #[test]
    fn hotkey_capture_disables_tabs_but_not_the_window() {
        let make = |window, dialog, capture| {
            let (enabled, tabs_enabled) = View::availability(window, dialog, capture);
            View {
                enabled,
                tabs_enabled,
                ..sample(1)
            }
        };
        let normal = make(true, false, false);
        let capture = make(true, false, true);
        let modal = make(false, true, false);
        assert!(normal.element_enabled(0));
        assert!(available(Some(normal), 1));
        assert!(
            capture.element_enabled(0),
            "capturing still accepts keyboard input"
        );
        assert!(!available(Some(capture), 1));
        assert_eq!(focus_target(1, capture), None);
        assert!(!modal.element_enabled(0));
        assert!(!available(Some(modal), 1));
        assert_eq!(
            changes(Some(normal), Some(capture)).enabled,
            [
                None,
                Some((true, false)),
                Some((true, false)),
                Some((true, false)),
                Some((true, false))
            ]
        );
        assert_eq!(
            changes(Some(capture), Some(normal)).enabled,
            [
                None,
                Some((false, true)),
                Some((false, true)),
                Some((false, true)),
                Some((false, true))
            ]
        );
        assert_eq!(
            changes(Some(capture), Some(modal)).enabled,
            [Some((true, false)), None, None, None, None]
        );
        assert_eq!(
            changes(Some(normal), Some(modal)).enabled,
            [Some((true, false)); 5]
        );
    }
    fn test_client(hwnd: usize) -> Result<()> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        struct Com;
        impl Drop for Com {
            fn drop(&mut self) {
                unsafe {
                    CoUninitialize();
                }
            }
        }
        let _guard = Com;
        unsafe {
            let u: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let root = u.ElementFromHandle(HWND(hwnd as _))?;
            let walker = u.RawViewWalker()?;
            let mut group = walker.GetFirstChildElement(&root)?;
            for _ in 0..8 {
                if group.CurrentAutomationId()? == IDS[1] {
                    break;
                }
                group = walker.GetNextSiblingElement(&group)?;
            }
            assert_eq!(group.CurrentAutomationId()?.to_string(), IDS[1]);
            assert_eq!(group.CurrentControlType()?, UIA_TabControlTypeId);
            let first = walker.GetFirstChildElement(&group)?;
            let second = walker.GetNextSiblingElement(&first)?;
            let third = walker.GetNextSiblingElement(&second)?;
            assert_eq!(first.CurrentName()?.to_string(), LABELS[0]);
            assert_eq!(second.CurrentName()?.to_string(), LABELS[1]);
            assert_eq!(third.CurrentName()?.to_string(), LABELS[2]);
            assert_eq!(third.CurrentControlType()?, UIA_TabItemControlTypeId);
            assert!(!third.CurrentHasKeyboardFocus()?.as_bool());
            let container: IUIAutomationSelectionPattern =
                group.GetCurrentPatternAs(UIA_SelectionPatternId)?;
            let item: IUIAutomationSelectionItemPattern =
                third.GetCurrentPatternAs(UIA_SelectionItemPatternId)?;
            assert!(!item.CurrentIsSelected()?.as_bool());
            // Call the actual provider method without asking UIA to activate its host.
            let instance = LIVE.lock().unwrap().unwrap().instance;
            let node = Node {
                hwnd,
                instance,
                id: 1,
            };
            assert!(group.CurrentIsKeyboardFocusable()?.as_bool());
            assert_eq!(
                Node {
                    instance: instance.wrapping_sub(1),
                    ..node
                }
                .fragment()
                .Focus(),
                status(UIA_E_ELEMENTNOTAVAILABLE)
            );
            assert_eq!(node.fragment().Focus(), S_OK);
            let until = Instant::now() + Duration::from_secs(3);
            while FOCUS_DISPATCHED.load(Ordering::Acquire) == 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(FOCUS_DISPATCHED.load(Ordering::Acquire), 1);
            assert!(!third.CurrentHasKeyboardFocus()?.as_bool());
            assert!(!item.CurrentIsSelected()?.as_bool());
            assert_eq!(container.GetCurrentSelection()?.Length()?, 1);
            assert_eq!(
                container
                    .GetCurrentSelection()?
                    .GetElement(0)?
                    .CurrentAutomationId()?
                    .to_string(),
                IDS[2]
            );
            item.Select()?;
            let until = Instant::now() + Duration::from_secs(3);
            while !item.CurrentIsSelected()?.as_bool() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(item.CurrentIsSelected()?.as_bool());
            assert_eq!(
                container
                    .GetCurrentSelection()?
                    .GetElement(0)?
                    .CurrentAutomationId()?
                    .to_string(),
                IDS[4]
            );
            publish(
                hwnd,
                Some(View {
                    enabled: false,
                    ..sample(2)
                }),
            );
            assert!(item.Select().is_err());
            let mut off = sample(2);
            off.bounds[4] = Bounds::default();
            publish(hwnd, Some(off));
            assert!(item.Select().is_err());
            let stale = LIVE.lock().unwrap().unwrap().action_ticket(2);
            assert!(!focus_request_matches(hwnd, stale, 2, hwnd, hwnd));
            publish(hwnd, Some(sample(2)));
            assert!(!request_matches(hwnd, stale, 2));
            assert!(!focus_request_matches(hwnd, stale, 2, hwnd, hwnd));
            let current = LIVE.lock().unwrap().unwrap().action_ticket(0);
            assert!(focus_request_matches(hwnd, current, 0, hwnd, hwnd));
            assert!(!focus_request_matches(hwnd, current, 0, 0, hwnd));
            assert!(!focus_request_matches(hwnd, current, 0, hwnd, 0));
            close(hwnd);
            assert!(item.Select().is_err());
            Ok(())
        }
    }
    #[test]
    fn accessibility_hidden_client_selects_tabs() {
        let _guard = LIVE_TEST.lock().unwrap();
        unsafe {
            let class = windows_core::w!("GVK_UIA_SelectTest");
            let instance = HINSTANCE(GetModuleHandleW(std::ptr::null()));
            assert_ne!(
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wnd_sys),
                    lpszClassName: class.as_ptr(),
                    hInstance: instance.0,
                    ..Default::default()
                }),
                0
            );
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                class,
                windows_core::w!("fixture"),
                WS_OVERLAPPED,
                0,
                0,
                100,
                100,
                None,
                None,
                Some(instance),
                None,
            )
            .unwrap();
            let h = hwnd.0 as usize;
            attach(h);
            publish(h, Some(sample(0)));
            let worker = std::thread::spawn(move || test_client(h));
            let mut msg = MSG::default();
            let until = Instant::now() + Duration::from_secs(12);
            while !worker.is_finished() && Instant::now() < until {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let finished = worker.is_finished();
            assert!(!IsWindowVisible(hwnd).as_bool());
            assert_ne!(GetForegroundWindow(), hwnd);
            DestroyWindow(hwnd).unwrap();
            assert!(finished);
            worker.join().unwrap().unwrap();
        }
    }
}
