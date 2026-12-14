//! Core Audio sessions. Construct and drop on the same MTA worker; only
//! transfer plain snapshots to the UI.
use std::{
    collections::HashMap,
    marker::PhantomData,
    path::Path,
    ptr,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::{CloseHandle, FILETIME},
        Media::Audio::{
            AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE_ACTIVE,
            IAudioSessionControl2, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator,
            ISimpleAudioVolume, MMDeviceEnumerator, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize, STGM_READ, StructuredStorage::PropVariantToStringAlloc,
            },
            Threading::{
                GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsIconic},
    },
    core::{Interface, PWSTR, Result as WinResult},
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

struct Process {
    path: String,
    created: u64,
}

pub struct AudioBackend {
    handles: HashMap<String, ISimpleAudioVolume>,
    devices: Vec<Device>,
    refreshed: Option<Instant>,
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

    fn enumerate() -> Result<Vec<Self>, String> {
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
            if devices.is_empty()
                && let Some(err) = last_error
            {
                return Err(win_error(err));
            }
            Ok(devices)
        }
    }

    fn snapshot(
        &self,
        ctl: IAudioSessionControl2,
        processes: &mut HashMap<u32, Option<Process>>,
    ) -> WinResult<Option<(AudioSession, ISimpleAudioVolume)>> {
        unsafe {
            let pid = ctl.GetProcessId()?;
            if pid == 0 || pid == std::process::id() {
                return Ok(None);
            }
            let state = ctl.GetState()?;
            if state == AudioSessionStateExpired {
                return Ok(None);
            }
            let Some(process) = processes
                .entry(pid)
                .or_insert_with(|| resolve(pid))
                .as_ref()
            else {
                return Ok(None);
            };
            let mixer: ISimpleAudioVolume = ctl.cast()?;
            let volume = mixer.GetMasterVolume()?;
            let muted = mixer.GetMute()?.as_bool();
            let label = ctl
                .GetDisplayName()
                .map(|s| take_string(s))
                .unwrap_or_default();
            let display_name = display_name(label.trim(), &process.path);
            let session_id = ctl
                .GetSessionIdentifier()
                .map(|s| take_string(s))
                .unwrap_or_default();
            let mut instance_id = ctl
                .GetSessionInstanceIdentifier()
                .map(|s| take_string(s))
                .unwrap_or_default();
            if instance_id.is_empty() && !session_id.is_empty() && process.created != 0 {
                instance_id = format!("process:{pid}:{}", process.created);
            }
            Ok(Some((
                AudioSession {
                    key: format!("{}|{pid}", self.id),
                    pid,
                    exe_path: process.path.clone(),
                    display_name,
                    device_id: self.id.clone(),
                    device_name: self.name.clone(),
                    session_id,
                    instance_id,
                    volume,
                    muted,
                    active: state == AudioSessionStateActive,
                },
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

fn resolve(pid: u32) -> Option<Process> {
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
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        let times = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        result.ok()?;
        if len == 0 {
            return None;
        }
        let path = String::from_utf16(&buf[..len as usize])
            .ok()?
            .to_lowercase();
        let created = if times.is_ok() {
            ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64
        } else {
            0
        };
        Some(Process { path, created })
    }
}

fn volume_target(value: f32) -> Result<f32, String> {
    if value.is_finite() {
        Ok(value.clamp(0.005, 1.0))
    } else {
        Err("Non-finite volume".into())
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
            refreshed: None,
            _apartment: Apartment(PhantomData),
        })
    }

    pub fn scan(&mut self) -> Result<Vec<AudioSession>, String> {
        self.handles.clear();
        if self.devices.is_empty()
            || self
                .refreshed
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
        {
            self.devices = Device::enumerate()?;
            self.refreshed = Some(Instant::now());
        }
        let mut sessions = Vec::<AudioSession>::new();
        let mut by_key = HashMap::<String, usize>::new();
        let mut processes = HashMap::new();
        let mut failures = 0;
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
                    self.refreshed = None;
                    failures += 1;
                    if failures == self.devices.len() {
                        return Err(win_error(err));
                    }
                    continue;
                }
            };
            for index in 0..count {
                // Sessions can disappear between GetCount and any property read.
                let control = unsafe { enumerator.GetSession(index).and_then(|s| s.cast()) };
                let Ok(Some((snapshot, mixer))) =
                    control.and_then(|ctl| device.snapshot(ctl, &mut processes))
                else {
                    continue;
                };
                // Preserve the original per-device/process key. Never let
                // an inactive duplicate replace a live mixer handle.
                if let Some(&slot) = by_key.get(&snapshot.key) {
                    if !snapshot.active {
                        continue;
                    }
                    self.handles.insert(snapshot.key.clone(), mixer);
                    sessions[slot] = snapshot;
                } else {
                    by_key.insert(snapshot.key.clone(), sessions.len());
                    self.handles.insert(snapshot.key.clone(), mixer);
                    sessions.push(snapshot);
                }
            }
        }
        Ok(sessions)
    }

    fn mixer(&self, key: &str) -> Result<&ISimpleAudioVolume, String> {
        self.handles
            .get(key)
            .ok_or_else(|| "Audio session no longer available".into())
    }

    pub fn set_volume(&self, key: &str, value: f32) -> Result<(), String> {
        let target = volume_target(value)?;
        let mixer = self.mixer(key)?;
        unsafe {
            let current = mixer.GetMasterVolume().map_err(win_error)?;
            if (current - target).abs() >= 0.0001 {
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
            let path = resolve(pid).map(|p| p.path).unwrap_or_default();
            (pid, path, IsIconic(hwnd).as_bool())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_rejects_invalid_scalars_and_bounds_finite_values() {
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(volume_target(invalid).is_err());
        }
        assert_eq!(volume_target(0.0), Ok(0.005));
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
        assert!(own.path.ends_with(".exe"));
        assert_ne!(own.created, 0);
    }

    #[test]
    #[ignore = "requires a live Windows audio service"]
    fn read_only_mixer_smoke() {
        let mut backend = AudioBackend::new().unwrap();
        for _ in 0..2 {
            let sessions = backend.scan().unwrap();
            eprintln!(
                "{} devices, {} sessions",
                backend.devices.len(),
                sessions.len()
            );
            assert_eq!(sessions.len(), backend.handles.len());
            for s in sessions {
                assert_ne!(s.pid, std::process::id());
                assert_ne!(s.pid, 0);
                assert!(!s.exe_path.is_empty());
                assert!(!s.device_name.is_empty());
                assert!(backend.handles.contains_key(&s.key));
                assert!((0.0..=1.0).contains(&s.volume));
            }
        }
        let _ = backend.foreground();
    }
}
