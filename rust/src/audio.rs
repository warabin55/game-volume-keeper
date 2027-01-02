//! Core Audio sessions. Construct and drop on the same MTA worker; only
//! transfer plain snapshots to the UI.
use std::{
    collections::{HashMap, HashSet},
    marker::PhantomData,
    path::Path,
    ptr,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::{CloseHandle, S_OK},
        Media::Audio::{
            AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE_ACTIVE,
            Endpoints::IAudioMeterInformation, IAudioSessionControl2, IAudioSessionManager2,
            IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize, STGM_READ, StructuredStorage::PropVariantToStringAlloc,
            },
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsIconic},
    },
    core::{HRESULT, IUnknown, Interface, PWSTR, Result as WinResult},
};

#[derive(Clone, Debug)]
pub struct AudioSession {
    pub key: String,
    pub pid: u32,
    pub exe_path: String,
    pub display_name: String,
    pub device_id: String,
    pub device_name: String,
    pub session_id: String,
    pub instance_id: String,
    pub volume: f32,
    pub muted: bool,
    pub active: bool,
    pub audible: bool,
}

// フルスケールを 1 としたときのピークしきい値（約 -60 dBFS）。
const AUDIBLE_PEAK: f32 = 0.001;

fn audible_peak(peak: f32) -> bool {
    peak.is_finite() && peak >= AUDIBLE_PEAK
}

impl AudioSession {
    pub fn can_control(&self) -> bool {
        !self.device_id.is_empty() && !self.session_id.is_empty() && !self.instance_id.is_empty()
    }

    fn make_read_only(&mut self, row: usize) {
        // The row number can be reused by another endpoint or process after a
        // partial scan. Keep that row from replacing the old output hint.
        self.key = format!(
            "unverified-row|{}:{}|{}|{row}",
            self.device_id.len(),
            self.device_id,
            self.pid
        );
        self.instance_id.clear();
    }
}

// windows 0.62.2 には未定義。Windows SDK の AUDCLNT_SUCCESS(0x00d)。
const AUDCLNT_S_NO_SINGLE_PROCESS: HRESULT = HRESULT(0x0889_000d);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProcessOwner {
    Single,
    Shared,
    Unknown,
}

impl ProcessOwner {
    fn from_status(status: HRESULT) -> WinResult<Self> {
        status.ok()?;
        Ok(match status {
            S_OK => Self::Single,
            AUDCLNT_S_NO_SINGLE_PROCESS => Self::Shared,
            _ => Self::Unknown,
        })
    }
}

struct SessionRows<T> {
    sessions: Vec<AudioSession>,
    exact: HashMap<String, usize>,
    ambiguous: HashSet<String>,
    handles: HashMap<String, T>,
    capture_uncertainty: HashSet<Option<u32>>,
}

impl<T> SessionRows<T> {
    fn new() -> Self {
        Self {
            sessions: Vec::new(),
            exact: HashMap::new(),
            ambiguous: HashSet::new(),
            handles: HashMap::new(),
            capture_uncertainty: HashSet::new(),
        }
    }

    /// 列挙の成否とミキサーの操作可否を分けて判定する。
    fn observe(
        &mut self,
        mut session: AudioSession,
        owner: ProcessOwner,
        mixer: T,
        same_mixer: impl FnOnce(&T, &T) -> bool,
    ) -> bool {
        if owner == ProcessOwner::Single {
            return self.push(session, mixer, same_mixer);
        }
        // 共有セッションで分かるのは作成元 PID のみ。別のゲームの計測は止めない。
        let complete = owner == ProcessOwner::Shared
            && !session.device_id.is_empty()
            && !session.session_id.is_empty();
        if session.active {
            self.capture_uncertainty
                .insert(complete.then_some(session.pid));
        }
        session.make_read_only(self.sessions.len());
        self.sessions.push(session);
        complete
    }

    /// False means the endpoint has observations whose identity we cannot prove.
    fn push(
        &mut self,
        mut session: AudioSession,
        mixer: T,
        same_mixer: impl FnOnce(&T, &T) -> bool,
    ) -> bool {
        let row = self.sessions.len();
        if !session.can_control() || self.ambiguous.contains(&session.key) {
            session.make_read_only(row);
            self.sessions.push(session);
            return false;
        }
        if let Some(&other) = self.exact.get(&session.key) {
            if self
                .handles
                .get(&session.key)
                .is_some_and(|prior| same_mixer(prior, &mixer))
            {
                if session.active {
                    self.handles.insert(session.key.clone(), mixer);
                    self.sessions[other] = session;
                }
                return true;
            }
            self.handles.remove(&session.key);
            self.exact.remove(&session.key);
            self.ambiguous.insert(session.key.clone());
            self.sessions[other].make_read_only(other);
            session.make_read_only(row);
            self.sessions.push(session);
            return false;
        }
        self.exact.insert(session.key.clone(), row);
        self.handles.insert(session.key.clone(), mixer);
        self.sessions.push(session);
        true
    }
}

struct Apartment(PhantomData<Rc<()>>);
impl Drop for Apartment {
    fn drop(&mut self) {
        // Every successful CoInitializeEx (including S_FALSE) needs one release.
        unsafe { CoUninitialize() }
    }
}

struct Device {
    id: String,
    name: String,
    manager: IAudioSessionManager2,
}

pub(crate) enum VolumeWriteError {
    ExternalChange,
    Other(String),
}

impl From<String> for VolumeWriteError {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

impl VolumeWriteError {
    pub(crate) fn message(self) -> String {
        match self {
            Self::ExternalChange => "Windows 音量ミキサーが更新されたため変更を見送りました".into(),
            Self::Other(error) => error,
        }
    }
}

pub struct AudioBackend {
    handles: HashMap<String, ISimpleAudioVolume>,
    devices: Vec<Device>,
    refresh: EndpointRefresh,
    pub(crate) capture_uncertainty: HashSet<Option<u32>>,
    // Fields drop in declaration order: release COM interfaces first.
    _apartment: Apartment,
}

// SAFETY: input must be an owned, null-terminated COM task allocation.
unsafe fn take_string(value: PWSTR) -> String {
    if value.is_null() {
        return String::new();
    }
    unsafe {
        let result = value.to_string().unwrap_or_default();
        CoTaskMemFree(Some(value.as_ptr().cast()));
        result
    }
}

fn friendly_name(device: &IMMDevice) -> WinResult<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ)?;
        // windows-rs drops the PROPVARIANT, but not the returned PWSTR.
        let prop = store.GetValue(&PKEY_Device_FriendlyName)?;
        Ok(take_string(PropVariantToStringAlloc(&prop)?))
    }
}

impl Device {
    fn open(device: IMMDevice) -> WinResult<Self> {
        unsafe {
            let id = take_string(device.GetId()?);
            let name = friendly_name(&device)
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| id.clone());
            let manager = device.Activate(CLSCTX_ALL, None)?;
            Ok(Self { id, name, manager })
        }
    }

    fn enumerate() -> Result<(Vec<Self>, Option<String>), String> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(win_error)?;
            let collection = enumerator
                .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
                .map_err(win_error)?;
            let count = collection.GetCount().map_err(win_error)?;
            let mut devices = Vec::new();
            let mut last_error = None;
            for index in 0..count {
                match collection.Item(index).and_then(Self::open) {
                    Ok(device) => devices.push(device),
                    Err(err) => last_error = Some(err),
                }
            }
            Ok((devices, last_error.map(win_error)))
        }
    }

    fn snapshot(
        &self,
        ctl: IAudioSessionControl2,
        processes: &mut HashMap<u32, Option<String>>,
        capture_uncertainty: &mut Option<Option<u32>>,
    ) -> WinResult<Option<(AudioSession, ProcessOwner, ISimpleAudioVolume)>> {
        unsafe {
            let mut pid = 0;
            let pid_status =
                (Interface::vtable(&ctl).GetProcessId)(Interface::as_raw(&ctl), &mut pid);
            let owner = ProcessOwner::from_status(pid_status)?;
            if pid == 0 || pid == std::process::id() {
                return Ok(None);
            }
            if owner == ProcessOwner::Single {
                *capture_uncertainty = Some(Some(pid));
            }
            let state = ctl.GetState()?;
            if state != AudioSessionStateActive {
                *capture_uncertainty = None;
            }
            if state == AudioSessionStateExpired {
                return Ok(None);
            }
            let path = processes
                .entry(pid)
                .or_insert_with(|| resolve(pid))
                .as_ref()
                .ok_or_else(|| {
                    windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)
                })?;
            let mixer: ISimpleAudioVolume = ctl.cast()?;
            let volume = mixer.GetMasterVolume()?;
            let muted = mixer.GetMute()?.as_bool();
            let label = ctl
                .GetDisplayName()
                .map(|s| take_string(s))
                .unwrap_or_default();
            let display_name = display_name(label.trim(), path);
            let session_id = ctl
                .GetSessionIdentifier()
                .map(|s| take_string(s))
                .unwrap_or_default();
            let instance_id = if owner == ProcessOwner::Single {
                ctl.GetSessionInstanceIdentifier()
                    .map(|s| take_string(s))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            // 音声ワーカーの列挙中に、セッションの直近ピークだけを読む。
            // メーターの非対応や消失は、列挙範囲と音量操作の可否に影響させない。
            let audible = state == AudioSessionStateActive
                && !muted
                && volume > 0.
                && !instance_id.is_empty()
                && !session_id.is_empty()
                && ctl
                    .cast::<IAudioMeterInformation>()
                    .and_then(|meter| meter.GetPeakValue())
                    .is_ok_and(audible_peak);
            Ok(Some((
                AudioSession {
                    key: format!(
                        "session|{}:{}|{pid}|{}:{instance_id}|{session_id}",
                        self.id.len(),
                        self.id,
                        instance_id.len()
                    ),
                    pid,
                    exe_path: path.clone(),
                    display_name,
                    device_id: self.id.clone(),
                    device_name: self.name.clone(),
                    session_id,
                    instance_id,
                    volume,
                    muted,
                    active: state == AudioSessionStateActive,
                    audible,
                },
                owner,
                mixer,
            )))
        }
    }
}

fn win_error(err: windows::core::Error) -> String {
    format!("Core Audio: {err}")
}

fn display_name(label: &str, path: &str) -> String {
    if label.is_empty() || label.starts_with('@') {
        Path::new(path)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    } else {
        label.to_owned()
    }
}

fn resolve(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 32768];
        let mut len = buf.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        result.ok()?;
        if len == 0 {
            return None;
        }
        Some(
            String::from_utf16(&buf[..len as usize])
                .ok()?
                .to_lowercase(),
        )
    }
}

/// Equality for mixer observations and intents: zero is never a quiet positive value.
pub(crate) fn same_mixer_volume(a: f32, b: f32) -> bool {
    (a == 0.) == (b == 0.) && (a - b).abs() < 0.0001
}

#[cfg(test)]
#[test]
fn mixer_deadline_can_expire_after_initial_check() {
    let before = Instant::now();
    assert!(check_volume_deadline(Some(before + std::time::Duration::from_secs(1))).is_ok());
    assert!(check_volume_deadline(Some(before - std::time::Duration::from_secs(1))).is_err());
    assert!(check_volume_deadline(None).is_ok());
}

pub(crate) fn check_volume_deadline(deadline: Option<Instant>) -> Result<(), VolumeWriteError> {
    if deadline.is_some_and(|d| Instant::now() > d) {
        return Err("新しい音声サンプルを待っています".to_string().into());
    }
    Ok(())
}

fn confirm_mixer_value(current: f32, expected: f32) -> Result<f32, VolumeWriteError> {
    if current > 0. && current <= 1. && same_mixer_volume(current, expected) {
        Ok(current)
    } else {
        Err(VolumeWriteError::ExternalChange)
    }
}

#[test]
fn confirmation_returns_the_observed_scalar_and_rejects_conflicts() {
    assert_eq!(confirm_mixer_value(0.25001, 0.25).ok(), Some(0.25001));
    for value in [0., 0.24, f32::NAN, f32::INFINITY] {
        assert!(matches!(
            confirm_mixer_value(value, 0.25),
            Err(VolumeWriteError::ExternalChange)
        ));
    }
    assert!(confirm_mixer_value(0., 0.).is_err());
    assert!(confirm_mixer_value(1.00001, 1.).is_err());
}

fn volume_target(value: f32) -> Result<f32, String> {
    if value.is_finite() {
        Ok(value.clamp(0., 1.0))
    } else {
        Err(crate::i18n::tr("音量の値が無効です", "Non-finite volume").into())
    }
}

const ENDPOINT_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const ENDPOINT_RETRY: Duration = Duration::from_secs(2);

#[derive(Default)]
struct EndpointRefresh {
    next: Option<Instant>,
    last_error: Option<String>,
    authoritative: bool,
}

impl EndpointRefresh {
    /// Continue scanning live managers on a refresh error, but do not attest
    /// session absence until we can refresh the endpoint catalog again.
    fn update<T, K: PartialEq>(
        &mut self,
        devices: &mut Vec<T>,
        clock: impl Fn() -> Instant,
        key: impl Fn(&T) -> K,
        enumerate: impl FnOnce() -> Result<(Vec<T>, Option<String>), String>,
    ) -> Result<bool, String> {
        if self.next.is_none_or(|t| clock() >= t) {
            match enumerate() {
                Ok((fresh, None)) => {
                    *devices = fresh;
                    self.last_error = None;
                    self.authoritative = true;
                    self.next = Some(clock() + ENDPOINT_REFRESH_INTERVAL);
                }
                Ok((fresh, Some(e))) => {
                    // Fresh observations replace matching managers; a partial
                    // catalog cannot prove that unobserved endpoints vanished.
                    devices.retain(|old| !fresh.iter().any(|new| key(old) == key(new)));
                    devices.extend(fresh);
                    self.last_error = Some(e);
                    self.authoritative = false;
                    self.next = Some(clock() + ENDPOINT_RETRY);
                }
                Err(e) => {
                    self.last_error = Some(e);
                    self.authoritative = false;
                    self.next = Some(clock() + ENDPOINT_RETRY);
                }
            }
        }
        match &self.last_error {
            Some(e) if devices.is_empty() => Err(e.clone()),
            Some(_) => Ok(false),
            None => Ok(true),
        }
    }

    fn retry_soon(&mut self, now: Instant) {
        self.authoritative = false;
        let next = now + ENDPOINT_RETRY;
        self.next = Some(self.next.map_or(next, |current| current.min(next)));
    }
}

impl AudioBackend {
    pub fn new() -> Result<Self, String> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(win_error)?;
        }
        Ok(Self {
            handles: HashMap::new(),
            devices: Vec::new(),
            refresh: EndpointRefresh::default(),
            capture_uncertainty: HashSet::new(),
            _apartment: Apartment(PhantomData),
        })
    }

    /// Active device catalog from the last complete refresh. Unlike per-device
    /// session coverage, this can prove an endpoint is not currently active.
    pub(crate) fn authoritative_active_endpoint_ids(
        &self,
    ) -> Option<std::collections::HashSet<String>> {
        self.refresh.authoritative.then(|| {
            self.devices
                .iter()
                .map(|device| device.id.clone())
                .collect()
        })
    }

    pub fn scan_fresh_with_coverage(
        &mut self,
    ) -> Result<(Vec<AudioSession>, std::collections::HashSet<String>), String> {
        if self.refresh.last_error.is_none() {
            self.refresh.next = None;
        }
        self.scan_with_coverage()
    }

    pub fn scan_with_coverage(
        &mut self,
    ) -> Result<(Vec<AudioSession>, std::collections::HashSet<String>), String> {
        self.handles.clear();
        self.capture_uncertainty.clear();
        let catalog_complete = self.refresh.update(
            &mut self.devices,
            Instant::now,
            |device| device.id.clone(),
            Device::enumerate,
        )?;
        let mut rows = SessionRows::new();
        let mut processes = HashMap::new();
        let mut failures = 0;
        let mut complete_devices = std::collections::HashSet::new();
        for device in &self.devices {
            let enumeration = unsafe {
                device
                    .manager
                    .GetSessionEnumerator()
                    .and_then(|e| e.GetCount().map(|n| (e, n)))
            };
            let (enumerator, count) = match enumeration {
                Ok(pair) => pair,
                Err(err) => {
                    // A disconnected endpoint must not break other devices.
                    self.refresh.retry_soon(Instant::now());
                    rows.capture_uncertainty.insert(None);
                    failures += 1;
                    if failures == self.devices.len() {
                        return Err(win_error(err));
                    }
                    continue;
                }
            };
            let mut complete = true;
            for index in 0..count {
                // Sessions can disappear between GetCount and any property read.
                let control = unsafe { enumerator.GetSession(index).and_then(|s| s.cast()) };
                let mut uncertainty = Some(None);
                let (snapshot, owner, mixer) = match control
                    .and_then(|ctl| device.snapshot(ctl, &mut processes, &mut uncertainty))
                {
                    Ok(Some(observation)) => observation,
                    Ok(None) => continue,
                    Err(_) => {
                        if let Some(pid) = uncertainty {
                            rows.capture_uncertainty.insert(pid);
                        }
                        complete = false;
                        continue;
                    }
                };
                complete &= rows.observe(snapshot, owner, mixer, |a, b| {
                    matches!((a.cast::<IUnknown>(), b.cast::<IUnknown>()), (Ok(a), Ok(b)) if a == b)
                });
            }
            if catalog_complete && complete {
                complete_devices.insert(device.id.clone());
            }
        }
        self.handles = rows.handles;
        self.capture_uncertainty = rows.capture_uncertainty;
        Ok((rows.sessions, complete_devices))
    }

    fn mixer(&self, key: &str) -> Result<&ISimpleAudioVolume, String> {
        self.handles.get(key).ok_or_else(|| {
            crate::i18n::tr(
                "音声セッションが終了しました",
                "Audio session no longer available",
            )
            .into()
        })
    }

    // The inventory may be up to one scan old. Check the exact retained
    // session immediately before every temporary trim / release step.
    pub fn set_starting_volume(
        &self,
        key: &str,
        expected: f32,
        value: f32,
        rise_deadline: Option<Instant>,
    ) -> Result<(), VolumeWriteError> {
        self.playing_mixer(key)?;
        self.set_volume_before(key, expected, value, rise_deadline)
    }

    // Confirmation is separate: a read failure cannot undo a successful write.
    pub(crate) fn confirmed_volume(
        &self,
        key: &str,
        expected: f32,
    ) -> Result<f32, VolumeWriteError> {
        let mixer = self.playing_mixer(key)?;
        let current = unsafe { mixer.GetMasterVolume().map_err(win_error)? };
        confirm_mixer_value(current, expected)
    }

    fn playing_mixer(&self, key: &str) -> Result<&ISimpleAudioVolume, VolumeWriteError> {
        let mixer = self.mixer(key)?;
        let control: IAudioSessionControl2 = mixer.cast().map_err(win_error)?;
        unsafe {
            if control.GetState().map_err(win_error)? != AudioSessionStateActive
                || mixer.GetMute().map_err(win_error)?.as_bool()
            {
                return Err("音声セッションの再生待ち".to_string().into());
            }
        }
        Ok(mixer)
    }

    pub fn set_volume(&self, key: &str, expected: f32, value: f32) -> Result<(), VolumeWriteError> {
        self.set_volume_before(key, expected, value, None)
    }

    fn set_volume_before(
        &self,
        key: &str,
        expected: f32,
        value: f32,
        rise_deadline: Option<Instant>,
    ) -> Result<(), VolumeWriteError> {
        let target = volume_target(value)?;
        let mixer = self.mixer(key)?;
        unsafe {
            let current = mixer.GetMasterVolume().map_err(win_error)?;
            if !same_mixer_volume(current, expected) {
                return Err(VolumeWriteError::ExternalChange);
            }
            if !same_mixer_volume(current, target) {
                check_volume_deadline(rise_deadline)?;
                mixer
                    .SetMasterVolume(target, ptr::null())
                    .map_err(win_error)?;
            }
        }
        Ok(())
    }

    /// A no-op is not ownership of a mute performed by the user.
    pub fn set_mute(&self, key: &str, muted: bool) -> Result<bool, String> {
        let mixer = self.mixer(key)?;
        unsafe {
            if mixer.GetMute().map_err(win_error)?.as_bool() == muted {
                return Ok(false);
            }
            mixer.SetMute(muted, ptr::null()).map_err(win_error)?;
        }
        Ok(true)
    }

    pub fn foreground(&self) -> (u32, String, bool) {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_invalid() {
                return (0, String::new(), false);
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let path = resolve(pid).unwrap_or_default();
            (pid, path, IsIconic(hwnd).as_bool())
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unverified_row_reuse_does_not_alias_another_output_or_process() {
        let observe = |device_id: &str, pid| {
            let mut rows = SessionRows::<u32>::new();
            let mut observation = row("absent", false);
            observation.device_id = device_id.into();
            observation.pid = pid;
            assert!(!rows.push(observation, 0, PartialEq::eq));
            assert!(rows.handles.is_empty());
            assert!(!rows.sessions[0].can_control());
            rows.sessions.pop().unwrap().key
        };
        let original = observe("device:1", 123);
        assert_ne!(original, observe("device:1", 456));
        assert_ne!(original, observe("device:2", 123));
    }

    fn benchmark_scan(backend: &mut AudioBackend) -> (usize, Duration) {
        let start = Instant::now();
        let result = backend.scan_with_coverage();
        let elapsed = start.elapsed();
        let (sessions, covered) = result.expect("enumerate audio sessions");
        let catalog = backend.authoritative_active_endpoint_ids();
        smoke_inventory_complete(catalog.as_ref(), &covered)
            .expect("cannot benchmark an incomplete WASAPI inventory");
        (sessions.len(), elapsed)
    }

    #[test]
    #[ignore = "read-only WASAPI benchmark; run manually on Windows"]
    fn warm_wasapi_scan_latency() {
        use std::thread;
        const N: usize = 20;
        let mut backend = super::AudioBackend::new().expect("initialize WASAPI");
        let _ = benchmark_scan(&mut backend);
        let mut samples = Vec::with_capacity(N);
        let (mut min_sessions, mut max_sessions) = (usize::MAX, 0);
        for _ in 0..N {
            thread::sleep(Duration::from_millis(850));
            let (count, elapsed) = benchmark_scan(&mut backend);
            samples.push(elapsed);
            min_sessions = min_sessions.min(count);
            max_sessions = max_sessions.max(count);
        }
        samples.sort_unstable();
        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        let median = (ms(samples[N / 2 - 1]) + ms(samples[N / 2])) / 2.;
        let p95 = ms(samples[(N * 95).div_ceil(100) - 1]);
        println!(
            "WASAPI warm scans n={N} sessions={min_sessions}..{max_sessions} median={median:.2}ms p95={p95:.2}ms max={:.2}ms",
            ms(samples[N - 1])
        );
    }
    use super::*;

    #[test]
    fn cached_managers_survive_refresh_failure_with_incomplete_coverage_and_backoff() {
        let base = Instant::now();
        let mut devices = Vec::new();
        let mut refresh = EndpointRefresh::default();
        assert!(!refresh.authoritative);
        assert_eq!(
            refresh.update(
                &mut devices,
                || base,
                |d| *d,
                || Ok((vec!["speakers"], None))
            ),
            Ok(true)
        );
        let just_before = base + ENDPOINT_REFRESH_INTERVAL - Duration::from_millis(1);
        assert_eq!(
            refresh.update(
                &mut devices,
                || just_before,
                |d| *d,
                || panic!("cache still valid")
            ),
            Ok(true)
        );
        assert!(refresh.authoritative);

        let due = base + ENDPOINT_REFRESH_INTERVAL;
        assert_eq!(
            refresh.update(
                &mut devices,
                || due,
                |d| *d,
                || Err("temporary error".into())
            ),
            Ok(false)
        );
        assert_eq!(devices, ["speakers"]);
        assert!(!refresh.authoritative);
        refresh.retry_soon(due + Duration::from_millis(200));
        assert_eq!(refresh.next, Some(due + ENDPOINT_RETRY));
        assert_eq!(
            refresh.update(
                &mut devices,
                || due + Duration::from_millis(500),
                |d| *d,
                || panic!("retry too early")
            ),
            Ok(false)
        );

        let retry = due + ENDPOINT_RETRY;
        assert_eq!(
            refresh.update(
                &mut devices,
                || retry,
                |d| *d,
                || Ok((vec!["speakers", "new-headset"], None))
            ),
            Ok(true)
        );
        assert_eq!(devices, ["speakers", "new-headset"]);
        assert!(refresh.authoritative);
        assert_eq!(refresh.next, Some(retry + ENDPOINT_REFRESH_INTERVAL));
    }

    #[test]
    fn partial_catalog_keeps_missing_managers_until_complete_refresh() {
        let base = Instant::now();
        let mut devices = vec![("A", 1), ("B", 1)];
        let mut refresh = EndpointRefresh::default();
        assert_eq!(
            refresh.update(
                &mut devices,
                || base,
                |d| d.0,
                || { Ok((vec![("A", 2), ("C", 1)], Some("B unavailable".into()))) }
            ),
            Ok(false)
        );
        assert_eq!(devices, [("B", 1), ("A", 2), ("C", 1)]);
        assert!(!refresh.authoritative);
        assert_eq!(refresh.next, Some(base + ENDPOINT_RETRY));
        assert_eq!(
            refresh.update(
                &mut devices,
                || base + ENDPOINT_RETRY,
                |d| d.0,
                || { Ok((vec![("A", 3), ("C", 2)], None)) }
            ),
            Ok(true)
        );
        assert_eq!(devices, [("A", 3), ("C", 2)]);
        assert!(refresh.authoritative);
        refresh.retry_soon(base + ENDPOINT_RETRY);
        assert!(!refresh.authoritative);
    }

    #[test]
    fn failed_cold_refresh_is_distinct_from_a_valid_empty_catalog() {
        let now = Instant::now();
        let mut devices = Vec::<u8>::new();
        let mut refresh = EndpointRefresh::default();
        assert_eq!(
            refresh.update(&mut devices, || now, |d| *d, || Err("unavailable".into())),
            Err("unavailable".into())
        );
        assert_eq!(
            refresh.update(&mut devices, || now, |d| *d, || panic!("retry too early")),
            Err("unavailable".into())
        );
        let retry = now + ENDPOINT_RETRY;
        assert_eq!(
            refresh.update(&mut devices, || retry, |d| *d, || Ok((vec![], None))),
            Ok(true)
        );
        assert_eq!(
            refresh.update(&mut devices, || retry, |d| *d, || panic!("empty but valid")),
            Ok(true)
        );
        assert!(refresh.authoritative);
    }

    fn row(key: &str, native: bool) -> AudioSession {
        AudioSession {
            key: key.into(),
            pid: 123,
            exe_path: "game.exe".into(),
            display_name: "Game".into(),
            device_id: "device".into(),
            device_name: "Headphones".into(),
            session_id: "group".into(),
            instance_id: if native {
                "instance".into()
            } else {
                String::new()
            },
            volume: 0.5,
            muted: false,
            active: true,
            audible: false,
        }
    }

    #[test]
    fn audible_peak_requires_a_finite_signal_at_the_threshold() {
        for peak in [0., AUDIBLE_PEAK / 2., f32::NAN, f32::INFINITY] {
            assert!(!audible_peak(peak));
        }
        assert!(audible_peak(AUDIBLE_PEAK));
        assert!(audible_peak(0.5));
    }

    #[test]
    fn only_s_ok_process_identity_can_register_mixer_handles() {
        use windows::Win32::Foundation::{E_FAIL, S_FALSE};

        for (key, status, complete, controllable) in [
            ("single", S_OK, true, true),
            ("shared", AUDCLNT_S_NO_SINGLE_PROCESS, true, false),
            ("unknown", S_FALSE, false, false),
        ] {
            let mut rows = SessionRows::<u32>::new();
            let owner = ProcessOwner::from_status(status).unwrap();
            assert_eq!(
                rows.observe(row(key, true), owner, 1, PartialEq::eq),
                complete
            );
            let observation = rows.sessions.last().unwrap();
            assert_eq!(observation.pid, 123);
            assert_eq!(observation.can_control(), controllable);
            assert_eq!(rows.handles.contains_key(key), controllable);
            assert_eq!(rows.capture_uncertainty.contains(&None), !complete);
        }
        assert!(ProcessOwner::from_status(E_FAIL).is_err());
    }

    #[test]
    fn shared_rows_are_read_only_and_limit_capture_only_for_the_active_creator() {
        let mut rows = SessionRows::new();
        let owner = ProcessOwner::from_status(AUDCLNT_S_NO_SINGLE_PROCESS).unwrap();
        for (pid, active) in [(123, false), (456, false), (789, true)] {
            let mut shared = row("shared", false);
            shared.pid = pid;
            shared.active = active;
            assert!(rows.observe(shared, owner, 1, PartialEq::eq));
        }
        assert_eq!(rows.sessions.len(), 3);
        assert!(rows.sessions.iter().all(|s| !s.can_control()));
        assert!(rows.handles.is_empty());
        assert_eq!(rows.capture_uncertainty, HashSet::from([Some(789)]));

        let mut missing_id = row("shared", false);
        missing_id.session_id.clear();
        assert!(!rows.observe(missing_id, owner, 1, PartialEq::eq));
        assert!(rows.capture_uncertainty.contains(&None));
    }

    #[test]
    fn unverified_and_colliding_native_instances_are_display_only() {
        let mut rows = SessionRows::<u32>::new();
        assert!(!rows.push(row("absent", false), 0, PartialEq::eq));
        assert!(rows.push(row("native", true), 1, PartialEq::eq));
        assert!(rows.push(row("native", true), 1, PartialEq::eq));
        assert_eq!(rows.sessions.len(), 2);
        assert_eq!(rows.handles["native"], 1);
        assert!(!rows.push(row("native", true), 2, PartialEq::eq));
        assert!(!rows.push(row("native", true), 3, PartialEq::eq));
        assert!(rows.push(row("other", true), 4, PartialEq::eq));
        assert_eq!(rows.sessions.len(), 5);
        assert_eq!(rows.handles.len(), 1);
        assert_eq!(rows.handles["other"], 4);
        let display_only: HashSet<_> = rows
            .sessions
            .iter()
            .filter(|s| !s.can_control())
            .map(|s| &s.key)
            .collect();
        assert_eq!(display_only.len(), 4);
    }

    #[test]
    #[ignore = "read-only WASAPI benchmark; run manually on Windows"]
    fn wasapi_compare_cached_and_refreshed_endpoints() {
        use std::thread;
        const N: usize = 20;
        let mut backend = AudioBackend::new().expect("initialize WASAPI");
        let _ = benchmark_scan(&mut backend);
        let mut samples = [Vec::with_capacity(N), Vec::with_capacity(N)];
        let mut session_range = [(usize::MAX, 0); 2];

        for _ in 0..N {
            thread::sleep(Duration::from_millis(850));
            for (index, timings) in samples.iter_mut().enumerate() {
                if index == 1 {
                    // Time exactly the periodic refresh path without changing audio topology.
                    backend.refresh.next = None;
                }
                let (count, elapsed) = benchmark_scan(&mut backend);
                timings.push(elapsed);
                let (min, max) = &mut session_range[index];
                *min = (*min).min(count);
                *max = (*max).max(count);
            }
        }

        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        for (index, timings) in samples.iter_mut().enumerate() {
            timings.sort_unstable();
            let label = ["cached", "endpoint refresh"][index];
            let (min, max) = session_range[index];
            let median = (ms(timings[N / 2 - 1]) + ms(timings[N / 2])) / 2.;
            let p95 = ms(timings[(N * 95).div_ceil(100) - 1]);
            println!(
                "WASAPI {label} n={N} sessions={min}..{max} median={median:.2}ms p95={p95:.2}ms max={:.2}ms",
                ms(timings[N - 1])
            );
        }
    }

    #[test]
    fn volume_rejects_invalid_scalars_and_bounds_finite_values() {
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(volume_target(invalid).is_err());
        }
        assert_eq!(volume_target(0.0), Ok(0.0));
        assert_eq!(volume_target(0.65), Ok(0.65));
        assert_eq!(volume_target(1.2), Ok(1.0));
    }

    #[test]
    fn indirect_labels_fall_back_to_executable_stem() {
        let path = r"c:\game\test.game.exe";
        assert_eq!(display_name("@library,-123", path), "test.game");
        assert_eq!(display_name("", path), "test.game");
        assert_eq!(display_name("Game session", path), "Game session");
    }

    #[test]
    fn process_resolution_is_read_only() {
        assert!(resolve(0).is_none());
        let own = resolve(std::process::id()).expect("resolve test executable");
        assert!(own.ends_with(".exe"));
    }

    fn mixer_rows_match<T>(sessions: &[AudioSession], handles: &HashMap<String, T>) -> bool {
        handles.len() == sessions.iter().filter(|s| s.can_control()).count()
            && sessions
                .iter()
                .all(|s| handles.contains_key(&s.key) == s.can_control())
    }

    #[test]
    fn mixer_smoke_checks_only_controllable_rows() {
        let mut rows = SessionRows::<u32>::new();
        assert!(rows.push(row("native", true), 1, PartialEq::eq));
        assert!(!rows.push(row("unverified", false), 2, PartialEq::eq));
        assert!(mixer_rows_match(&rows.sessions, &rows.handles));
        assert_eq!(rows.handles.remove("native"), Some(1));
        assert!(!mixer_rows_match(&rows.sessions, &rows.handles));
        rows.handles.insert("native".into(), 1);
        rows.handles.insert(rows.sessions[1].key.clone(), 2);
        assert!(!mixer_rows_match(&rows.sessions, &rows.handles));
        rows.handles.remove("native");
        assert!(!mixer_rows_match(&rows.sessions, &rows.handles));
    }

    fn smoke_inventory_complete(
        catalog: Option<&HashSet<String>>,
        covered: &HashSet<String>,
    ) -> Result<(), &'static str> {
        let catalog = catalog.ok_or("Unverifiable active endpoint catalog")?;
        if !catalog.is_subset(covered) {
            return Err("Incomplete active endpoint session inventory");
        }
        Ok(())
    }

    #[test]
    fn mixer_smoke_requires_a_complete_inventory_even_when_empty() {
        let active = HashSet::from(["test endpoint A".to_owned(), "test endpoint B".to_owned()]);
        let partial = HashSet::from(["test endpoint A".to_owned()]);
        let none = HashSet::new();
        assert_eq!(
            smoke_inventory_complete(Some(&active), &partial),
            Err("Incomplete active endpoint session inventory")
        );
        assert_eq!(
            smoke_inventory_complete(Some(&active), &none),
            Err("Incomplete active endpoint session inventory")
        );
        assert_eq!(
            smoke_inventory_complete(None, &none),
            Err("Unverifiable active endpoint catalog")
        );
        assert_eq!(smoke_inventory_complete(Some(&active), &active), Ok(()));
        assert_eq!(smoke_inventory_complete(Some(&none), &none), Ok(()));
    }

    #[test]
    #[ignore = "requires a live Windows audio service"]
    fn read_only_mixer_smoke() {
        let mut backend = AudioBackend::new().unwrap();
        for _ in 0..2 {
            let (sessions, covered) = backend.scan_with_coverage().unwrap();
            let catalog = backend.authoritative_active_endpoint_ids();
            smoke_inventory_complete(catalog.as_ref(), &covered).unwrap();
            eprintln!(
                "{} devices, {} sessions",
                backend.devices.len(),
                sessions.len()
            );
            assert!(mixer_rows_match(&sessions, &backend.handles));
            for s in sessions {
                assert_ne!(s.pid, std::process::id());
                assert_ne!(s.pid, 0);
                assert!(!s.exe_path.is_empty());
                assert!(!s.device_name.is_empty());
                assert!((0.0..=1.0).contains(&s.volume));
            }
        }
        let _ = backend.foreground();
    }
}
