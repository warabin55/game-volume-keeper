//! One worker owns all Core Audio interfaces and serializes commands, polling and cleanup.
#[path = "remeasure_queue.rs"]
mod remeasure_queue;
#[path = "worker_io.rs"]
mod worker_io;

use crate::i18n::{tf, tr};
use crate::{
    audio::{AudioBackend, AudioSession, VolumeWriteError, same_mixer_volume},
    capture::Capture,
    config::{self, GameSettings, Settings, normalize_path},
    dsp::{LoudnessHop, LoudnessMeter, MinuteEstimator},
    view_mailbox::{Publish, ViewSender},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

#[derive(Default, Debug, Clone, PartialEq)]
pub struct View {
    pub activated: bool,
    pub healthy: bool,
    pub slider_revision: u64,
    pub settings: Settings,
    pub can_undo: Vec<String>,
    pub can_undo_sessions: Vec<String>,
    pub foreground_feedback: Option<(u64, u32, String)>,
    pub reasons: BTreeMap<String, String>,
    pub progress: BTreeMap<String, usize>,
    pub calibration_total: BTreeMap<String, usize>,
    pub measurement_session_keys: BTreeMap<String, String>,
    pub sessions: Vec<SessionView>,
    pub audible_sessions: Vec<String>,
    pub game_remeasure_block: BTreeMap<String, &'static str>,
    pub armed: bool,
    pub bypass: bool,
    pub status: String,
    pub save_error: Option<String>,
    pub overlay: Option<OverlayView>,
}
#[derive(Default, Debug, Clone, PartialEq)]
pub struct SessionView {
    pub identity_verified: bool,
    pub reference_lufs: Option<f64>,
    pub session_fixed: bool,
    pub mixer_priority: bool,
    pub session_reason: Option<String>,
    pub key: String,
    pub remeasure_block: Option<&'static str>,
    pub exe_path: String,
    pub name: String,
    pub device: String,
    pub volume: f32,
    pub muted: bool,
    pub auto_muted: bool,
    pub active: bool,
    pub enabled: bool,
    pub mute_when_inactive: bool,
    pub target_lufs: f64,
}
#[derive(Default, Debug, Clone, PartialEq)]
pub struct OverlayView {
    pub pid: u32,
    pub exe_path: String,
    pub name: String,
    pub samples: usize,
    pub total: usize,
    pub target_lufs: f64,
    pub remeasuring: bool,
    pub waiting: Option<&'static str>,
}
#[derive(Clone, Debug)]
pub enum Command {
    SetLanguage(crate::i18n::LanguagePreference),
    SetGlobalTarget(f64, u64),
    SetRemeasureHotkey(String),
    StepInitialSampleCount(bool),
    ToggleTooltips,
    TogglePreferMixerVolume,
    ToggleHideIgnored,
    SetHideIgnored(bool),
    CompleteTutorial,
    CompleteLevelSetup,
    SaveStartupChoice,
    ApplyAll,
    Unlock(String),
    RemoveGame(String),
    TargetFromGame(String),
    AddDir(String),
    RemoveDir(String),
    AddIgnore(String),
    RemoveIgnore(String),
    ToggleAutoDetect,
    SetAudioScope(bool),
    SlideVolume {
        live: bool,
        targets: Vec<(String, String)>,
        volume: f32,
        commit: Option<u64>,
    },
    CancelVolumeSlide(u64),
    RemeasureForeground(u32),
    RemeasureSession(String),
    UndoSession(String),
    SetSessionVolume(String, f32),
    SetSessionMute(String, bool),
    TargetFromSession(String),
    RemeasureAll,
    Shutdown,
    ToggleBypass,
    Remeasure(String),
    Undo(String),
    SetEnabled(String, bool),
    SetMuteWhenInactive(String, bool),
    SetVolume(String, f32),
}

type Foreground = (u32, String, bool);
fn foreground(s: &AudioSession, fg: &Foreground) -> bool {
    !fg.2
        && (s.pid == fg.0
            || (!fg.1.is_empty() && normalize_path(&fg.1) == normalize_path(&s.exe_path)))
}
fn valid(s: &AudioSession) -> bool {
    s.pid > 0
        && s.pid != std::process::id()
        && !s.exe_path.is_empty()
        && s.exe_path.to_ascii_lowercase().ends_with(".exe")
}
pub(crate) fn excluded(cfg: &Settings, path: &str) -> bool {
    let name = path.rsplit('\\').next().unwrap_or("");
    cfg.exclude_exes.iter().any(|ex| {
        let rule = normalize_path(ex);
        rule == name || rule == path
    })
}
struct ExclusionRules(HashSet<String>);
impl ExclusionRules {
    fn new(cfg: &Settings) -> Self {
        Self(
            cfg.exclude_exes
                .iter()
                .map(|rule| normalize_path(rule))
                .collect(),
        )
    }

    fn matches(&self, path: &str) -> bool {
        self.0.contains(path) || self.0.contains(path.rsplit('\\').next().unwrap_or(""))
    }
}

fn controllable(s: &AudioSession) -> bool {
    valid(s) && s.can_control()
}
fn valid_game_dir(normalized: &str) -> bool {
    use std::path::{Component, Path, Prefix};
    let path = Path::new(normalized);
    path.is_absolute()
        && path.file_name().is_some()
        && matches!(path.components().next(), Some(Component::Prefix(prefix)) if match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => true,
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                !server.is_empty() && !share.is_empty()
            }
            _ => false,
        })
}

#[cfg(test)]
fn discovered(cfg: &Settings, path: &str) -> bool {
    discovered_with_launcher(cfg, path, false)
}

fn discovered_with_launcher(cfg: &Settings, path: &str, launcher_match: bool) -> bool {
    let filename = path.rsplit('\\').next().unwrap_or("");
    !excluded(cfg, path)
        && ![
            "launcher",
            "launchhelper",
            "webhelper",
            "webview2",
            "cef_helper",
            "cefsubprocess",
            "anticheat",
            "anti_cheat",
            "crash",
            "unins",
            "setup",
            "updater",
            "redist",
            "dxsetup",
            "vc_redist",
            "obs-nvenc-test",
            "obs-amf-test",
            "obs-qsv-test",
            "get-graphics-offsets",
        ]
        .iter()
        .any(|token| filename.contains(token))
        && (launcher_match
            || cfg.game_dirs.iter().any(|dir| {
                let d = normalize_path(dir);
                let d = d.trim_end_matches('\\');
                valid_game_dir(d) && path.strip_prefix(d).is_some_and(|s| s.starts_with('\\'))
            }))
}
fn remeasure_timeout(sample_count: usize) -> Duration {
    Duration::from_secs(45).max(Duration::from_millis(
        (sample_count as u64).saturating_mul(300),
    ))
}

fn name(s: &AudioSession) -> String {
    if s.display_name.is_empty() {
        s.exe_path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_owned()
    } else {
        s.display_name.clone()
    }
}
trait Mixer {
    fn starting_volume(
        &self,
        key: &str,
        expected: f32,
        value: f32,
        rise_deadline: Option<Instant>,
    ) -> Result<(), VolumeWriteError> {
        crate::audio::check_volume_deadline(rise_deadline)?;
        self.volume(key, expected, value)
    }
    fn confirmed_volume(&self, _key: &str, expected: f32) -> Result<f32, VolumeWriteError> {
        Ok(expected)
    }
    fn volume(&self, key: &str, expected: f32, value: f32) -> Result<(), VolumeWriteError>;
    fn mute(&self, key: &str, value: bool) -> Result<bool, String>;
}
impl Mixer for AudioBackend {
    fn starting_volume(
        &self,
        key: &str,
        expected: f32,
        value: f32,
        rise_deadline: Option<Instant>,
    ) -> Result<(), VolumeWriteError> {
        self.set_starting_volume(key, expected, value, rise_deadline)
    }
    fn confirmed_volume(&self, key: &str, expected: f32) -> Result<f32, VolumeWriteError> {
        AudioBackend::confirmed_volume(self, key, expected)
    }
    fn volume(&self, key: &str, expected: f32, value: f32) -> Result<(), VolumeWriteError> {
        self.set_volume(key, expected, value)
    }
    fn mute(&self, key: &str, value: bool) -> Result<bool, String> {
        self.set_mute(key, value)
    }
}
#[derive(Hash, Eq, PartialEq, Clone)]
struct Stable(String, String, String);
fn stable(s: &AudioSession) -> Option<Stable> {
    controllable(s).then(|| {
        Stable(
            s.device_id.clone(),
            normalize_path(&s.exe_path),
            s.session_id.clone(),
        )
    })
}
#[derive(Default)]
struct Mutes {
    // Core Audio only exposes the current mute bit. Never adopt ownership
    // of a different instance, even if Windows may have carried the bit over.
    owners: HashMap<Stable, HashSet<String>>,
    // A manual unmute suspends only this exact audio session until foreground.
    released: HashSet<(Stable, String)>,
}
impl Mutes {
    fn owns(&self, s: &AudioSession) -> bool {
        stable(s)
            .and_then(|id| self.owners.get(&id))
            .is_some_and(|instances| instances.contains(&s.instance_id))
    }
    fn reconcile(&mut self, sessions: &[AudioSession], complete: &HashSet<String>) {
        let mut seen: HashMap<Stable, Vec<&AudioSession>> = HashMap::new();
        for s in sessions {
            if let Some(id) = stable(s) {
                seen.entry(id).or_default().push(s)
            }
        }
        self.released.retain(|(id, instance)| {
            !complete.contains(&id.0)
                || seen
                    .get(id)
                    .is_some_and(|rows| rows.iter().any(|s| s.instance_id == *instance))
        });
        self.owners.retain(|id, instances| {
            let current = seen.get(id);
            instances.retain(|instance| {
                let mut exact = current
                    .into_iter()
                    .flatten()
                    .filter(|s| s.instance_id == *instance);
                match exact.next() {
                    Some(session) => session.muted && exact.all(|s| s.muted),
                    None => !complete.contains(&id.0),
                }
            });
            !instances.is_empty()
        });
    }
    fn apply(&mut self, m: &impl Mixer, s: &mut AudioSession, want: bool) -> Result<(), String> {
        let Some(id) = stable(s) else { return Ok(()) };
        let exact = (id.clone(), s.instance_id.clone());
        if !want {
            self.released.remove(&exact);
        }
        if want && self.released.contains(&exact) {
            return Ok(());
        }
        if want && !s.muted {
            if m.mute(&s.key, true)? {
                self.owners
                    .entry(id)
                    .or_default()
                    .insert(s.instance_id.clone());
                s.muted = true;
            }
        } else if !want
            && self
                .owners
                .get(&id)
                .is_some_and(|v| v.contains(&s.instance_id))
        {
            m.mute(&s.key, false)?;
            s.muted = false;
            self.owners.get_mut(&id).unwrap().remove(&s.instance_id);
        }
        Ok(())
    }
}
struct InitialJob {
    key: String,
    deadline: Instant,
    total: usize,
    minute: MinuteEstimator,
    last_rise: Option<(Instant, usize)>,
    pending_finish: Option<StartStep>,
    last_settling_drop: Option<Instant>,
    verified_settle_mute_at: Option<Instant>,
}
impl InitialJob {
    fn new(key: String, now: Instant, total: usize) -> Self {
        Self {
            key,
            deadline: now + Duration::from_millis((total as u64 * 300).max(45_000)),
            total,
            minute: MinuteEstimator::new(total),
            last_rise: None,
            pending_finish: None,
            last_settling_drop: None,
            verified_settle_mute_at: None,
        }
    }
    fn pause_settling_for_mute(&mut self, now: Instant, verified_muted: bool) {
        if self.minute.complete() && verified_muted {
            // Count only intervals bounded by two verified observations.
            // An unknown/missing/replaced source cannot extend the deadline.
            if let Some(last) = self.verified_settle_mute_at.replace(now) {
                self.deadline += now.saturating_duration_since(last);
            }
        } else {
            self.verified_settle_mute_at = None;
        }
    }

    fn candidate(&mut self, poll: InitialPoll<'_>) -> Option<StartStep> {
        if let Some(step) = self
            .pending_finish
            .filter(|step| same_mixer_volume(step.volume, poll.current))
        {
            return Some(step);
        }
        if !poll.started {
            // Do not accumulate any evidence until our initial write succeeded
            // (or the floor made it a no-op) and the exact lease is live.
            return Some(StartStep {
                volume: poll.current.min(INITIAL_FACTOR.max(poll.floor)),
                completed: None,
            });
        }
        let audible =
            self.minute.sample_count() + poll.hops.iter().filter(|hop| hop.audible).count();
        let release_allowed = audible >= 20
            && poll.raw_audible
            && self.last_rise.is_none_or(|(at, count)| {
                poll.now.saturating_duration_since(at) >= Duration::from_secs(1)
                    && audible.saturating_sub(count) >= 10
            });
        let was_complete = self.minute.complete();
        let step = initial_step(
            &mut self.minute,
            poll.hops,
            poll.current,
            poll.original,
            poll.target,
            poll.floor,
            (poll.unsettled, release_allowed),
        );
        if !was_complete && self.minute.complete() {
            // The configured audible evidence is frozen now. Even at the
            // 1% floor, 20 paced steps span 4.5 seconds plus polling time.
            self.deadline = poll.now + Duration::from_secs(8);
        }
        let step = step?;
        if self.minute.complete()
            && step.volume < poll.current
            && !same_mixer_volume(step.volume, poll.current)
        {
            if self.last_settling_drop.is_some_and(|at| {
                poll.now.saturating_duration_since(at) < Duration::from_millis(225)
            }) {
                return None;
            }
            self.last_settling_drop = Some(poll.now);
        }
        if step.volume > poll.current {
            self.last_rise = Some((poll.now, self.minute.sample_count()));
        }
        Some(step)
    }
}

struct InitialPoll<'a> {
    now: Instant,
    started: bool,
    hops: &'a [LoudnessHop],
    raw_audible: bool,
    unsettled: f64,
    current: f32,
    original: f32,
    target: f64,
    floor: f32,
}

const CAPTURE_GAIN_SETTLE: Duration = Duration::from_millis(150);
const CAPTURE_GAIN_FRESH: Duration = Duration::from_millis(225);

#[derive(Default)]
struct CaptureGainEpoch {
    scalar: Option<f32>,
    drain_until: Option<Instant>,
    last_accepted: Option<Instant>,
}

impl CaptureGainEpoch {
    // Return (reset the DSP window, post-session scalar if this batch is safe).
    fn capture(
        &mut self,
        gain: f32,
        now: Instant,
        gap: bool,
        received: Option<Instant>,
        batch_duration: Duration,
    ) -> (bool, Option<f32>) {
        let gain = (gain.is_finite() && gain > 0.0 && gain <= 1.0).then_some(gain);
        if gap || self.scalar != gain {
            self.scalar = gain;
            self.drain_until = Some(now + CAPTURE_GAIN_SETTLE);
            self.last_accepted = None;
            return (true, None);
        }
        let Some(received) = received else {
            return (false, None);
        };
        if now.saturating_duration_since(received) > CAPTURE_GAIN_FRESH
            || batch_duration > CAPTURE_GAIN_FRESH
        {
            self.last_accepted = None;
            return (true, None);
        }
        if let Some(until) = self.drain_until {
            // Drop the first whole batch received after the settle boundary:
            // it can include an older frame, even when the last arrival is fresh.
            if received >= until {
                self.drain_until = None;
            }
            return (false, None);
        }
        let reset = self
            .last_accepted
            .is_some_and(|last| received.saturating_duration_since(last) > CAPTURE_GAIN_FRESH);
        self.last_accepted = Some(received);
        (reset, gain)
    }
}

fn capture_source_lufs(level: f64, gain: f32) -> f64 {
    level - 20. * f64::from(gain).log10()
}

struct Stream {
    key: String,
    pid: u32,
    cap: Capture,
    pcm: Vec<f32>,
    meter: LoudnessMeter,
    gain_epoch: CaptureGainEpoch,
    source_unsettled: f64,
    source_window_ready: bool,
    initial_hops: Vec<LoudnessHop>,
    captured_at: Option<Instant>,
}
impl Stream {
    fn new(s: &AudioSession) -> Result<Option<Self>, String> {
        let Some(cap) = Capture::new(s.pid)? else {
            return Ok(None);
        };
        let meter = LoudnessMeter::new(cap.sample_rate(), cap.channels(), cap.channel_mask())?;
        Ok(Some(Self {
            key: s.key.clone(),
            pid: s.pid,
            cap,
            pcm: Vec::new(),
            meter,
            gain_epoch: CaptureGainEpoch::default(),
            source_unsettled: f64::NEG_INFINITY,
            source_window_ready: false,
            initial_hops: Vec::new(),
            captured_at: None,
        }))
    }
    fn levels(&mut self, gain: f32) -> Result<(), String> {
        self.captured_at = None;
        self.source_unsettled = f64::NEG_INFINITY;
        self.initial_hops.clear();
        let received = self.cap.read_into(&mut self.pcm)?;
        let gap = self.cap.take_gap();
        let channels = self.cap.channels().max(1) as usize;
        let batch_duration = Duration::from_secs_f64(
            (self.pcm.len() / channels) as f64 / f64::from(self.cap.sample_rate()),
        );
        let (reset, stable_gain) =
            self.gain_epoch
                .capture(gain, Instant::now(), gap, received, batch_duration);
        if reset {
            self.source_window_ready = false;
            self.meter = LoudnessMeter::new(
                self.cap.sample_rate(),
                self.cap.channels(),
                self.cap.channel_mask(),
            )?;
        }
        let Some(stable_gain) = stable_gain else {
            return Ok(());
        };
        self.initial_hops = self.meter.feed_hops(&self.pcm);
        self.source_window_ready |= self
            .initial_hops
            .iter()
            .any(|hop| hop.momentary_lufs.is_some());
        // Process loopback is affected by session gain. Keep the actual raw
        // audio/silence test, but estimate loudness at unity session gain so
        // the same attenuation is not applied a second time.
        for hop in &mut self.initial_hops {
            hop.momentary_lufs = hop
                .momentary_lufs
                .map(|v| capture_source_lufs(v, stable_gain));
        }
        self.source_unsettled = capture_source_lufs(self.meter.unsettled_lufs(), stable_gain);
        self.captured_at = received;
        Ok(())
    }
}

type KnownSession = (String, Instant, String, u32, bool);

struct ScopedCandidate {
    session_only: bool,
    path: String,
    pid: u32,
    volume: f32,
    expected: f32,
    lufs: f64,
    hotkey: bool,
    deadline: Instant,
    reported: bool,
}

const GAME_CAPTURE_SLICE: Duration = Duration::from_secs(6);

struct GameCaptureChoice {
    key: String,
    last_progress: Instant,
}

impl GameCaptureChoice {
    // Candidates are sorted by exact session key. Keep a viable selection
    // through enumeration reordering and through gaps after audible progress.
    fn select(&mut self, candidates: &[&str], now: Instant) -> bool {
        let next = match candidates.binary_search(&self.key.as_str()) {
            Ok(index)
                if candidates.len() > 1
                    && now.duration_since(self.last_progress) >= GAME_CAPTURE_SLICE =>
            {
                candidates[(index + 1) % candidates.len()]
            }
            Ok(_) => return false,
            Err(_) => candidates[0],
        };
        self.key = next.into();
        self.last_progress = now;
        true
    }
}

#[derive(Default)]
struct AudibleRecency {
    order: Vec<String>,
    audible: HashSet<String>,
}

impl AudibleRecency {
    fn observe(&mut self, sessions: &[AudioSession]) {
        let mut live = HashSet::new();
        let mut audible = HashSet::new();
        for s in sessions.iter().filter(|s| controllable(s)) {
            live.insert(s.key.as_str());
            if s.audible && s.active && !s.muted && s.volume > 0. {
                audible.insert(s.key.clone());
            }
        }
        self.order.retain(|key| live.contains(key.as_str()));
        let known: HashSet<_> = self.order.iter().cloned().collect();
        self.order.extend(
            sessions
                .iter()
                .filter(|s| audible.contains(&s.key) && !known.contains(&s.key))
                .map(|s| s.key.clone()),
        );
        // 同じ列挙周期内で鳴り続けるセッションの順序を保ち、新たに鳴ったものを優先する。
        self.order.sort_by_key(
            |key| match (audible.contains(key), self.audible.contains(key)) {
                (true, false) => 0,
                (true, true) => 1,
                (false, _) => 2,
            },
        );
        self.audible = audible;
    }
}

#[derive(Default)]
struct Controller {
    audible_recency: AudibleRecency,
    launchers: config::LauncherInventory,
    last_touch: HashMap<String, Instant>,
    slider_revision: u64,
    // セッションごとにパス、ドラッグ前の値、最後の要求値を保持する。
    volume_preview: HashMap<String, (String, f32, f32)>,
    reasons: BTreeMap<String, String>,
    forgotten: HashSet<String>,
    cfg: Settings,
    armed: bool,
    mutes: Mutes,
    // A temporary change may only be reverted while the exact mixer value is still ours.
    temporary: HashMap<String, (f32, f32, f32)>,
    applied: HashMap<String, f32>,
    managed_session_seen: HashSet<String>,
    // The preference is evaluated only on first observation of each exact session.
    mixer_priority: HashMap<String, bool>,
    first_write_conflicts: HashMap<String, f32>,
    // A confirmation scan cannot erase narrower evidence for an exact instance.
    external_session_only: HashMap<String, String>,
    allowed_raise: HashMap<String, (f32, bool)>,
    streams: HashMap<String, Stream>,
    retry: HashMap<String, Instant>,
    baseline: HashMap<String, f32>,
    guard: HashMap<String, (String, f32)>,
    // Exact key whose guard is a startup trim, not an ordinary overload guard.
    starting: HashMap<String, String>,
    initial_jobs: HashMap<String, InitialJob>,
    manual_jobs: HashMap<String, InitialJob>,
    manual_totals: HashMap<String, usize>,
    manual_restore: HashSet<String>,
    manual_game_skip: HashSet<String>,
    manual_game_apply: HashSet<String>,
    initial_suppressed: HashSet<String>,
    remeasure: HashSet<String>,
    undo: HashMap<String, HashMap<String, (f32, f32)>>,
    undo_pending: HashSet<String>,
    undo_retry: HashMap<String, HashSet<String>>,
    pending_undo: HashMap<String, String>,
    session_loudness: HashMap<String, f64>,
    pending_hotkey: HashSet<String>,
    remeasure_queue: remeasure_queue::Queue,
    pending_volume_feedback: HashMap<String, ScopedCandidate>,
    foreground_feedback: Option<(u64, u32, String)>,
    foreground_feedback_serial: u64,
    completion_feedback_path: Option<String>,
    scoped_remeasure: HashMap<String, (u32, String, bool)>,
    session_override: HashMap<String, f32>,
    session_devices: HashMap<String, KnownSession>,
    active_endpoint_catalog: Option<HashSet<String>>,
    reference_inventory_complete: bool,
    capture_uncertainty: HashSet<Option<u32>>,
    remeasure_deadlines: HashMap<String, Instant>,
    game_capture_choice: HashMap<String, GameCaptureChoice>,
    dirty: bool,
    status: String,
    save_error: Option<String>,
}
pub(crate) fn local_timestamp() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(time: *mut SYSTEMTIME);
    }
    let mut t = SYSTEMTIME::default();
    // SAFETY: GetLocalTime writes to one valid caller-owned SYSTEMTIME and retains no pointer.
    unsafe { GetLocalTime(&mut t) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}
/// Manual remeasurement is an explicit request to replace the previous result.
/// Automatic increases, when enabled, are limited to 3 dB per decision.

#[derive(Clone, Copy)]
enum RemeasureBlock {
    Zero,
    Unavailable,
    Paused,
    MultipleOutputs,
    IncompleteInventory,
}

impl RemeasureBlock {
    fn message(self) -> &'static str {
        match self {
            Self::Zero => "再計測するには、ゲーム音量を0%より上げてください",
            Self::Unavailable => "再計測できる対象ゲームの音声がありません",
            Self::Paused => "再計測できません（自動制御が停止中）",
            Self::IncompleteInventory => {
                "再生先の状態を確認できません。少し待ってやり直してください"
            }
            Self::MultipleOutputs => {
                "複数の再生先で音が出ています。再計測する再生先だけ残してください"
            }
        }
    }
}

#[cfg(test)]
fn decision_volume(original: f32, calculated: f32, manual: bool) -> f32 {
    if manual {
        calculated
    } else {
        original.min(calculated)
    }
}

#[cfg(test)]
const START_CAP: f32 = 0.25;
const INITIAL_FACTOR: f32 = 0.707_945_76; // -3 dB

fn new_game_trim(g: &GameSettings, volume: f32) -> bool {
    g.enabled
        && g.manual_volume.is_none()
        && g.fixed_volume.is_none()
        && g.measured_lufs.is_none()
        && volume > 0.
}

#[derive(Debug, Clone, Copy)]
struct StartStep {
    volume: f32,
    completed: Option<f64>,
}

fn initial_step(
    estimator: &mut MinuteEstimator,
    hops: &[LoudnessHop],
    current: f32,
    original: f32,
    target: f64,
    floor: f32,
    (unsettled, release_allowed): (f64, bool),
) -> Option<StartStep> {
    for &hop in hops {
        estimator.push(hop);
    }
    let reference = estimator.reference_lufs()?;
    let final_goal = original.min(crate::dsp::gain_for_target(reference, target, floor));
    let safe = crate::dsp::gain_for_target(unsettled, target, floor);
    let last_audible = hops.last().is_some_and(|hop| hop.audible);
    if estimator.complete() {
        // Use only the frozen evidence for final attenuation. If the latest
        // audio doesn't make a release safe, confirm and keep today's value.
        let volume = if final_goal <= current {
            final_goal.max(current * 0.794_328_2) // at most -2 dB per settling step
        } else {
            let release = final_goal.min(current * 1.059_253_7);
            if last_audible && release_allowed && release <= safe {
                release
            } else {
                current
            }
        };
        return Some(StartStep {
            volume,
            completed: (final_goal >= current || same_mixer_volume(volume, final_goal))
                .then_some(reference),
        });
    }
    if !last_audible {
        return None;
    }
    let goal = final_goal.min(safe);
    if goal > current && !release_allowed && !same_mixer_volume(goal, current) {
        return None;
    }
    let ratio = if goal < current {
        0.794_328_2
    } else {
        1.059_253_7 // +0.5 dB
    };
    let next = if goal < current {
        goal.max(current * ratio)
    } else {
        goal.min(current * ratio)
    };
    (!same_mixer_volume(next, current)).then_some(StartStep {
        volume: next,
        completed: None,
    })
}

impl Controller {
    fn observe_save_result(&mut self, result: Option<Result<(), String>>) -> bool {
        let Some(result) = result else {
            return false;
        };
        let next = result.err();
        self.dirty |= next.is_some();
        if self.save_error == next {
            return false;
        }
        self.save_error = next;
        true
    }

    // A rejected first write has an observation baseline, not a successful
    // write. Keep those separate so Undo/restoration never claims ownership.
    fn prefers_mixer_volume(&self, key: &str) -> bool {
        self.cfg.prefer_existing_mixer_volume && self.mixer_priority.get(key) == Some(&true)
    }

    fn remember_mixer_baseline(&mut self, s: &AudioSession) {
        self.mixer_priority.entry(s.key.clone()).or_insert_with(|| {
            self.cfg.prefer_existing_mixer_volume && !same_mixer_volume(s.volume, 1.)
        });
    }

    fn observed_external_volume(&self, s: &AudioSession) -> bool {
        self.applied
            .get(&s.key)
            .or_else(|| self.first_write_conflicts.get(&s.key))
            .is_some_and(|v| !same_mixer_volume(*v, s.volume))
    }

    fn has_owned_effects(&self) -> bool {
        !self.temporary.is_empty() || self.mutes.owners.values().any(|owners| !owners.is_empty())
    }

    fn clear_measurement(&mut self, path: &str) {
        self.guard.remove(path);
        self.initial_jobs.remove(path);
        self.clear_measurement_job(path);
    }

    fn guard_owner(&self, path: &str) -> Option<&String> {
        self.starting.get(path)
    }

    fn has_owned_guard(&self, path: &str, key: Option<&str>) -> bool {
        self.guard_owner(path).is_some_and(|starting| {
            key.is_none_or(|key| key == starting)
                && self
                    .guard
                    .get(path)
                    .is_some_and(|(owner, _)| owner == starting)
        })
    }

    fn clear_request(&mut self, path: &str) {
        let scoped = self
            .scoped_remeasure
            .get(path)
            .map(|(_, key, _)| key.as_str());
        if !self.has_owned_guard(path, None)
            && self
                .guard
                .get(path)
                .is_some_and(|(owner, _)| scoped.is_none_or(|key| key == owner))
        {
            self.guard.remove(path);
        }
        self.clear_measurement_job(path);
    }

    fn clear_measurement_job(&mut self, path: &str) {
        self.manual_totals.remove(path);
        if let Some(job) = self.manual_jobs.remove(path) {
            if self.temporary.contains_key(&job.key) {
                self.manual_restore.insert(job.key.clone());
            }
            if self.guard.get(path).is_some_and(|(key, _)| *key == job.key) {
                self.guard.remove(path);
                self.starting.remove(path);
            }
        }
        self.pending_volume_feedback
            .retain(|_, candidate| candidate.path != path);
        self.streams.remove(path);
        self.baseline.remove(path);
        self.remeasure_deadlines.remove(path);
        self.game_capture_choice.remove(path);
        self.remeasure.remove(path);
        self.scoped_remeasure.remove(path);
        self.pending_hotkey.remove(path);
        self.retry.remove(path);
    }
    fn invalidate_session_measurement(&mut self, path: &str, key: &str) {
        let owns_guard = self.guard.get(path).is_some_and(|(owner, _)| owner == key);
        let owns_job = if let Some((_, owner, _)) = self.scoped_remeasure.get(path) {
            owner == key
        } else if self
            .pending_volume_feedback
            .values()
            .any(|candidate| candidate.path == path)
        {
            self.pending_volume_feedback
                .get(key)
                .is_some_and(|candidate| candidate.path == path)
        } else if self.remeasure.contains(path) {
            // Starting a game-wide request clears pending exact results.
            // It writes every sibling, regardless of the capture source.
            true
        } else if let Some(stream) = self.streams.get(path) {
            stream.key == key
        } else if let Some(choice) = self.game_capture_choice.get(path) {
            choice.key == key
        } else {
            !self.guard.contains_key(path) || owns_guard
        };
        if self.manual_jobs.get(path).is_some_and(|job| job.key == key) {
            self.clear_measurement_job(path);
        }
        if self
            .initial_jobs
            .get(path)
            .is_some_and(|job| job.key == key)
        {
            self.initial_jobs.remove(path);
        }
        if owns_guard {
            self.guard.remove(path);
        }
        if owns_job {
            self.clear_measurement_job(path);
        }
    }

    fn relinquish_undo(&mut self, path: &str) {
        self.undo.remove(path);
        self.undo_pending.remove(path);
        self.undo_retry.remove(path);
        self.pending_undo.retain(|_, undo_path| undo_path != path);
    }

    fn stop_managing_game(&mut self, path: &str) {
        self.clear_measurement(path);
        self.volume_preview.retain(|_, (p, ..)| p != path);
        self.remeasure_queue.retain(|request| request.path != path);
        self.relinquish_undo(path);
    }

    fn relinquish_raise_for_game(&mut self, path: &str, ss: &[AudioSession]) {
        self.allowed_raise.retain(|key, _| {
            self.session_devices
                .get(key)
                .is_none_or(|(_, _, exe, ..)| exe != path)
                && !ss
                    .iter()
                    .any(|s| s.key == *key && normalize_path(&s.exe_path) == path)
        });
    }

    fn forget(&mut self, path: &str) {
        self.cfg.games.remove(path);
        self.stop_managing_game(path);
        for (key, (_, _, exe, ..)) in &self.session_devices {
            if exe == path {
                self.session_override.remove(key);
                self.allowed_raise.remove(key);
                self.pending_undo.remove(key);
                self.pending_volume_feedback.remove(key);
                self.session_loudness.remove(key);
            }
        }
        self.last_touch.remove(path);
        self.reasons.remove(path);
        // Don't let directory discovery immediately recreate a deleted running row.
        self.forgotten.insert(path.to_string());
        self.dirty = true;
    }

    fn recalculate(&mut self, path: &str, unlock: bool) {
        let Some(g) = self.cfg.games.get_mut(path) else {
            return;
        };
        if g.manual_volume.is_some() && !unlock {
            return;
        }
        let old = g.manual_volume.take().or(g.fixed_volume);
        let measured = g.measured_lufs;
        if let Some(level) = measured {
            let v = crate::dsp::gain_for_target(
                level,
                g.target_lufs.unwrap_or(self.cfg.target_lufs),
                self.cfg.min_volume,
            );
            if old.is_some_and(|before| (before - v).abs() > 0.0001) {
                self.undo_pending.insert(path.into());
                self.reasons
                    .insert(path.into(), "目標音量に合わせて調整".into());
            }
            g.fixed_volume = Some(v);
        } else {
            g.fixed_volume = None;
        }
        if self.has_owned_guard(path, None) {
            self.clear_measurement_job(path);
        } else {
            self.clear_measurement(path);
        }
        if unlock {
            self.remeasure_queue.retain(|request| request.path != path);
            // An earlier Undo must not re-pin a session after explicit unlock.
            self.pending_undo.retain(|_, undo_path| undo_path != path);
        }
        self.dirty = true;
    }
    fn global_target(&mut self, v: f64, unlock: bool, ss: &[AudioSession]) {
        if !v.is_finite() {
            return;
        }
        let target = v.clamp(-60., -1.);
        if !unlock && (target - self.cfg.target_lufs).abs() < f64::EPSILON {
            return;
        }
        let effective_changed = (target - self.cfg.target_lufs).abs() >= f64::EPSILON;
        self.cfg.target_lufs = target;
        let rules = ExclusionRules::new(&self.cfg);
        if unlock {
            self.allowed_raise.retain(|key, _| {
                self.session_devices
                    .get(key)
                    .is_none_or(|(_, _, path, ..)| {
                        rules.matches(path) || !self.cfg.games.contains_key(path)
                    })
            });
        } else {
            // A manual remeasurement uses the game's effective target.
            // Preserve it only when this exact session is still verified and
            // its individual target is unaffected by the global change.
            self.allowed_raise.retain(|key, (_, manual)| {
                *manual
                    && self.reference_inventory_complete
                    && self
                        .session_devices
                        .get(key)
                        .is_some_and(|(device, _, path, pid, _)| {
                            self.cfg.games.get(path).is_some_and(|game| {
                                game.enabled && game.target_lufs.is_some() && !rules.matches(path)
                            }) && ss.iter().any(|s| {
                                s.key == *key
                                    && s.pid == *pid
                                    && s.device_id == *device
                                    && controllable(s)
                                    && normalize_path(&s.exe_path) == *path
                            })
                        })
            });
        }
        let paths: Vec<_> = self.cfg.games.keys().cloned().collect();
        for path in paths {
            if rules.matches(&path)
                || (!self.cfg.apply_to_all_audio_apps && self.cfg.games[&path].scope_only())
                || (!unlock && self.cfg.games[&path].target_lufs.is_some())
            {
                continue;
            }
            if effective_changed && self.cfg.games[&path].target_lufs.is_none() {
                let pid = self.hotkey_measurement_pid(&path, None);
                // A pinned game skips recalculation. Cancel its old-target work
                // regardless of origin, including results awaiting a mixer write.
                // Queued requests have not yet captured a target.
                if self.remeasure.contains(&path)
                    || self
                        .pending_volume_feedback
                        .values()
                        .any(|c| c.path == path)
                {
                    self.clear_request(&path);
                    let message = "再計測を中止しました（目標音量が変更されました）";
                    self.reasons.insert(path.clone(), message.into());
                    if let Some(pid) = pid {
                        self.feedback(pid, message);
                    } else {
                        self.status = message.into();
                    }
                }
            }
            self.recalculate(&path, unlock);
        }
        self.dirty = true;
    }
    fn set_reference_target(&mut self, level: f64, base: f32, ss: &[AudioSession]) {
        if base <= 0. {
            self.status = "基準にするには、ゲーム音量を0%より上げてください".into();
            return;
        }
        let target = level + 20. * f64::from(base).log10();
        self.global_target((target * 10.).round() / 10., false, ss);
    }

    fn add_dir(&mut self, dir: &str) {
        let d = normalize_path(dir);
        if !valid_game_dir(&d) {
            self.status =
                "ドライブや共有のルートではなく、ゲーム用のフォルダーを指定してください".into();
        } else if !self.cfg.game_dirs.iter().any(|s| normalize_path(s) == d) {
            self.cfg.game_dirs.push(dir.trim_ascii().into());
            self.dirty = true;
        }
    }
    // Explicit preference edits write only the Rust configuration. In preview mode
    // changing a preference still cannot opt the process into mixer control.
    fn preference(&mut self, c: &Command, ss: &[AudioSession]) -> bool {
        match c {
            Command::SetGlobalTarget(v, revision) => {
                self.global_target(*v, false, ss);
                self.slider_revision = *revision;
                return true;
            }
            Command::StepInitialSampleCount(increase) => {
                let next =
                    config::step_initial_sample_count(self.cfg.initial_sample_count, *increase);
                if next == self.cfg.initial_sample_count {
                    return true;
                }
                self.cfg.initial_sample_count = next;
            }
            Command::SetRemeasureHotkey(measure) => {
                self.cfg.remeasure_hotkey = measure.trim().into();
            }
            Command::SetLanguage(pref) => self.cfg.language = *pref,
            Command::ToggleTooltips => self.cfg.show_tooltips = !self.cfg.show_tooltips,
            Command::TogglePreferMixerVolume => {
                self.cfg.prefer_existing_mixer_volume = !self.cfg.prefer_existing_mixer_volume;
                if !self.cfg.prefer_existing_mixer_volume {
                    self.mixer_priority
                        .values_mut()
                        .for_each(|value| *value = false);
                }
            }
            Command::ToggleHideIgnored => self.cfg.hide_ignored = !self.cfg.hide_ignored,
            Command::SetHideIgnored(v) => self.cfg.hide_ignored = *v,
            Command::CompleteTutorial => self.cfg.tutorial_completed = true,
            Command::CompleteLevelSetup => self.cfg.level_setup_completed = true,
            Command::SaveStartupChoice => {}
            Command::SetAudioScope(all) => {
                self.cfg.apply_to_all_audio_apps = *all;
                self.cfg.all_audio_apps_prompted = true;
                let scoped: Vec<_> = self
                    .cfg
                    .games
                    .iter()
                    .filter(|(_, g)| g.scope_only())
                    .map(|(path, _)| path.clone())
                    .collect();
                for path in scoped {
                    let detected = self.detected_game(&path);
                    let game = self.cfg.games.get_mut(&path).unwrap();
                    if detected {
                        game.set_scope_only(false);
                    }
                    game.enabled = detected || *all;
                    if !game.enabled {
                        self.stop_managing_game(&path);
                        self.relinquish_raise_for_game(&path, ss);
                    }
                }
                for session in ss {
                    self.discover_session(session);
                }
            }
            Command::ToggleAutoDetect => {
                self.cfg.auto_detect_dirs = !self.cfg.auto_detect_dirs;
                // Do not classify new games from an older launcher inventory while rescanning.
                self.launchers = Default::default();
            }
            Command::AddDir(dir) => self.add_dir(dir),
            Command::RemoveDir(dir) => {
                let d = normalize_path(dir);
                self.cfg.game_dirs.retain(|s| normalize_path(s) != d);
            }
            Command::AddIgnore(value) | Command::RemoveIgnore(value) => {
                let path = normalize_path(value);
                let file = path.rsplit('\\').next().unwrap_or_default();
                if matches!(c, Command::AddIgnore(_)) {
                    if file.len() <= 4 || !file.ends_with(".exe") {
                        return true;
                    }
                    let paths: Vec<_> = self
                        .cfg
                        .games
                        .keys()
                        .filter(|p| p.rsplit('\\').next() == Some(file) && !excluded(&self.cfg, p))
                        .cloned()
                        .collect();
                    self.cfg.exclude_exes.retain(|s| normalize_path(s) != file);
                    self.cfg.exclude_exes.push(file.into());
                    self.cfg.exclude_exes.sort();
                    for path in paths {
                        self.stop_managing_game(&path);
                        self.relinquish_raise_for_game(&path, ss);
                    }
                } else {
                    self.cfg.exclude_exes.retain(|s| s != value);
                }
            }
            _ => return false,
        }
        self.dirty = true;
        true
    }
    fn feedback(&mut self, pid: u32, message: impl Into<String>) {
        let message = message.into();
        self.status = message.clone();
        self.foreground_feedback_serial = self.foreground_feedback_serial.wrapping_add(1);
        self.foreground_feedback = Some((self.foreground_feedback_serial, pid, message));
        self.completion_feedback_path = None;
    }

    fn clear_previous_completion(&mut self, path: &str) {
        if self.completion_feedback_path.as_deref() == Some(path) {
            self.foreground_feedback = None;
            self.completion_feedback_path = None;
        }
    }

    fn hotkey_measurement_pid(&self, path: &str, key: Option<&str>) -> Option<u32> {
        if let Some((pid, owner, _)) = self.scoped_remeasure.get(path)
            && key.is_none_or(|key| owner == key)
            && self.pending_hotkey.contains(path)
        {
            return Some(*pid);
        }
        self.pending_volume_feedback
            .iter()
            .find_map(|(owner, candidate)| {
                (candidate.path == path && candidate.hotkey && key.is_none_or(|key| owner == key))
                    .then_some(candidate.pid)
            })
    }

    fn result_feedback(&mut self, pid: u32, hotkey: bool, message: impl Into<String>) {
        if hotkey {
            self.feedback(pid, message);
        } else {
            self.status = message.into();
        }
    }

    fn endpoint_may_be_active(&self, device: &str) -> bool {
        self.active_endpoint_catalog
            .as_ref()
            .is_none_or(|ids| ids.contains(device))
    }

    fn has_same_game_sibling(&self, path: &str, key: &str, live: &[AudioSession]) -> bool {
        live.iter()
            .any(|other| other.key != key && normalize_path(&other.exe_path) == path)
            || self
                .session_devices
                .iter()
                .any(|(other, (device, _, exe, ..))| {
                    other != key && exe == path && self.endpoint_may_be_active(device)
                })
    }

    fn session_only_scope(
        &self,
        path: &str,
        key: &str,
        live: &[AudioSession],
        complete_inventory: bool,
    ) -> bool {
        !complete_inventory || self.has_same_game_sibling(path, key, live)
    }

    fn session_reference_lufs(&self, path: &str, key: &str, ss: &[AudioSession]) -> Option<f64> {
        self.session_loudness.get(key).copied().or_else(|| {
            let measured = self.cfg.games.get(path)?.measured_lufs?;
            (!self.session_only_scope(path, key, ss, self.reference_inventory_complete))
                .then_some(measured)
        })
    }

    fn uncertain_capture(&self, pid: u32) -> bool {
        self.capture_uncertainty.contains(&None) || self.capture_uncertainty.contains(&Some(pid))
    }

    fn has_other_active_output(&self, s: &AudioSession, ss: &[AudioSession]) -> bool {
        ss.iter()
            .any(|other| other.pid == s.pid && other.active && other.key != s.key)
            || self
                .session_devices
                .iter()
                .any(|(key, (device, _, _, pid, active))| {
                    *active
                        && self.endpoint_may_be_active(device)
                        && *pid == s.pid
                        && *key != s.key
                        && !ss.iter().any(|other| other.key == *key)
                })
    }

    fn session_remeasure_block(
        &self,
        s: &AudioSession,
        ss: &[AudioSession],
    ) -> Option<RemeasureBlock> {
        let path = normalize_path(&s.exe_path);
        self.session_remeasure_block_for(s, ss, &path, || excluded(&self.cfg, &path))
    }

    fn session_remeasure_block_for(
        &self,
        s: &AudioSession,
        ss: &[AudioSession],
        path: &str,
        is_excluded: impl FnOnce() -> bool,
    ) -> Option<RemeasureBlock> {
        if !self.armed || self.cfg.bypass || !self.cfg.level_setup_completed {
            Some(RemeasureBlock::Paused)
        } else if !controllable(s)
            || !s.active
            || is_excluded()
            || !self.cfg.games.get(path).is_some_and(|g| g.enabled)
        {
            Some(RemeasureBlock::Unavailable)
        } else if s.volume <= 0. {
            Some(RemeasureBlock::Zero)
        } else if self.uncertain_capture(s.pid) {
            Some(RemeasureBlock::IncompleteInventory)
        } else if self.has_other_active_output(s, ss) {
            Some(RemeasureBlock::MultipleOutputs)
        } else {
            None
        }
    }

    fn game_remeasure_block(&self, path: &str, ss: &[AudioSession]) -> Option<RemeasureBlock> {
        let mut reason = RemeasureBlock::Unavailable;
        for s in ss
            .iter()
            .filter(|s| controllable(s) && s.active && normalize_path(&s.exe_path) == path)
        {
            match self.session_remeasure_block(s, ss) {
                None => return None,
                Some(block) if !matches!(block, RemeasureBlock::Zero) => reason = block,
                Some(block) if matches!(reason, RemeasureBlock::Unavailable) => reason = block,
                _ => {}
            }
        }
        Some(reason)
    }

    fn begin_session_measurement(
        &mut self,
        s: &AudioSession,
        ss: &[AudioSession],
        hotkey: bool,
        queued_scope: Option<bool>,
    ) {
        let path = normalize_path(&s.exe_path);
        let failure = self.session_remeasure_block(s, ss);
        if let Some(message) = failure.map(RemeasureBlock::message) {
            if hotkey {
                self.feedback(s.pid, message);
            } else {
                self.status = message.into();
            }
            return;
        }
        if self
            .scoped_remeasure
            .get(&path)
            .is_some_and(|(_, key, _)| *key == s.key)
        {
            if hotkey {
                self.pending_hotkey.insert(path);
                self.feedback(s.pid, "この再生セッションは再計測中です");
            } else {
                self.status = "この再生セッションは再計測中です".into();
            }
            return;
        }
        let busy = self.remeasure.contains(&path)
            || self.pending_volume_feedback.keys().any(|key| {
                key == &s.key
                    || self
                        .session_devices
                        .get(key)
                        .is_some_and(|(_, _, exe, ..)| *exe == path)
            });
        let session_only = queued_scope.unwrap_or(false)
            || self.session_only_scope(&path, &s.key, ss, self.reference_inventory_complete);
        if busy || (queued_scope.is_none() && self.remeasure_queue.has_path(&path)) {
            let result = self.remeasure_queue.push(remeasure_queue::Request {
                path,
                pid: s.pid,
                key: s.key.clone(),
                hotkey,
                session_only,
            });
            let message = match result {
                remeasure_queue::PushResult::Queued => {
                    "再計測を予約しました。実行中の計測が終わり次第開始します"
                }
                remeasure_queue::PushResult::Duplicate => {
                    "この再生セッションは再計測を予約済みです"
                }
                remeasure_queue::PushResult::Full => {
                    "再計測の予約がいっぱいです。完了後にやり直してください"
                }
            };
            if hotkey {
                self.feedback(s.pid, message);
            } else {
                self.status = message.into();
            }
            return;
        }
        if !self.has_owned_guard(&path, Some(&s.key))
            && self.guard.get(&path).is_some_and(|(key, _)| *key == s.key)
        {
            self.guard.remove(&path);
        }
        self.clear_measurement_job(&path);
        self.clear_previous_completion(&path);
        self.remeasure.insert(path.clone());
        self.scoped_remeasure
            .insert(path.clone(), (s.pid, s.key.clone(), session_only));
        self.manual_totals
            .insert(path.clone(), self.cfg.initial_sample_count);
        self.remeasure_deadlines.insert(
            path.clone(),
            Instant::now() + remeasure_timeout(self.cfg.initial_sample_count),
        );
        if hotkey {
            self.pending_hotkey.insert(path);
        }
    }

    fn start_ready_measurements(&mut self, ss: &[AudioSession]) {
        if self.cfg.bypass {
            return;
        }
        let mut ended = Vec::new();
        self.remeasure_queue.retain(|request| {
            let keep = ss
                .iter()
                .any(|s| s.key == request.key && s.pid == request.pid)
                || self.session_devices.get(&request.key).is_some_and(
                    |(device, seen, _, pid, _)| {
                        *pid == request.pid
                            && seen.elapsed() < Duration::from_secs(5)
                            && self
                                .active_endpoint_catalog
                                .as_ref()
                                .is_none_or(|ids| ids.contains(device))
                    },
                );
            if !keep {
                ended.push((request.pid, request.hotkey));
            }
            keep
        });
        for (pid, hotkey) in ended {
            self.result_feedback(
                pid,
                hotkey,
                "予約した再計測を中止しました（音声セッションを確認できません）",
            );
        }
        // Check only each path's first waiting request, without blocking unrelated games.
        loop {
            let mut checked = HashSet::new();
            let next = self.remeasure_queue.take_ready(|request| {
                checked.insert(request.path.clone())
                    && !self.remeasure.contains(&request.path)
                    && !self.pending_undo.contains_key(&request.key)
                    && !self.pending_volume_feedback.keys().any(|key| {
                        key == &request.key
                            || self
                                .session_devices
                                .get(key)
                                .is_some_and(|(_, _, path, ..)| *path == request.path)
                    })
                    && ss
                        .iter()
                        .any(|s| s.key == request.key && s.pid == request.pid)
            });
            let Some(request) = next else {
                break;
            };
            if let Some(s) = ss
                .iter()
                .find(|s| s.key == request.key && s.pid == request.pid)
            {
                self.begin_session_measurement(s, ss, request.hotkey, Some(request.session_only));
            }
        }
    }

    fn undo_baseline(&self, s: &AudioSession, path: &str) -> Option<f32> {
        let &(before, after) = self.undo.get(path)?.get(&s.key)?;
        let owned = self
            .applied
            .get(&s.key)
            .is_some_and(|last| same_mixer_volume(*last, s.volume));
        let base = self
            .temporary
            .get(&s.key)
            .filter(|(last, _, _)| same_mixer_volume(*last, s.volume))
            .map_or(s.volume, |(_, _, adjusted)| *adjusted);
        (controllable(s)
            && owned
            && !same_mixer_volume(before, after)
            && same_mixer_volume(base, after))
        .then_some(before)
    }

    fn can_cancel_manual_trial(&self, s: &AudioSession, path: &str) -> bool {
        controllable(s)
            && self
                .manual_jobs
                .get(path)
                .is_some_and(|job| job.key == s.key)
    }

    fn can_cancel_unadjusted_initial(&self, s: &AudioSession, path: &str) -> bool {
        controllable(s)
            && self
                .initial_jobs
                .get(path)
                .is_some_and(|job| job.key == s.key)
            && !self.temporary.contains_key(&s.key)
            && !self.remeasure.contains(path)
            && !self
                .pending_volume_feedback
                .values()
                .any(|candidate| candidate.path == path)
    }

    fn initial_total(&self, path: &str, key: &str) -> usize {
        self.initial_jobs
            .get(path)
            .filter(|job| job.key == key)
            .map_or(self.cfg.initial_sample_count, |job| job.total)
    }

    fn session_undo(&mut self, s: &AudioSession, path: &str) -> bool {
        if self.undo_baseline(s, path).is_none() {
            return false;
        }
        self.pending_volume_feedback.remove(&s.key);
        self.pending_undo.insert(s.key.clone(), path.into());
        true
    }

    // An explicit mixer operation can release an auto-mute lease, but never changes settings.
    fn manual_session_mute(
        &mut self,
        mixer: &impl Mixer,
        ss: &mut [AudioSession],
        fg: &Foreground,
        key: &str,
        target: bool,
    ) {
        if !self.armed || self.cfg.bypass || !self.cfg.level_setup_completed {
            self.status = "現在はミュートを変更できません".into();
            return;
        }
        let mut rows = ss.iter_mut().filter(|s| s.key == key);
        let Some(s) = rows
            .next()
            .filter(|s| controllable(s) && rows.next().is_none())
        else {
            self.status = "再生セッションを確認できません。選び直してください".into();
            return;
        };
        let path = normalize_path(&s.exe_path);
        let temporarily_release = !target
            && !excluded(&self.cfg, &path)
            && self
                .cfg
                .games
                .get(&path)
                .is_some_and(|g| g.enabled && g.mute_when_inactive)
            && (fg.0 == 0 || !foreground(s, fg));
        // The UI requested the opposite of its snapshot. GetMute inside mute()
        // checks again at write time; a no-op must never turn into a toggle.
        if s.muted == target {
            self.status = "ミュート状態が変わったため操作しませんでした".into();
            return;
        }
        self.status = match mixer.mute(key, target) {
            Ok(changed) => {
                s.muted = target;
                if let Some(id) = stable(s) {
                    if !target && let Some(instances) = self.mutes.owners.get_mut(&id) {
                        instances.remove(&s.instance_id);
                        if instances.is_empty() {
                            self.mutes.owners.remove(&id);
                        }
                    }
                    let exact = (id, s.instance_id.clone());
                    if temporarily_release {
                        self.mutes.released.insert(exact);
                    } else {
                        self.mutes.released.remove(&exact);
                    }
                }
                if !changed {
                    "ミュート状態が変わったため操作しませんでした"
                } else if target {
                    "ミュートしました"
                } else if temporarily_release {
                    "選んだ出力のミュートを一時解除しました"
                } else {
                    "ミュートを解除しました"
                }
                .into()
            }
            Err(_) => "ミュートを変更できませんでした".into(),
        };
    }

    fn detected_game(&self, path: &str) -> bool {
        self.cfg.auto_detect_dirs
            && discovered_with_launcher(&self.cfg, path, self.launchers.matches(path))
    }

    fn discover_session(&mut self, s: &AudioSession) {
        if !controllable(s) {
            return;
        }
        let path = normalize_path(&s.exe_path);
        if path.is_empty() || self.forgotten.contains(&path) || excluded(&self.cfg, &path) {
            return;
        }
        if let Some(game) = self.cfg.games.get(&path) {
            if game.scope_only() && self.detected_game(&path) {
                let game = self.cfg.games.get_mut(&path).unwrap();
                game.enabled = true;
                game.set_scope_only(false);
                self.dirty = true;
            }
            return;
        }
        let detected = self.detected_game(&path);
        if detected || self.cfg.apply_to_all_audio_apps {
            let mut game = GameSettings {
                display_name: name(s),
                ..Default::default()
            };
            if !detected {
                game.set_scope_only(true);
            }
            self.cfg.games.insert(path, game);
            self.dirty = true;
        }
    }

    fn slide_volume(
        &mut self,
        live: bool,
        targets: Vec<(String, String)>,
        volume: f32,
        commit: bool,
        ss: &[AudioSession],
    ) {
        if !volume.is_finite() || self.cfg.bypass || !self.cfg.level_setup_completed {
            self.volume_preview.clear();
            return;
        }
        let volume = volume.clamp(0., 1.);
        for (key, path) in targets {
            if excluded(&self.cfg, &path) || !self.cfg.games.get(&path).is_some_and(|g| g.enabled) {
                continue;
            }
            let sessions = ss.iter().filter(|s| {
                controllable(s) && (!live || s.key == key) && normalize_path(&s.exe_path) == path
            });
            if commit && !live {
                self.change(Command::SetVolume(path.clone(), volume), ss);
            }
            for s in sessions {
                let before = self
                    .volume_preview
                    .get(&s.key)
                    .filter(|(p, ..)| p == &path)
                    .map_or(s.volume, |(_, before, _)| *before);
                if commit {
                    if live {
                        self.change(Command::SetSessionVolume(s.key.clone(), volume), ss);
                    }
                    self.temporary.remove(&s.key);
                    self.manual_restore.remove(&s.key);
                    // 実際に反映できた場合だけ undo_baseline が有効になる。
                    if !same_mixer_volume(before, volume) {
                        self.undo
                            .entry(path.clone())
                            .or_default()
                            .insert(s.key.clone(), (before, volume));
                    }
                } else {
                    self.remeasure_queue.retain(|request| request.key != s.key);
                    self.invalidate_session_measurement(&path, &s.key);
                    self.pending_undo.remove(&s.key);
                    self.manual_restore.remove(&s.key);
                    self.volume_preview
                        .insert(s.key.clone(), (path.clone(), before, volume));
                }
            }
        }
        if commit {
            self.volume_preview.clear();
        }
    }

    fn change(&mut self, c: Command, ss: &[AudioSession]) {
        if self.preference(&c, ss) {
            return;
        }
        if let Command::RemeasureForeground(pid) = c {
            if let Some(s) = ss
                .iter()
                .find(|s| s.pid == pid && s.active && controllable(s))
            {
                self.begin_session_measurement(s, ss, true, None);
            } else if pid != 0 {
                self.feedback(pid, "前面のゲームから再計測できる音声がありません");
            }
            return;
        }
        if !self.armed {
            return;
        }
        match c {
            Command::SlideVolume {
                live,
                targets,
                volume,
                commit,
            } => {
                if let Some(revision) = commit {
                    self.slider_revision = revision;
                }
                self.slide_volume(live, targets, volume, commit.is_some(), ss);
                return;
            }
            Command::CancelVolumeSlide(revision) => {
                self.slider_revision = revision;
                self.volume_preview.clear();
                return;
            }
            _ => {}
        }
        match &c {
            Command::RemeasureSession(key)
            | Command::UndoSession(key)
            | Command::SetSessionVolume(key, _)
            | Command::TargetFromSession(key) => {
                let Some(s) = ss.iter().find(|s| s.key == *key && controllable(s)) else {
                    self.status = "この再生セッションは終了しました".into();
                    return;
                };
                let path = normalize_path(&s.exe_path);
                if matches!(c, Command::RemeasureSession(_)) {
                    self.begin_session_measurement(s, ss, false, None);
                    return;
                }
                if self.cfg.bypass
                    || !self.cfg.level_setup_completed
                    || excluded(&self.cfg, &path)
                    || !self.cfg.games.get(&path).is_some_and(|g| g.enabled)
                {
                    return;
                }
                match c {
                    Command::UndoSession(_) => {
                        if self.can_cancel_manual_trial(s, &path) {
                            self.clear_request(&path);
                            self.reasons.insert(path, "再計測を取り消しました".into());
                        } else if self.session_undo(s, &path) {
                            self.invalidate_session_measurement(&path, &s.key);
                        } else if self.can_cancel_unadjusted_initial(s, &path) {
                            self.invalidate_session_measurement(&path, &s.key);
                            self.starting.remove(&path);
                            self.initial_suppressed.insert(s.key.clone());
                            self.reasons.insert(path, "初回計測を取り消しました".into());
                        }
                    }
                    Command::SetSessionVolume(_, v) if v.is_finite() => {
                        self.pending_volume_feedback.remove(&s.key);
                        self.remeasure_queue.retain(|request| request.key != s.key);
                        self.pending_undo.remove(&s.key);
                        self.temporary.remove(&s.key);
                        self.manual_restore.remove(&s.key);
                        self.session_override.insert(s.key.clone(), v.clamp(0., 1.));
                        self.allowed_raise.remove(&s.key);
                        if let Some(entries) = self.undo.get_mut(&path) {
                            entries.remove(&s.key);
                        }
                        if let Some(keys) = self.undo_retry.get_mut(&path) {
                            keys.remove(&s.key);
                        }
                        self.invalidate_session_measurement(&path, &s.key);
                    }
                    Command::TargetFromSession(_) => {
                        if let Some(level) = self.session_reference_lufs(&path, &s.key, ss) {
                            let base = self
                                .temporary
                                .get(&s.key)
                                .map_or(s.volume, |(_, base, _)| *base);
                            self.set_reference_target(level, base, ss);
                        } else {
                            self.status = "先にこの再生セッションを計測してください".into();
                        }
                    }
                    _ => {}
                }
                return;
            }
            _ => {}
        }
        let path = match &c {
            Command::ToggleBypass => {
                self.volume_preview.clear();
                self.cfg.bypass = !self.cfg.bypass;
                let active_manual: Vec<_> = self.manual_jobs.keys().cloned().collect();
                let mut discarded: Vec<_> = self.pending_volume_feedback.drain().collect();
                discarded.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                for (_, candidate) in discarded {
                    let message = "音量を反映しませんでした（バイパスに切り替え）";
                    self.reasons.insert(candidate.path, message.into());
                    self.result_feedback(candidate.pid, candidate.hotkey, message);
                }
                for path in active_manual {
                    self.clear_request(&path);
                }
                self.dirty = true;
                self.streams.clear();
                self.guard.clear();
                self.baseline.clear();
                self.applied.clear();
                self.first_write_conflicts.clear();
                self.external_session_only.clear();
                // Bypass relinquishes ownership; do not reuse a pre-bypass checkpoint.
                self.undo.clear();
                self.pending_undo.clear();
                self.allowed_raise.clear();
                self.undo_pending.clear();
                self.undo_retry.clear();
                return;
            }
            Command::RemeasureAll => {
                let paths: HashSet<_> = ss
                    .iter()
                    .filter(|s| {
                        valid(s)
                            && s.active
                            && self
                                .cfg
                                .games
                                .get(&normalize_path(&s.exe_path))
                                .is_some_and(|g| g.enabled)
                    })
                    .map(|s| normalize_path(&s.exe_path))
                    .collect();
                for path in paths {
                    self.change(Command::Remeasure(path), ss);
                }
                return;
            }
            Command::ApplyAll => {
                self.session_override.retain(|key, volume| {
                    let Some((_, _, path, ..)) = self.session_devices.get(key) else {
                        return true;
                    };
                    if *volume == 0.
                        || excluded(&self.cfg, path)
                        || !self.cfg.games.contains_key(path)
                    {
                        return true;
                    }
                    if self.cfg.games[path].measured_lufs.is_some() {
                        self.undo_retry
                            .entry(path.clone())
                            .or_default()
                            .insert(key.clone());
                    }
                    false
                });
                self.global_target(self.cfg.target_lufs, true, ss);
                return;
            }
            Command::Remeasure(p)
            | Command::SetVolume(p, _)
            | Command::Undo(p)
            | Command::SetEnabled(p, _)
            | Command::SetMuteWhenInactive(p, _)
            | Command::RemoveGame(p)
            | Command::Unlock(p)
            | Command::TargetFromGame(p) => normalize_path(p),
            _ => return,
        };
        let live = ss
            .iter()
            .find(|s| valid(s) && normalize_path(&s.exe_path) == path);
        if let Command::SetEnabled(_, enabled) = c {
            if let Some(g) = self.cfg.games.get_mut(&path)
                && g.scope_only()
                && (g.enabled || enabled)
            {
                g.set_scope_only(false);
                self.dirty = true;
            }
            // Re-adding an already managed game is not a state transition.
            // Preserve in-flight exact-session work for every sibling.
            if enabled
                && self.cfg.games.get(&path).is_some_and(|g| g.enabled)
                && !excluded(&self.cfg, &path)
            {
                return;
            }
            if let Some(s) = live.filter(|_| enabled) {
                self.forgotten.remove(&path);
                self.cfg
                    .games
                    .entry(path.clone())
                    .or_insert_with(|| GameSettings {
                        display_name: name(s),
                        ..Default::default()
                    });
            }
            let Some(g) = self.cfg.games.get_mut(&path) else {
                return;
            };
            g.enabled = enabled;
            if !enabled {
                self.stop_managing_game(&path);
                self.relinquish_raise_for_game(&path, ss);
            }
            if enabled {
                let file = path.rsplit('\\').next().unwrap_or_default();
                self.cfg.exclude_exes.retain(|s| {
                    let excluded = normalize_path(s);
                    excluded != file && excluded != path
                });
                self.clear_measurement(&path);
            }
            self.dirty = true;
            return;
        }
        let ignored = excluded(&self.cfg, &path);
        let Some(g) = self.cfg.games.get_mut(&path) else {
            return;
        };
        match c {
            Command::RemoveGame(_) => {
                self.forget(&path);
                return;
            }
            Command::SetMuteWhenInactive(_, on) => {
                g.mute_when_inactive = on;
                self.dirty = true;
                return;
            }
            Command::TargetFromGame(_) => {
                let Some(level) = g.measured_lufs else {
                    self.status = "先にゲーム音を計測してください".into();
                    return;
                };
                let base = g.manual_volume.or(g.fixed_volume).unwrap_or(1.);
                self.set_reference_target(level, base, ss);
                return;
            }
            Command::Unlock(_) if !ignored => {
                let keys: HashSet<_> = self
                    .session_devices
                    .iter()
                    .filter(|(_, (_, _, exe, ..))| *exe == path)
                    .map(|(key, _)| key)
                    .chain(
                        ss.iter()
                            .filter(|s| normalize_path(&s.exe_path) == path)
                            .map(|s| &s.key),
                    )
                    .collect();
                self.session_override.retain(|key, _| {
                    if !keys.contains(key) {
                        return true;
                    }
                    if g.measured_lufs.is_some() {
                        self.undo_retry
                            .entry(path.clone())
                            .or_default()
                            .insert(key.clone());
                    }
                    false
                });
                self.allowed_raise.retain(|key, _| !keys.contains(key));
                self.recalculate(&path, true);
                return;
            }
            _ if self.cfg.bypass || !g.enabled || ignored => return,
            Command::SetVolume(_, v) if v.is_finite() => {
                self.remeasure_queue.retain(|request| request.path != path);
                for (key, (_, _, exe, ..)) in &self.session_devices {
                    if *exe == path {
                        self.pending_undo.remove(key);
                        self.session_override.remove(key);
                        self.allowed_raise.remove(key);
                    }
                }
                for s in ss.iter().filter(|s| normalize_path(&s.exe_path) == path) {
                    self.pending_undo.remove(&s.key);
                    self.session_override.remove(&s.key);
                    self.allowed_raise.remove(&s.key);
                }
                g.manual_volume = Some(v.clamp(0., 1.));
                g.fixed_volume = None;
                self.undo.remove(&path);
                self.undo_pending.remove(&path);
                self.undo_retry.remove(&path);
                self.reasons.insert(path.clone(), "手動で設定".into());
            }
            Command::Undo(_) => {
                let mut restored = false;
                for s in ss.iter().filter(|s| normalize_path(&s.exe_path) == path) {
                    restored |= self.session_undo(s, &path);
                }
                if !restored {
                    return;
                }
            }
            Command::Remeasure(_) => {
                if let Some(reason) = self.game_remeasure_block(&path, ss) {
                    self.status = reason.message().into();
                    return;
                }
                if self.has_owned_guard(&path, None) {
                    if let Some(row) = ss.iter().find(|s| self.guard_owner(&path) == Some(&s.key)) {
                        self.begin_session_measurement(row, ss, false, None);
                    } else {
                        self.status = "調整中の再生セッションを確認できません".into();
                    }
                    return;
                }
                if self.remeasure.contains(&path)
                    || self
                        .pending_volume_feedback
                        .values()
                        .any(|c| c.path == path)
                {
                    return;
                }
                self.clear_measurement(&path);
                self.clear_previous_completion(&path);
                self.remeasure.insert(path.clone());
                self.manual_totals
                    .insert(path.clone(), self.cfg.initial_sample_count);
                self.remeasure_deadlines.insert(
                    path.clone(),
                    Instant::now() + remeasure_timeout(self.cfg.initial_sample_count),
                );
                return;
            }
            _ => return,
        }
        self.clear_measurement(&path);
        self.dirty = true;
    }
    #[cfg(test)]
    fn scanned(&mut self, ss: &[AudioSession]) {
        let complete: HashSet<_> = self
            .session_devices
            .values()
            .map(|(id, ..)| id.clone())
            .chain(ss.iter().map(|s| s.device_id.clone()))
            .collect();
        let catalog = self.active_endpoint_catalog.clone();
        if catalog.is_none() {
            self.active_endpoint_catalog = Some(complete.clone());
        }
        self.scanned_with_coverage(ss, &complete);
        self.active_endpoint_catalog = catalog;
    }

    #[cfg(test)]
    fn scanned_with_coverage(&mut self, ss: &[AudioSession], complete: &HashSet<String>) {
        self.observe_sessions(ss, complete, true);
    }

    fn observe_sessions(
        &mut self,
        ss: &[AudioSession],
        complete: &HashSet<String>,
        fresh_catalog: bool,
    ) {
        self.audible_recency.observe(ss);
        if !self.armed {
            return;
        }
        self.mutes.reconcile(ss, complete);
        let live: HashSet<_> = ss.iter().map(|s| &s.key).collect();
        let now = Instant::now();
        for s in ss {
            self.session_devices.insert(
                s.key.clone(),
                (
                    s.device_id.clone(),
                    now,
                    normalize_path(&s.exe_path),
                    s.pid,
                    s.active,
                ),
            );
        }
        let known_endpoints = self.active_endpoint_catalog.as_ref();
        // Normal scans use a bounded-age authoritative endpoint catalog.
        // A reference can reuse it only if every endpoint was scanned successfully.
        self.reference_inventory_complete =
            known_endpoints.is_some_and(|ids| ids.is_subset(complete));
        let complete_inventory = fresh_catalog && self.reference_inventory_complete;
        self.external_session_only.retain(|key, device| {
            live.contains(key)
                || (!complete.contains(device)
                    && !known_endpoints.is_some_and(|ids| fresh_catalog && !ids.contains(device)))
        });
        self.session_devices
            .retain(|key, (device, seen, path, _, active)| {
                live.contains(key)
                    || (!complete.contains(device)
                        && (self.temporary.contains_key(key)
                            || ((*active || self.forgotten.contains(path))
                                && known_endpoints.is_none_or(|ids| ids.contains(device)))
                            || seen.elapsed() < Duration::from_secs(60)))
            });
        self.forgotten.retain(|path| {
            self.session_devices
                .iter()
                .any(|(key, (device, _, exe, ..))| {
                    exe == path
                        && (live.contains(key)
                            || known_endpoints.is_none_or(|ids| ids.contains(device)))
                })
        });
        let exact_unavailable = |key: &String| {
            !live.contains(key)
                && self.session_devices.get(key).is_none_or(|(device, ..)| {
                    known_endpoints.is_some_and(|ids| !ids.contains(device))
                })
        };
        let finished: Vec<_> = self
            .pending_volume_feedback
            .keys()
            .filter(|key| exact_unavailable(key))
            .cloned()
            .collect();
        let ended: Vec<_> = self
            .scoped_remeasure
            .iter()
            .filter(|(_, (_, key, _))| exact_unavailable(key))
            .map(|(path, _)| path.clone())
            .collect();
        let lost_manual: Vec<_> = self
            .manual_jobs
            .iter()
            .filter(|(_, job)| exact_unavailable(&job.key))
            .map(|(path, _)| path.clone())
            .collect();
        for path in ended {
            if self.pending_hotkey.contains(&path)
                && let Some(&(pid, _, _)) = self.scoped_remeasure.get(&path)
            {
                self.feedback(pid, "再計測を中止しました（音声セッションが終了）");
            }
            self.clear_request(&path);
            self.reasons
                .insert(path, "再計測中止（音声セッションが終了）".into());
        }
        for key in finished {
            if let Some(candidate) = self.pending_volume_feedback.remove(&key) {
                let message = "音量を反映できませんでした（音声セッションが終了）";
                self.reasons.insert(candidate.path, message.into());
                self.result_feedback(candidate.pid, candidate.hotkey, message);
            }
        }
        for path in lost_manual {
            self.clear_request(&path);
        }
        // An observed sibling permanently narrows an in-flight exact request,
        // even if it closes before the measurement finishes.
        for (path, (_, key, session_only)) in &mut self.scoped_remeasure {
            *session_only |= ss
                .iter()
                .any(|s| s.key != *key && normalize_path(&s.exe_path) == *path);
        }
        self.remeasure_queue.narrow_scope(|request| {
            ss.iter()
                .any(|s| s.key != request.key && normalize_path(&s.exe_path) == request.path)
        });
        let tracked = &self.session_devices;
        self.managed_session_seen
            .retain(|key| tracked.contains_key(key));
        self.mixer_priority
            .retain(|key, _| tracked.contains_key(key));
        self.guard.retain(|_, (key, _)| tracked.contains_key(key));
        self.applied.retain(|k, _| tracked.contains_key(k));
        self.first_write_conflicts
            .retain(|k, _| tracked.contains_key(k));
        self.temporary.retain(|k, _| tracked.contains_key(k));
        self.initial_suppressed.retain(|k| tracked.contains_key(k));
        self.manual_restore.retain(|k| tracked.contains_key(k));
        self.manual_game_skip.retain(|k| tracked.contains_key(k));
        self.manual_game_apply.retain(|k| tracked.contains_key(k));

        self.initial_jobs
            .retain(|_, job| tracked.contains_key(&job.key));
        self.allowed_raise.retain(|k, _| tracked.contains_key(k));
        self.volume_preview.retain(|k, _| tracked.contains_key(k));
        self.session_override.retain(|k, _| tracked.contains_key(k));
        self.pending_undo.retain(|k, _| tracked.contains_key(k));
        self.session_loudness.retain(|k, _| tracked.contains_key(k));
        self.undo_retry.retain(|_, keys| {
            keys.retain(|key| tracked.contains_key(key));
            !keys.is_empty()
        });
        self.undo.retain(|_, entries| {
            entries.retain(|key, _| tracked.contains_key(key));
            !entries.is_empty()
        });
        for s in ss.iter().filter(|s| valid(s)) {
            if controllable(s) {
                self.remember_mixer_baseline(s);
            }
            let path = normalize_path(&s.exe_path);
            self.discover_session(s);
            let external_volume = self.observed_external_volume(s);
            let prior_session_only = self.external_session_only.remove(&s.key).is_some();
            self.first_write_conflicts.remove(&s.key);
            if excluded(&self.cfg, &path) || !self.cfg.level_setup_completed {
                continue;
            }
            if s.active
                && let Some(g) = self.cfg.games.get_mut(&path)
                && self
                    .last_touch
                    .get(&path)
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(900))
            {
                g.extra.insert("last_seen".into(), local_timestamp().into());
                self.last_touch.insert(path.clone(), Instant::now());
                self.dirty = true;
            }
            // A physical mixer adjustment outside GVK pins that user's choice.
            if !self.cfg.bypass && external_volume {
                self.volume_preview.remove(&s.key);
                self.temporary.remove(&s.key);
                self.applied.remove(&s.key);
                self.allowed_raise.remove(&s.key);
                self.pending_undo.remove(&s.key);
                let mut queued_hotkey_pid = None;
                self.remeasure_queue.retain(|request| {
                    if request.key != s.key {
                        return true;
                    }
                    if request.hotkey {
                        queued_hotkey_pid = Some(request.pid);
                    }
                    false
                });
                self.session_override.remove(&s.key);
                let active_hotkey_pid = self.hotkey_measurement_pid(&path, Some(&s.key));
                if self
                    .scoped_remeasure
                    .get(&path)
                    .is_some_and(|(_, key, _)| *key == s.key)
                    && let Some(pid) = active_hotkey_pid
                {
                    self.feedback(pid, "再計測を中止しました（Windows 音量ミキサーで変更）");
                }
                if let Some(candidate) = self.pending_volume_feedback.remove(&s.key) {
                    self.result_feedback(
                        candidate.pid,
                        candidate.hotkey,
                        "音量を反映しませんでした（Windows 音量ミキサーで変更）",
                    );
                }
                if active_hotkey_pid.is_none()
                    && let Some(pid) = queued_hotkey_pid
                {
                    self.feedback(pid, "再計測を中止しました（Windows 音量ミキサーで変更）");
                }
                if let Some(keys) = self.undo_retry.get_mut(&path) {
                    keys.remove(&s.key);
                }
                let session_only = prior_session_only
                    || self.session_only_scope(&path, &s.key, ss, complete_inventory);
                if let Some(g) = self.cfg.games.get_mut(&path).filter(|g| g.enabled) {
                    // The mixer value the user chose is already the intended value.
                    let manual = s.volume;
                    if session_only {
                        self.session_override.insert(s.key.clone(), manual);
                    } else {
                        g.manual_volume = Some(manual);
                        g.fixed_volume = None;
                    }
                    self.reasons
                        .insert(path.clone(), "Windows 音量ミキサーで変更".into());
                    self.invalidate_session_measurement(&path, &s.key);
                    if let Some(entries) = self.undo.get_mut(&path) {
                        entries.remove(&s.key);
                    }
                    self.dirty = true;
                }
            }
        }
    }
    fn release_volume_undo(&mut self, path: &str, key: &str) {
        self.temporary.remove(key);
        self.release_undo_checkpoint(path, key);
    }

    fn release_undo_checkpoint(&mut self, path: &str, key: &str) {
        self.pending_undo.remove(key);
        if let Some(entries) = self.undo.get_mut(path) {
            entries.remove(key);
        }
        if let Some(keys) = self.undo_retry.get_mut(path) {
            keys.remove(key);
        }
    }

    fn apply(&mut self, m: &impl Mixer, ss: &mut [AudioSession], fg: &Foreground, exit: bool) {
        let rules = ExclusionRules::new(&self.cfg);
        self.apply_with_rules(m, ss, fg, exit, &rules);
    }

    fn apply_with_rules(
        &mut self,
        m: &impl Mixer,
        ss: &mut [AudioSession],
        fg: &Foreground,
        exit: bool,
        rules: &ExclusionRules,
    ) {
        if !self.armed {
            return;
        }
        for path in self.undo_pending.drain() {
            let keys: HashSet<_> = ss
                .iter()
                // A batched explicit session fix/Undo supersedes the pending game baseline.
                .filter(|s| {
                    controllable(s)
                        && normalize_path(&s.exe_path) == path
                        && !self.session_override.contains_key(&s.key)
                })
                .map(|s| s.key.clone())
                .collect();
            self.undo_retry.insert(path, keys);
        }
        for s in ss.iter_mut().filter(|s| controllable(s)) {
            if !exit {
                self.remember_mixer_baseline(s);
            }
            self.session_devices.insert(
                s.key.clone(),
                (
                    s.device_id.clone(),
                    Instant::now(),
                    normalize_path(&s.exe_path),
                    s.pid,
                    s.active,
                ),
            );
            let path = normalize_path(&s.exe_path);
            let game = self.cfg.games.get(&path).filter(|g| {
                g.enabled
                    && self.cfg.level_setup_completed
                    && !rules.matches(&path)
                    && !self.cfg.bypass
                    && !exit
            });
            let auto_mute = game.is_some_and(|g| g.mute_when_inactive);
            if !auto_mute || fg.0 != 0 {
                let mute = auto_mute && !foreground(s, fg);
                if let Err(e) = self.mutes.apply(m, s, mute) {
                    self.status = e;
                }
            }
            if self.first_write_conflicts.contains_key(&s.key) {
                // Apply only after a fresh observation reconciles the conflict.
                continue;
            }
            let temp = self
                .temporary
                .get(&s.key)
                .copied()
                .filter(|(last, _, _)| same_mixer_volume(*last, s.volume));
            if self.manual_restore.contains(&s.key)
                && temp.is_none()
                && self.temporary.contains_key(&s.key)
            {
                // The user changed the exact row before rollback. Do not
                // reapply either the trial or the remembered value.
                self.temporary.remove(&s.key);
                self.manual_restore.remove(&s.key);
                self.session_override.insert(s.key.clone(), s.volume);
                self.applied.insert(s.key.clone(), s.volume);
                continue;
            }
            let original = temp.map_or(s.volume, |(_, v, _)| v);
            // A pending Undo is a proposed value, not a committed session pin.
            let pending_before = if game.is_some() && self.pending_undo.get(&s.key) == Some(&path) {
                self.undo_baseline(s, &path)
            } else {
                None
            };
            if pending_before.is_none() {
                self.pending_undo.remove(&s.key);
            }
            let prefer_mixer = self.prefers_mixer_volume(&s.key);
            let fixed = game.and_then(|g| {
                self.session_override
                    .get(&s.key)
                    .copied()
                    .or(g.manual_volume)
                    .or_else(|| {
                        let ceiling = self
                            .allowed_raise
                            .get(&s.key)
                            .map(|(volume, _)| *volume)
                            .unwrap_or(original)
                            .max(original);
                        g.fixed_volume
                            .filter(|_| {
                                (g.measured_lufs.is_none() || s.active)
                                    && !prefer_mixer
                                    && !self.manual_game_skip.contains(&s.key)
                            })
                            .map(|v| v.min(ceiling))
                    })
            });
            if game.is_some()
                && pending_before.is_none()
                && self
                    .manual_jobs
                    .get(&path)
                    .is_some_and(|job| job.key == s.key)
            {
                // Only the measured, freshness-checked path may change an
                // in-flight manual trial; do not reassert the old pin here.
                continue;
            }
            let base = if self.manual_restore.contains(&s.key) {
                pending_before.unwrap_or(original)
            } else {
                pending_before.or(fixed).unwrap_or(original)
            };
            let adjustment = self
                .undo_retry
                .get(&path)
                .is_some_and(|keys| keys.contains(&s.key));
            let managed = game.is_some();
            let guard = game
                .filter(|_| !prefer_mixer)
                .and_then(|_| self.guard.get(&path))
                .filter(|(key, _)| *key == s.key)
                .map(|(_, volume)| *volume);
            let preview = self
                .volume_preview
                .get(&s.key)
                .filter(|(p, ..)| managed && *p == path);
            let value =
                preview.map_or_else(|| guard.unwrap_or(base).min(base), |(_, _, value)| *value);
            // Do not apply a new reversible effect if its ownership cannot be retained.
            if (preview.is_some() || guard.is_some())
                && value != base
                && !self.temporary.contains_key(&s.key)
                && self.temporary.len() >= 4096
            {
                continue;
            }
            let manual_group_write = !exit && self.manual_game_apply.remove(&s.key);
            let changed_volume = !same_mixer_volume(value, s.volume);
            let initial_remembered_decrease = preview.is_none()
                && !self.managed_session_seen.contains(&s.key)
                && pending_before.is_none()
                && guard.is_none()
                && !self.session_override.contains_key(&s.key)
                && game.is_some_and(|g| {
                    g.manual_volume.is_none()
                        && g.fixed_volume.is_some()
                        && g.measured_lufs.is_some()
                })
                && value < original;
            if changed_volume || pending_before.is_some() {
                let write = if manual_group_write {
                    m.starting_volume(&s.key, s.volume, value, None)
                } else {
                    m.volume(&s.key, s.volume, value)
                };
                if let Err(e) = write {
                    if manual_group_write {
                        self.manual_game_skip.insert(s.key.clone());
                        self.allowed_raise.remove(&s.key);
                    }

                    if matches!(e, VolumeWriteError::ExternalChange) {
                        self.release_volume_undo(&path, &s.key);
                        if managed && !self.applied.contains_key(&s.key) {
                            self.first_write_conflicts.insert(s.key.clone(), s.volume);
                        }
                    }
                    self.status = e.message();
                    continue;
                }
                if let Some(before) = pending_before
                    && let Some(undo_path) = self.pending_undo.remove(&s.key)
                {
                    self.session_override.insert(s.key.clone(), before);
                    self.remeasure_queue.retain(|request| request.key != s.key);
                    if let Some(entries) = self.undo.get_mut(&undo_path) {
                        entries.remove(&s.key);
                    }
                    self.reasons.insert(undo_path, "調整前に戻して固定".into());
                }
                if changed_volume && initial_remembered_decrease && !adjustment {
                    self.undo
                        .entry(path.clone())
                        .or_default()
                        .entry(s.key.clone())
                        .or_insert((original, value));
                }
                if preview.is_none() && changed_volume && managed && !exit && adjustment {
                    let adjusted = guard.unwrap_or(base).min(base);
                    if !same_mixer_volume(adjusted, original) {
                        // Replace only the checkpoint for the session that actually changed.
                        self.undo
                            .entry(path.clone())
                            .or_default()
                            .insert(s.key.clone(), (original, adjusted));
                    }
                }
                s.volume = value;
            }
            self.manual_restore.remove(&s.key);
            if let Some(keys) = self.undo_retry.get_mut(&path) {
                keys.remove(&s.key);
            }
            if let Some((_, before, _)) = preview {
                self.temporary
                    .insert(s.key.clone(), (s.volume, *before, *before));
            } else if guard.is_some() && value != base {
                self.temporary.insert(
                    s.key.clone(),
                    (s.volume, base, guard.unwrap_or(base).min(base)),
                );
            } else {
                self.temporary.remove(&s.key);
            }
            if managed {
                // A mixer-priority skip is not the first application of a remembered level.
                if (s.active && !prefer_mixer) || fixed.is_some() || pending_before.is_some() {
                    self.managed_session_seen.insert(s.key.clone());
                }
                self.applied.insert(s.key.clone(), s.volume);
            } else {
                self.applied.remove(&s.key);
            }
        }
        self.undo_retry.retain(|_, keys| !keys.is_empty());
    }
    fn record_inventory_coverage(&mut self, complete: bool) {
        if !complete {
            for (_, _, session_only) in self.scoped_remeasure.values_mut() {
                *session_only = true;
            }
            self.remeasure_queue.narrow_scope(|_| true);
            for candidate in self.pending_volume_feedback.values_mut() {
                candidate.session_only = true;
            }
        }
    }

    fn confirm_scoped_results(&mut self, m: &impl Mixer, ss: &mut [AudioSession]) {
        let keys: Vec<_> = self.pending_volume_feedback.keys().cloned().collect();
        for key in keys {
            let mut c = self.pending_volume_feedback.remove(&key).unwrap();
            let Some(i) = ss.iter().position(|s| {
                s.key == key
                    && s.pid == c.pid
                    && normalize_path(&s.exe_path) == c.path
                    && controllable(s)
            }) else {
                self.pending_volume_feedback.insert(key, c);
                continue;
            };
            let s = &ss[i];
            let trial = self
                .manual_jobs
                .get(&c.path)
                .is_some_and(|job| job.key == key);
            if !self.armed
                || self.cfg.bypass
                || !self.cfg.level_setup_completed
                || excluded(&self.cfg, &c.path)
                || !self.cfg.games.get(&c.path).is_some_and(|g| g.enabled)
                || !s.active
                || s.muted
                || s.volume <= 0.
                || self.uncertain_capture(s.pid)
                || self.has_other_active_output(s, ss)
                || !same_mixer_volume(s.volume, c.expected)
            {
                let message = "音量を反映しませんでした（再生セッションの状態が変更されました）";
                if trial {
                    self.clear_request(&c.path);
                }
                self.reasons.insert(c.path, message.into());
                self.result_feedback(c.pid, c.hotkey, message);
                continue;
            }
            // A sibling in this observation also narrows any retry.
            let game_wide = trial && !self.scoped_remeasure.contains_key(&c.path);
            if !game_wide {
                c.session_only |= self.has_same_game_sibling(&c.path, &key, ss);
            }
            let (before, previous) = self
                .temporary
                .get(&key)
                .filter(|(last, _, _)| same_mixer_volume(*last, s.volume))
                .map_or((s.volume, s.volume), |(_, base, adjusted)| {
                    (*base, *adjusted)
                });
            let applied = if trial {
                m.confirmed_volume(&key, c.volume)
            } else {
                m.volume(&key, c.expected, c.volume)
                    .and_then(|()| m.confirmed_volume(&key, c.volume))
            };
            let confirmed = match applied {
                Ok(value) => value,
                Err(e) => {
                    if matches!(e, VolumeWriteError::ExternalChange) {
                        if self.has_owned_guard(&c.path, Some(&key)) {
                            self.starting.remove(&c.path);
                            self.guard.remove(&c.path);
                            self.first_write_conflicts.insert(key.clone(), s.volume);
                        }
                        self.release_volume_undo(&c.path, &key);
                        if trial {
                            self.temporary.remove(&key);
                            self.clear_request(&c.path);
                            self.first_write_conflicts.insert(key.clone(), s.volume);
                        }
                        self.status = e.message();
                        self.reasons.insert(c.path, self.status.clone());
                        self.result_feedback(c.pid, c.hotkey, self.status.clone());
                        continue;
                    }
                    self.status = e.message();
                    if !c.reported {
                        self.result_feedback(
                            c.pid,
                            c.hotkey,
                            "音量を反映できませんでした。再試行します",
                        );
                        c.reported = true;
                    }
                    self.pending_volume_feedback.insert(key, c);
                    continue;
                }
            };
            c.volume = confirmed;
            if self
                .initial_jobs
                .get(&c.path)
                .is_some_and(|job| job.key == key)
            {
                self.initial_jobs.remove(&c.path);
            }
            self.session_loudness.insert(key.clone(), c.lufs);
            self.mixer_priority.insert(key.clone(), false);
            if c.session_only {
                self.session_override.insert(key.clone(), c.volume);
            } else {
                self.session_override.remove(&key);
                self.manual_game_skip.remove(&key);
                self.allowed_raise.insert(key.clone(), (c.volume, true));
                if game_wide {
                    for sibling in ss
                        .iter()
                        .filter(|row| row.key != key && normalize_path(&row.exe_path) == c.path)
                    {
                        if controllable(sibling)
                            && sibling.active
                            && !sibling.muted
                            && sibling.volume > 0.
                            && !self.uncertain_capture(sibling.pid)
                            && !self.has_other_active_output(sibling, ss)
                            && !self.session_override.contains_key(&sibling.key)
                            && !self.pending_undo.contains_key(&sibling.key)
                            && !self.prefers_mixer_volume(&sibling.key)
                        {
                            self.manual_game_skip.remove(&sibling.key);
                            self.manual_game_apply.insert(sibling.key.clone());
                            self.allowed_raise
                                .insert(sibling.key.clone(), (c.volume, true));
                        } else {
                            self.manual_game_skip.insert(sibling.key.clone());
                            self.manual_game_apply.remove(&sibling.key);
                            self.allowed_raise.remove(&sibling.key);
                        }
                    }
                }
                if let Some(g) = self.cfg.games.get_mut(&c.path) {
                    g.manual_volume = None;
                    g.fixed_volume = Some(c.volume);
                    g.measured_lufs = Some(c.lufs);
                }
                self.dirty = true;
            }
            if self.has_owned_guard(&c.path, Some(&key)) {
                self.starting.remove(&c.path);
                self.guard.remove(&c.path);
                if same_mixer_volume(before, c.volume) {
                    self.release_undo_checkpoint(&c.path, &key);
                }
            }
            if (!same_mixer_volume(previous, c.volume) && !same_mixer_volume(s.volume, c.volume))
                || (trial && !same_mixer_volume(before, c.volume))
            {
                self.undo
                    .entry(c.path.clone())
                    .or_default()
                    .insert(key.clone(), (before, c.volume));
            }
            self.pending_undo.remove(&key);
            self.temporary.remove(&key);
            if trial {
                self.clear_request(&c.path);
            }
            self.applied.insert(key, c.volume);
            ss[i].volume = c.volume;
            let scope = if c.session_only {
                tr("この再生セッションのみ", "session only")
            } else {
                tr("ゲームの記憶音量に保存", "saved for game")
            };
            self.reasons.insert(
                c.path.clone(),
                if c.session_only {
                    "再計測完了（この再生セッションのみ）"
                } else {
                    "再計測完了（ゲームの記憶音量に保存）"
                }
                .into(),
            );
            self.result_feedback(
                c.pid,
                c.hotkey,
                tf!(
                    "再計測完了（{scope}）：基準 {:.0}%（{:.1} LUFS）",
                    "Remeasured ({scope}) · {:.0}% ({:.1} LUFS)",
                    c.volume * 100.,
                    c.lufs
                ),
            );
            if c.hotkey {
                self.completion_feedback_path = Some(c.path);
            }
        }
    }

    fn expire_remeasurements(&mut self) {
        let timed_out: Vec<_> = self
            .pending_volume_feedback
            .iter()
            .filter(|(_, c)| c.deadline <= Instant::now())
            .map(|(key, _)| key.clone())
            .collect();
        for key in timed_out {
            let c = self.pending_volume_feedback.remove(&key).unwrap();
            if self
                .manual_jobs
                .get(&c.path)
                .is_some_and(|job| job.key == key)
            {
                self.clear_request(&c.path);
            }
            let message = "音量を反映できませんでした（反映待ちの時間切れ）";
            self.reasons.insert(c.path, message.into());
            self.result_feedback(c.pid, c.hotkey, message);
        }
        let expired: Vec<_> = self
            .remeasure_deadlines
            .iter()
            .filter(|(_, deadline)| **deadline <= Instant::now())
            .map(|(path, _)| path.clone())
            .collect();
        for path in expired {
            let message = if self.cfg.bypass {
                "再計測を中止しました（バイパス中に制限時間に達しました）"
            } else {
                "再計測を中止しました（制限時間内に音声を計測できませんでした）"
            };
            if self.pending_hotkey.contains(&path)
                && let Some(&(pid, _, _)) = self.scoped_remeasure.get(&path)
            {
                self.feedback(pid, message);
            }
            self.clear_request(&path);
            self.reasons.insert(path, message.into());
            self.status = message.into();
        }
    }

    fn initial_capture_safe(&self, path: &str, key: &str, ss: &[AudioSession]) -> bool {
        self.reference_inventory_complete
            && !ss.iter().any(|other| {
                other.key != key
                    && normalize_path(&other.exe_path) == path
                    && (other.active || !controllable(other))
            })
            && !self
                .session_devices
                .iter()
                .any(|(other, (device, _, exe, _, active))| {
                    other != key
                        && exe == path
                        && *active
                        && self.endpoint_may_be_active(device)
                        && !ss.iter().any(|row| &row.key == other)
                })
    }

    fn choose_game_capture(
        &mut self,
        ss: &[AudioSession],
        active_counts: &HashMap<u32, usize>,
        now: Instant,
        rules: &ExclusionRules,
    ) {
        let mut by_path: HashMap<String, Vec<&str>> = HashMap::new();
        for s in ss.iter().filter(|s| {
            controllable(s)
                && s.active
                && !s.muted
                && s.volume > 0.
                && !self.uncertain_capture(s.pid)
                && active_counts.get(&s.pid).is_none_or(|count| *count == 1)
        }) {
            let path = normalize_path(&s.exe_path);
            let explicit = self.remeasure.contains(&path);
            if !self.scoped_remeasure.contains_key(&path)
                && !rules.matches(&path)
                && self.cfg.games.get(&path).is_some_and(|g| {
                    g.enabled
                        && (explicit
                            || (g.manual_volume.is_none()
                                && (!new_game_trim(g, s.volume)
                                    || self.initial_capture_safe(&path, &s.key, ss))
                                && !self.session_override.contains_key(&s.key)
                                && !self.prefers_mixer_volume(&s.key)))
                })
            {
                by_path.entry(path).or_default().push(&s.key);
            }
        }
        self.game_capture_choice
            .retain(|path, _| by_path.contains_key(path));
        for (path, mut candidates) in by_path {
            candidates.sort_unstable();
            if self.manual_jobs.contains_key(&path) {
                continue;
            }
            let choice = self
                .game_capture_choice
                .entry(path.clone())
                .or_insert_with(|| GameCaptureChoice {
                    key: candidates[0].into(),
                    last_progress: now,
                });
            if choice.select(&candidates, now) {
                self.streams.remove(&path);
                self.baseline.remove(&path);
                self.retry.remove(&path);
            }
        }
    }

    fn write_measured(
        &mut self,
        m: &impl Mixer,
        s: &mut AudioSession,
        path: &str,
        value: f32,
        received: Option<Instant>,
    ) -> bool {
        let deadline = if value > s.volume {
            let Some(deadline) = received.map(|t| t + Duration::from_millis(225)) else {
                return false;
            };
            if Instant::now() > deadline {
                return false;
            }
            Some(deadline)
        } else {
            None
        };
        if let Err(e) = m.starting_volume(&s.key, s.volume, value, deadline) {
            if matches!(e, VolumeWriteError::ExternalChange) {
                if self
                    .manual_jobs
                    .get(path)
                    .is_some_and(|job| job.key == s.key)
                {
                    self.temporary.remove(&s.key);
                    self.manual_restore.remove(&s.key);
                }
                self.invalidate_session_measurement(path, &s.key);
                self.release_volume_undo(path, &s.key);
                self.first_write_conflicts.insert(s.key.clone(), s.volume);
            }
            self.status = e.message();
            return false;
        }
        s.volume = value;
        self.applied.insert(s.key.clone(), value);
        true
    }

    fn apply_start(
        &mut self,
        m: &impl Mixer,
        s: &mut AudioSession,
        path: String,
        step: StartStep,
        received: Option<Instant>,
    ) {
        let original = self.temporary.get(&s.key).map_or(s.volume, |v| v.1);
        let value = step.volume.min(original);
        if !same_mixer_volume(s.volume, value) && !self.write_measured(m, s, &path, value, received)
        {
            return;
        }
        s.volume = value;
        self.applied.insert(s.key.clone(), value);
        if !same_mixer_volume(value, original) {
            self.undo
                .entry(path.clone())
                .or_default()
                .insert(s.key.clone(), (original, value));
        } else {
            self.release_undo_checkpoint(&path, &s.key);
        }
        if !same_mixer_volume(value, original) {
            self.temporary
                .insert(s.key.clone(), (value, original, value));
        } else {
            self.temporary.remove(&s.key);
        }
        self.guard.insert(path.clone(), (s.key.clone(), value));
        self.starting.insert(path.clone(), s.key.clone());
        if let Some(level) = step.completed {
            if let Some(job) = self.initial_jobs.get_mut(&path) {
                job.pending_finish = Some(step);
            }
            match m.confirmed_volume(&s.key, value) {
                Ok(confirmed) => {
                    s.volume = confirmed;
                }
                Err(err) => {
                    if matches!(err, VolumeWriteError::ExternalChange) {
                        self.invalidate_session_measurement(&path, &s.key);
                        self.release_volume_undo(&path, &s.key);
                        self.temporary.remove(&s.key);
                        self.first_write_conflicts.insert(s.key.clone(), value);
                    }
                    self.status = err.message();
                    return;
                }
            }
            self.temporary.remove(&s.key);
            self.clear_measurement(&path);
            self.starting.remove(&path);
            let value = s.volume;
            self.applied.insert(s.key.clone(), value);
            if let Some(entry) = self
                .undo
                .get_mut(&path)
                .and_then(|entries| entries.get_mut(&s.key))
            {
                entry.1 = value;
            }
            let g = self.cfg.games.get_mut(&path).unwrap();
            g.fixed_volume = Some(value);
            g.measured_lufs = Some(level);
            self.session_loudness.insert(s.key.clone(), level);
            self.reasons.insert(path, "計測完了".into());
            self.status = format!("{}: {:.1} LUFS → {:.0}%", name(s), level, value * 100.);
            self.dirty = true;
        }
    }

    fn apply_manual_trial(
        &mut self,
        m: &impl Mixer,
        s: &mut AudioSession,
        path: String,
        step: StartStep,
        received: Option<Instant>,
        session_only: bool,
    ) {
        let original = self.temporary.get(&s.key).map_or(s.volume, |v| v.1);
        let value = step.volume;
        if !same_mixer_volume(s.volume, value) && !self.write_measured(m, s, &path, value, received)
        {
            return;
        }
        let applied = s.volume;
        if !same_mixer_volume(applied, original) {
            self.temporary
                .insert(s.key.clone(), (applied, original, applied));
        } else {
            self.temporary.remove(&s.key);
        }
        self.guard.insert(path.clone(), (s.key.clone(), applied));
        self.starting.insert(path.clone(), s.key.clone());
        if let Some(lufs) = step.completed {
            let hotkey = self.pending_hotkey.contains(&path);
            self.remeasure_deadlines.remove(&path);
            self.pending_volume_feedback.insert(
                s.key.clone(),
                ScopedCandidate {
                    path,
                    pid: s.pid,
                    expected: applied,
                    volume: applied,
                    lufs,
                    session_only,
                    hotkey,
                    deadline: Instant::now() + Duration::from_secs(5),
                    reported: false,
                },
            );
        }
    }

    fn measure(&mut self, m: &impl Mixer, ss: &mut [AudioSession], rules: &ExclusionRules) {
        self.starting
            .retain(|p, k| self.guard.get(p).is_some_and(|(owner, _)| owner == k));
        let mut steps = Vec::new();
        let mut manual_steps = Vec::new();
        let now = Instant::now();
        let verified_muted: HashSet<_> = ss
            .iter()
            .filter(|s| {
                s.active
                    && s.muted
                    && controllable(s)
                    && !self.uncertain_capture(s.pid)
                    && !self.has_other_active_output(s, ss)
                    && self
                        .initial_jobs
                        .get(&normalize_path(&s.exe_path))
                        .is_some_and(|job| job.key == s.key && job.minute.complete())
            })
            .map(|s| s.key.as_str())
            .collect();
        for job in self.initial_jobs.values_mut() {
            job.pause_settling_for_mute(now, verified_muted.contains(job.key.as_str()));
        }
        let expired: Vec<_> = self
            .initial_jobs
            .iter()
            .filter(|(path, job)| {
                now >= job.deadline
                    && job.verified_settle_mute_at.is_none()
                    && !self.remeasure.contains(*path)
                    && !self
                        .pending_volume_feedback
                        .values()
                        .any(|candidate| &candidate.path == *path)
            })
            .map(|(path, job)| (path.clone(), job.key.clone()))
            .collect();
        for (path, key) in expired {
            self.initial_jobs.remove(&path);
            self.initial_suppressed.insert(key);
            self.starting.remove(&path);
            self.clear_measurement(&path);
            // apply() releases only our unchanged temporary gain.
            self.reasons
                .insert(path, "初回計測を中止しました（時間切れ）".into());
        }
        if !self.armed || self.cfg.bypass || !self.cfg.level_setup_completed {
            return;
        }
        let mut seen = HashSet::new();
        let mut active_counts = HashMap::new();
        for s in ss.iter().filter(|s| s.active) {
            *active_counts.entry(s.pid).or_insert(0usize) += 1;
        }
        let current_keys: HashSet<_> = ss.iter().map(|current| &current.key).collect();
        for (key, (device, _, _, pid, active)) in &self.session_devices {
            if *active && self.endpoint_may_be_active(device) && !current_keys.contains(key) {
                *active_counts.entry(*pid).or_default() += 1;
            }
        }
        let ambiguous: Vec<_> = self
            .scoped_remeasure
            .iter()
            .filter(|(_, (pid, _, _))| active_counts.get(pid).is_some_and(|count| *count > 1))
            .map(|(path, (pid, _, _))| (path.clone(), *pid))
            .collect();
        for (path, pid) in ambiguous {
            let message = "再計測を中止しました（同じゲームが複数の再生先を使用中）";
            if self.pending_hotkey.contains(&path) {
                self.feedback(pid, message);
            }
            self.clear_request(&path);
            self.reasons.insert(path, message.into());
        }
        self.choose_game_capture(ss, &active_counts, Instant::now(), rules);
        for (index, s) in ss
            .iter()
            .enumerate()
            .filter(|(_, s)| controllable(s) && s.active && !s.muted && s.volume > 0.)
        {
            let p = normalize_path(&s.exe_path);
            if self.volume_preview.contains_key(&s.key)
                || self.uncertain_capture(s.pid)
                || active_counts.get(&s.pid).is_some_and(|count| *count > 1)
            {
                continue;
            }
            let explicit = self.remeasure.contains(&p);
            let total = if explicit {
                self.manual_totals
                    .get(&p)
                    .copied()
                    .unwrap_or(self.cfg.initial_sample_count)
            } else {
                self.initial_total(&p, &s.key)
            };
            let scoped = self.scoped_remeasure.get(&p);
            if self.manual_jobs.get(&p).is_some_and(|job| job.key != s.key)
                || scoped.is_some_and(|(pid, key, _)| *pid != s.pid || *key != s.key)
                || self
                    .game_capture_choice
                    .get(&p)
                    .is_some_and(|choice| choice.key != s.key)
                || (!explicit
                    && (self.session_override.contains_key(&s.key)
                        || self.prefers_mixer_volume(&s.key)))
                || self
                    .pending_volume_feedback
                    .values()
                    .any(|candidate| candidate.path == p)
            {
                continue;
            }
            if rules.matches(&p) {
                continue;
            }
            let starting = self.starting.get(&p).is_some_and(|key| *key == s.key);
            let single = !explicit && self.initial_capture_safe(&p, &s.key, ss);
            if !explicit
                && (self.initial_suppressed.contains(&s.key)
                    || !single
                    || self
                        .initial_jobs
                        .get(&p)
                        .is_some_and(|job| job.key != s.key))
            {
                continue;
            }
            if self.first_write_conflicts.contains_key(&s.key)
                || (!explicit && self.starting.contains_key(&p) && (!starting || !single))
                || (!explicit
                    && !single
                    && self
                        .cfg
                        .games
                        .get(&p)
                        .is_some_and(|g| new_game_trim(g, s.volume)))
            {
                continue;
            }
            let Some(g) = self
                .cfg
                .games
                .get_mut(&p)
                .filter(|g| g.enabled && (explicit || g.manual_volume.is_none()))
            else {
                continue;
            };
            let target = g.target_lufs.unwrap_or(self.cfg.target_lufs);
            if !explicit && !new_game_trim(g, s.volume) {
                continue;
            }
            if !seen.insert(p.clone()) || self.retry.get(&p).is_some_and(|t| *t > Instant::now()) {
                continue;
            }
            if !self
                .streams
                .get(&p)
                .is_some_and(|st| st.key == s.key && st.pid == s.pid)
            {
                self.streams.remove(&p);
                self.baseline.remove(&p);
                if !explicit && self.guard.get(&p).is_some_and(|(key, _)| *key != s.key) {
                    self.guard.remove(&p);
                }
                match Stream::new(s) {
                    Ok(Some(st)) => {
                        self.retry.remove(&p);
                        self.streams.insert(p.clone(), st);
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        self.status = e;
                        self.retry
                            .insert(p, Instant::now() + Duration::from_secs(5));
                        continue;
                    }
                }
            }
            let session_only = scoped.is_some_and(|(_, _, session_only)| *session_only)
                || (scoped.is_some() && self.has_same_game_sibling(&p, &s.key, ss))
                || !self.reference_inventory_complete;
            let st = self.streams.get_mut(&p).unwrap();
            match st.levels(s.volume) {
                Ok(()) => {}
                Err(e) => {
                    self.status = e;
                    self.streams.remove(&p);
                    self.retry
                        .insert(p, Instant::now() + Duration::from_secs(5));
                    continue;
                }
            };
            let base = self.temporary.get(&s.key).map_or(s.volume, |(_, v, _)| *v);
            let original = *self.baseline.entry(p.clone()).or_insert(base);
            if !explicit {
                let now = Instant::now();
                let fresh = st.captured_at.is_some_and(|at| {
                    now.saturating_duration_since(at) <= Duration::from_millis(225)
                });
                let hops = if fresh {
                    st.initial_hops.as_slice()
                } else {
                    &[]
                };
                let heard = hops.iter().any(|hop| hop.audible);
                if heard && let Some(choice) = self.game_capture_choice.get_mut(&p) {
                    choice.last_progress = now;
                }
                let can_start =
                    !self.guard.contains_key(&p) && self.temporary.len() < 4096 && heard;
                if !starting && !can_start {
                    continue;
                }
                let job = self
                    .initial_jobs
                    .entry(p.clone())
                    .or_insert_with(|| InitialJob::new(s.key.clone(), now, total));
                if let Some(step) = job.candidate(InitialPoll {
                    now,
                    started: starting,
                    hops,
                    raw_audible: fresh && st.source_window_ready && st.meter.recent_audible(),
                    unsettled: st.source_unsettled,
                    current: s.volume,
                    original,
                    target,
                    floor: self.cfg.min_volume,
                }) {
                    steps.push((index, p, step, st.captured_at));
                }
                continue;
            }
            let now = Instant::now();
            let fresh = st
                .captured_at
                .is_some_and(|at| now.saturating_duration_since(at) <= Duration::from_millis(225));
            let hops = if fresh {
                st.initial_hops.as_slice()
            } else {
                &[]
            };
            if self.guard.get(&p).is_some_and(|(key, _)| *key != s.key)
                || !self.manual_jobs.contains_key(&p)
                    && (!hops.iter().any(|hop| hop.audible) || self.temporary.len() >= 4096)
            {
                continue;
            }
            let job = self
                .manual_jobs
                .entry(p.clone())
                .or_insert_with(|| InitialJob::new(s.key.clone(), now, total));
            let was_complete = job.minute.complete();
            if let Some(step) = job.candidate(InitialPoll {
                now,
                started: starting,
                hops,
                raw_audible: fresh && st.source_window_ready && st.meter.recent_audible(),
                unsettled: st.source_unsettled,
                current: s.volume,
                original: 1.0,
                target,
                floor: self.cfg.min_volume,
            }) {
                manual_steps.push((index, p.clone(), step, st.captured_at, session_only));
            }
            if !was_complete && job.minute.complete() {
                self.remeasure_deadlines.insert(p.clone(), job.deadline);
            }
        }
        self.streams.retain(|p, _| seen.contains(p));
        self.baseline.retain(|p, _| seen.contains(p));
        for (index, path, step, received, session_only) in manual_steps {
            self.apply_manual_trial(m, &mut ss[index], path, step, received, session_only);
        }
        for (index, path, step, received) in steps {
            self.apply_start(m, &mut ss[index], path, step, received);
        }
    }

    fn view(&self, ss: &[AudioSession], fg: &Foreground) -> View {
        let rules = ExclusionRules::new(&self.cfg);
        let is_excluded = |p: &str| rules.matches(p);
        let mut game_blocks = HashMap::new();
        let mut v = View {
            settings: self.cfg.clone(),
            audible_sessions: self.audible_recency.order.clone(),
            foreground_feedback: self.foreground_feedback.clone(),
            can_undo_sessions: ss
                .iter()
                .filter(|s| {
                    let path = normalize_path(&s.exe_path);
                    self.armed
                        && !self.cfg.bypass
                        && self.cfg.level_setup_completed
                        && !is_excluded(&path)
                        && self.cfg.games.get(&path).is_some_and(|g| g.enabled)
                        && (self.undo_baseline(s, &path).is_some()
                            || self.can_cancel_unadjusted_initial(s, &path)
                            || self.can_cancel_manual_trial(s, &path))
                })
                .map(|s| s.key.clone())
                .collect(),
            can_undo: self
                .cfg
                .games
                .iter()
                .filter(|(p, g)| {
                    self.armed
                        && !self.cfg.bypass
                        && self.cfg.level_setup_completed
                        && g.enabled
                        && !is_excluded(p)
                        && self.undo.contains_key(*p)
                        && ss.iter().any(|s| self.undo_baseline(s, p).is_some())
                })
                .map(|(p, _)| p.clone())
                .collect(),
            reasons: self.reasons.clone(),
            progress: self
                .manual_totals
                .keys()
                .map(|p| {
                    (
                        p.clone(),
                        self.manual_jobs
                            .get(p)
                            .map_or(0, |job| job.minute.sample_count()),
                    )
                })
                .chain(
                    self.initial_jobs
                        .iter()
                        .filter(|(p, _)| !self.remeasure.contains(*p))
                        .map(|(p, job)| (p.clone(), job.minute.sample_count())),
                )
                .collect(),
            calibration_total: self
                .manual_totals
                .iter()
                .map(|(p, total)| (p.clone(), *total))
                .chain(
                    self.initial_jobs
                        .iter()
                        .filter(|(p, _)| !self.remeasure.contains(*p))
                        .map(|(p, job)| (p.clone(), job.total)),
                )
                .collect(),
            measurement_session_keys: self
                .streams
                .iter()
                .map(|(path, stream)| (path.clone(), stream.key.clone()))
                .chain(
                    self.initial_jobs
                        .iter()
                        .map(|(path, job)| (path.clone(), job.key.clone())),
                )
                .chain(
                    self.game_capture_choice
                        .iter()
                        .map(|(path, choice)| (path.clone(), choice.key.clone())),
                )
                .chain(
                    self.scoped_remeasure
                        .iter()
                        .map(|(path, (_, key, _))| (path.clone(), key.clone())),
                )
                .collect(),
            armed: self.armed,
            bypass: self.cfg.bypass,
            slider_revision: self.slider_revision,
            status: self.status.clone(),
            save_error: self.save_error.clone(),
            ..Default::default()
        };
        for s in ss.iter().filter(|s| valid(s)) {
            let p = normalize_path(&s.exe_path);
            let g = self.cfg.games.get(&p);
            let enabled = controllable(s) && g.is_some_and(|g| g.enabled) && !is_excluded(&p);
            let target_lufs = g
                .and_then(|g| g.target_lufs)
                .unwrap_or(self.cfg.target_lufs);
            let label = name(s);
            if enabled
                && foreground(s, fg)
                && s.active
                && !s.muted
                && g.is_some_and(|g| g.fixed_volume.is_none() && g.manual_volume.is_none())
                && let Some(job) = self.initial_jobs.get(&p).filter(|job| job.key == s.key)
            {
                v.overlay = Some(OverlayView {
                    pid: s.pid,
                    exe_path: s.exe_path.clone(),
                    name: label.clone(),
                    samples: job.minute.sample_count(),
                    total: job.total,
                    target_lufs,
                    remeasuring: false,
                    waiting: None,
                });
            }
            let exact = controllable(s);
            let block = self.session_remeasure_block_for(s, ss, &p, || is_excluded(&p));
            if exact && s.active && g.is_some() {
                let reason = game_blocks
                    .entry(p.clone())
                    .or_insert(Some(RemeasureBlock::Unavailable));
                match block {
                    None => *reason = None,
                    Some(block)
                        if reason.is_some()
                            && (!matches!(block, RemeasureBlock::Zero)
                                || matches!(reason, Some(RemeasureBlock::Unavailable))) =>
                    {
                        *reason = Some(block)
                    }
                    _ => {}
                }
            }
            let remeasure_block = block.map(RemeasureBlock::message);
            let session_fixed = exact && self.session_override.contains_key(&s.key);
            let mixer_priority = self.armed
                && enabled
                && self.cfg.level_setup_completed
                && !self.cfg.bypass
                && !session_fixed
                && g.is_some_and(|g| g.manual_volume.is_none())
                && !self.pending_undo.contains_key(&s.key)
                && !self.pending_volume_feedback.contains_key(&s.key)
                && !(self.remeasure.contains(&p)
                    && self
                        .scoped_remeasure
                        .get(&p)
                        .is_none_or(|(_, key, _)| *key == s.key))
                && self.prefers_mixer_volume(&s.key);
            let session_reason = if exact && self.pending_volume_feedback.contains_key(&s.key) {
                Some("計測完了・音量を反映中".into())
            } else if exact
                && self
                    .scoped_remeasure
                    .get(&p)
                    .is_some_and(|(pid, key, _)| *pid == s.pid && *key == s.key)
            {
                let reason = if self.cfg.bypass {
                    "再計測一時停止（バイパス中も制限時間は進みます）"
                } else if !s.active
                    || s.muted
                    || s.volume <= 0.
                    || self.uncertain_capture(s.pid)
                    || self.retry.contains_key(&p)
                    || v.progress.get(&p).is_none_or(|n| *n == 0)
                {
                    "再計測待ち（音声待ち）"
                } else {
                    "この再生セッションを再計測中"
                };
                Some(reason.into())
            } else if session_fixed {
                Some("この再生セッションの音量を固定".into())
            } else if mixer_priority {
                Some("Windows のミキサー設定を優先".into())
            } else {
                None
            };
            v.sessions.push(SessionView {
                identity_verified: exact,
                reference_lufs: if exact {
                    self.session_reference_lufs(&p, &s.key, ss)
                } else {
                    None
                },
                session_fixed,
                mixer_priority,
                session_reason,
                remeasure_block,
                key: s.key.clone(),
                exe_path: s.exe_path.clone(),
                name: label,
                device: s.device_name.clone(),
                volume: s.volume,
                muted: s.muted,
                auto_muted: self.mutes.owns(s),
                active: s.active,
                enabled,
                mute_when_inactive: g.is_some_and(|g| g.mute_when_inactive),
                target_lufs,
            });
        }
        for path in self.cfg.games.keys() {
            if let Some(reason) = game_blocks
                .get(path)
                .copied()
                .unwrap_or(Some(RemeasureBlock::Unavailable))
            {
                v.game_remeasure_block
                    .insert(path.clone(), reason.message());
            }
        }
        for path in &self.remeasure {
            let available = ss.iter().any(|s| {
                valid(s)
                    && s.active
                    && !s.muted
                    && s.volume > 0.
                    && normalize_path(&s.exe_path) == *path
            });
            let reason = if self.cfg.bypass {
                "再計測一時停止（バイパス中も制限時間は進みます）"
            } else if self.retry.contains_key(path) && available {
                "再計測待ち（音声取得を再試行）"
            } else if !available || v.progress.get(path).is_none_or(|n| *n == 0) {
                "再計測待ち（音声待ち）"
            } else {
                "再計測中"
            };
            v.reasons.insert(path.clone(), reason.into());
        }
        for candidate in self.pending_volume_feedback.values() {
            v.reasons
                .insert(candidate.path.clone(), "計測完了・音量を反映中".into());
        }
        if self
            .pending_volume_feedback
            .values()
            .any(|candidate| !candidate.reported)
        {
            v.status = "計測完了・音量を反映中".into();
        }
        if let Some(pending) = self.pending_overlay(ss, fg) {
            v.overlay = Some(pending);
        }
        v
    }

    /// A user-requested measurement stays pending across gaps in audio/session
    /// availability. Only the current matching foreground window may display it.
    fn pending_overlay(&self, ss: &[AudioSession], fg: &Foreground) -> Option<OverlayView> {
        if !self.armed || self.cfg.bypass || !self.cfg.level_setup_completed || fg.0 == 0 || fg.2 {
            return None;
        }
        let foreground_path = normalize_path(&fg.1);
        let p = self.remeasure.get(&foreground_path).or_else(|| {
            ss.iter()
                .filter(|s| valid(s) && s.pid == fg.0)
                .find_map(|s| self.remeasure.get(&normalize_path(&s.exe_path)))
        })?;
        let scoped = self.scoped_remeasure.get(p);
        if scoped.is_some_and(|(pid, _, _)| *pid != fg.0) {
            return None;
        }
        let game = self
            .cfg
            .games
            .get(p)
            .filter(|g| g.enabled && !excluded(&self.cfg, p))?;
        let usable = ss.iter().any(|s| {
            valid(s)
                && s.active
                && !s.muted
                && s.volume > 0.
                && normalize_path(&s.exe_path) == *p
                && scoped.is_none_or(|(pid, key, _)| *pid == s.pid && *key == s.key)
        });
        let samples = self
            .manual_jobs
            .get(p)
            .map_or(0, |job| job.minute.sample_count());
        let waiting = if !usable {
            Some("audio_session_unavailable")
        } else if self.retry.contains_key(p) {
            Some("capture_retry")
        } else if samples == 0 {
            Some("waiting_for_audio")
        } else {
            None
        };
        let name = if game.display_name.is_empty() {
            p.rsplit(['\\', '/']).next().unwrap_or(p).to_owned()
        } else {
            game.display_name.clone()
        };
        Some(OverlayView {
            pid: fg.0,
            exe_path: p.clone(),
            name,
            samples,
            total: self
                .manual_totals
                .get(p)
                .copied()
                .unwrap_or(self.cfg.initial_sample_count),
            target_lufs: game.target_lufs.unwrap_or(self.cfg.target_lufs),
            remeasuring: true,
            waiting,
        })
    }
}

struct ObservedScan {
    sessions: Vec<AudioSession>,
    complete: HashSet<String>,
    catalog: Option<HashSet<String>>,
    uncertainty: HashSet<Option<u32>>,
    fresh_catalog: bool,
}

impl ObservedScan {
    fn collect(audio: &mut AudioBackend, fresh_catalog: bool) -> Result<Self, String> {
        let (sessions, complete) = if fresh_catalog {
            audio.scan_fresh_with_coverage()?
        } else {
            audio.scan_with_coverage()?
        };
        Ok(Self {
            sessions,
            complete,
            catalog: audio.authoritative_active_endpoint_ids(),
            uncertainty: audio.capture_uncertainty.clone(),
            fresh_catalog,
        })
    }

    fn observe(self, state: &mut Controller) -> (Vec<AudioSession>, HashSet<String>, bool) {
        state.active_endpoint_catalog = self.catalog;
        state.capture_uncertainty = self.uncertainty;
        if state.active_endpoint_catalog.is_none() {
            state.capture_uncertainty.insert(None);
        }
        let complete_inventory = self.fresh_catalog
            && state
                .active_endpoint_catalog
                .as_ref()
                .is_some_and(|ids| ids.is_subset(&self.complete));
        state.observe_sessions(&self.sessions, &self.complete, self.fresh_catalog);
        (self.sessions, self.complete, complete_inventory)
    }
}

fn refresh_external_observation(
    scan: ObservedScan,
    state: &mut Controller,
    refresh: impl FnOnce() -> Result<ObservedScan, String>,
) -> Result<ObservedScan, String> {
    if !scan.fresh_catalog
        && !state.cfg.bypass
        && scan
            .sessions
            .iter()
            .any(|s| state.observed_external_volume(s))
    {
        // Only observed releases carry over from the discarded snapshot.
        // Missing rows alone do not prove the mute owner is gone.
        state.mutes.reconcile(&scan.sessions, &HashSet::new());
        // Revoke exact Undo ownership on observed evidence, even if refresh
        // fails or the level returns to its previous value before refresh.
        let covered = scan
            .catalog
            .as_ref()
            .is_some_and(|ids| ids.is_subset(&scan.complete));
        for s in scan.sessions.iter().filter(|s| controllable(s)) {
            if state.observed_external_volume(s) {
                let path = normalize_path(&s.exe_path);
                if state.session_only_scope(&path, &s.key, &scan.sessions, covered) {
                    state
                        .external_session_only
                        .insert(s.key.clone(), s.device_id.clone());
                }
                if let Some((last, _, _)) = state.temporary.remove(&s.key) {
                    // Do not recover the old baseline or reapply a game pin
                    // if the refresh sees the old mixer value.
                    // If the external value persists, observe_sessions will
                    // replace this provisional session pin with that value.
                    state.session_override.insert(s.key.clone(), last);
                    if state.guard.get(&path).is_some_and(|(key, _)| *key == s.key) {
                        state.guard.remove(&path);
                    }
                }
                state.release_undo_checkpoint(&path, &s.key);
            }
        }
        // Persistent game settings require fresh inventory and mixer values.
        refresh()
    } else {
        Ok(scan)
    }
}

fn observe_scan(
    scan: Result<ObservedScan, String>,
    state: &mut Controller,
) -> Option<(Vec<AudioSession>, bool)> {
    // A real scan can narrow a candidate even when it cannot authorize a write.
    // No scheduled scan means no new evidence; the worker does not call us then.
    match scan {
        Ok(observation) => {
            let confirmed = observation.fresh_catalog && observation.catalog.is_some();
            let (sessions, _, complete) = observation.observe(state);
            state.record_inventory_coverage(complete);
            Some((sessions, confirmed))
        }
        Err(e) => {
            state.record_inventory_coverage(false);
            state.active_endpoint_catalog = None;
            state.reference_inventory_complete = false;
            state.status = e;
            state.streams.clear();
            None
        }
    }
}

fn restore_on_exit<M: Mixer>(
    state: &mut Controller,
    mixer: &mut M,
    mut scan: impl FnMut(&mut M) -> Result<ObservedScan, String>,
) -> Result<(), String> {
    if !state.armed {
        return Ok(());
    }
    // Only fresh observations may be restored; retry incomplete endpoints once.
    let mut error = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(80));
        }
        match scan(mixer) {
            Ok(observation) => {
                let (mut fresh, complete, _) = observation.observe(state);
                state.status.clear();
                state.apply(mixer, &mut fresh, &Foreground::default(), true);
                let unresolved =
                    !state.temporary.is_empty()
                        || state.mutes.owners.iter().any(|(id, instances)| {
                            !instances.is_empty() && !complete.contains(&id.0)
                        });
                if state.status.is_empty() && !unresolved {
                    return Ok(());
                }
                error = if state.status.is_empty() {
                    tr(
                        "復元対象の音声デバイスを確認できませんでした",
                        "Could not identify the audio device to restore",
                    )
                    .into()
                } else {
                    state.status.clone()
                };
            }
            Err(_) if !state.has_owned_effects() => return Ok(()),
            Err(e) => error = e,
        }
    }
    Err(tf!(
        "終了時にミキサーを復元できませんでした: {error}",
        "Could not restore the mixer on exit: {error}"
    ))
}

struct LauncherDiscovery {
    worker: Option<std::thread::JoinHandle<config::LauncherInventory>>,
    requested: bool,
    retry_at: Option<Instant>,
}

impl Default for LauncherDiscovery {
    fn default() -> Self {
        Self {
            worker: None,
            requested: true,
            retry_at: None,
        }
    }
}

impl LauncherDiscovery {
    fn request(&mut self) {
        self.requested = true;
    }

    fn failed(&mut self, now: Instant) {
        self.requested = true;
        self.retry_at = Some(now + Duration::from_secs(5));
    }

    fn tick(
        &mut self,
        enabled: bool,
        now: Instant,
        spawn: impl FnOnce() -> std::io::Result<std::thread::JoinHandle<config::LauncherInventory>>,
    ) -> Option<config::LauncherInventory> {
        let mut result = None;
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            match self.worker.take().expect("finished worker").join() {
                Ok(exes) if enabled && !self.requested => result = Some(exes),
                Ok(_) => {}
                Err(_) => self.failed(now),
            }
        }
        if enabled
            && self.requested
            && self.worker.is_none()
            && self.retry_at.is_none_or(|deadline| now >= deadline)
        {
            match spawn() {
                Ok(worker) => {
                    self.worker = Some(worker);
                    self.requested = false;
                    self.retry_at = None;
                }
                Err(_) => self.failed(now),
            }
        }
        result
    }
}

fn submit_settings_if_due(
    state: &mut Controller,
    saver: &mut worker_io::ConfigWriter,
    now: Instant,
    save_at: &mut Instant,
) -> bool {
    if !state.dirty || now < *save_at {
        return false;
    }
    *save_at = now + Duration::from_millis(500);
    match saver.submit(&state.cfg) {
        Ok(true) => state.dirty = false,
        Ok(false) => {}
        Err(e) => return state.observe_save_result(Some(Err(e))),
    }
    false
}

fn before_session_scan<T>(
    state: &mut Controller,
    saver: &mut worker_io::ConfigWriter,
    now: Instant,
    save_at: &mut Instant,
    changed: &mut bool,
    scan: impl FnOnce(&mut Controller) -> T,
) -> T {
    // Hand due settings to the writer before synchronous driver calls.
    *changed |= submit_settings_if_due(state, saver, now, save_at);
    scan(state)
}

pub fn run(
    path: PathBuf,
    armed: bool,
    cmd: Receiver<Command>,
    view: ViewSender,
) -> Result<(), String> {
    let mut provisional = crate::update_install::is_provisional();
    let mut state = Controller {
        cfg: if armed && !provisional {
            config::load(&path)?
        } else {
            config::load_read_only(&path)?
        },
        armed: armed && !provisional,
        ..Default::default()
    };
    crate::i18n::apply(state.cfg.language);
    let mut audio = AudioBackend::new()?;
    let mut saver = worker_io::ConfigWriter::start(path.clone())?;
    let mut launchers = LauncherDiscovery::default();

    let mut sessions = Vec::new();
    let mut scan_at = Instant::now();
    let mut publish_at = scan_at;
    let mut save_at = scan_at;
    let mut pending = None;
    let mut last = None;
    let mut publish_view = true;
    let mut healthy = false;
    'worker: loop {
        let mut activated_now = false;
        if provisional {
            // Discard non-shutdown commands received during the preceding
            // provisional wait, including the iteration that observes COMMIT.
            if matches!(pending.take(), Some(Command::Shutdown)) {
                break 'worker;
            }
            if crate::update_install::activation_status()? {
                provisional = false;
                activated_now = true;
                state.armed = armed;
                scan_at = Instant::now();
            } else {
                // The hidden startup UI cannot submit actions. Still discard
                // anything except Shutdown until the helper commits.
                if cmd.try_iter().any(|c| matches!(c, Command::Shutdown)) {
                    break 'worker;
                }
            }
        }
        let now = Instant::now();
        let mut changed = activated_now || pending.is_some();
        changed |= state.observe_save_result(saver.poll());
        // Give periodic mixer and measurement work a turn even during UI drag floods.
        const MAX_COMMANDS_PER_TICK: usize = 32;
        let mut budget = MAX_COMMANDS_PER_TICK;
        let mut batch = pending
            .take()
            .into_iter()
            .chain(
                cmd.try_iter()
                    .take(if provisional { 0 } else { usize::MAX }),
            )
            .peekable();
        while budget > 0
            && let Some(c) = batch.peek()
        {
            match c {
                Command::Shutdown => break 'worker,
                Command::SetGlobalTarget(_, _) => {
                    state.change(batch.next().unwrap(), if healthy { &sessions } else { &[] });
                    budget -= 1;
                    changed = true;
                }
                Command::ToggleBypass if !state.cfg.bypass => {
                    state.change(batch.next().unwrap(), &sessions);
                    budget -= 1;
                    if healthy {
                        let fg = audio.foreground();
                        state.apply(&audio, &mut sessions, &fg, false);
                    }
                    changed = true;
                }
                _ => break,
            }
        }
        let mut confirmed_coverage = false;
        if now >= scan_at {
            // Narrow the inventory-staleness window while explicitly measuring.
            // An output can still start between this scan and the end of capture.
            let fresh = !state.remeasure.is_empty() || !state.pending_volume_feedback.is_empty();
            let scan = before_session_scan(
                &mut state,
                &mut saver,
                now,
                &mut save_at,
                &mut changed,
                |state| {
                    ObservedScan::collect(&mut audio, fresh).and_then(|scan| {
                        refresh_external_observation(scan, state, || {
                            ObservedScan::collect(&mut audio, true)
                        })
                    })
                },
            );
            if let Some((observed, confirmed)) = observe_scan(scan, &mut state) {
                sessions = observed;
                confirmed_coverage = confirmed;
                healthy = true;
            } else {
                healthy = false;
            }
            scan_at = Instant::now() + Duration::from_millis(if armed { 850 } else { 1500 });
        }
        let fg = audio.foreground();
        // try_iter() can see new commands after scan returns; an earlier peek()
        // may have cached the previously empty queue.
        for c in batch
            .chain(
                cmd.try_iter()
                    .take(if provisional { 0 } else { usize::MAX }),
            )
            .take(budget)
        {
            if matches!(c, Command::Shutdown) {
                break 'worker;
            }
            changed = true;
            match c {
                Command::SetSessionMute(key, target) => {
                    state.manual_session_mute(
                        &audio,
                        if healthy { &mut sessions } else { &mut [] },
                        &fg,
                        &key,
                        target,
                    );
                    scan_at = Instant::now();
                }
                _ => {
                    if matches!(c, Command::SetAudioScope(_) | Command::SetLanguage(_)) {
                        save_at = now;
                    }
                    if matches!(c, Command::ToggleAutoDetect) && !state.cfg.auto_detect_dirs {
                        launchers.request();
                    }
                    state.change(c, if healthy { &sessions } else { &[] });
                }
            }
        }
        if let Some(inventory) = launchers.tick(
            !provisional && state.cfg.auto_detect_dirs,
            Instant::now(),
            || {
                std::thread::Builder::new()
                    .name("launcher-discovery".into())
                    .spawn(config::discover_launchers)
            },
        ) {
            state.launchers = inventory;
            scan_at = Instant::now();
        }
        state.expire_remeasurements();
        if healthy {
            if confirmed_coverage {
                state.confirm_scoped_results(&audio, &mut sessions);
            }
            let rules = ExclusionRules::new(&state.cfg);
            state.apply_with_rules(&audio, &mut sessions, &fg, false, &rules);
            state.start_ready_measurements(&sessions);
            let pending_before = state.pending_volume_feedback.len();
            state.measure(&audio, &mut sessions, &rules);
            if state.pending_volume_feedback.len() > pending_before {
                scan_at = Instant::now();
            }
        }
        changed |= submit_settings_if_due(&mut state, &mut saver, now, &mut save_at);
        if publish_view && (now >= publish_at || changed) {
            let mut next = state.view(&sessions, &fg);
            next.healthy = healthy;
            next.activated = !provisional;
            if view.has_pending_ready() || last.as_ref() != Some(&next) {
                // Main drops the view receiver before enqueueing Shutdown.
                // Still drain commands in order, or exit if command senders disconnect.
                match view.publish(&next) {
                    Publish::Published => last = Some(next),
                    Publish::Busy => {}
                    Publish::Closed => publish_view = false,
                }
            }
            publish_at = now + Duration::from_millis(150);
        }
        let wait = if !armed {
            500
        } else if state.streams.is_empty() {
            150
        } else {
            50
        };
        match cmd.recv_timeout(Duration::from_millis(wait)) {
            Ok(c) => pending = Some(c),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    finish_shutdown(saver, &mut state, |state| {
        restore_on_exit(state, &mut audio, |audio| {
            ObservedScan::collect(audio, true)
        })
    })
}

fn finish_shutdown(
    saver: worker_io::ConfigWriter,
    state: &mut Controller,
    restore: impl FnOnce(&mut Controller) -> Result<(), String>,
) -> Result<(), String> {
    // Commands before Shutdown have been applied. Give their latest settings
    // to the writer before any driver call can stall restoration.
    let pending = saver.enqueue_final(&state.cfg, std::mem::take(&mut state.dirty));
    let restored = restore(state);
    let saved = pending.finish(state.dirty.then_some(&state.cfg));
    match (restored, saved) {
        (Err(r), Err(e)) => Err(format!("{r}; {e}")),
        (Err(e), _) | (_, Err(e)) => Err(e),
        _ => Ok(()),
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn language_round_trip_preserves_legacy_settings() {
        use crate::i18n::LanguagePreference::*;
        let path = config::fixture_dir("language").join("config.json");
        std::fs::write(
            &path,
            r#"{"target_lufs":-28.0,"game_dirs":[],"custom_value":7}"#,
        )
        .unwrap();
        let mut state = Controller {
            cfg: config::load(&path).unwrap(),
            ..Default::default()
        };
        assert_eq!(state.cfg.language, Auto);
        for pref in [En, Ja, Auto] {
            state.change(Command::SetLanguage(pref), &[]);
            assert!(state.dirty);
            config::save(&path, &state.cfg).unwrap();
            state.dirty = false;
            let saved = config::load_read_only(&path).unwrap();
            assert_eq!(saved.language, pref);
            assert_eq!(saved.target_lufs, -28.0);
            assert_eq!(saved.extra["custom_value"], 7);
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn distinguishes_unicode_space_in_windows_names() {
        let mut state = Controller::default();
        state.cfg.game_dirs.clear();
        let dir = r"C:\Games";
        let wide_dir = format!("{dir}\u{3000}");
        let exe = r"C:\Games\game.exe";
        let wide_exe = "C:\\Games\\\u{3000}game.exe";
        state.preference(&Command::AddDir(wide_dir.clone()), &[]);
        assert_eq!(
            state.cfg.game_dirs.as_slice(),
            std::slice::from_ref(&wide_dir)
        );
        assert!(discovered(
            &state.cfg,
            &normalize_path(&format!("{wide_dir}\\game.exe"))
        ));
        assert!(!discovered(&state.cfg, &normalize_path(exe)));
        state.preference(&Command::AddDir(format!("  {dir}  ")), &[]);
        state.preference(&Command::AddDir(" \t ".into()), &[]);
        state.preference(&Command::AddIgnore("\u{3000}game.exe".into()), &[]);
        let path = config::fixture_dir("unicode-space").join("config.json");
        config::save(&path, &state.cfg).unwrap();
        state.cfg = config::load(&path).unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        assert_eq!(state.cfg.game_dirs, [wide_dir.clone(), String::from(dir)]);
        assert!(excluded(&state.cfg, &normalize_path(wide_exe)));
        assert!(!excluded(&state.cfg, &normalize_path(exe)));
        state.preference(&Command::RemoveIgnore("game.exe".into()), &[]);
        assert!(excluded(&state.cfg, &normalize_path(wide_exe)));
        state.preference(&Command::RemoveIgnore("\u{3000}game.exe".into()), &[]);
        assert!(!excluded(&state.cfg, &normalize_path(wide_exe)));
        state.preference(&Command::RemoveDir(wide_dir), &[]);
        assert_eq!(state.cfg.game_dirs, [dir]);
    }

    use super::*;
    use std::cell::{Cell, RefCell};
    #[derive(Default)]
    struct Mock {
        fail_volume_once: Cell<bool>,
        fail_confirmation_once: Cell<bool>,
        external_volume_once: Cell<bool>,
        volumes: RefCell<Vec<f32>>,
        mutes: RefCell<Vec<bool>>,
        mute_result: Cell<Option<Result<bool, String>>>,
    }
    impl Mixer for Mock {
        fn confirmed_volume(&self, _: &str, expected: f32) -> Result<f32, VolumeWriteError> {
            if self.fail_confirmation_once.replace(false) {
                return Err("transient read error".to_string().into());
            }
            Ok(expected)
        }
        fn volume(&self, _: &str, _: f32, v: f32) -> Result<(), VolumeWriteError> {
            if self.external_volume_once.replace(false) {
                return Err(VolumeWriteError::ExternalChange);
            }
            if self.fail_volume_once.replace(false) {
                return Err("temporary mixer error".to_string().into());
            }
            self.volumes.borrow_mut().push(v);
            Ok(())
        }
        fn mute(&self, _: &str, v: bool) -> Result<bool, String> {
            if let Some(result) = self.mute_result.take() {
                return result;
            }
            self.mutes.borrow_mut().push(v);
            Ok(true)
        }
    }
    const EXE: &str = r"C:\GVKTest\Example.exe";
    fn session(key: &str, muted: bool) -> AudioSession {
        AudioSession {
            key: key.into(),
            pid: 1234567,
            exe_path: EXE.into(),
            display_name: "Game".into(),
            device_id: "device".into(),
            device_name: "dev".into(),
            session_id: "session".into(),
            instance_id: key.into(),
            volume: 0.8,
            muted,
            active: true,
            audible: false,
        }
    }
    fn state() -> Controller {
        let mut c = Controller {
            armed: true,
            ..Default::default()
        };
        c.cfg.level_setup_completed = true;
        c.cfg.games.insert(
            normalize_path(EXE),
            GameSettings {
                enabled: true,
                mute_when_inactive: true,
                ..Default::default()
            },
        );
        c
    }

    #[test]
    fn audible_recency_tracks_onsets_and_falls_back_after_sessions_exit() {
        let mut c = Controller::default();
        let mut a = session("a", false);
        let mut b = session("b", false);
        b.exe_path = r"C:\GVKTest\Other.exe".into();
        let mut sibling = session("sibling", false);
        let snapshot = |c: &mut Controller, sessions: &[AudioSession]| {
            c.scanned(sessions);
            c.view(sessions, &fg()).audible_sessions
        };

        assert!(snapshot(&mut c, &[a.clone(), b.clone()]).is_empty());
        a.audible = true;
        assert_eq!(snapshot(&mut c, &[a.clone(), b.clone()]), ["a"]);
        b.audible = true;
        assert_eq!(snapshot(&mut c, &[a.clone(), b.clone()]), ["b", "a"]);
        assert_eq!(snapshot(&mut c, &[b.clone(), a.clone()]), ["b", "a"]);
        sibling.audible = true;
        b.audible = false;
        assert_eq!(
            snapshot(&mut c, &[a.clone(), b.clone(), sibling]),
            ["sibling", "a", "b"]
        );
        a.audible = false;
        assert_eq!(snapshot(&mut c, &[a.clone(), b.clone()]), ["a", "b"]);
        assert_eq!(snapshot(&mut c, &[b]), ["b"]);
        assert!(snapshot(&mut c, &[]).is_empty());
    }

    #[test]
    fn audible_recency_ignores_muted_inactive_and_unverified_sessions() {
        let mut rows = [
            session("mute", true),
            session("inactive", false),
            session("unverified", false),
            session("zero", false),
        ];
        for row in &mut rows {
            row.audible = true;
        }
        rows[1].active = false;
        rows[2].instance_id.clear();
        rows[3].volume = 0.;
        let mut tracker = AudibleRecency::default();
        tracker.observe(&rows);
        assert!(tracker.order.is_empty());
    }
    #[test]
    fn audio_scope_respects_exclusions_control_and_explicit_registration() {
        let mut c = state();
        c.cfg.auto_detect_dirs = false;
        c.cfg.exclude_exes = vec!["CHAT.exe".into(), "C:/Apps/Video.exe".into()];
        let mut rows: Vec<_> = [
            "Player",
            "Chat",
            "Video",
            "Self",
            "System",
            "Unverified",
            "Disabled",
            "Keep",
        ]
        .into_iter()
        .map(|name| {
            let mut s = session(name, false);
            s.exe_path = format!(r"C:\Apps\{name}.exe");
            s
        })
        .collect();
        rows[3].pid = std::process::id();
        rows[4].pid = 0;
        rows[5].instance_id.clear();
        let path = |i: usize| normalize_path(&rows[i].exe_path);
        c.cfg.games.insert(
            path(6),
            GameSettings {
                enabled: false,
                ..Default::default()
            },
        );
        c.scanned(&rows);
        assert!(!c.cfg.games.contains_key(&path(0)));
        c.change(Command::SetAudioScope(true), &rows);
        assert!(c.cfg.apply_to_all_audio_apps && c.cfg.all_audio_apps_prompted);
        for i in 1..6 {
            assert!(!c.cfg.games.contains_key(&path(i)));
        }
        assert!(c.cfg.games[&path(0)].enabled && !c.cfg.games[&path(6)].enabled);
        c.change(Command::SetEnabled(path(7), true), &rows);
        c.change(Command::SetVolume(path(0), 0.31), &rows);
        c.cfg = serde_json::from_str(&serde_json::to_string(&c.cfg).unwrap()).unwrap();
        c.change(Command::SetAudioScope(false), &rows);
        assert!(!c.cfg.games[&path(0)].enabled);
        assert!(c.cfg.games[&path(7)].enabled && c.cfg.games[&normalize_path(EXE)].enabled);
        let mut current = rows.clone();
        c.apply(&Mock::default(), &mut current, &fg(), false);
        assert_eq!(current[0].volume, 0.8);
        c.change(Command::SetAudioScope(true), &rows);
        c.apply(&Mock::default(), &mut current, &fg(), false);
        assert_eq!(current[0].volume, 0.31);
        c.change(Command::AddIgnore(path(0)), &rows);
        assert!(
            !c.view(&rows, &fg())
                .sessions
                .iter()
                .any(|s| s.key == "Player" && s.enabled)
        );
        c.change(Command::SetAudioScope(false), &rows);
        c.change(Command::SetAudioScope(true), &rows);
        current[0].volume = 0.7;
        c.apply(&Mock::default(), &mut current, &fg(), false);
        assert_eq!(current[0].volume, 0.7);
    }

    #[test]
    fn audio_scope_keeps_detected_games_when_returning_to_games_only() {
        let mut c = state();
        c.cfg.games.clear();
        c.cfg.game_dirs.push(r"C:\GVKTest".into());
        let ss = [session("a", false)];
        c.change(Command::SetAudioScope(true), &ss);
        c.change(Command::SetAudioScope(false), &ss);
        assert!(c.cfg.games[&normalize_path(EXE)].enabled);
    }

    #[test]
    fn volume_drag_is_transient_then_commits_and_undo_restores_the_first_value() {
        for live in [true, false] {
            let mut c = state();
            let path = normalize_path(EXE);
            let mut ss = [session("a", false), session("b", false)];
            ss[1].volume = 0.6;
            let m = Mock::default();
            c.scanned(&ss);
            c.dirty = false;
            let slide = |volume, commit| Command::SlideVolume {
                live,
                targets: vec![("a".into(), path.clone())],
                volume,
                commit: if commit { Some(1) } else { None },
            };
            for v in [0.52, 0.33, 0.33] {
                c.change(slide(v, false), &ss);
                c.apply(&m, &mut ss, &fg(), false);
                assert_eq!(ss[0].volume, v);
                assert_eq!(ss[1].volume, if live { 0.6 } else { v });
                assert!(!c.dirty);
                assert!(c.cfg.games[&path].manual_volume.is_none());
            }
            assert_eq!(m.volumes.borrow().len(), if live { 2 } else { 4 });
            c.change(slide(0.33, true), &ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(c.dirty, !live);
            assert_eq!(c.cfg.games[&path].manual_volume, (!live).then_some(0.33));
            assert_eq!(c.session_override.get("a").copied(), live.then_some(0.33));
            assert!(c.undo_baseline(&ss[0], &path).is_some());
            c.change(
                if live {
                    Command::UndoSession("a".into())
                } else {
                    Command::Undo(path.clone())
                },
                &ss,
            );
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!((ss[0].volume, ss[1].volume), (0.8, 0.6));
            c.change(Command::Unlock(path.clone()), &ss);
            assert!(c.session_override.is_empty());
            assert!(c.cfg.games[&path].manual_volume.is_none());
        }
    }

    #[test]
    fn volume_cancel_stale_identity_and_silent_preview_do_not_save_or_retarget() {
        let mut c = state();
        let path = normalize_path(EXE);
        let m = Mock::default();
        let mut ss = [session("a", false)];
        let slide = |key: &str, commit| Command::SlideVolume {
            live: true,
            targets: vec![(key.to_string(), path.clone())],
            volume: 0.1,
            commit: if commit { Some(1) } else { None },
        };
        c.change(slide("a", false), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        c.change(Command::CancelVolumeSlide(1), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.8);
        assert_eq!(*m.volumes.borrow(), [0.1, 0.8]);
        c.change(slide("missing", true), &ss);
        c.armed = false;
        c.change(slide("a", true), &ss);
        assert!(!c.dirty && c.session_override.is_empty());
        c.armed = true;
        c.change(
            Command::SlideVolume {
                live: false,
                targets: vec![(path.clone(), path.clone())],
                volume: 0.12,
                commit: Some(2),
            },
            &[],
        );
        assert_eq!(c.cfg.games[&path].manual_volume, Some(0.12));
    }

    #[test]
    fn initial_trim_requires_unknown_level_and_respects_floor_and_priority() {
        let mut game = GameSettings::default();
        assert!(new_game_trim(&game, 1.));
        let mut c = state();
        c.cfg.prefer_existing_mixer_volume = true;
        let mut row = session("default", false);
        row.volume = 1.;
        c.remember_mixer_baseline(&row);
        assert!(!c.prefers_mixer_volume(&row.key));
        row.volume = START_CAP;
        c.remember_mixer_baseline(&row);
        assert!(!c.prefers_mixer_volume(&row.key));
        let other = session("adjusted", false);
        c.remember_mixer_baseline(&other);
        assert!(c.prefers_mixer_volume(&other.key));
        assert!(new_game_trim(&game, 0.05));
        assert!(!new_game_trim(&game, 0.));
        game.fixed_volume = Some(0.7);
        assert!(!new_game_trim(&game, 1.));
        game.fixed_volume = None;
        game.manual_volume = Some(0.4);
        assert!(!new_game_trim(&game, 1.));
        game.manual_volume = None;
        game.measured_lufs = Some(-17.);
        assert!(!new_game_trim(&game, 1.));
    }

    #[test]
    fn captured_lufs_reconstructs_same_goal_across_session_scalars() {
        let source = -18.26;
        let mut goals = Vec::new();
        for gain in [1.0_f32, 0.5, 0.25] {
            let captured = source + 20. * f64::from(gain).log10();
            assert!((capture_source_lufs(captured, gain) - source).abs() < 1e-10);
            assert_eq!(
                capture_source_lufs(f64::NEG_INFINITY, gain),
                f64::NEG_INFINITY
            );
            let mut estimator = MinuteEstimator::new(150);
            for _ in 0..150 {
                estimator.push(LoudnessHop {
                    momentary_lufs: Some(capture_source_lufs(captured, gain)),
                    audible: true,
                });
            }
            goals.push(crate::dsp::gain_for_target(
                estimator.reference_lufs().unwrap(),
                -30.,
                0.01,
            ));
        }
        assert_eq!(goals, vec![goals[0]; 3]);
        assert!(goals[0] > 0.24 && goals[0] < 0.26);
    }

    #[test]
    fn capture_gain_epoch_drains_crossing_stale_and_gap_batches() {
        let now = Instant::now();
        let batch = Duration::from_millis(40);
        let t = |ms| now + Duration::from_millis(ms);
        let mut state = CaptureGainEpoch::default();
        assert_eq!(
            state.capture(0.5, t(0), false, Some(t(0)), batch),
            (true, None)
        );
        assert_eq!(
            state.capture(0.5, t(120), false, Some(t(120)), batch),
            (false, None)
        );
        assert_eq!(
            state.capture(0.5, t(160), false, Some(t(160)), batch),
            (false, None)
        );
        assert_eq!(
            state.capture(0.5, t(200), false, Some(t(200)), batch),
            (false, Some(0.5))
        );
        assert_eq!(
            state.capture(0.25, t(240), false, Some(t(240)), batch),
            (true, None)
        );
        assert_eq!(
            state.capture(0.25, t(450), false, Some(t(200)), batch),
            (true, None)
        );
        assert_eq!(
            state.capture(0.25, t(480), false, Some(t(480)), batch),
            (false, None)
        );
        assert_eq!(
            state.capture(0.25, t(520), false, Some(t(520)), batch),
            (false, Some(0.25))
        );
        assert_eq!(
            state.capture(0.25, t(560), true, Some(t(560)), batch),
            (true, None)
        );
        assert_eq!(
            state.capture(0.25, t(740), false, Some(t(740)), batch),
            (false, None)
        );
        assert_eq!(
            state.capture(0.25, t(780), false, Some(t(780)), batch),
            (false, Some(0.25))
        );
        assert_eq!(
            state.capture(
                0.25,
                t(810),
                false,
                Some(t(810)),
                Duration::from_millis(500)
            ),
            (true, None)
        );
        assert_eq!(
            state.capture(f32::NAN, t(850), false, Some(t(850)), batch),
            (true, None)
        );
    }

    #[test]
    fn initial_gain_changes_before_completion_and_does_not_rise_in_silence() {
        let mut estimator = MinuteEstimator::new(150);
        let quiet = LoudnessHop {
            momentary_lufs: Some(-42.),
            audible: true,
        };
        let silence = LoudnessHop {
            momentary_lufs: Some(-42.),
            audible: false,
        };
        let blocked = initial_step(
            &mut estimator,
            &[quiet],
            0.56,
            0.8,
            -30.,
            0.01,
            (f64::NEG_INFINITY, false),
        );
        assert!(blocked.is_none());
        let step = initial_step(
            &mut estimator,
            &[quiet],
            0.56,
            0.8,
            -30.,
            0.01,
            (f64::NEG_INFINITY, true),
        )
        .unwrap();
        assert!(step.volume > 0.56 && step.volume < 0.8 && step.completed.is_none());
        assert_eq!(estimator.sample_count(), 2);
        assert!(
            initial_step(
                &mut estimator,
                &[silence],
                step.volume,
                0.8,
                -30.,
                0.01,
                (f64::NEG_INFINITY, true)
            )
            .is_none()
        );
        assert_eq!(estimator.sample_count(), 2);
    }

    #[test]
    fn end_of_calibration_does_not_save_a_transient_onset() {
        let mut estimator = MinuteEstimator::new(150);
        let hop = LoudnessHop {
            momentary_lufs: Some(-30.),
            audible: true,
        };
        for _ in 0..149 {
            estimator.push(hop);
        }
        let step =
            initial_step(&mut estimator, &[hop], 0.8, 0.8, -30., 0.01, (-12., true)).unwrap();
        assert!(estimator.complete());
        assert_eq!(step.volume, 0.8);
        assert_eq!(step.completed, Some(-30.));
        let step = initial_step(
            &mut estimator,
            &[hop],
            0.8,
            0.8,
            -30.,
            0.01,
            (f64::NEG_INFINITY, true),
        )
        .unwrap();
        assert_eq!(step.completed, Some(-30.));
    }

    #[test]
    fn final_initial_gain_requires_exact_readback_without_repeating_write() {
        let (mut c, m, mut ss, path) = trimmed();
        let candidate = StartStep {
            volume: 0.2,
            completed: Some(-15.),
        };
        c.initial_jobs.insert(
            path.clone(),
            InitialJob::new(ss[0].key.clone(), Instant::now(), 600),
        );
        m.fail_confirmation_once.set(true);
        c.apply_start(&m, &mut ss[0], path.clone(), candidate, None);
        assert!(c.cfg.games[&path].fixed_volume.is_none());
        assert_eq!(ss[0].volume, 0.2);
        assert!(c.temporary.contains_key(&ss[0].key));
        let writes = m.volumes.borrow().len();
        let retry = c
            .initial_jobs
            .get_mut(&path)
            .unwrap()
            .candidate(InitialPoll {
                now: Instant::now(),
                started: true,
                hops: &[],
                raw_audible: false,
                unsettled: f64::NEG_INFINITY,
                current: ss[0].volume,
                original: 0.8,
                target: -30.,
                floor: 0.01,
            })
            .unwrap();
        assert_eq!(retry.volume, candidate.volume);
        c.apply_start(&m, &mut ss[0], path.clone(), retry, None);
        assert_eq!(m.volumes.borrow().len(), writes);
        assert_eq!(c.cfg.games[&path].fixed_volume, Some(0.2));
        assert!(!c.temporary.contains_key(&ss[0].key));
    }

    #[test]
    fn duration_changes_until_first_audible_job_then_snapshots() {
        let mut c = state();
        let path = normalize_path(EXE);
        assert_eq!(c.initial_total(&path, "a"), 300);
        c.preference(&Command::StepInitialSampleCount(false), &[]);
        assert_eq!(c.initial_total(&path, "a"), 150);
        let total = c.initial_total(&path, "a");
        c.initial_jobs.insert(
            path.clone(),
            InitialJob::new("a".into(), Instant::now(), total),
        );
        for _ in 0..3 {
            c.preference(&Command::StepInitialSampleCount(true), &[]);
        }
        assert_eq!(c.initial_total(&path, "a"), 150);
        assert_eq!(c.initial_total(&path, "b"), 600);
    }

    #[test]
    fn initial_seed_is_idempotent_across_new_sessions_and_respects_floor() {
        let now = Instant::now();
        let start = |key: &str, current, floor| {
            let mut job = InitialJob::new(key.into(), now, 600);
            job.candidate(InitialPoll {
                now,
                started: false,
                hops: &[],
                raw_audible: true,
                unsettled: f64::NEG_INFINITY,
                current,
                original: current,
                target: -30.,
                floor,
            })
            .unwrap()
            .volume
        };
        let once = start("a", 1., 0.01);
        assert_eq!(once, INITIAL_FACTOR);
        assert_eq!(start("b", once, 0.01), once);
        assert_eq!(start("c", 0.3, 0.01), 0.3);
        assert_eq!(start("d", 1., 0.8), 0.8);
        assert_eq!(start("e", 0.6, 0.8), 0.6);
    }

    #[test]
    fn audible_minute_with_silent_pause_adjusts_real_mock_gain_and_then_holds() {
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("a", false)];
        ss[0].volume = 1.;
        c.scanned(&ss);
        let path = normalize_path(EXE);
        let start = Instant::now();
        c.initial_jobs
            .insert(path.clone(), InitialJob::new(ss[0].key.clone(), start, 600));
        let tick =
            |c: &mut Controller, ss: &mut [AudioSession], elapsed, hops: &[LoudnessHop], raw| {
                let now = start + Duration::from_millis(elapsed);
                let started = c.has_owned_guard(&path, Some(&ss[0].key));
                let job = c.initial_jobs.get_mut(&path).unwrap();
                if let Some(step) = job.candidate(InitialPoll {
                    now,
                    started,
                    hops,
                    raw_audible: raw,
                    unsettled: f64::NEG_INFINITY,
                    current: ss[0].volume,
                    original: 1.,
                    target: -30.,
                    floor: 0.01,
                }) {
                    c.apply_start(&m, &mut ss[0], path.clone(), step, Some(now));
                }
            };
        let soft = LoudnessHop {
            momentary_lufs: Some(-42.),
            audible: true,
        };
        let loud = LoudnessHop {
            momentary_lufs: Some(-18.),
            audible: true,
        };
        let silent = LoudnessHop {
            momentary_lufs: None,
            audible: false,
        };
        tick(&mut c, &mut ss, 0, &[soft], true);
        assert_eq!(ss[0].volume, INITIAL_FACTOR);
        for i in 1..=300 {
            tick(&mut c, &mut ss, i * 100, &[soft], true);
        }
        assert!(ss[0].volume > INITIAL_FACTOR && c.cfg.games[&path].fixed_volume.is_none());
        let writes = m.volumes.borrow().len();
        for i in 301..=400 {
            tick(&mut c, &mut ss, i * 100, &[silent], false);
        }
        assert_eq!(c.initial_jobs[&path].minute.sample_count(), 300);
        assert_eq!(m.volumes.borrow().len(), writes);
        for i in 401..=700 {
            tick(&mut c, &mut ss, i * 100, &[loud], true);
        }
        assert!(m.volumes.borrow().len() > writes);
        assert!(ss[0].volume < INITIAL_FACTOR);
        assert_eq!(c.cfg.games[&path].fixed_volume, Some(ss[0].volume));
        assert!(!c.initial_jobs.contains_key(&path) && c.temporary.is_empty());
        let writes = m.volumes.borrow().len();
        let rules = ExclusionRules::new(&c.cfg);
        for _ in 0..3 {
            c.measure(&m, &mut ss, &rules);
            c.apply(&m, &mut ss, &fg(), false);
        }
        assert_eq!(m.volumes.borrow().len(), writes);
        assert!(c.streams.is_empty());
    }

    #[test]
    fn undo_cancels_unadjusted_exact_job_without_mixer_write_or_game_pin() {
        let (mut c, m, mut ss, path) = trimmed();
        c.apply_start(
            &m,
            &mut ss[0],
            path.clone(),
            StartStep {
                volume: 0.8,
                completed: None,
            },
            Some(Instant::now()),
        );
        c.initial_jobs.insert(
            path.clone(),
            InitialJob::new(ss[0].key.clone(), Instant::now(), 600),
        );
        let writes = m.volumes.borrow().len();
        assert!(c.view(&ss, &fg()).can_undo_sessions.contains(&ss[0].key));
        c.change(Command::UndoSession(ss[0].key.clone()), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(m.volumes.borrow().len(), writes);
        assert!(!c.initial_jobs.contains_key(&path));
        assert!(c.initial_suppressed.contains(&ss[0].key));
        assert!(!c.session_override.contains_key(&ss[0].key));
    }

    #[test]
    fn repeated_seed_failures_never_advance_initial_measurement() {
        let mut c = state();
        let m = Mock::default();
        let mut row = session("a", false);
        let path = normalize_path(EXE);
        let now = Instant::now();
        c.initial_jobs
            .insert(path.clone(), InitialJob::new(row.key.clone(), now, 150));
        let heard = LoudnessHop {
            momentary_lufs: Some(-42.),
            audible: true,
        };
        for _ in 0..160 {
            let started = c.has_owned_guard(&path, Some(&row.key));
            let step = c
                .initial_jobs
                .get_mut(&path)
                .unwrap()
                .candidate(InitialPoll {
                    now,
                    started,
                    hops: &[heard],
                    raw_audible: true,
                    unsettled: f64::NEG_INFINITY,
                    current: row.volume,
                    original: 0.8,
                    target: -30.,
                    floor: 0.01,
                })
                .unwrap();
            m.fail_volume_once.set(true);
            c.apply_start(&m, &mut row, path.clone(), step, Some(now));
        }
        assert_eq!(c.initial_jobs[&path].minute.sample_count(), 0);
        assert!(!c.has_owned_guard(&path, Some(&row.key)));
        let hops = [heard];
        let poll = |started, current| InitialPoll {
            now,
            started,
            hops: &hops,
            raw_audible: true,
            unsettled: f64::NEG_INFINITY,
            current,
            original: 0.8,
            target: -30.,
            floor: 0.01,
        };
        let step = c
            .initial_jobs
            .get_mut(&path)
            .unwrap()
            .candidate(poll(false, row.volume))
            .unwrap();
        c.apply_start(&m, &mut row, path.clone(), step, Some(now));
        assert!(c.has_owned_guard(&path, Some(&row.key)));
        let job = c.initial_jobs.get_mut(&path).unwrap();
        assert_eq!(job.minute.sample_count(), 0);
        job.candidate(poll(true, row.volume));
        assert_eq!(job.minute.sample_count(), 1);
    }

    #[test]
    fn late_peak_can_lower_the_frozen_goal_only_in_paced_steps() {
        let now = Instant::now();
        let mut job = InitialJob::new("a".into(), now, 150);
        for _ in 0..149 {
            job.minute.push(LoudnessHop {
                momentary_lufs: Some(-40.),
                audible: true,
            });
        }
        let last = LoudnessHop {
            momentary_lufs: Some(-4.),
            audible: true,
        };
        let poll = |now, hops, current| InitialPoll {
            now,
            started: true,
            hops,
            raw_audible: true,
            unsettled: f64::NEG_INFINITY,
            current,
            original: 0.8,
            target: -40.,
            floor: 0.01,
        };
        let first = job
            .candidate(poll(now, std::slice::from_ref(&last), 0.8))
            .unwrap();
        assert!(job.minute.complete() && first.completed.is_none());
        assert!((first.volume / 0.8 - 0.794_328_2).abs() < 0.0001);
        assert!(
            job.candidate(poll(now + Duration::from_millis(150), &[], first.volume))
                .is_none()
        );
        let next = job
            .candidate(poll(now + Duration::from_millis(225), &[], first.volume))
            .unwrap();
        assert!(next.volume < first.volume && next.volume >= first.volume * 0.794_328_2);
        assert_eq!(job.minute.sample_count(), 150);
    }

    #[test]
    fn settling_deadline_only_pauses_between_verified_mute_observations() {
        let start = Instant::now();
        let mut job = InitialJob::new("a".into(), start, 150);
        let hop = LoudnessHop {
            momentary_lufs: Some(-30.),
            audible: true,
        };
        job.pause_settling_for_mute(start, true);
        assert!(job.verified_settle_mute_at.is_none());
        for _ in 0..150 {
            job.minute.push(hop);
        }
        job.deadline = start + Duration::from_secs(8);
        job.pause_settling_for_mute(start + Duration::from_secs(1), true);
        job.pause_settling_for_mute(start + Duration::from_secs(11), true);
        assert_eq!(job.deadline, start + Duration::from_secs(18));
        job.pause_settling_for_mute(start + Duration::from_secs(16), false);
        assert_eq!(job.deadline, start + Duration::from_secs(18));
        assert!(job.verified_settle_mute_at.is_none());
    }

    #[test]
    fn expired_settle_waits_for_same_active_session_with_manual_or_automatic_mute() {
        for owned in [false, true] {
            let (mut c, m, mut ss, path) = trimmed();
            let now = Instant::now();
            let mut job = InitialJob::new(ss[0].key.clone(), now, 150);
            for _ in 0..150 {
                job.minute.push(LoudnessHop {
                    momentary_lufs: Some(-30.),
                    audible: true,
                });
            }
            job.deadline = now;
            c.initial_jobs.insert(path.clone(), job);
            if owned {
                c.mutes.apply(&m, &mut ss[0], true).unwrap();
                assert!(c.mutes.owns(&ss[0]));
            } else {
                ss[0].muted = true;
            }
            let rules = ExclusionRules::new(&c.cfg);
            c.measure(&m, &mut ss, &rules);
            assert!(c.initial_jobs.contains_key(&path));
            assert!(c.temporary.contains_key(&ss[0].key));
            ss[0].active = false;
            c.measure(&m, &mut ss, &rules);
            assert!(!c.initial_jobs.contains_key(&path));
        }
    }

    #[test]
    fn initial_timeout_restores_owned_gain_without_saving() {
        let (mut c, m, mut ss, path) = trimmed();
        c.initial_jobs.insert(
            path.clone(),
            InitialJob::new(
                ss[0].key.clone(),
                Instant::now() - Duration::from_secs(180),
                600,
            ),
        );
        let rules = ExclusionRules::new(&c.cfg);
        c.measure(&m, &mut ss, &rules);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.8);
        assert!(c.cfg.games[&path].fixed_volume.is_none());
        assert!(c.initial_suppressed.contains(&ss[0].key));
    }

    #[test]
    fn suspended_initial_job_retains_audible_time_for_its_exact_session() {
        let (mut c, m, mut ss, path) = trimmed();
        let hop = LoudnessHop {
            momentary_lufs: Some(-30.),
            audible: true,
        };
        let mut job = InitialJob::new(ss[0].key.clone(), Instant::now(), 600);
        for _ in 0..300 {
            job.minute.push(hop);
        }
        c.initial_jobs.insert(path.clone(), job);
        let rules = ExclusionRules::new(&c.cfg);
        ss[0].muted = true;
        c.measure(&m, &mut ss, &rules);
        let job = c.initial_jobs.get_mut(&path).unwrap();
        assert_eq!(job.minute.sample_count(), 300);
        for _ in 0..300 {
            job.minute.push(hop);
        }
        assert!(job.minute.complete());
        c.invalidate_session_measurement(&path, "a");
        assert!(!c.initial_jobs.contains_key(&path));
    }

    #[test]
    fn expired_initial_job_preserves_pending_manual_apply_retry() {
        let (mut c, m, mut ss, path) = trimmed();
        c.initial_jobs.insert(
            path.clone(),
            InitialJob::new(
                ss[0].key.clone(),
                Instant::now() - Duration::from_secs(180),
                600,
            ),
        );
        c.pending_volume_feedback.insert(
            ss[0].key.clone(),
            ScopedCandidate {
                path: path.clone(),
                pid: ss[0].pid,
                volume: 0.5,
                expected: 0.25,
                lufs: -24.,
                deadline: Instant::now() + Duration::from_secs(5),
                reported: false,
                hotkey: false,
                session_only: false,
            },
        );
        m.fail_volume_once.set(true);
        c.confirm_scoped_results(&m, &mut ss);
        assert!(c.pending_volume_feedback.contains_key(&ss[0].key));
        let rules = ExclusionRules::new(&c.cfg);
        c.measure(&m, &mut ss, &rules);
        assert!(c.pending_volume_feedback.contains_key(&ss[0].key));
        c.confirm_scoped_results(&m, &mut ss);
        assert_eq!(c.cfg.games[&path].fixed_volume, Some(0.5));
        let result = c.reasons[&path].clone();
        c.measure(&m, &mut ss, &rules);
        assert_eq!(c.reasons[&path], result);
        assert!(!c.initial_jobs.contains_key(&path));
    }

    fn trimmed() -> (Controller, Mock, [AudioSession; 1], String) {
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("a", false)];
        let path = normalize_path(EXE);
        c.scanned(&ss);
        c.apply(&m, &mut ss, &fg(), false);
        c.dirty = false;
        let step = StartStep {
            volume: START_CAP,
            completed: None,
        };
        c.apply_start(&m, &mut ss[0], path.clone(), step, Some(Instant::now()));
        assert_eq!(ss[0].volume, 0.25);
        assert_eq!(c.undo_baseline(&ss[0], &path), Some(0.8));
        assert!(!c.dirty);
        (c, m, ss, path)
    }

    #[test]
    fn startup_low_level_no_initial_write_and_retarget_keeps_owned_trim() {
        let mut c = state();
        let mixer = Mock::default();
        let mut s = [session("low", false)];
        s[0].volume = 0.2;
        let path = normalize_path(EXE);
        c.apply_start(
            &mixer,
            &mut s[0],
            path.clone(),
            StartStep {
                volume: 0.2,
                completed: None,
            },
            Some(Instant::now()),
        );
        assert!(mixer.volumes.borrow().is_empty() && c.temporary.is_empty());
        assert_eq!(c.undo_baseline(&s[0], &path), None);
        let (mut c, m, mut ss, path) = trimmed();
        c.change(Command::SetGlobalTarget(-43., 1), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        c.recalculate(&path, true);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(*m.volumes.borrow(), [0.25]);
        assert_eq!(c.undo_baseline(&ss[0], &path), Some(0.8));
        assert_eq!(c.cfg.games[&path].fixed_volume, None);
    }

    #[test]
    fn startup_game_remeasure_does_not_release_an_absent_guard_owner() {
        let (mut c, m, mut ss, p) = trimmed();
        let mut other = session("b", false);
        other.pid += 1;
        c.change(Command::Remeasure(p.clone()), &[other]);
        assert!(!c.remeasure.contains(&p));
        c.apply(&m, &mut ss, &fg(), false);
        assert!(c.has_owned_guard(&p, Some("a")));
        assert_eq!(*m.volumes.borrow(), [0.25]);
    }

    #[test]
    fn startup_guard_hands_to_manual_only_after_confirmed_result() {
        for exact in [false, true] {
            let (mut c, m, mut ss, p) = trimmed();
            c.change(
                if exact {
                    Command::RemeasureSession("a".into())
                } else {
                    Command::Remeasure(p.clone())
                },
                &ss,
            );
            assert!(c.remeasure.contains(&p) && c.has_owned_guard(&p, Some("a")));
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(*m.volumes.borrow(), [0.25]);
            // Simulate measurement finishing, but before the authoritative
            // mixer confirmation tick. A failed write must keep the trim.
            c.clear_request(&p);
            c.pending_volume_feedback.insert(
                "a".into(),
                ScopedCandidate {
                    session_only: false,
                    path: p.clone(),
                    pid: ss[0].pid,
                    volume: 0.65,
                    expected: 0.25,
                    lufs: -30.,
                    hotkey: false,
                    deadline: Instant::now() + Duration::from_secs(5),
                    reported: false,
                },
            );
            m.fail_volume_once.set(true);
            c.confirm_scoped_results(&m, &mut ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(*m.volumes.borrow(), [0.25]);
            assert_eq!(c.cfg.games[&p].fixed_volume, None);
            c.confirm_scoped_results(&m, &mut ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(*m.volumes.borrow(), [0.25, 0.65]);
            assert_eq!(c.cfg.games[&p].fixed_volume, Some(0.65));
            assert_eq!(c.undo_baseline(&ss[0], &p), Some(0.8));
        }
    }

    #[test]
    fn startup_stale_batch_cannot_write_or_persist_an_increase() {
        let (mut c, m, mut ss, path) = trimmed();
        let step = StartStep {
            volume: 0.28,
            completed: Some(-42.),
        };
        for when in [Some(Instant::now() - Duration::from_secs(1)), None] {
            c.apply_start(&m, &mut ss[0], path.clone(), step, when);
            assert!(!c.dirty);
            assert_eq!(*m.volumes.borrow(), [0.25]);
        }
        c.apply_start(&m, &mut ss[0], path, step, Some(Instant::now()));
        assert_eq!(*m.volumes.borrow(), [0.25, 0.28]);
    }

    #[test]
    fn startup_waits_for_a_single_exact_session() {
        let mut c = state();
        let mut ss = [session("a", false), session("b", false)];
        ss[1].pid += 1;
        let m = Mock::default();
        let p = normalize_path(EXE);
        let rules = ExclusionRules::new(&c.cfg);
        c.scanned(&ss);
        c.apply(&m, &mut ss, &fg(), false);
        c.measure(&m, &mut ss, &rules);
        assert!(c.streams.is_empty() && c.game_capture_choice.is_empty());
        assert_eq!(c.cfg.games[&p].fixed_volume, None);
        assert!(!c.temporary.contains_key("a"));
        let one = &ss[..1];
        c.scanned(one);
        c.choose_game_capture(one, &HashMap::new(), Instant::now(), &rules);
        assert_eq!(c.game_capture_choice[&p].key, "a");
        assert!(c.initial_capture_safe(&p, "a", one));
    }

    #[test]
    fn startup_undo_bypass_exclude_and_shutdown_restore_only_owned_original() {
        for cmd in [
            None,
            Some(Command::UndoSession("a".into())),
            Some(Command::ToggleBypass),
            Some(Command::AddIgnore(EXE.into())),
        ] {
            let (mut c, m, mut ss, p) = trimmed();
            let exit = cmd.is_none();
            if let Some(cmd) = cmd {
                c.change(cmd, &ss);
            }
            c.apply(&m, &mut ss, &fg(), exit);
            assert_eq!(ss[0].volume, 0.8);
            assert!(c.temporary.is_empty());
            assert_eq!(c.cfg.games[&p].fixed_volume, None);
        }
    }

    #[test]
    fn startup_conflict_and_replacement_never_inherit_release() {
        let (mut c, m, mut ss, p) = trimmed();
        m.external_volume_once.set(true);
        c.apply_start(
            &m,
            &mut ss[0],
            p.clone(),
            StartStep {
                volume: 0.28,
                completed: None,
            },
            Some(Instant::now()),
        );
        assert!(c.temporary.is_empty() && c.guard.is_empty());
        ss[0].volume = 0.1;
        c.scanned(&ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.1);
        assert_eq!(c.undo_baseline(&ss[0], &p), None);
        let (mut c, m, _, _) = trimmed();
        let mut other = [session("b", false)];
        c.scanned(&other);
        c.apply(&m, &mut other, &fg(), false);
        assert!(c.temporary.is_empty() && c.guard.is_empty());
        assert_eq!(other[0].volume, 0.8);
    }

    #[test]
    fn initial_capture_with_shared_sessions_requires_complete_inventory_and_no_shared_sibling() {
        let path = normalize_path(EXE);
        for (active, same_game, covered, allowed) in [
            (false, false, true, true),
            (true, false, true, true),
            (false, true, true, false),
            (true, true, true, false),
            (false, false, false, false),
        ] {
            let mut c = state();
            let game = session("game", false);
            let mut shared = session("shared", false);
            shared.instance_id.clear();
            shared.device_id = "other".into();
            shared.active = active;
            shared.pid += 1;
            if !same_game {
                shared.exe_path = r"C:\Other\Service.exe".into();
            }
            let devices = HashSet::from([game.device_id.clone(), shared.device_id.clone()]);
            let scan = ObservedScan {
                complete: if covered {
                    devices.clone()
                } else {
                    HashSet::from([game.device_id.clone()])
                },
                catalog: Some(devices),
                uncertainty: active.then_some(Some(shared.pid)).into_iter().collect(),
                sessions: vec![game, shared],
                fresh_catalog: true,
            };
            let (rows, _, complete) = scan.observe(&mut c);
            assert_eq!(complete, covered);
            assert_eq!(c.initial_capture_safe(&path, "game", &rows), allowed);
            let rules = ExclusionRules::new(&c.cfg);
            c.choose_game_capture(&rows, &HashMap::new(), Instant::now(), &rules);
            assert_eq!(c.game_capture_choice.contains_key(&path), allowed);
            assert_eq!(
                c.session_only_scope(&path, "game", &rows, complete),
                !allowed
            );
            assert!(c.session_remeasure_block(&rows[0], &rows).is_none());
            assert!(c.session_remeasure_block(&rows[1], &rows).is_some());
        }
    }

    #[test]
    #[ignore = "実機の WASAPI 列挙とテスト用ゲームによる読み取り専用の確認"]
    fn live_inventory_allows_initial_game_capture() {
        let mut audio = AudioBackend::new().unwrap();
        let mut scan = ObservedScan::collect(&mut audio, true).unwrap();
        let mut game = session("game", false);
        game.device_id = scan
            .complete
            .iter()
            .next()
            .expect("再生デバイスが必要です")
            .clone();
        scan.sessions.push(game);
        let mut c = state();
        let (rows, _, complete) = scan.observe(&mut c);
        assert!(complete);
        let path = normalize_path(EXE);
        assert!(c.initial_capture_safe(&path, "game", &rows));
        let rules = ExclusionRules::new(&c.cfg);
        c.choose_game_capture(&rows, &HashMap::new(), Instant::now(), &rules);
        assert_eq!(c.game_capture_choice[&path].key, "game");
    }

    #[test]
    fn initial_measurement_ignores_only_verified_inactive_live_siblings() {
        let (mut c, m, [active], path) = trimmed();
        let mut inactive = session("inactive", false);
        inactive.active = false;
        let mut rows = [active, inactive];
        c.scanned(&rows);
        let rules = ExclusionRules::new(&c.cfg);
        c.choose_game_capture(&rows, &HashMap::new(), Instant::now(), &rules);
        assert_eq!(c.game_capture_choice[&path].key, "a");
        assert!(c.initial_capture_safe(&path, "a", &rows));
        assert!(c.session_only_scope(&path, "a", &rows, true));

        rows[1].active = true;
        c.scanned(&rows);
        assert!(!c.initial_capture_safe(&path, "a", &rows));
        assert!(!c.initial_capture_safe(&path, "a", &rows[..1]));
        rows[1].active = false;
        c.reference_inventory_complete = false;
        assert!(!c.initial_capture_safe(&path, "a", &rows));
        c.scanned(&rows);
        assert!(c.initial_capture_safe(&path, "a", &rows));

        c.apply_start(
            &m,
            &mut rows[0],
            path.clone(),
            StartStep {
                volume: 0.2,
                completed: Some(-20.),
            },
            Some(Instant::now()),
        );
        assert_eq!(c.cfg.games[&path].fixed_volume, Some(0.2));
        c.apply(&m, &mut rows, &fg(), false);
        assert_eq!(rows[1].volume, 0.8);
        rows[1].active = true;
        c.apply(&m, &mut rows, &fg(), false);
        assert_eq!(rows[1].volume, 0.2);
    }

    #[test]
    fn startup_pauses_on_mute_split_or_incomplete_inventory() {
        for case in 0..3 {
            let (mut c, m, ss, p) = trimmed();
            let mut ss = ss.to_vec();
            match case {
                0 => ss[0].muted = true,
                1 => {
                    let mut other = session("b", false);
                    other.pid += 1;
                    ss.push(other);
                }
                _ => c.reference_inventory_complete = false,
            }
            c.measure(&m, &mut ss, &ExclusionRules::new(&c.cfg));
            assert!(c.streams.is_empty());
            assert_eq!(c.guard[&p].1, 0.25);
            assert_eq!(*m.volumes.borrow(), [0.25]);
        }
    }

    #[test]
    fn existing_mixer_preference_preserves_only_the_new_nondefault_session() {
        let mut c = state();
        c.cfg.prefer_existing_mixer_volume = true;
        let game = c.cfg.games.get_mut(&normalize_path(EXE)).unwrap();
        game.fixed_volume = Some(0.3);
        game.measured_lufs = Some(-20.);
        let mixer = Mock::default();
        let mut rows = [session("existing", false), session("default", false)];
        rows[1].pid += 1;
        rows[1].volume = 1.;
        c.apply(&mixer, &mut rows, &fg(), false);
        assert_eq!(rows[0].volume, 0.8);
        assert_eq!(rows[1].volume, 0.3);
        let path = normalize_path(EXE);
        let rules = ExclusionRules::new(&c.cfg);
        c.choose_game_capture(&rows, &HashMap::new(), Instant::now(), &rules);
        assert_eq!(c.game_capture_choice[&path].key, "default");
        assert!(c.view(&rows, &fg()).sessions[0].session_reason.is_some());

        // Explicit session fixes still override the mixer preference.
        c.session_override.insert("existing".into(), 0.4);
        c.apply(&mixer, &mut rows, &fg(), false);
        assert_eq!(rows[0].volume, 0.4);
    }

    #[test]
    fn disabling_mixer_priority_keeps_undo_for_first_remembered_decrease() {
        let mut c = state();
        c.cfg.prefer_existing_mixer_volume = true;
        let path = normalize_path(EXE);
        let game = c.cfg.games.get_mut(&path).unwrap();
        game.fixed_volume = Some(0.3);
        game.measured_lufs = Some(-20.);
        let mixer = Mock::default();
        let mut rows = [session("existing", false)];
        c.apply(&mixer, &mut rows, &fg(), false);
        assert_eq!(rows[0].volume, 0.8);
        assert!(c.view(&rows, &fg()).sessions[0].mixer_priority);
        c.change(Command::TogglePreferMixerVolume, &rows);
        c.apply(&mixer, &mut rows, &fg(), false);
        assert_eq!(rows[0].volume, 0.3);
        assert!(!c.view(&rows, &fg()).sessions[0].mixer_priority);
        assert!(c.session_undo(&rows[0], &path));
        c.apply(&mixer, &mut rows, &fg(), false);
        assert_eq!(rows[0].volume, 0.8);
    }

    #[test]
    fn enabling_mixer_priority_does_not_mistake_our_current_adjustment_for_user_settings() {
        let mut c = state();
        c.cfg
            .games
            .get_mut(&normalize_path(EXE))
            .unwrap()
            .fixed_volume = Some(0.3);
        let mixer = Mock::default();
        let mut rows = [session("old", false)];
        c.apply(&mixer, &mut rows, &fg(), false);
        assert_eq!(rows[0].volume, 0.3);
        c.change(Command::TogglePreferMixerVolume, &rows);
        assert!(!c.prefers_mixer_volume("old"));
        let mut next = [session("new", false)];
        c.apply(&mixer, &mut next, &fg(), false);
        assert!(c.prefers_mixer_volume("new"));
        c.change(Command::TogglePreferMixerVolume, &next);
        assert!(!c.prefers_mixer_volume("new"));
        c.change(Command::TogglePreferMixerVolume, &next);
        assert!(!c.prefers_mixer_volume("new"));
    }

    #[test]
    fn manual_session_mute_unregistered_single_row_no_lease_or_volume_change() {
        let mut c = state();
        c.cfg.games.clear();
        let m = Mock::default();
        let fg = (1, String::new(), false);
        let mut rows = [session("a", false), session("b", false)];
        c.manual_session_mute(&m, &mut rows, &fg, "b", true);
        assert!(!rows[0].muted && rows[1].muted);
        c.apply(&m, &mut rows, &fg, true);
        assert!(rows[1].muted && c.mutes.owners.is_empty());
        c.manual_session_mute(&m, &mut rows, &fg, "b", false);
        assert!(!rows[1].muted);
        assert_eq!(*m.mutes.borrow(), [true, false]);
        assert!(m.volumes.borrow().is_empty() && c.cfg.games.is_empty() && !c.dirty);
    }
    #[test]
    fn manual_session_mute_preserves_pin_and_undo_rejects_stale_or_unsafe_actions() {
        let mut c = state();
        let m = Mock::default();
        let mut rows = [session("a", false)];
        let fg = (rows[0].pid, String::new(), false);
        c.session_override.insert("a".into(), 0.25);
        c.pending_undo.insert("a".into(), normalize_path(EXE));
        c.manual_session_mute(&m, &mut rows, &fg, "a", false);
        c.manual_session_mute(&m, &mut rows, &fg, "gone", true);
        c.armed = false;
        c.manual_session_mute(&m, &mut rows, &fg, "a", true);
        c.armed = true;
        c.cfg.bypass = true;
        c.manual_session_mute(&m, &mut rows, &fg, "a", true);
        c.cfg.bypass = false;
        rows[0].instance_id.clear();
        c.manual_session_mute(&m, &mut rows, &fg, "a", true);
        rows[0] = session("a", false);
        m.mute_result.set(Some(Err("lost".into())));
        c.manual_session_mute(&m, &mut rows, &fg, "a", true);
        assert!(!rows[0].muted);
        m.mute_result.set(Some(Ok(false)));
        c.manual_session_mute(&m, &mut rows, &fg, "a", true);
        assert!(rows[0].muted && m.mutes.borrow().is_empty());
        c.manual_session_mute(&m, &mut rows, &fg, "a", false);
        assert_eq!(*m.mutes.borrow(), [false]);
        assert_eq!(c.session_override["a"], 0.25);
        assert_eq!(c.pending_undo["a"], normalize_path(EXE));
    }
    #[test]
    fn manual_unmute_suspends_only_selected_output_until_foreground() {
        let mut c = state();
        let m = Mock::default();
        let mut rows = [session("a", false), session("b", false)];
        rows[1].device_id = "second-output".into();
        let front = (rows[0].pid, String::new(), false);
        let back = background();
        c.cfg
            .games
            .get_mut(&normalize_path(EXE))
            .unwrap()
            .mute_when_inactive = true;
        c.apply(&m, &mut rows, &back, false);
        assert!(rows.iter().all(|s| s.muted && c.mutes.owns(s)));
        m.mute_result.set(Some(Err("lost".into())));
        c.manual_session_mute(&m, &mut rows, &back, "a", false);
        assert!(rows[0].muted && c.mutes.owns(&rows[0]) && c.mutes.released.is_empty());
        c.manual_session_mute(&m, &mut rows, &back, "a", false);
        assert!(!rows[0].muted && !c.mutes.owns(&rows[0]));
        c.apply(&m, &mut rows, &Foreground::default(), false);
        c.apply(&m, &mut rows, &back, false);
        assert!(!rows[0].muted && rows[1].muted && c.mutes.owns(&rows[1]));
        c.apply(&m, &mut rows, &front, false);
        assert!(rows.iter().all(|s| !s.muted));
        assert!(c.mutes.released.is_empty());
        c.apply(&m, &mut rows, &back, false);
        assert!(rows.iter().all(|s| s.muted));
    }
    #[test]
    fn manual_unmute_does_not_survive_a_recreated_session() {
        let mut c = state();
        let m = Mock::default();
        let back = background();
        let mut rows = [session("old", false)];
        c.apply(&m, &mut rows, &back, false);
        c.manual_session_mute(&m, &mut rows, &back, "old", false);
        assert!(!rows[0].muted);
        rows[0] = session("new", false);
        c.mutes
            .reconcile(&rows, &HashSet::from([rows[0].device_id.clone()]));
        assert!(c.mutes.released.is_empty());
        c.apply(&m, &mut rows, &back, false);
        assert!(rows[0].muted);
    }
    #[test]
    fn r57_status_ended_candidate_clears_applying_reason() {
        let mut c = state();
        let path = normalize_path(EXE);
        let row = session("a", false);
        c.scanned(std::slice::from_ref(&row));
        c.pending_volume_feedback.insert(
            row.key.clone(),
            ScopedCandidate {
                session_only: false,
                path: path.clone(),
                pid: row.pid,
                volume: 0.5,
                expected: row.volume,
                lufs: -26.,
                hotkey: false,
                deadline: Instant::now() + Duration::from_secs(5),
                reported: false,
            },
        );
        assert_eq!(
            c.view(std::slice::from_ref(&row), &background()).reasons[&path],
            "計測完了・音量を反映中"
        );
        c.scanned_with_coverage(&[], &HashSet::from([row.device_id]));
        assert!(c.pending_volume_feedback.is_empty());
        assert!(c.view(&[], &background()).reasons[&path].contains("音声セッションが終了"));
    }

    #[test]
    fn r57_status_waiting_identifies_only_the_requested_session() {
        let mut c = state();
        let path = normalize_path(EXE);
        let a = session("a", false);
        let mut b = session("b", false);
        b.pid += 1;
        let rows = [a, b];
        c.scanned(&rows);
        c.change(Command::RemeasureSession("a".into()), &rows);
        c.retry
            .insert(path, Instant::now() + Duration::from_secs(5));
        let v = c.view(&rows, &background());
        assert!(v.overlay.is_none());
        assert!(
            v.sessions[0]
                .session_reason
                .as_deref()
                .unwrap()
                .contains("音声待ち")
        );
        assert!(v.sessions[1].session_reason.is_none());
    }

    #[test]
    fn first_mixer_write_conflict_preserves_external_zero() {
        for (complete, sibling) in [(true, false), (false, false), (true, true)] {
            let path = normalize_path(EXE);
            let mut c = state();
            c.cfg.games.get_mut(&path).unwrap().manual_volume = Some(0.6);
            let mut ss = vec![session("a", false)];
            let m = Mock::default();
            m.external_volume_once.set(true);
            c.apply(&m, &mut ss, &fg(), false);
            assert!(!c.applied.contains_key("a"));
            assert!(m.volumes.borrow().is_empty());

            ss[0].volume = 0.;
            if sibling {
                ss.push(session("b", false));
            }
            c.active_endpoint_catalog = Some(HashSet::from(["device".into()]));
            let covered = if complete {
                HashSet::from(["device".into()])
            } else {
                HashSet::new()
            };
            c.observe_sessions(&ss, &covered, complete);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, 0.);
            if complete && !sibling {
                assert_eq!(c.cfg.games[&path].manual_volume, Some(0.));
                assert!(m.volumes.borrow().is_empty());
            } else {
                assert_eq!(c.cfg.games[&path].manual_volume, Some(0.6));
                assert_eq!(c.session_override.get("a"), Some(&0.));
                assert_eq!(
                    m.volumes.borrow().as_slice(),
                    if sibling { &[0.6][..] } else { &[] }
                );
            }
        }
    }

    #[test]
    fn observed_external_change_revokes_exact_undo_before_inventory_refresh() {
        assert_observed_external_change_revokes_exact_undo(false);
    }

    #[test]
    fn observed_external_change_revokes_exact_undo_when_inventory_refresh_fails() {
        assert_observed_external_change_revokes_exact_undo(true);
    }

    #[test]
    fn external_refresh_does_not_broaden_scope() {
        for (sibling, complete, fail) in [
            (true, true, false),
            (false, true, false),
            (false, false, false),
            (true, true, true),
        ] {
            let path = normalize_path(EXE);
            let mut c = state();
            c.applied.insert("a".into(), 0.4);
            let mut a = session("a", false);
            a.volume = 0.5;
            let mut rows = vec![a.clone()];
            if sibling {
                rows.push(session("b", false));
            }
            let scan = |sessions, fresh_catalog, complete| ObservedScan {
                sessions,
                complete: if complete {
                    HashSet::from(["device".into()])
                } else {
                    HashSet::new()
                },
                catalog: Some(HashSet::from(["device".into()])),
                uncertainty: HashSet::new(),
                fresh_catalog,
            };
            let observation =
                refresh_external_observation(scan(rows, false, complete), &mut c, || {
                    if fail {
                        Err("refresh failed".into())
                    } else {
                        Ok(scan(vec![a.clone()], true, true))
                    }
                });
            assert_eq!(observe_scan(observation, &mut c).is_none(), fail);
            if fail {
                assert_eq!(c.cfg.games[&path].manual_volume, None);
                assert!(!c.session_override.contains_key("a"));
                observe_scan(Ok(scan(vec![a], true, true)), &mut c);
            }
            if sibling || !complete {
                assert_eq!(c.cfg.games[&path].manual_volume, None);
                assert_eq!(c.session_override.get("a"), Some(&0.5));
            } else {
                assert_eq!(c.cfg.games[&path].manual_volume, Some(0.5));
                assert!(!c.session_override.contains_key("a"));
            }
        }
    }

    fn assert_observed_external_change_revokes_exact_undo(fail: bool) {
        {
            let path = normalize_path(EXE);
            let mut c = state();
            let mut a = session("a", false);
            let mut b = session("b", false);
            for s in [&mut a, &mut b] {
                s.volume = 0.4;
                c.applied.insert(s.key.clone(), 0.4);
                c.temporary.insert(s.key.clone(), (0.4, 0.8, 0.8));
                c.undo
                    .entry(path.clone())
                    .or_default()
                    .insert(s.key.clone(), (1., 0.8));
            }
            c.guard.insert(path.clone(), ("a".into(), 0.4));
            let scan = |sessions, fresh_catalog| ObservedScan {
                sessions,
                complete: HashSet::from(["device".into()]),
                catalog: Some(HashSet::from(["device".into(), "other".into()])),
                uncertainty: HashSet::new(),
                fresh_catalog,
            };
            let mut changed = a.clone();
            changed.volume = 0.5;
            let observed =
                refresh_external_observation(scan(vec![changed, b.clone()], false), &mut c, || {
                    if fail {
                        Err("temporary scan failure".into())
                    } else {
                        Ok(scan(vec![a.clone(), b.clone()], true))
                    }
                });
            assert_eq!(observe_scan(observed, &mut c).is_none(), fail);
            if fail {
                observe_scan(Ok(scan(vec![a.clone(), b.clone()], false)), &mut c);
            }
            assert!(
                c.undo_baseline(&a, &path).is_none(),
                "refresh failed: {fail}"
            );
            assert_eq!(c.undo_baseline(&b, &path), Some(1.));
            assert_eq!(c.cfg.games[&path].manual_volume, None);
            assert!(c.temporary.contains_key("b"));
            let mixer = Mock::default();
            let mut sessions = [a, b];
            c.apply(&mixer, &mut sessions, &fg(), false);
            assert_eq!(sessions[0].volume, 0.4, "must not reapply the guard");
            c.apply(&mixer, &mut sessions, &fg(), true);
            assert_eq!(sessions[0].volume, 0.4, "must not restore forfeited volume");
            assert_eq!(sessions[1].volume, 0.8, "sibling restoration must survive");
        }
    }

    #[test]
    fn undo_compare_mismatch_releases_only_the_changed_session() {
        let path = normalize_path(EXE);
        let mut c = state();
        let mut ss = [session("a", false), session("b", false)];
        for s in &mut ss {
            s.volume = 0.4;
            c.applied.insert(s.key.clone(), 0.4);
            c.undo
                .entry(path.clone())
                .or_default()
                .insert(s.key.clone(), (1., 0.4));
        }
        assert!(c.session_undo(&ss[0], &path));
        let m = Mock::default();
        m.external_volume_once.set(true);
        c.apply(&m, &mut ss, &fg(), false);
        // The external volume returns to 40% before the next periodic snapshot.
        c.scanned(&ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.4);
        assert!(c.undo_baseline(&ss[0], &path).is_none());
        assert!(c.session_undo(&ss[1], &path));
        m.fail_volume_once.set(true);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[1].volume, 0.4);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[1].volume, 1.);
        assert_eq!(*m.volumes.borrow(), [1.]);
    }

    #[test]
    fn save_retry_is_observable() {
        let mut state = Controller::default();
        let err = || Some(Err("simulated sharing violation".to_owned()));
        assert!(state.observe_save_result(err()));
        assert!(state.dirty);
        state.status = "unrelated operation".into();
        assert!(!state.observe_save_result(err()));
        assert_eq!(
            state
                .view(&[], &Foreground::default())
                .save_error
                .as_deref(),
            Some("simulated sharing violation")
        );
        assert!(
            state.observe_save_result(Some(Ok(()))),
            "successful retry must publish recovery"
        );
        assert!(state.view(&[], &Foreground::default()).save_error.is_none());
        assert_eq!(state.status, "unrelated operation");
        assert!(state.observe_save_result(err()), "same error can recur");
    }

    #[test]
    fn accepted_settings_reach_writer_before_session_scan_returns() {
        let (saved_tx, saved_rx) = std::sync::mpsc::channel();
        let mut saver = worker_io::ConfigWriter::spawn(move |cfg| {
            saved_tx.send(cfg.target_lufs).unwrap();
            Ok(())
        })
        .unwrap();
        let mut state = Controller::default();
        let mut changed = false;
        let now = Instant::now();
        let mut save_at = now;
        state.global_target(-45., false, &[]);
        before_session_scan(
            &mut state,
            &mut saver,
            now,
            &mut save_at,
            &mut changed,
            |_| {
                assert_eq!(saved_rx.recv_timeout(Duration::from_secs(2)), Ok(-45.));
            },
        );
        state.global_target(-46., false, &[]);
        saver
            .enqueue_final(&state.cfg, state.dirty)
            .finish(None)
            .unwrap();
        assert_eq!(saved_rx.try_recv(), Ok(-46.));
    }

    #[test]
    fn shutdown_stall_does_not_block_accepted_settings_and_saves_later_restore_changes() {
        let (saved_tx, saved_rx) = std::sync::mpsc::channel();
        let saver = worker_io::ConfigWriter::spawn(move |cfg| {
            saved_tx.send(cfg.target_lufs).unwrap();
            if cfg.target_lufs == -46. {
                Err("save failure".into())
            } else {
                Ok(())
            }
        })
        .unwrap();
        let mut state = Controller::default();
        state.cfg.target_lufs = -45.;
        state.dirty = true;
        let result = finish_shutdown(saver, &mut state, |state| {
            // A driver stall occupies the caller, not the settings writer.
            assert_eq!(saved_rx.recv_timeout(Duration::from_secs(2)), Ok(-45.));
            state.cfg.target_lufs = -46.;
            state.dirty = true;
            Err("restore failure".into())
        });
        assert_eq!(saved_rx.try_recv(), Ok(-46.));
        assert_eq!(result, Err("restore failure; save failure".into()));
    }
    #[test]
    fn unlock_same_remembered_volume_records_real_session_adjustment() {
        assert_release_pin_undo(false);
    }
    #[test]
    fn apply_all_same_remembered_volume_records_real_session_adjustment() {
        assert_release_pin_undo(true);
    }
    fn assert_release_pin_undo(all: bool) {
        {
            let mut c = state();
            let p = normalize_path(EXE);
            let mut ss = [
                session("a", false),
                session("sibling", false),
                session("excluded", false),
            ];
            ss[1].volume = 0.2;
            ss[2].exe_path = r"C:\GVKTest\Excluded.exe".into();
            c.cfg.exclude_exes.push("Excluded.exe".into());
            let excluded = normalize_path(&ss[2].exe_path);
            c.cfg.games.insert(excluded, GameSettings::default());
            c.cfg.target_lufs = 20. * 0.2_f64.log10() - 20.;
            let g = c.cfg.games.get_mut(&p).unwrap();
            g.fixed_volume = Some(0.2);
            g.measured_lufs = Some(-20.);
            c.scanned(&ss);
            c.session_override.insert("a".into(), 0.8);
            c.session_override.insert("excluded".into(), 0.8);
            c.undo
                .insert(p.clone(), HashMap::from([("sibling".into(), (0.6, 0.2))]));
            let m = Mock::default();
            c.apply(&m, &mut ss, &fg(), false);
            c.change(
                if all {
                    Command::ApplyAll
                } else {
                    Command::Unlock(EXE.into())
                },
                &ss,
            );
            m.fail_volume_once.set(true);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, 0.8);
            assert_eq!(c.undo_baseline(&ss[0], &p), None);
            c.apply(&m, &mut ss, &fg(), false);
            assert!(same_mixer_volume(ss[0].volume, 0.2));
            assert_eq!(c.undo_baseline(&ss[0], &p), Some(0.8), "ApplyAll={all}");
            assert_eq!(c.undo_baseline(&ss[1], &p), Some(0.6));
            assert_eq!(c.session_override.get("excluded"), Some(&0.8));
            c.change(Command::UndoSession("a".into()), &ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, 0.8);
        }
    }

    #[test]
    fn game_adjustment_preserves_sibling_exact_undo() {
        let mut c = state();
        let p = normalize_path(EXE);
        let m = Mock::default();
        let mut ss = [session("a", false), session("b", false)];
        ss[1].pid += 1;
        c.session_override.insert("a".into(), 0.8);
        c.undo
            .insert(p.clone(), HashMap::from([("a".into(), (0.9, 0.8))]));
        c.cfg.games.get_mut(&p).unwrap().fixed_volume = Some(0.4);
        c.undo_pending.insert(p.clone());
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.8, 0.4]);
        assert_eq!(c.undo_baseline(&ss[0], &p), Some(0.9));
        assert_eq!(c.undo_baseline(&ss[1], &p), Some(0.8));
        c.change(Command::UndoSession("a".into()), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.9, 0.4]);
        assert_eq!(c.undo_baseline(&ss[1], &p), Some(0.8));
    }

    #[test]
    fn bypass_reports_discard_without_reviving_candidate() {
        let mut c = state();
        let p = normalize_path(EXE);
        let a = session("a", false);
        let ss = std::slice::from_ref(&a);
        c.pending_volume_feedback.insert(
            a.key.clone(),
            ScopedCandidate {
                path: p.clone(),
                pid: a.pid,
                session_only: false,
                volume: 0.4,
                expected: a.volume,
                lufs: -20.,
                hotkey: true,
                deadline: Instant::now() + Duration::from_secs(5),
                reported: false,
            },
        );
        c.change(Command::ToggleBypass, ss);
        assert!(c.pending_volume_feedback.is_empty());
        assert!(c.reasons.get(&p).is_some_and(|s| s.contains("バイパス")));
        assert!(
            c.foreground_feedback
                .as_ref()
                .is_some_and(|(_, pid, s)| *pid == a.pid && s.contains("バイパス"))
        );
        c.change(Command::ToggleBypass, ss);
        assert!(c.pending_volume_feedback.is_empty());
    }

    #[test]
    fn bypass_reports_hard_deadline_and_does_not_revive_expired_job() {
        let mut c = state();
        let p = normalize_path(EXE);
        let a = session("a", false);
        let ss = std::slice::from_ref(&a);
        c.change(Command::Remeasure(p.clone()), ss);
        let deadline = c.remeasure_deadlines[&p];
        c.change(Command::ToggleBypass, ss);
        assert_eq!(c.remeasure_deadlines[&p], deadline);
        assert!(c.view(ss, &fg()).reasons[&p].contains("制限時間"));
        c.remeasure_deadlines.insert(p.clone(), Instant::now());
        c.expire_remeasurements();
        assert!(!c.remeasure.contains(&p));
        assert!(c.reasons[&p].contains("バイパス中に制限時間"));
        c.change(Command::ToggleBypass, ss);
        assert!(!c.remeasure.contains(&p));
        assert!(c.pending_volume_feedback.is_empty());
    }

    #[test]
    fn abandoned_session_undo_preserves_prior_committed_override() {
        let path = normalize_path(EXE);
        for fail_first in [false, true] {
            let mut c = state();
            let m = Mock::default();
            let mut a = session("a", false);
            let mut b = session("b", false);
            a.volume = 0.2;
            b.pid += 1;
            let mut ss = [a, b];
            c.cfg.games.get_mut(&path).unwrap().manual_volume = Some(0.8);
            c.session_override.insert("a".into(), 0.2);
            c.apply(&m, &mut ss, &fg(), false);
            c.undo
                .insert(path.clone(), HashMap::from([("a".into(), (0.6, 0.2))]));
            c.change(Command::UndoSession("a".into()), &ss);
            if fail_first {
                m.fail_volume_once.set(true);
                c.apply(&m, &mut ss, &fg(), false);
                assert!(c.pending_undo.contains_key("a"));
                assert_eq!(ss[0].volume, 0.2);
            }
            c.change(Command::ToggleBypass, &ss);
            c.apply(&m, &mut ss, &fg(), false);
            c.change(Command::ToggleBypass, &ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, 0.2);
            assert_eq!(ss[1].volume, 0.8);
            assert_eq!(c.session_override.get("a"), Some(&0.2));
            assert!(!c.pending_undo.contains_key("a"));
        }
    }

    #[test]
    fn bypass_relinquishes_preexisting_undo_even_if_volume_matches_again() {
        let p = normalize_path(EXE);
        for volume in [0.2, 0.8, 0.4] {
            let mut c = state();
            let m = Mock::default();
            let mut ss = [session("a", false)];
            c.cfg.games.get_mut(&p).unwrap().fixed_volume = Some(0.4);
            c.undo
                .insert(p.clone(), HashMap::from([("a".into(), (1., 0.4))]));
            ss[0].volume = 0.4;
            c.applied.insert("a".into(), 0.4);
            assert!(c.view(&ss, &fg()).can_undo.contains(&p));
            c.change(Command::ToggleBypass, &ss);
            c.apply(&m, &mut ss, &fg(), false);
            ss[0].volume = volume;
            c.scanned(&ss);
            c.change(Command::ToggleBypass, &ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert!(!c.view(&ss, &fg()).can_undo.contains(&p));
            c.change(Command::Undo(EXE.into()), &ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, volume.min(0.4));
        }
    }

    #[test]
    fn disabling_or_excluding_a_game_relinquishes_only_its_undo() {
        let p = normalize_path(EXE);
        let unrelated = normalize_path("other.exe");
        for exclude in [false, true] {
            let mut c = state();
            let m = Mock::default();
            let mut ss = [session("a", false)];
            c.cfg.games.get_mut(&p).unwrap().fixed_volume = Some(0.4);
            c.undo
                .insert(p.clone(), HashMap::from([("a".into(), (1., 0.4))]));
            c.undo
                .insert(unrelated.clone(), HashMap::from([("b".into(), (0.9, 0.3))]));
            ss[0].volume = 0.4;
            c.applied.insert("a".into(), 0.4);
            assert!(c.view(&ss, &fg()).can_undo.contains(&p));
            let (release, resume) = if exclude {
                (
                    Command::AddIgnore(EXE.into()),
                    Command::RemoveIgnore("example.exe".into()),
                )
            } else {
                (
                    Command::SetEnabled(EXE.into(), false),
                    Command::SetEnabled(EXE.into(), true),
                )
            };
            c.change(release, &ss);
            assert!(!c.undo.contains_key(&p));
            assert!(c.undo.contains_key(&unrelated));
            c.apply(&m, &mut ss, &fg(), false);
            ss[0].volume = 0.8;
            c.scanned(&ss);
            c.change(resume, &ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, 0.4);
            assert!(!c.view(&ss, &fg()).can_undo.contains(&p));
            c.change(Command::Undo(EXE.into()), &ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, 0.4);
        }
    }

    #[test]
    fn filename_exclusion_relinquishes_only_its_raise_permissions() {
        let mut c = state();
        let m = Mock::default();
        let mut rows = [session("a", false), session("b", false)];
        rows[1].exe_path = r"C:\GVKTest\Other.exe".into();
        let a = normalize_path(EXE);
        let b = normalize_path(&rows[1].exe_path);
        c.cfg.games.insert(b.clone(), GameSettings::default());
        for row in &mut rows {
            row.volume = 0.2;
        }
        c.scanned(&rows);
        c.cfg.games.get_mut(&a).unwrap().fixed_volume = Some(0.8);
        c.allowed_raise
            .extend([("a".into(), (0.8, false)), ("b".into(), (0.8, false))]);

        c.change(Command::AddIgnore(b.clone()), &rows);
        assert!(!c.allowed_raise.contains_key("b"));
        assert!(c.cfg.games.contains_key(&b));
        c.apply(&m, &mut rows, &fg(), false);
        assert_eq!(*m.volumes.borrow(), [0.8]);
        assert_eq!(rows[1].volume, 0.2);
    }

    #[test]
    fn initial_guard_survives_temporary_gap_for_the_same_session() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut ss = [session("a", true)];
        ss[0].volume = 1.;
        let guard = 10f32.powf(-3. / 20.);
        c.guard.insert(p.clone(), ("a".into(), guard));
        c.apply(&Mock::default(), &mut ss, &fg(), false);
        c.measure(&Mock::default(), &mut ss, &ExclusionRules::new(&c.cfg)); // A muted session supplies no capture samples.
        assert_eq!(c.guard[&p], ("a".into(), guard));
        c.apply(&Mock::default(), &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, guard);
    }

    #[test]
    fn exclusion_rules_are_equivalent_at_each_command_boundary() {
        let mut c = state();
        let inputs = [
            r"C:\One\éditeur.exe",
            r"C:\Two\éditeur.exe",
            r"C:\One\game.exe",
        ];
        for entries in [
            vec![],
            vec!["ÉDITEUR.exe"],
            vec![r" C:/One/./ÉDITEUR.exe "],
            vec![r"C:\One\ÉDITEUR.exe", "GAME.EXE"],
            vec!["GAME.EXE"],
        ] {
            c.cfg.exclude_exes = entries.into_iter().map(str::to_owned).collect();
            let rules = ExclusionRules::new(&c.cfg);
            for input in inputs {
                let path = normalize_path(input);
                assert_eq!(rules.matches(&path), excluded(&c.cfg, &path));
            }
        }
    }

    #[test]
    fn unicode_filename_exclusions_match_across_paths_but_full_paths_do_not() {
        let mut c = state();
        let first = normalize_path(r"C:\One\éditeur.exe");
        let second = normalize_path(r"C:\Two\éditeur.exe");
        c.cfg.exclude_exes = vec!["ÉDITEUR.exe".into()];
        assert!(excluded(&c.cfg, &first));
        assert!(excluded(&c.cfg, &second));
        c.cfg.exclude_exes = vec![r"C:\One\ÉDITEUR.exe".into()];
        assert!(excluded(&c.cfg, &first));
        assert!(!excluded(&c.cfg, &second));
    }

    fn background() -> Foreground {
        (999, "other.exe".into(), false)
    }
    fn fg() -> Foreground {
        (1234567, EXE.into(), false)
    }

    #[test]
    fn transient_unknown_foreground_preserves_mute_until_foreground_or_bypass() {
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("a", false)];
        let unknown = (0, String::new(), false);
        c.cfg
            .games
            .get_mut(&normalize_path(EXE))
            .unwrap()
            .mute_when_inactive = true;
        c.apply(&m, &mut ss, &unknown, false);
        assert!(!ss[0].muted);
        c.apply(&m, &mut ss, &background(), false);
        assert!(ss[0].muted);
        c.apply(&m, &mut ss, &unknown, false);
        assert!(ss[0].muted);
        c.apply(&m, &mut ss, &fg(), false);
        assert!(!ss[0].muted);
        c.apply(&m, &mut ss, &background(), false);
        c.change(Command::ToggleBypass, &ss);
        c.apply(&m, &mut ss, &unknown, false);
        assert!(!ss[0].muted);
    }

    #[test]
    fn game_capture_rotates_silent_pid_but_keeps_audible_progress() {
        let now = Instant::now();
        let mut choice = GameCaptureChoice {
            key: "a".into(),
            last_progress: now,
        };
        let candidates = ["a", "b"];
        assert!(!choice.select(&candidates, now + GAME_CAPTURE_SLICE / 2));
        assert!(choice.select(&candidates, now + GAME_CAPTURE_SLICE));
        assert_eq!(choice.key, "b");
        choice.last_progress = now + GAME_CAPTURE_SLICE * 2;
        assert!(!choice.select(&candidates, now + GAME_CAPTURE_SLICE * 2));
        assert!(choice.select(&candidates, now + GAME_CAPTURE_SLICE * 3));
        assert_eq!(choice.key, "a");
        assert!(choice.select(&["b"], now + GAME_CAPTURE_SLICE * 4));
        assert_eq!(choice.key, "b");
        assert!(!choice.select(&["b"], now + GAME_CAPTURE_SLICE * 5));
    }

    #[test]
    fn game_remeasure_rotation_is_order_independent_and_clears_only_capture_retry() {
        let mut c = state();
        let a = session("a", false);
        let mut b = a.clone();
        b.key = "b".into();
        b.pid += 1;
        let path = normalize_path(&a.exe_path);
        let counts = HashMap::from([(a.pid, 1), (b.pid, 1)]);
        let now = Instant::now();
        let deadline = now + remeasure_timeout(60);
        c.remeasure.insert(path.clone());
        c.remeasure_deadlines.insert(path.clone(), deadline);
        c.choose_game_capture(
            &[b.clone(), a.clone()],
            &counts,
            now,
            &ExclusionRules::new(&c.cfg),
        );
        assert_eq!(c.game_capture_choice[&path].key, "a");
        c.retry.insert(path.clone(), now + GAME_CAPTURE_SLICE * 2);
        c.baseline.insert(path.clone(), 0.5);
        c.choose_game_capture(
            &[a.clone(), b.clone()],
            &counts,
            now + GAME_CAPTURE_SLICE,
            &ExclusionRules::new(&c.cfg),
        );
        assert_eq!(c.game_capture_choice[&path].key, "b");
        assert!(!c.retry.contains_key(&path));
        assert!(!c.baseline.contains_key(&path));
        assert_eq!(c.remeasure_deadlines[&path], deadline);
        c.clear_measurement_job(&path);
        assert!(c.game_capture_choice.is_empty());
        c.choose_game_capture(
            &[a.clone(), b.clone()],
            &counts,
            now,
            &ExclusionRules::new(&c.cfg),
        );
        assert!(c.game_capture_choice.is_empty()); // First calibration waits for an exact singleton.
        c.cfg.games.get_mut(&path).unwrap().fixed_volume = Some(0.6);
        c.choose_game_capture(
            &[a.clone(), b.clone()],
            &counts,
            now,
            &ExclusionRules::new(&c.cfg),
        );
        assert_eq!(c.game_capture_choice[&path].key, "a"); // Remembered monitoring retains rotation.
        c.choose_game_capture(
            &[a.clone(), b.clone()],
            &counts,
            now + GAME_CAPTURE_SLICE,
            &ExclusionRules::new(&c.cfg),
        );
        assert_eq!(c.game_capture_choice[&path].key, "b");
        c.change(Command::RemeasureForeground(a.pid), &[a.clone(), b.clone()]);
        assert!(c.scoped_remeasure.contains_key(&path));
        c.choose_game_capture(
            &[a, b],
            &counts,
            now + GAME_CAPTURE_SLICE * 2,
            &ExclusionRules::new(&c.cfg),
        );
        assert!(c.game_capture_choice.is_empty()); // Exact hotkey path.
    }

    #[test]
    fn fixed_volume_monitor_rotates_silent_pid_but_not_manual_fixed_or_overrides() {
        let mut c = state();
        let a = session("a", false);
        let b = AudioSession {
            pid: a.pid + 1,
            ..session("b", false)
        };
        let path = normalize_path(EXE);
        let sessions = [a.clone(), b.clone()];
        let counts = HashMap::from([(a.pid, 1), (b.pid, 1)]);
        let now = Instant::now();
        c.cfg.games.get_mut(&path).unwrap().fixed_volume = Some(0.5);
        c.choose_game_capture(&sessions, &counts, now, &ExclusionRules::new(&c.cfg));
        assert_eq!(
            c.game_capture_choice.get(&path).map(|x| x.key.as_str()),
            Some("a")
        );
        c.choose_game_capture(
            &sessions,
            &counts,
            now + GAME_CAPTURE_SLICE,
            &ExclusionRules::new(&c.cfg),
        );
        assert_eq!(c.game_capture_choice[&path].key, "b");
        c.session_override.insert(b.key, 0.5);
        c.choose_game_capture(
            &sessions,
            &counts,
            now + GAME_CAPTURE_SLICE,
            &ExclusionRules::new(&c.cfg),
        );
        assert_eq!(c.game_capture_choice[&path].key, "a");
        c.cfg.games.get_mut(&path).unwrap().manual_volume = Some(0.5);
        c.choose_game_capture(
            &sessions,
            &counts,
            now + GAME_CAPTURE_SLICE,
            &ExclusionRules::new(&c.cfg),
        );
        assert!(!c.game_capture_choice.contains_key(&path));
    }

    #[test]
    fn manual_measurement_snapshots_shared_duration_in_all_entry_points() {
        let default = Settings::default().initial_sample_count;
        for count in [default, 150, 1200] {
            let sessions = [session("a", false)];
            for cmd in [
                Command::Remeasure(EXE.into()),
                Command::RemeasureSession("a".into()),
                Command::RemeasureForeground(sessions[0].pid),
            ] {
                let mut c = state();
                c.cfg.initial_sample_count = count;
                c.scanned(&sessions);
                let earliest = Instant::now() + remeasure_timeout(count);
                c.change(cmd, &sessions);
                c.cfg.initial_sample_count = 900;
                let overlay = c.pending_overlay(&sessions, &fg()).unwrap();
                assert!(overlay.remeasuring);
                assert_eq!(overlay.total, count);
                assert!(c.remeasure_deadlines[&normalize_path(EXE)] >= earliest);
            }
        }
    }

    #[test]
    fn remeasure_timeout_is_bounded_by_shared_audible_duration() {
        assert_eq!(
            remeasure_timeout(Settings::default().initial_sample_count),
            Duration::from_secs(90)
        );
        assert_eq!(remeasure_timeout(150), Duration::from_secs(45));
        assert_eq!(remeasure_timeout(600), Duration::from_secs(180));
        assert_eq!(remeasure_timeout(1200), Duration::from_secs(360));
    }

    #[test]
    fn manual_trial_seeds_then_raises_above_old_gain_and_saves_only_verified_value() {
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("a", false)];
        let path = normalize_path(EXE);
        c.cfg.games.get_mut(&path).unwrap().fixed_volume = Some(0.8);
        c.cfg.initial_sample_count = 150;
        c.scanned(&ss);
        c.change(Command::Remeasure(EXE.into()), &ss);
        let start = Instant::now();
        c.manual_jobs
            .insert(path.clone(), InitialJob::new(ss[0].key.clone(), start, 150));
        let hop = LoudnessHop {
            momentary_lufs: Some(-48.),
            audible: true,
        };
        for i in 0..=150 {
            let now = start + Duration::from_millis(i * 100);
            let started = c.has_owned_guard(&path, Some(&ss[0].key));
            let step = c
                .manual_jobs
                .get_mut(&path)
                .unwrap()
                .candidate(InitialPoll {
                    now,
                    started,
                    hops: &[hop],
                    raw_audible: true,
                    unsettled: f64::NEG_INFINITY,
                    original: 1.,
                    current: ss[0].volume,
                    target: -30.,
                    floor: 0.01,
                });
            if let Some(step) = step {
                c.apply_manual_trial(&m, &mut ss[0], path.clone(), step, Some(now), false);
            }
            if i == 0 {
                assert_eq!(ss[0].volume, INITIAL_FACTOR);
                assert_eq!(c.manual_jobs[&path].minute.sample_count(), 0);
            }
            assert_eq!(c.cfg.games[&path].fixed_volume, Some(0.8));
            c.apply(&m, &mut ss, &fg(), false);
        }
        assert!(ss[0].volume > 0.8);
        let writes = m.volumes.borrow().len();
        m.fail_confirmation_once.set(true);
        c.confirm_scoped_results(&m, &mut ss);
        assert_eq!(c.cfg.games[&path].fixed_volume, Some(0.8));
        assert!(c.pending_volume_feedback.contains_key(&ss[0].key));
        c.confirm_scoped_results(&m, &mut ss);
        assert_eq!(m.volumes.borrow().len(), writes);
        assert_eq!(c.cfg.games[&path].fixed_volume, Some(ss[0].volume));
    }

    #[test]
    fn manual_trial_inherits_initial_exact_lease_without_a_second_seed_or_baseline_loss() {
        let (mut c, m, mut ss, path) = trimmed();
        let now = Instant::now();
        c.initial_jobs
            .insert(path.clone(), InitialJob::new(ss[0].key.clone(), now, 600));
        c.change(Command::RemeasureSession(ss[0].key.clone()), &ss);
        assert!(c.has_owned_guard(&path, Some(&ss[0].key)));
        c.manual_jobs
            .insert(path.clone(), InitialJob::new(ss[0].key.clone(), now, 600));
        let hop = LoudnessHop {
            momentary_lufs: Some(-48.),
            audible: true,
        };
        let writes = m.volumes.borrow().len();
        let step = c
            .manual_jobs
            .get_mut(&path)
            .unwrap()
            .candidate(InitialPoll {
                now,
                started: true,
                hops: &[hop],
                raw_audible: true,
                unsettled: f64::NEG_INFINITY,
                current: ss[0].volume,
                original: 1.,
                target: -30.,
                floor: 0.01,
            });
        assert!(step.is_none());
        assert_eq!(c.manual_jobs[&path].minute.sample_count(), 1);
        assert_eq!(m.volumes.borrow().len(), writes);
        c.change(Command::UndoSession(ss[0].key.clone()), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.8);
    }

    #[test]
    fn manual_trial_game_level_update_respects_unverified_or_muted_siblings() {
        let mut c = state();
        let m = Mock::default();
        let path = normalize_path(EXE);
        let mut ss = [session("a", false), session("b", false), session("c", true)];
        ss[1].pid += 1;
        ss[2].pid += 2;
        c.cfg.games.get_mut(&path).unwrap().fixed_volume = Some(0.8);
        c.scanned(&ss);
        c.change(Command::Remeasure(EXE.into()), &ss);
        let now = Instant::now();
        c.manual_jobs
            .insert(path.clone(), InitialJob::new(ss[0].key.clone(), now, 600));
        c.apply_manual_trial(
            &m,
            &mut ss[0],
            path.clone(),
            StartStep {
                volume: 0.6,
                completed: Some(-20.),
            },
            Some(now),
            false,
        );
        assert_eq!(ss[1].volume, 0.8);
        c.confirm_scoped_results(&m, &mut ss);
        assert_eq!(c.cfg.games[&path].fixed_volume, Some(0.6));
        c.cfg.games.get_mut(&path).unwrap().mute_when_inactive = false;
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume, ss[2].volume], [0.6, 0.6, 0.8]);
    }

    #[test]
    fn bypass_cancels_unconfirmed_manual_trial_without_resurrecting_it() {
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("a", false)];
        let path = normalize_path(EXE);
        c.cfg.games.get_mut(&path).unwrap().fixed_volume = Some(0.8);
        c.scanned(&ss);
        c.change(Command::Remeasure(EXE.into()), &ss);
        c.manual_jobs.insert(
            path.clone(),
            InitialJob::new(ss[0].key.clone(), Instant::now(), 600),
        );
        c.apply_manual_trial(
            &m,
            &mut ss[0],
            path.clone(),
            StartStep {
                volume: 0.6,
                completed: Some(-20.),
            },
            None,
            false,
        );
        c.change(Command::ToggleBypass, &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.8);
        c.change(Command::ToggleBypass, &ss);
        assert!(!c.manual_jobs.contains_key(&path));
        assert!(!c.remeasure.contains(&path));
        assert!(c.pending_volume_feedback.is_empty());
        assert_eq!(c.cfg.games[&path].fixed_volume, Some(0.8));
    }

    #[test]
    fn aborted_manual_trial_restores_exact_owned_volume_but_not_external_changes() {
        for external in [false, true] {
            let mut c = state();
            let m = Mock::default();
            let mut ss = [session("a", false)];
            let path = normalize_path(EXE);
            c.cfg.games.get_mut(&path).unwrap().fixed_volume = Some(0.5);
            c.scanned(&ss);
            c.change(Command::Remeasure(EXE.into()), &ss);
            c.manual_jobs.insert(
                path.clone(),
                InitialJob::new(ss[0].key.clone(), Instant::now(), 600),
            );
            c.apply_manual_trial(
                &m,
                &mut ss[0],
                path.clone(),
                StartStep {
                    volume: 0.6,
                    completed: None,
                },
                None,
                false,
            );
            assert!(c.view(&ss, &fg()).can_undo_sessions.contains(&ss[0].key));
            c.change(Command::UndoSession(ss[0].key.clone()), &ss);
            if external {
                ss[0].volume = 0.4;
            }
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, if external { 0.4 } else { 0.8 });
            assert_eq!(c.cfg.games[&path].fixed_volume, Some(0.5));
        }
    }

    #[test]
    fn helper_exes_are_not_discovered_but_can_be_manually_added() {
        let mut c = state();
        c.cfg.game_dirs = vec![r"C:\GVKTest".into()];
        let mut ss = [session("a", false)];
        ss[0].exe_path = r"C:\GVKTest\GameCrashReporter.exe".into();
        let p = normalize_path(&ss[0].exe_path);
        c.scanned(&ss);
        assert!(!c.cfg.games.contains_key(&p));
        c.change(Command::SetEnabled(p.clone(), true), &ss);
        assert!(c.cfg.games[&p].enabled);
    }

    fn reserve_fixture(
        candidates: impl IntoIterator<Item = std::path::PathBuf>,
    ) -> std::path::PathBuf {
        candidates
            .into_iter()
            .find(|dir| match std::fs::create_dir(dir) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
                Err(e) => panic!("fixture directory: {e}"),
            })
            .expect("could not reserve fixture directory")
    }

    fn fixture_dir() -> std::path::PathBuf {
        let parent = std::env::temp_dir();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        reserve_fixture((0..128).map(|attempt| {
            parent.join(format!(
                "gvk-worker-shutdown-{}-{nonce}-{attempt}",
                std::process::id()
            ))
        }))
    }

    #[test]
    fn fixture_reservation_does_not_touch_existing_contents() {
        let dir = fixture_dir();
        let sentinel = dir.join("sentinel");
        std::fs::write(&sentinel, b"preserve").unwrap();
        let next = dir.join("next");
        assert_eq!(reserve_fixture([dir.clone(), next.clone()]), next);
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"preserve");
        std::fs::remove_dir(next).unwrap();
        std::fs::remove_file(sentinel).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn worker_flushes_commands_across_multiple_batches_after_view_receiver_closes() {
        let dir = fixture_dir();
        let path = dir.join("config.json");
        let (tx, rx) = std::sync::mpsc::channel();
        let (view, views) = crate::view_mailbox::mailbox();
        drop(views);
        for n in 0..80 {
            tx.send(Command::SetGlobalTarget(
                -20. - f64::from(n) / 10.,
                n as u64,
            ))
            .unwrap();
        }
        tx.send(Command::Shutdown).unwrap();
        std::thread::spawn({
            let path = path.clone();
            move || run(path, false, rx, view)
        })
        .join()
        .unwrap()
        .unwrap();
        let target = config::load(&path).unwrap().target_lufs;
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(target, -27.9);
    }

    #[test]
    fn later_session_fix_cancels_queued_remeasurement() {
        let mut c = state();
        let a = session("a", false);
        let mut b = session("b", false);
        b.pid += 1;
        let mut sessions = [a, b];
        c.scanned(&sessions);
        c.change(Command::RemeasureSession("a".into()), &sessions);
        c.change(Command::RemeasureSession("b".into()), &sessions);
        c.change(Command::SetSessionVolume("b".into(), 0.25), &sessions);
        c.clear_measurement(&normalize_path(EXE));
        c.start_ready_measurements(&sessions);
        c.apply(&Mock::default(), &mut sessions, &fg(), false);
        assert!(c.remeasure.is_empty());
        assert_eq!(sessions[1].volume, 0.25);
    }

    #[test]
    fn a_new_request_neither_duplicates_nor_overtakes_waiting_work() {
        let mut c = state();
        let path = normalize_path(EXE);
        let mut b = session("b", false);
        b.pid += 1;
        let mut third = session("c", false);
        third.pid += 2;
        let sessions = [session("a", false), b, third];
        c.scanned(&sessions);
        for key in ["a", "b"] {
            c.change(Command::RemeasureSession(key.into()), &sessions);
        }
        c.change(Command::SetSessionVolume("a".into(), 0.25), &sessions);
        c.change(Command::RemeasureSession("c".into()), &sessions);
        c.change(Command::RemeasureSession("b".into()), &sessions);
        c.start_ready_measurements(&sessions);
        assert_eq!(c.scoped_remeasure[&path].1, "b");
        c.clear_measurement(&path);
        c.start_ready_measurements(&sessions);
        assert_eq!(c.scoped_remeasure[&path].1, "c");
        c.clear_measurement(&path);
        c.start_ready_measurements(&sessions);
        assert!(c.remeasure.is_empty());
    }

    #[test]
    fn apply_all_preserves_zero_and_overrides_outside_affected_games() {
        let mut c = state();
        let mut excluded_session = session("excluded", false);
        excluded_session.exe_path = r"C:\GVKTest\Excluded.exe".into();
        let excluded_path = normalize_path(&excluded_session.exe_path);
        c.cfg.games.insert(excluded_path, GameSettings::default());
        c.cfg.exclude_exes.push("Excluded.exe".into());
        let sessions = [
            session("affected", false),
            session("zero", false),
            excluded_session,
        ];
        c.scanned(&sessions);
        for (key, volume) in [
            ("affected", 0.25),
            ("zero", 0.),
            ("unknown", 0.4),
            ("excluded", 0.5),
        ] {
            c.session_override.insert(key.into(), volume);
        }
        c.change(Command::ApplyAll, &sessions);
        assert!(!c.session_override.contains_key("affected"));
        assert_eq!(c.session_override["zero"], 0.);
        assert_eq!(c.session_override["unknown"], 0.4);
        assert_eq!(c.session_override["excluded"], 0.5);
    }

    #[test]
    fn apply_all_supersedes_an_uncommitted_game_undo() {
        let mut c = state();
        let p = normalize_path(EXE);
        c.cfg.games.get_mut(&p).unwrap().measured_lufs = Some(-20.);
        c.cfg.target_lufs = -40.;
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.undo
            .insert(p.clone(), HashMap::from([("a".into(), (0.42, 0.8))]));
        c.applied.insert("a".into(), 0.8);
        c.change(Command::Undo(p), &ss);
        assert!(c.pending_undo.contains_key("a"));
        c.change(Command::ApplyAll, &ss);
        c.apply(&Mock::default(), &mut ss, &fg(), false);
        assert!((ss[0].volume - 0.1).abs() < 0.0001);
        assert!(!c.session_override.contains_key("a"));
    }

    #[test]
    fn game_reference_uses_saved_volume_independent_of_session_order() {
        let mut c = state();
        let path = normalize_path(EXE);
        let g = c.cfg.games.get_mut(&path).unwrap();
        g.measured_lufs = Some(-20.);
        g.manual_volume = Some(0.5);
        let mut sessions = [session("a", false), session("b", false)];
        sessions[0].volume = 0.1;
        sessions[1].volume = 0.8;
        c.session_loudness.insert("a".into(), -20.);
        c.change(Command::TargetFromGame(EXE.into()), &sessions);
        assert_eq!(c.cfg.target_lufs, -26.);
        c.change(Command::TargetFromSession("a".into()), &sessions);
        assert_eq!(c.cfg.target_lufs, -40.);
        sessions.reverse();
        c.change(Command::TargetFromGame(EXE.into()), &sessions);
        assert_eq!(c.cfg.target_lufs, -26.);
        c.change(Command::TargetFromGame(EXE.into()), &[]);
        assert_eq!(c.cfg.target_lufs, -26.);
    }

    #[test]
    fn pending_undo_blocks_older_queued_remeasurement_but_not_other_games() {
        let mut c = state();
        let path = normalize_path(EXE);
        let mut sessions = [
            session("a", false),
            session("b", false),
            session("c", false),
        ];
        sessions[1].pid += 1;
        sessions[2].pid += 2;
        sessions[2].exe_path = r"C:\Game\other.exe".into();
        let other = normalize_path(&sessions[2].exe_path);
        c.cfg
            .games
            .insert(other.clone(), c.cfg.games[&path].clone());
        c.scanned(&sessions);
        let mixer = Mock::default();
        c.apply(&mixer, &mut sessions, &fg(), false);
        c.begin_session_measurement(&sessions[0], &sessions, false, None);
        c.begin_session_measurement(&sessions[1], &sessions, false, None);
        c.remeasure_queue.push(remeasure_queue::Request {
            path: other.clone(),
            pid: sessions[2].pid,
            key: "c".into(),
            hotkey: false,
            session_only: false,
        });
        c.undo
            .entry(path.clone())
            .or_default()
            .insert("b".into(), (0.6, 0.8));
        c.change(Command::UndoSession("b".into()), &sessions);
        c.clear_request(&path);
        mixer.fail_volume_once.set(true);
        c.apply(&mixer, &mut sessions, &fg(), false);
        assert!(c.pending_undo.contains_key("b"));
        c.start_ready_measurements(&sessions);
        assert!(!c.remeasure.contains(&path));
        assert!(c.remeasure.contains(&other));
        c.apply(&mixer, &mut sessions, &fg(), false);
        c.start_ready_measurements(&sessions);
        assert_eq!(sessions[1].volume, 0.6);
        assert!(!c.remeasure.contains(&path));
        assert!(!c.remeasure_queue.has_path(&path));
    }

    #[test]
    fn successful_undo_or_external_volume_cancels_only_that_sessions_queued_measurement() {
        for undo in [true, false] {
            let mut c = state();
            let path = normalize_path(EXE);
            let mut sessions = [session("a", false), session("b", false)];
            c.scanned(&sessions);
            c.apply(&Mock::default(), &mut sessions, &fg(), false);
            for s in &sessions {
                c.remeasure_queue.push(remeasure_queue::Request {
                    path: path.clone(),
                    pid: s.pid,
                    key: s.key.clone(),
                    hotkey: false,
                    session_only: false,
                });
            }
            if undo {
                c.undo
                    .entry(path.clone())
                    .or_default()
                    .insert("a".into(), (0.6, 0.8));
                c.change(Command::UndoSession("a".into()), &sessions);
                let m = Mock::default();
                m.fail_volume_once.set(true);
                c.apply(&m, &mut sessions, &fg(), false);
                assert_eq!(sessions[0].volume, 0.8);
                c.apply(&m, &mut sessions, &fg(), false);
                assert_eq!(sessions[0].volume, 0.6);
            } else {
                sessions[0].volume = 0.6;
                c.scanned(&sessions);
            }
            assert_eq!(c.remeasure_queue.take_ready(|_| true).unwrap().key, "b");
            assert!(c.remeasure_queue.take_ready(|_| true).is_none());
        }
    }

    #[test]
    fn r38_external_edit_partial_inventory_stays_session_local() {
        let mut c = state();
        let m = Mock::default();
        let mut a = session("a", false);
        let mut b = session("b", false);
        b.device_id = "other".into();
        b.volume = 0.2;
        let path = normalize_path(EXE);
        c.cfg.games.get_mut(&path).unwrap().fixed_volume = Some(0.2);
        c.active_endpoint_catalog = Some(HashSet::from(["device".into(), "other".into()]));
        c.apply(&m, std::slice::from_mut(&mut a), &fg(), false);
        a.volume = 0.8;
        c.scanned_with_coverage(std::slice::from_ref(&a), &HashSet::from(["device".into()]));
        let mut ss = [a, b];
        c.scanned_with_coverage(&ss, &HashSet::from(["device".into(), "other".into()]));
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.8);
        assert_eq!(ss[1].volume, 0.2);
        assert_eq!(c.cfg.games[&path].manual_volume, None);
    }

    #[test]
    fn r38_external_edit_reports_canceled_queued_hotkey_once() {
        for hotkey in [false, true] {
            let mut c = state();
            let path = normalize_path(EXE);
            let mut ss = [session("a", false), session("b", false)];
            ss[0].pid = 73;
            ss[1].pid = 74;
            c.scanned(&ss);
            c.apply(&Mock::default(), &mut ss, &fg(), false);
            c.remeasure.insert(path.clone());
            c.scoped_remeasure
                .insert(path.clone(), (74, "b".into(), true));
            c.pending_hotkey.insert(path.clone());
            c.remeasure_queue.push(remeasure_queue::Request {
                path: path.clone(),
                pid: 73,
                key: "a".into(),
                hotkey,
                session_only: true,
            });
            ss[0].volume = 0.6;
            c.scanned(&ss);
            c.scanned(&ss);
            assert_eq!(
                c.foreground_feedback.as_ref().map(|(n, pid, _)| (*n, *pid)),
                hotkey.then_some((1, 73))
            );
            assert!(c.remeasure_queue.take_ready(|_| true).is_none());
            assert_eq!(c.scoped_remeasure[&path].1, "b");
            assert!(c.remeasure.contains(&path));
        }
    }

    #[test]
    fn game_save_and_delete_clear_overrides_even_when_endpoint_is_unavailable() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut sessions = [session("a", false)];
        c.scanned(&sessions);
        c.change(Command::SetSessionVolume("a".into(), 0.8), &sessions);
        c.scanned_with_coverage(&[], &HashSet::new());
        c.change(Command::SetVolume(EXE.into(), 0.), &[]);
        c.apply(&Mock::default(), &mut sessions, &fg(), false);
        assert_eq!(sessions[0].volume, 0.);
        c.change(Command::SetSessionVolume("a".into(), 0.2), &sessions);
        c.change(Command::RemoveGame(EXE.into()), &[]);
        assert!(c.session_override.is_empty());
        c.scanned_with_coverage(&[], &HashSet::new());
        assert!(c.forgotten.contains(&p));
        c.scanned_with_coverage(&[], &HashSet::from(["device".into()]));
        assert!(!c.forgotten.contains(&p));
    }
    #[test]
    fn deleting_game_discards_only_its_exact_session_calibration() {
        let mut c = state();
        let a = session("a", false);
        let mut other = session("other", false);
        other.exe_path = r"C:\GVKTest\Other.exe".into();
        c.scanned(&[a, other]);
        c.session_loudness.insert("a".into(), -20.);
        c.session_loudness.insert("other".into(), -30.);
        c.change(Command::RemoveGame(EXE.into()), &[]);
        assert_eq!(c.session_loudness, HashMap::from([("other".into(), -30.)]));
    }

    #[test]
    fn stopping_game_management_cancels_waiting_sessions_for_that_game_only() {
        let path = normalize_path(EXE);
        for command in [
            Command::SetEnabled(EXE.into(), false),
            Command::AddIgnore(EXE.into()),
            Command::RemoveGame(EXE.into()),
        ] {
            let mut c = state();
            let a = session("a", false);
            let mut b = session("b", false);
            b.pid += 1;
            let mut sessions = [a, b];
            c.scanned(&sessions);
            c.change(Command::RemeasureSession("a".into()), &sessions);
            c.change(Command::RemeasureSession("b".into()), &sessions);
            assert!(c.remeasure_queue.has_path(&path));
            let other = remeasure_queue::Request {
                path: "other".into(),
                key: "other".into(),
                pid: 3,
                hotkey: false,
                session_only: true,
            };
            c.remeasure_queue.push(other.clone());
            let mixer = Mock::default();
            c.apply(&mixer, &mut sessions, &background(), false);
            assert!(sessions.iter().all(|s| s.muted));
            c.pending_undo.insert("a".into(), path.clone());
            c.pending_undo.insert("other".into(), other.path.clone());
            let removing = matches!(command, Command::RemoveGame(_));
            c.change(command, &sessions);
            assert_eq!(c.cfg.games.contains_key(&path), !removing);
            assert_eq!(
                c.pending_undo,
                HashMap::from([("other".into(), other.path.clone())])
            );
            assert!(c.has_owned_effects());
            c.apply(&mixer, &mut sessions, &background(), false);
            assert!(sessions.iter().all(|s| !s.muted));
            assert!(!c.remeasure.contains(&path));
            assert!(!c.remeasure_queue.has_path(&path));
            assert_eq!(c.remeasure_queue.take_ready(|_| true), Some(other));
        }
    }

    #[test]
    fn shutdown_observes_last_moment_external_volume_and_retries() {
        let mut c = state();
        let mut m = Mock::default();
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.guard.insert(normalize_path(EXE), ("a".into(), 0.4));
        c.apply(&m, &mut ss, &fg(), false);
        m.volumes.borrow_mut().clear();
        let mut calls = 0;
        restore_on_exit(&mut c, &mut m, |_| {
            calls += 1;
            if calls == 1 {
                return Err("transient".into());
            }
            let mut current = session("a", false);
            current.volume = 0.27;
            Ok(ObservedScan {
                sessions: vec![current],
                complete: HashSet::from(["device".into()]),
                catalog: Some(HashSet::from(["device".into()])),
                uncertainty: HashSet::new(),
                fresh_catalog: true,
            })
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert!(m.volumes.borrow().is_empty());
    }
    #[test]
    fn external_volume_is_game_wide_only_with_fresh_complete_inventory() {
        for (fresh_catalog, complete_other, expect_global) in [
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            let mut c = state();
            let path = normalize_path(EXE);
            c.applied.insert("a".into(), 0.9);
            let mut a = session("a", false);
            a.volume = 0.27;
            let mut complete = HashSet::from(["device".into()]);
            if complete_other {
                complete.insert("other".into());
            }
            ObservedScan {
                sessions: vec![a],
                complete,
                catalog: Some(HashSet::from(["device".into(), "other".into()])),
                uncertainty: HashSet::new(),
                fresh_catalog,
            }
            .observe(&mut c);
            assert_eq!(
                c.cfg.games[&path].manual_volume,
                expect_global.then_some(0.27)
            );
            assert_eq!(
                c.session_override.get("a").copied(),
                (!expect_global).then_some(0.27)
            );
        }
    }

    #[test]
    fn shutdown_uses_catalog_from_same_scan_as_session_coverage() {
        let mut c = state();
        let path = normalize_path(EXE);
        c.active_endpoint_catalog = Some(HashSet::from(["device".into()]));
        c.applied.insert("a".into(), 0.9);
        let mut a = session("a", false);
        a.volume = 0.27;
        restore_on_exit(&mut c, &mut Mock::default(), |_| {
            Ok(ObservedScan {
                sessions: vec![a.clone()],
                complete: HashSet::from(["device".into()]),
                catalog: Some(HashSet::from(["device".into(), "other".into()])),
                uncertainty: HashSet::new(),
                fresh_catalog: true,
            })
        })
        .unwrap();
        assert_eq!(c.cfg.games[&path].manual_volume, None);
        assert_eq!(c.session_override.get("a").copied(), Some(0.27));
    }

    #[test]
    fn shutdown_refuses_stale_snapshot_when_scan_fails() {
        let mut c = state();
        let mut m = Mock::default();
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.apply(&m, &mut ss, &background(), false);
        m.volumes.borrow_mut().clear();
        m.mutes.borrow_mut().clear();
        let err = restore_on_exit(&mut c, &mut m, |_| Err("unavailable".into())).unwrap_err();
        assert!(err.contains("unavailable"));
        assert!(m.volumes.borrow().is_empty() && m.mutes.borrow().is_empty());
    }
    #[test]
    fn preview_never_modifies_mixer_or_config() {
        let mut c = state();
        c.armed = false;
        let m = Mock::default();
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.change(Command::SetVolume(EXE.into(), 0.15), &ss);
        c.apply(&m, &mut ss, &background(), false);
        c.apply(&m, &mut ss, &fg(), true);
        assert!(m.mutes.borrow().is_empty() && m.volumes.borrow().is_empty() && !c.dirty);
    }
    #[test]
    fn new_instance_is_never_unmuted_even_after_endpoint_loss() {
        for gap in [false, true] {
            let mut c = state();
            let m = Mock::default();
            let mut ss = [session("a", false)];
            c.scanned(&ss);
            c.apply(&m, &mut ss, &background(), false);
            if gap {
                c.scanned_with_coverage(&[], &HashSet::new());
            } else {
                c.scanned(&[]);
            }
            let mut replacement = [session("b", true)];
            c.scanned(&replacement);
            c.apply(&m, &mut replacement, &fg(), false);
            assert!(replacement[0].muted);
            assert_eq!(*m.mutes.borrow(), vec![true]);
        }
    }

    #[test]
    fn discarded_scan_revokes_observed_mute_release_without_inferring_absence() {
        for fail_refresh in [false, true] {
            let mut c = state();
            let m = Mock::default();
            let mut a = session("a", false);
            let mut b = session("b", false);
            let mut absent = session("absent", false);
            c.mutes.apply(&m, &mut a, true).unwrap();
            c.mutes.apply(&m, &mut absent, true).unwrap();
            c.applied.insert(b.key.clone(), b.volume);
            b.volume = 0.2;
            let mut released = a.clone();
            released.muted = false;
            let scan = |sessions, fresh_catalog| ObservedScan {
                sessions,
                complete: HashSet::from([a.device_id.clone()]),
                catalog: Some(HashSet::from([a.device_id.clone()])),
                uncertainty: HashSet::new(),
                fresh_catalog,
            };
            let result = refresh_external_observation(
                scan(vec![released, b.clone()], false),
                &mut c,
                || {
                    if fail_refresh {
                        Err("refresh failed".into())
                    } else {
                        Ok(scan(vec![a.clone(), b.clone(), absent.clone()], true))
                    }
                },
            );
            assert_eq!(observe_scan(result, &mut c).is_none(), fail_refresh);
            let (sessions, _, _) = scan(vec![a.clone(), b, absent.clone()], true).observe(&mut c);
            assert_eq!(sessions.len(), 3);
            c.mutes.apply(&m, &mut a, false).unwrap();
            c.mutes.apply(&m, &mut absent, false).unwrap();
            assert!(
                a.muted,
                "external mute must survive; refresh failed: {fail_refresh}"
            );
            assert!(
                !absent.muted,
                "absence in discarded scan is not evidence of release"
            );
            assert_eq!(*m.mutes.borrow(), vec![true, true, false]);
        }
    }

    #[test]
    fn incomplete_endpoint_revokes_ownership_of_observed_unmuted_instance() {
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.apply(&m, &mut ss, &background(), false);
        ss[0].muted = false;
        c.scanned_with_coverage(&ss, &HashSet::new());
        ss[0].muted = true;
        c.scanned_with_coverage(&ss, &HashSet::new());
        c.apply(&m, &mut ss, &fg(), false);
        assert!(ss[0].muted);
        assert_eq!(*m.mutes.borrow(), vec![true]);
    }

    #[test]
    fn exact_owned_mute_restores_after_incomplete_endpoint_snapshot() {
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.apply(&m, &mut ss, &background(), false);
        c.scanned_with_coverage(&[], &HashSet::new());
        c.scanned(&ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert!(!ss[0].muted);
        assert_eq!(*m.mutes.borrow(), vec![true, false]);
    }

    #[test]
    fn foreground_remeasure_reports_external_change_only_for_its_owner() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut ss = [session("a", false), session("b", false)];
        ss[1].pid = ss[0].pid + 1;
        c.apply(&Mock::default(), &mut ss, &fg(), false);
        c.change(Command::RemeasureForeground(ss[0].pid), &ss);
        ss[1].volume = 0.4;
        c.scanned(&ss);
        assert!(c.scoped_remeasure.contains_key(&p));
        assert!(c.foreground_feedback.is_none());
        ss[0].volume = 0.3;
        c.scanned(&ss);
        assert!(!c.scoped_remeasure.contains_key(&p));
        let (serial, pid, message) = c.foreground_feedback.clone().unwrap();
        assert_eq!(pid, ss[0].pid);
        assert!(message.contains("Windows 音量ミキサー"));
        c.scanned(&ss);
        c.apply(&Mock::default(), &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.3);
        assert_eq!(c.foreground_feedback.unwrap().0, serial);
    }

    #[test]
    fn foreground_remeasure_reports_only_changed_effective_target_even_when_pinned() {
        let mut c = state();
        let p = normalize_path(EXE);
        let ss = [session("a", false)];
        let g = c.cfg.games.get_mut(&p).unwrap();
        g.target_lufs = Some(-40.);
        g.manual_volume = Some(0.5);
        c.change(Command::RemeasureForeground(ss[0].pid), &ss);
        c.global_target(-42., false, &[]);
        assert!(c.scoped_remeasure.contains_key(&p));
        assert!(c.foreground_feedback.is_none());
        c.cfg.games.get_mut(&p).unwrap().target_lufs = None;
        c.global_target(-43., false, &[]);
        assert!(!c.scoped_remeasure.contains_key(&p));
        let (serial, pid, message) = c.foreground_feedback.clone().unwrap();
        assert_eq!(pid, ss[0].pid);
        assert!(message.contains("目標"));
        c.global_target(-43., false, &[]);
        assert_eq!(c.foreground_feedback.unwrap().0, serial);
        assert_eq!(c.cfg.games[&p].manual_volume, Some(0.5));
    }

    #[test]
    fn global_target_preserves_only_verified_individual_manual_raise() {
        for (individual, covered, visible, manual, expected) in [
            (true, true, true, true, 0.8),
            (false, true, true, true, 0.2),
            (true, false, true, true, 0.2),
            (true, true, false, true, 0.2),
            (true, true, true, false, 0.2),
        ] {
            let mut c = state();
            let path = normalize_path(EXE);
            let mut ss = [session("a", false)];
            ss[0].volume = 0.2;
            c.scanned(&ss);
            c.reference_inventory_complete = covered;
            let game = c.cfg.games.get_mut(&path).unwrap();
            game.target_lufs = individual.then_some(-42.);
            game.measured_lufs = Some(-40.);
            game.fixed_volume = Some(0.8);
            c.allowed_raise.insert("a".into(), (0.8, manual));
            c.change(
                Command::SetGlobalTarget(-45., 1),
                if visible { &ss } else { &[] },
            );
            c.apply(&Mock::default(), &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, expected);
        }
    }

    #[test]
    fn global_target_invalidates_only_stale_pinned_measurements() {
        let path = normalize_path(EXE);
        let ss = [session("a", false)];
        let mut mismatches = Vec::new();
        for origin in ["live", "remembered", "awaiting"] {
            for (individual_target, target, stale) in [
                (None, -54.5, true),
                (None, -34.5, false),
                (Some(-42.), -54.5, false),
            ] {
                let mut c = state();
                c.cfg.target_lufs = -34.5;
                let game = c.cfg.games.get_mut(&path).unwrap();
                game.manual_volume = Some(0.2);
                game.target_lufs = individual_target;
                match origin {
                    "live" => c.change(Command::RemeasureSession("a".into()), &ss),
                    "remembered" => c.change(Command::Remeasure(path.clone()), &ss),
                    _ => {
                        c.pending_volume_feedback.insert(
                            "a".into(),
                            ScopedCandidate {
                                path: path.clone(),
                                pid: ss[0].pid,
                                session_only: false,
                                volume: 1.,
                                expected: ss[0].volume,
                                lufs: -34.5,
                                hotkey: false,
                                deadline: Instant::now() + Duration::from_secs(5),
                                reported: false,
                            },
                        );
                    }
                }
                let outstanding = |c: &Controller| {
                    c.remeasure.contains(&path) || c.pending_volume_feedback.contains_key("a")
                };
                assert!(outstanding(&c), "{origin}: test setup");
                c.global_target(target, false, &[]);
                if outstanding(&c) == stale {
                    mismatches.push((origin, individual_target, target));
                }
                if stale {
                    assert!(
                        c.view(&ss, &background()).reasons[&path]
                            .contains("目標音量が変更されました")
                    );
                }
                assert_eq!(c.cfg.games[&path].manual_volume, Some(0.2));
                assert!(c.foreground_feedback.is_none());
            }
        }
        assert!(
            mismatches.is_empty(),
            "stale-target mismatches: {mismatches:?}"
        );
    }

    #[test]
    fn unchanged_target_keeps_calibration_undo_and_pending_requests() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut ss = [session("a", false)];
        c.cfg.games.get_mut(&p).unwrap().measured_lufs = Some(-20.);
        c.cfg.games.get_mut(&p).unwrap().fixed_volume = Some(0.4);
        c.change(Command::RemeasureForeground(ss[0].pid), &ss);
        c.undo_pending.insert(p.clone());
        c.dirty = false;
        c.change(Command::SetGlobalTarget(c.cfg.target_lufs, 5), &ss);
        assert!(c.scoped_remeasure.contains_key(&p));
        assert!(c.undo_pending.contains(&p));
        assert_eq!(c.cfg.games[&p].fixed_volume, Some(0.4));
        assert_eq!(c.slider_revision, 5);
        assert!(!c.dirty);
        c.apply(&Mock::default(), &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.4);
    }
    #[test]
    fn ambiguous_or_different_device_is_not_unmuted() {
        for ambiguous in [false, true] {
            let mut c = state();
            let m = Mock::default();
            let mut ss = [session("a", false)];
            c.scanned(&ss);
            c.apply(&m, &mut ss, &background(), false);
            c.scanned(&[]);
            let mut ss = vec![session("b", true)];
            if ambiguous {
                ss.push(session("c", true))
            } else {
                ss[0].device_id = "other".into();
            }
            c.scanned(&ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert!(ss.iter().all(|s| s.muted));
        }
    }
    #[test]
    fn bypass_restores_guard_only_when_still_owned() {
        for manual in [true, false] {
            let mut c = state();
            let m = Mock::default();
            let mut ss = [session("a", false)];
            c.scanned(&ss);
            c.guard.insert(normalize_path(EXE), ("a".into(), 0.4));
            c.apply(&m, &mut ss, &background(), false);
            assert!(ss[0].muted && ss[0].volume < 0.8);
            if manual {
                ss[0].volume = 0.33
            }
            c.scanned(&ss);
            c.change(Command::ToggleBypass, &ss);
            c.apply(&m, &mut ss, &background(), false);
            assert!(!ss[0].muted);
            assert_eq!(ss[0].volume, if manual { 0.33 } else { 0.8 });
        }
    }
    #[test]
    fn undo_is_pinned_until_remeasurement() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut ss = [session("a", false)];
        c.undo
            .insert(p.clone(), HashMap::from([("a".into(), (0.42, 0.8))]));
        c.applied.insert("a".into(), 0.8);
        c.change(Command::Undo(EXE.into()), &ss);
        assert!(!c.session_override.contains_key("a"));
        c.apply(&Mock::default(), &mut ss, &fg(), false);
        assert_eq!(c.session_override["a"], 0.42);
        c.change(Command::RemeasureAll, &ss);
        assert_eq!(c.session_override["a"], 0.42);
        assert!(c.remeasure.contains(&p));
    }
    #[test]
    fn launcher_reenable_replaces_stale_result_without_overlapping_workers() {
        let now = Instant::now();
        let mut discovery = LauncherDiscovery::default();
        let (release, wait) = std::sync::mpsc::channel();
        assert_eq!(
            discovery.tick(true, now, || std::thread::Builder::new().spawn(move || {
                wait.recv_timeout(Duration::from_secs(2)).unwrap();
                config::LauncherInventory::from_dirs(["C:/Old".into()])
            })),
            None
        );
        assert_eq!(discovery.tick(false, now, || panic!("disabled")), None);
        discovery.request();
        assert_eq!(discovery.tick(true, now, || panic!("overlap")), None);
        release.send(()).unwrap();
        wait_for_launcher_worker(&discovery);
        assert_eq!(
            discovery.tick(true, now, || std::thread::Builder::new()
                .spawn(|| config::LauncherInventory::from_dirs(["C:/New".into()]))),
            None
        );
        wait_for_launcher_worker(&discovery);
        assert_eq!(
            discovery.tick(true, now, || panic!("unsolicited scan")),
            Some(config::LauncherInventory::from_dirs(["C:/New".into()]))
        );
    }

    #[test]
    fn launcher_worker_failure_retries_with_backoff_and_only_while_enabled() {
        let now = Instant::now();
        let mut discovery = LauncherDiscovery::default();
        assert_eq!(
            discovery.tick(true, now, || Err(std::io::Error::other(
                "mock spawn failure"
            ))),
            None
        );
        assert_eq!(
            discovery.tick(true, now + Duration::from_secs(4), || panic!(
                "retry too early"
            )),
            None
        );
        let retry = now + Duration::from_secs(5);
        assert_eq!(discovery.tick(false, retry, || panic!("disabled")), None);
        assert_eq!(
            discovery.tick(true, retry, || std::thread::Builder::new()
                .spawn(|| panic!("mock worker failure"))),
            None
        );
        wait_for_launcher_worker(&discovery);
        assert_eq!(
            discovery.tick(true, retry, || panic!("worker failure needs backoff")),
            None
        );
        let retry = retry + Duration::from_secs(5);
        assert_eq!(
            discovery.tick(true, retry, || std::thread::Builder::new()
                .spawn(config::LauncherInventory::default)),
            None
        );
        wait_for_launcher_worker(&discovery);
        assert_eq!(
            discovery.tick(true, retry, || panic!("unsolicited scan")),
            Some(config::LauncherInventory::default())
        );
    }

    fn wait_for_launcher_worker(discovery: &LauncherDiscovery) {
        let until = Instant::now() + Duration::from_secs(2);
        while !discovery.worker.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < until, "mock scan did not finish");
            std::thread::yield_now();
        }
    }

    #[test]
    fn launcher_roots_are_additive_but_respect_session_and_rule_filters() {
        for (exe, expected) in [
            ("D:/SteamApps/Common/Name/Title.exe", true),
            ("E:/GOG/Title/Game.exe", true),
            ("F:/XboxGames/Title/Content/Bin/Game.exe", true),
            ("F:/XboxGames/Title/Content/GameLaunchHelper.exe", false),
            ("F:/XboxGames/Title/Content2/Game.exe", false),
            ("E:/GOG/Title/Launcher.exe", false),
            ("E:/GOG/Title/UnityCrashHandler.exe", false),
            ("E:/GOG/Title/Excluded.exe", false),
            ("E:/GOG/Title/Blocked.exe", false),
            ("C:/Manual/Game.exe", true),
            ("C:/Other/Game.exe", false),
        ] {
            let mut c = state();
            c.cfg.games.clear();
            c.cfg.auto_detect_dirs = true;
            c.cfg.game_dirs = vec!["C:/Manual".into()];
            c.cfg.exclude_exes = vec!["Excluded.exe".into(), "E:/GOG/Title/Blocked.exe".into()];
            c.launchers = config::LauncherInventory::from_dirs([
                "D:/SteamApps/common/".into(),
                "E:/GOG/Title".into(),
                "F:/XboxGames/Title/Content".into(),
                "C:/".into(),
            ]);
            c.scanned(&[]);
            assert!(c.cfg.games.is_empty());
            let mut s = session("game", false);
            s.exe_path = exe.into();
            c.scanned(&[s]);
            assert_eq!(
                c.cfg.games.contains_key(&normalize_path(exe)),
                expected,
                "{exe}"
            );
            assert_eq!(c.cfg.game_dirs, ["C:/Manual"]);
        }
    }

    #[test]
    fn epic_detection_is_exact_opt_out_and_exclusion_aware() {
        let exe = r"C:\Games\Foo\Bin\Foo.exe";
        let sibling = r"C:\Games\Foo\Bin\Other.exe";
        for (auto, exclude, path, expected) in [
            (true, false, exe, true),
            (false, false, exe, false),
            (true, true, exe, false),
            (true, false, sibling, false),
        ] {
            let mut c = state();
            c.cfg.auto_detect_dirs = auto;
            c.cfg.game_dirs.clear();
            c.cfg.games.clear();
            c.launchers.exes.insert(normalize_path(exe));
            if exclude {
                c.cfg.exclude_exes.push("Foo.exe".into());
            }
            let mut s = session("epic", false);
            s.exe_path = path.into();
            c.scanned(&[s]);
            assert_eq!(c.cfg.games.contains_key(&normalize_path(path)), expected);
            assert!(c.cfg.game_dirs.is_empty());
        }
    }

    #[test]
    fn epic_reenable_never_registers_from_the_previous_cache() {
        let old = r"C:\EpicOld\Old.exe";
        let fresh = r"C:\EpicNew\Fresh.exe";
        let saved = r"C:\EpicOld\Saved.exe";
        let manual = r"C:\ManuallyAdded\Manual.exe";
        let mut c = state();
        c.cfg.auto_detect_dirs = true;
        c.cfg.game_dirs = vec![r"C:\ManuallyAdded".into()];
        c.cfg.games.clear();
        c.cfg
            .games
            .insert(normalize_path(saved), GameSettings::default());
        c.launchers.exes = [normalize_path(old), normalize_path(saved)].into();
        let mut old_session = session("old-epic", false);
        old_session.exe_path = old.into();
        let mut manual_session = session("manual", false);
        manual_session.exe_path = manual.into();
        let mut fresh_session = session("fresh-epic", false);
        fresh_session.exe_path = fresh.into();

        c.change(Command::ToggleAutoDetect, &[]);
        c.change(Command::ToggleAutoDetect, &[]);
        c.scanned(&[old_session.clone(), manual_session]);
        assert!(!c.cfg.games.contains_key(&normalize_path(old)));
        assert!(c.cfg.games.contains_key(&normalize_path(saved)));
        assert!(c.cfg.games.contains_key(&normalize_path(manual)));

        c.launchers.exes = [normalize_path(fresh)].into();
        c.scanned(&[old_session, fresh_session]);
        assert!(!c.cfg.games.contains_key(&normalize_path(old)));
        assert!(c.cfg.games.contains_key(&normalize_path(fresh)));
    }

    #[test]
    fn auto_detection_requires_directory_boundary_and_honors_exclusions() {
        let mut cfg = Settings {
            game_dirs: vec![r"C:\GVKTest".into()],
            ..Default::default()
        };
        assert!(discovered(&cfg, &normalize_path(EXE)));
        assert!(!discovered(
            &cfg,
            &normalize_path(r"C:\GVKTest2\Example.exe")
        ));
        cfg.exclude_exes.push("EXAMPLE.EXE".into());
        assert!(!discovered(&cfg, &normalize_path(EXE)));
    }
    #[test]
    fn preview_persists_only_explicit_preferences_not_mixer_commands() {
        let mut c = state();
        c.armed = false;
        let m = Mock::default();
        let mut ss = [session("a", false)];
        let original = c.cfg.games.clone();
        for cmd in [
            Command::SetRemeasureHotkey(" Ctrl+A ".into()),
            Command::CompleteTutorial,
            Command::CompleteLevelSetup,
            Command::ToggleTooltips,
            Command::SetHideIgnored(true),
            Command::SetVolume(EXE.into(), 0.3),
            Command::RemoveGame(EXE.into()),
        ] {
            c.change(cmd, &ss)
        }
        c.apply(&m, &mut ss, &background(), false);
        let snap = c.view(&ss, &fg());
        assert_eq!(snap.settings.games, original);
        assert!(c.dirty);
        assert!(m.mutes.borrow().is_empty() && m.volumes.borrow().is_empty());
        assert_eq!(snap.settings.remeasure_hotkey, "Ctrl+A");
        assert!(snap.settings.tutorial_completed && snap.settings.level_setup_completed);
        assert!(!snap.settings.show_tooltips && snap.settings.hide_ignored);
    }

    #[test]
    fn offline_game_edits_survive_refresh_and_delete() {
        let mut c = state();
        let p = normalize_path(EXE);
        for cmd in [
            Command::SetVolume(EXE.into(), 0.25),
            Command::SetMuteWhenInactive(EXE.into(), false),
            Command::SetEnabled(EXE.into(), false),
        ] {
            c.change(cmd, &[]);
        }
        c.scanned(&[]);
        let snap = c.view(&[], &fg());
        assert!(snap.sessions.is_empty());
        let g = &snap.settings.games[&p];
        assert_eq!(g.manual_volume, Some(0.25));
        assert!(!g.enabled && !g.mute_when_inactive);
        c.change(Command::RemoveGame(EXE.into()), &[]);
        assert!(!c.cfg.games.contains_key(&p));
    }

    #[test]
    fn global_target_preserves_pins_until_apply_all_and_supports_undo() {
        let mut c = state();
        let p = normalize_path(EXE);
        let g = c.cfg.games.get_mut(&p).unwrap();
        g.measured_lufs = Some(-20.);
        g.manual_volume = Some(0.5);
        c.change(Command::SetGlobalTarget(-40., 1), &[]);
        assert_eq!(c.cfg.games[&p].manual_volume, Some(0.5));
        c.change(Command::ApplyAll, &[]);
        let g = &c.cfg.games[&p];
        assert!(g.manual_volume.is_none());
        assert!((g.fixed_volume.unwrap() - 0.1).abs() < 0.0001);
        assert!(c.view(&[], &fg()).can_undo.is_empty());
        c.change(Command::Undo(EXE.into()), &[]);
        assert!(c.cfg.games[&p].manual_volume.is_none());
        c.change(Command::Unlock(EXE.into()), &[]);
        assert!((c.cfg.games[&p].fixed_volume.unwrap() - 0.1).abs() < 0.0001);
    }

    #[test]
    fn known_absent_endpoint_is_not_an_active_output_but_keeps_ownership() {
        let mut c = state();
        let mut first = session("first", false);
        let mut second = session("second", false);
        first.device_id = "present".into();
        second.device_id = "absent".into();
        first.active = true;
        second.active = true;
        c.scanned(&[first.clone(), second.clone()]);
        c.temporary.insert(second.key.clone(), (0.2, 0.8, 0.8));
        c.active_endpoint_catalog = Some(HashSet::from([first.device_id.clone()]));
        c.scanned_with_coverage(
            std::slice::from_ref(&first),
            &HashSet::from([first.device_id.clone()]),
        );
        assert!(!c.has_other_active_output(&first, std::slice::from_ref(&first)));
        assert!(c.temporary.contains_key(&second.key));
        c.active_endpoint_catalog = None;
        assert!(c.has_other_active_output(&first, std::slice::from_ref(&first)));
    }

    #[test]
    fn external_volume_after_endpoint_switch_is_saved_for_lone_game_session() {
        let mut c = state();
        let mut old = session("old", false);
        old.device_id = "old-output".into();
        let mut current = session("current", false);
        current.device_id = "current-output".into();
        c.scanned(&[old.clone(), current.clone()]);
        c.temporary.insert(old.key.clone(), (0.2, 0.8, 0.8));
        c.applied.insert(current.key.clone(), 0.8);
        current.volume = 0.3;
        let active = HashSet::from([current.device_id.clone()]);
        c.active_endpoint_catalog = Some(active.clone());
        c.scanned_with_coverage(std::slice::from_ref(&current), &active);
        assert_eq!(c.cfg.games[&normalize_path(EXE)].manual_volume, Some(0.3));
        assert!(!c.session_override.contains_key(&current.key));
        assert!(c.temporary.contains_key(&old.key));
    }

    #[test]
    fn forgotten_game_can_be_detected_after_authoritative_endpoint_disconnect() {
        let mut c = state();
        let path = normalize_path(EXE);
        c.cfg.game_dirs.clear();
        c.add_dir(r"C:\GVKTest");
        let mut old = session("old", false);
        old.device_id = "old-output".into();
        c.scanned(std::slice::from_ref(&old));
        c.change(Command::RemoveGame(EXE.into()), std::slice::from_ref(&old));
        c.temporary.insert(old.key.clone(), (0.2, 0.8, 0.8));
        c.scanned_with_coverage(&[], &HashSet::new());
        assert!(c.forgotten.contains(&path));

        let mut restarted = session("restarted", false);
        restarted.device_id = "new-output".into();
        let active = HashSet::from([restarted.device_id.clone()]);
        c.active_endpoint_catalog = Some(active.clone());
        c.scanned_with_coverage(&[], &active);
        assert!(!c.forgotten.contains(&path));
        assert!(c.temporary.contains_key(&old.key));
        c.scanned_with_coverage(&[restarted], &active);
        assert!(c.cfg.games.contains_key(&path));
    }

    #[test]
    fn unfix_cancels_pending_remeasure_and_unpins_unavailable_session() {
        let mut c = state();
        let p = normalize_path(EXE);
        let sessions = [session("a", false)];
        c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(0.2);
        c.cfg.games.get_mut(&p).unwrap().measured_lufs = None;
        c.scanned(&sessions);
        c.change(Command::SetSessionVolume("a".into(), 0.2), &sessions);
        c.scanned_with_coverage(&[], &HashSet::new());
        assert!(c.session_override.contains_key("a"));
        c.remeasure.insert(p.clone());
        c.change(Command::Unlock(EXE.into()), &[]);
        assert!(!c.session_override.contains_key("a"));
        assert!(c.cfg.games[&p].manual_volume.is_none());
        assert!(c.cfg.games[&p].fixed_volume.is_none());
        assert_eq!(decision_volume(0.2, 0.8, c.remeasure.contains(&p)), 0.2);
    }

    #[test]
    fn reference_target_uses_positive_sub_half_percent_mixer_volume() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut s = session("a", false);
        c.session_loudness.insert(s.key.clone(), -5.);
        c.cfg.games.get_mut(&p).unwrap().measured_lufs = Some(-5.);
        for (volume, expected) in [(0.0025, -57.), (0.005, -51.), (1., -5.), (0.0001, -60.)] {
            s.volume = volume;
            c.change(
                Command::TargetFromSession(s.key.clone()),
                std::slice::from_ref(&s),
            );
            assert_eq!(c.cfg.target_lufs, expected, "live {volume}");
            c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(volume);
            c.change(Command::TargetFromGame(EXE.into()), &[]);
            assert_eq!(c.cfg.target_lufs, expected, "saved {volume}");
        }
        s.volume = 0.;
        c.change(
            Command::TargetFromSession(s.key.clone()),
            std::slice::from_ref(&s),
        );
        assert_eq!(c.cfg.target_lufs, -60.);
        assert!(c.status.contains("0%"));
        c.status.clear();
        c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(0.);
        c.change(Command::TargetFromGame(EXE.into()), &[]);
        assert_eq!(c.cfg.target_lufs, -60.);
        assert!(c.status.contains("0%"));
    }

    #[test]
    fn reference_uses_saved_volume_and_clamps_lufs() {
        let mut c = state();
        let p = normalize_path(EXE);
        let g = c.cfg.games.get_mut(&p).unwrap();
        g.measured_lufs = Some(-20.);
        g.manual_volume = Some(0.5);
        let mut ss = [session("a", false)];
        c.apply(&Mock::default(), &mut ss, &fg(), false);
        c.change(Command::TargetFromGame(EXE.into()), &ss);
        assert_eq!(c.cfg.target_lufs, -26.);
        c.change(Command::SetGlobalTarget(-80., 1), &ss);
        assert_eq!(c.cfg.target_lufs, -60.);
        c.change(Command::SetGlobalTarget(f64::NAN, 2), &ss);
        assert_eq!(c.cfg.target_lufs, -60.);
        assert_eq!(c.view(&ss, &fg()).slider_revision, 2);
    }
    #[test]
    fn persisted_folder_rules_obey_manual_folder_scope() {
        for (dir, exe, expected) in [
            (r"D:\", r"D:\Games\example.exe", false),
            (
                r"\\server\share",
                r"\\server\share\tools\example.exe",
                false,
            ),
            (r"\\server", r"\\server\share\tools\example.exe", false),
            (r"\Games", r"\Games\example.exe", false),
            (r"D:\Games", r"D:\Games\example.exe", true),
            (
                r"\\server\share\Games",
                r"\\server\share\Games\example.exe",
                true,
            ),
        ] {
            let mut c = state();
            c.cfg.game_dirs.clear();
            c.add_dir(dir);
            assert_eq!(!c.cfg.game_dirs.is_empty(), expected, "manual: {dir}");
            c.cfg.game_dirs = vec![dir.into()];
            assert_eq!(
                discovered(&c.cfg, &normalize_path(exe)),
                expected,
                "persisted: {dir}"
            );
            assert_eq!(c.cfg.game_dirs, vec![dir.to_owned()]);
        }
    }

    #[test]
    fn exclusion_and_delete_dont_immediately_reregister_running_game() {
        let mut c = state();
        c.cfg.game_dirs.clear();
        let p = normalize_path(EXE);
        let ss = [session("a", false)];
        for dir in [r"C:\GVKTest", "c:/gvktest/"] {
            c.change(Command::AddDir(dir.into()), &ss);
        }
        assert_eq!(c.cfg.game_dirs.len(), 1);
        c.change(Command::RemoveGame(EXE.into()), &ss);
        c.scanned(&ss);
        assert!(!c.cfg.games.contains_key(&p));
        c.scanned(&[]);
        c.scanned(&ss);
        assert!(c.cfg.games.contains_key(&p));
        c.change(Command::AddIgnore(EXE.into()), &ss);
        c.scanned(&[]);
        c.scanned(&ss);
        assert!(c.cfg.games.contains_key(&p));
        assert!(excluded(&c.cfg, &p));
        c.change(Command::RemoveIgnore("example.exe".into()), &ss);
        c.scanned(&ss);
        assert!(c.cfg.games.contains_key(&p));
        c.change(Command::RemoveDir("C:/GVKTest".into()), &ss);
        assert!(c.cfg.game_dirs.is_empty());
    }
    #[test]
    fn unknown_app_requires_explicit_opt_in() {
        let mut c = Controller {
            armed: true,
            ..Default::default()
        };
        c.cfg.level_setup_completed = true;
        c.cfg.game_dirs.clear();
        let m = Mock::default();
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.change(Command::SetVolume(EXE.into(), 0.4), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert!(m.volumes.borrow().is_empty());
        c.change(Command::SetEnabled(EXE.into(), true), &ss);
        c.change(Command::SetVolume(EXE.into(), 0.4), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.4);
    }
    #[test]
    fn enabling_already_managed_game_preserves_exact_measurement_and_queue() {
        let mut c = state();
        let a = session("a", false);
        let mut b = session("b", false);
        b.pid += 1;
        let ss = [a, b];
        let p = normalize_path(EXE);
        c.scanned(&ss);
        c.begin_session_measurement(&ss[0], &ss, true, None);
        c.begin_session_measurement(&ss[1], &ss, false, None);
        let deadline = c.remeasure_deadlines[&p];
        c.dirty = false;
        c.change(Command::SetEnabled(p.clone(), true), &ss);
        assert_eq!(c.remeasure_deadlines.get(&p), Some(&deadline));
        assert_eq!(c.scoped_remeasure[&p].1, ss[0].key);
        assert!(c.pending_hotkey.contains(&p));
        assert!(c.remeasure_queue.has_path(&p));
        assert!(!c.dirty);

        c.clear_request(&p);
        c.pending_volume_feedback.insert(
            ss[0].key.clone(),
            ScopedCandidate {
                session_only: true,
                path: p.clone(),
                pid: ss[0].pid,
                volume: 0.4,
                expected: ss[0].volume,
                lufs: -20.,
                hotkey: true,
                deadline,
                reported: false,
            },
        );
        c.change(Command::SetEnabled(p.clone(), true), &ss);
        assert!(c.pending_volume_feedback.contains_key(&ss[0].key));
        assert!(c.remeasure_queue.has_path(&p));
    }

    #[test]
    fn explicit_readd_removes_matching_exclusions_and_retains_others() {
        let mut c = state();
        let ss = [session("a", false)];
        c.change(Command::AddIgnore(EXE.into()), &ss);
        c.cfg.exclude_exes = vec![" EXAMPLE.EXE ".into(), EXE.into(), "other.exe".into()];
        c.change(Command::SetEnabled(EXE.into(), true), &ss);
        assert_eq!(c.cfg.exclude_exes, vec!["other.exe"]);
        assert!(c.cfg.games[&normalize_path(EXE)].enabled);
        c.cfg.exclude_exes.push("example.exe".into());
        c.change(Command::SetEnabled(EXE.into(), true), &[]);
        assert_eq!(c.cfg.exclude_exes, vec!["other.exe"]);
    }

    #[test]
    fn last_seen_is_rate_limited() {
        let mut c = state();
        let ss = [session("a", false)];
        c.scanned(&ss);
        let stamp = c.cfg.games[&normalize_path(EXE)].extra["last_seen"]
            .as_str()
            .unwrap();
        assert_eq!(stamp.len(), 19);
        assert!(c.dirty);
        c.dirty = false;
        c.scanned(&ss);
        assert!(!c.dirty);
    }

    #[test]
    fn manual_remeasure_uses_computed_volume_but_automatic_rises_require_opt_in() {
        let calculated = crate::dsp::gain_for_target(-42.9337, -45., 0.01);
        assert!((calculated - 0.7883).abs() < 0.001);
        assert_eq!(decision_volume(0.2, calculated, true), calculated);
        let cfg: Settings = serde_json::from_str(r#"{"allow_auto_volume_increase":true}"#).unwrap();
        assert!(cfg.allow_auto_volume_increase); // Load old configs; runtime ignores the setting.
        assert_eq!(decision_volume(0.2, calculated, false), 0.2);
        assert_eq!(decision_volume(0.9, 0.2, false), 0.2);
    }

    #[test]
    fn accepted_remeasure_retires_only_the_same_games_prior_completion() {
        let s = session("test", false);
        let path = normalize_path(&s.exe_path);
        let sessions = std::slice::from_ref(&s);
        let mut c = state();
        c.feedback(s.pid, "prior completion");
        c.completion_feedback_path = Some(path.clone());
        let prior_serial = c.foreground_feedback_serial;
        assert!(c.view(sessions, &fg()).overlay.is_none());
        c.change(Command::RemeasureForeground(s.pid), sessions);
        let view = c.view(sessions, &fg());
        assert!(view.overlay.unwrap().remeasuring);
        assert!(view.foreground_feedback.is_none());
        c.change(Command::RemeasureForeground(s.pid), sessions);
        assert!(
            c.foreground_feedback
                .as_ref()
                .unwrap()
                .2
                .contains("再計測中")
        );
        assert_ne!(c.foreground_feedback_serial, prior_serial);

        let mut c = state();
        c.feedback(s.pid + 1, "other game completion");
        c.completion_feedback_path = Some("another.exe".into());
        c.change(Command::RemeasureForeground(s.pid), sessions);
        assert_eq!(c.foreground_feedback.unwrap().2, "other game completion");
    }

    #[test]
    fn immediate_remeasure_stays_visible_while_waiting_for_audio_and_retry() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut s = session("test", false);
        let game = c.cfg.games.get_mut(&p).unwrap();
        game.fixed_volume = Some(0.2);
        game.measured_lufs = Some(-44.2);
        assert!(c.view(std::slice::from_ref(&s), &fg()).overlay.is_none());

        c.change(Command::RemeasureAll, std::slice::from_ref(&s));
        let waiting = c.view(std::slice::from_ref(&s), &fg()).overlay.unwrap();
        assert!(waiting.remeasuring);
        assert_eq!(waiting.samples, 0);
        assert_eq!(waiting.waiting, Some("waiting_for_audio"));
        c.retry
            .insert(p.clone(), Instant::now() + Duration::from_secs(5));
        let retry = c.view(std::slice::from_ref(&s), &fg()).overlay.unwrap();
        assert_eq!(retry.waiting, Some("capture_retry"));

        s.active = false;
        let inactive = c.view(&[s], &fg()).overlay.unwrap();
        assert_eq!(inactive.waiting, Some("audio_session_unavailable"));
        assert!(c.view(&[], &fg()).overlay.is_some());
        assert!(c.view(&[], &background()).overlay.is_none());
        let mut minimized = fg();
        minimized.2 = true;
        assert!(c.view(&[], &minimized).overlay.is_none());
        c.cfg.bypass = true;
        assert!(c.view(&[], &fg()).overlay.is_none());
        c.cfg.bypass = false;
        c.clear_measurement(&p);
        assert!(c.view(&[], &fg()).overlay.is_none());
    }

    #[test]
    fn exclusion_releases_owned_effects_without_erasing_settings() {
        let mut c = state();
        let p = normalize_path(EXE);
        c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(0.8);
        let mut ss = [session("a", false), session("b", true)];
        ss[1].instance_id = "manual".into();
        let m = Mock::default();
        c.apply(&m, &mut ss, &background(), false);
        c.change(Command::AddIgnore("example.exe".into()), &ss);
        c.apply(&m, &mut ss, &background(), false);
        assert_eq!(c.cfg.games[&p].manual_volume, Some(0.8));
        assert!(!ss[0].muted && ss[1].muted);
        assert_eq!(ss[0].volume, 0.8);
        assert!(!c.view(&ss, &fg()).sessions[0].enabled);
        c.change(Command::Remeasure(EXE.into()), &ss);
        assert!(!c.remeasure.contains(&p));
    }

    #[test]
    fn only_measured_session_may_use_allowed_raise_and_manual_zero_is_exact() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut ss = [session("a", false), session("b", false)];
        ss[0].volume = 0.3;
        ss[1].volume = 0.1;
        c.cfg.games.get_mut(&p).unwrap().fixed_volume = Some(0.4);
        let m = Mock::default();
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.3, 0.1]);
        c.allowed_raise.insert("a".into(), (0.4, false));
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.4, 0.1]);
        c.change(Command::SetVolume(EXE.into(), 0.), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0., 0.]);
    }

    #[test]
    fn foreground_remeasure_preserves_old_fixed_and_ignores_background() {
        let mut c = state();
        let p = normalize_path(EXE);
        c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(0.3);
        let front = session("front", false);
        let mut back = session("back", false);
        back.exe_path = r"C:\GVKTest\Other.exe".into();
        back.pid += 1;
        let other = normalize_path(&back.exe_path);
        c.cfg.games.insert(
            other.clone(),
            GameSettings {
                enabled: true,
                target_lufs: Some(-50.),
                manual_volume: Some(0.2),
                ..Default::default()
            },
        );
        let pid = front.pid;
        let mut twin = session("twin", false);
        twin.pid += 2;
        let twin_fg = (twin.pid, EXE.into(), false);
        let mut ss = [front, back, twin];
        c.change(Command::RemeasureForeground(pid), &ss);
        assert!(c.remeasure.contains(&p) && !c.remeasure.contains(&other));
        assert_eq!(c.scoped_remeasure[&p], (pid, "front".into(), true));
        assert!(c.pending_overlay(&ss, &twin_fg).is_none());
        assert_eq!(c.cfg.games[&p].manual_volume, Some(0.3));
        c.change(Command::ToggleBypass, &ss);
        assert_eq!(c.cfg.games[&p].manual_volume, Some(0.3));
        c.change(Command::ToggleBypass, &ss);
        c.cfg.games.get_mut(&p).unwrap().measured_lufs = Some(-20.);
        c.change(Command::TargetFromGame(EXE.into()), &ss);
        assert_eq!(c.cfg.games[&other].manual_volume, Some(0.2));
        assert_eq!(c.cfg.games[&other].target_lufs, Some(-50.));
        ss[0].active = false;
        ss[2].active = false;
        c.clear_measurement(&p);
        c.change(Command::Remeasure(EXE.into()), &ss);
        assert!(!c.remeasure.contains(&p));
        assert_eq!(c.cfg.games[&p].manual_volume, Some(0.3));
    }

    #[test]
    fn remembered_auto_volume_records_only_the_new_session_successful_decrease() {
        let mut c = state();
        let path = normalize_path(EXE);
        let game = c.cfg.games.get_mut(&path).unwrap();
        game.fixed_volume = Some(0.4);
        game.measured_lufs = Some(-24.);
        let m = Mock::default();
        let mut ss = [session("new", false), session("already-quiet", false)];
        ss[1].volume = 0.4;
        m.fail_volume_once.set(true);
        c.apply(&m, &mut ss, &fg(), false);
        assert!(!c.undo.contains_key(&path));
        assert_eq!(ss[0].volume, 0.8);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.4);
        assert_eq!(
            c.undo.get(&path).and_then(|u| u.get("new")),
            Some(&(0.8, 0.4))
        );
        assert!(!c.undo[&path].contains_key("already-quiet"));
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(c.undo[&path]["new"], (0.8, 0.4));
        c.change(Command::UndoSession("new".into()), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.8, 0.4]);
    }

    #[test]
    fn remembered_application_does_not_replace_existing_undo_or_record_manual_fix() {
        let path = normalize_path(EXE);
        let m = Mock::default();
        for manual in [false, true] {
            let mut c = state();
            let game = c.cfg.games.get_mut(&path).unwrap();
            game.measured_lufs = Some(-24.);
            if manual {
                game.manual_volume = Some(0.4);
            } else {
                game.fixed_volume = Some(0.4);
                c.undo
                    .entry(path.clone())
                    .or_default()
                    .insert("new".into(), (0.9, 0.4));
            }
            let mut sessions = [session("new", false)];
            c.apply(&m, &mut sessions, &fg(), false);
            assert_eq!(sessions[0].volume, 0.4);
            if manual {
                assert!(!c.undo.contains_key(&path));
            } else {
                assert_eq!(c.undo[&path]["new"], (0.9, 0.4));
            }
        }
    }

    #[test]
    fn undo_restores_touched_sessions_and_respects_external_zero() {
        let mut c = state();
        let p = normalize_path(EXE);
        let m = Mock::default();
        let mut ss = [session("loud", false), session("quiet", false)];
        ss[1].volume = 0.1;
        c.cfg.games.get_mut(&p).unwrap().fixed_volume = Some(0.4);
        c.undo_pending.insert(p.clone());
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.4, 0.1]);
        c.change(Command::Undo(EXE.into()), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.8, 0.1]);
        ss[1].volume = 0.005;
        c.applied.insert("quiet".into(), 0.005);
        ss[1].volume = 0.;
        c.scanned(&ss);
        assert_eq!(c.session_override["quiet"], 0.);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.8, 0.]);
    }

    #[test]
    fn zero_is_exact_at_the_mixer_boundary() {
        assert!(same_mixer_volume(-0., 0.));
        assert!(!same_mixer_volume(0.00005, 0.));
        assert!(same_mixer_volume(0.20005, 0.2));
        assert!(!same_mixer_volume(0.2002, 0.2));
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("tiny", false)];
        ss[0].volume = 0.00005;
        c.change(Command::SetSessionVolume("tiny".into(), 0.), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(m.volumes.borrow().as_slice(), &[0.]);
        assert_eq!(ss[0].volume, 0.);
    }

    #[test]
    fn external_zero_is_not_restored_after_tiny_guard() {
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("tiny", false)];
        c.guard
            .insert(normalize_path(EXE), ("tiny".into(), 0.00005));
        c.apply(&m, &mut ss, &fg(), false);
        assert!((0. ..0.0001).contains(&ss[0].volume) && ss[0].volume > 0.);
        ss[0].volume = 0.;
        c.scanned(&ss);
        c.guard.clear();
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.);
        assert_eq!(m.volumes.borrow().len(), 1);
    }

    #[test]
    fn incomplete_endpoint_does_not_lose_guard_restore_baseline() {
        let mut c = state();
        let m = Mock::default();
        let mut ss = [session("first", false), session("second", false)];
        ss[1].device_id = "second-device".into();
        c.guard.insert(normalize_path(EXE), ("second".into(), 0.4));
        c.apply(&m, &mut ss, &fg(), false);
        assert!(ss[1].volume < 0.8);
        c.session_devices.get_mut("second").unwrap().1 = Instant::now() - Duration::from_secs(90);
        c.scanned_with_coverage(&ss[..1], &HashSet::from(["device".into()]));
        assert!(c.temporary.contains_key("second"));
        c.scanned(&ss);
        c.guard.clear();
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.8, 0.8]);
    }

    #[test]
    fn pending_game_adjustment_does_not_record_an_explicit_session_fix_as_undo() {
        for reverse_order in [false, true] {
            let mut c = state();
            let path = normalize_path(EXE);
            let mixer = Mock::default();
            let mut ss = [session("a", false), session("b", false)];
            if reverse_order {
                ss.reverse();
            }
            c.cfg.games.get_mut(&path).unwrap().fixed_volume = Some(0.4);
            c.undo_pending.insert(path.clone());
            c.change(Command::SetSessionVolume("a".into(), 0.3), &ss);
            c.apply(&mixer, &mut ss, &fg(), false);

            let volume = |key: &str| ss.iter().find(|s| s.key == key).unwrap().volume;
            assert_eq!(volume("a"), 0.3);
            assert_eq!(volume("b"), 0.4);
            assert!(!c.undo[&path].contains_key("a"));
            assert_eq!(c.undo[&path]["b"], (0.8, 0.4));
        }
    }

    #[test]
    fn undo_checkpoint_is_recorded_on_successful_retry_not_first_failure() {
        let mut c = state();
        let p = normalize_path(EXE);
        let m = Mock::default();
        let mut ss = [session("a", false), session("b", false)];
        c.cfg.games.get_mut(&p).unwrap().fixed_volume = Some(0.4);
        c.undo_pending.insert(p.clone());
        m.fail_volume_once.set(true);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.8);
        assert!(!c.undo[&p].contains_key("a"));
        assert_eq!(c.undo[&p]["b"], (0.8, 0.4));
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.4);
        assert_eq!(c.undo[&p]["a"], (0.8, 0.4));
        assert_eq!(c.undo[&p]["b"], (0.8, 0.4));
        c.change(Command::UndoSession("a".into()), &ss);
        m.fail_volume_once.set(true);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.4);
        assert!(c.undo[&p].contains_key("a"));
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.8, 0.4]);
        assert!(!c.undo[&p].contains_key("a"));
    }

    #[test]
    fn remeasure_view_shares_exact_and_game_eligibility() {
        let mut c = state();
        let path = normalize_path(EXE);
        let offline = r"c:\offline.exe".to_owned();
        c.cfg.games.insert(
            offline.clone(),
            GameSettings {
                enabled: true,
                ..Default::default()
            },
        );
        let mut ss = [
            session("a", false),
            session("b", false),
            session("c", false),
        ];
        ss[2].pid += 1;
        ss[2].volume = 0.;
        let v = c.view(&ss, &fg());
        assert_eq!(
            v.game_remeasure_block[&offline],
            RemeasureBlock::Unavailable.message()
        );
        assert_eq!(
            v.sessions
                .iter()
                .map(|row| row.key.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert!(v.sessions[0].remeasure_block.unwrap().contains("複数"));
        assert!(v.sessions[2].remeasure_block.unwrap().contains("0%"));
        assert!(v.game_remeasure_block[&path].contains("複数"));
        ss.reverse();
        assert_eq!(
            c.view(&ss, &fg())
                .sessions
                .iter()
                .map(|row| row.key.as_str())
                .collect::<Vec<_>>(),
            ["c", "b", "a"]
        );
        assert_eq!(
            c.view(&ss, &fg()).game_remeasure_block[&path],
            v.game_remeasure_block[&path]
        );
        ss.reverse();
        c.change(Command::Remeasure(path.clone()), &ss);
        assert!(!c.remeasure.contains(&path));
        ss[2].volume = 0.5;
        let v = c.view(&ss, &fg());
        assert_eq!(v.sessions[2].remeasure_block, None);
        assert!(!v.game_remeasure_block.contains_key(&path));
        c.change(Command::Remeasure(path.clone()), &ss);
        assert!(c.remeasure.contains(&path));
    }

    #[test]
    fn live_row_volume_and_hotkey_ambiguity_are_session_scoped() {
        let mut c = state();
        let p = normalize_path(EXE);
        let m = Mock::default();
        let mut ss = [session("a", false), session("b", false)];
        c.change(Command::RemeasureForeground(ss[0].pid), &ss);
        assert!(!c.remeasure.contains(&p));
        assert!(c.foreground_feedback.as_ref().unwrap().2.contains("複数"));
        c.change(Command::RemeasureSession("b".into()), &ss);
        assert!(!c.remeasure.contains(&p));
        c.change(Command::SetSessionVolume("missing".into(), 0.), &ss);
        c.change(Command::SetSessionVolume("b".into(), 0.), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.8, 0.]);
        assert!(c.cfg.games[&p].manual_volume.is_none());
    }

    #[test]
    fn hotkey_completion_waits_for_verified_mixer_and_repeated_requests_preserve_target() {
        let mut c = state();
        let p = normalize_path(EXE);
        let m = Mock::default();
        let mut ss = [session("a", false), session("b", false)];
        ss[1].pid += 1;
        c.change(Command::RemeasureForeground(ss[0].pid), &ss);
        c.change(Command::RemeasureSession("b".into()), &ss);
        assert_eq!(c.scoped_remeasure[&p].1, "a");
        c.undo
            .insert(p.clone(), HashMap::from([("b".into(), (0.5, 0.8))]));
        c.applied.insert("b".into(), 0.8);
        c.change(Command::UndoSession("b".into()), &ss);
        assert_eq!(c.scoped_remeasure[&p].1, "a");
        c.clear_measurement(&p);
        c.start_ready_measurements(&ss);
        assert!(!c.scoped_remeasure.contains_key(&p));
        c.apply(&m, &mut ss, &fg(), false);
        c.start_ready_measurements(&ss);
        assert_eq!(ss[1].volume, 0.5);
        assert!(!c.scoped_remeasure.contains_key(&p));
        c.pending_volume_feedback.insert(
            "a".into(),
            ScopedCandidate {
                path: p.clone(),
                pid: ss[0].pid,
                volume: 0.4,
                expected: ss[0].volume,
                lufs: -20.,
                deadline: Instant::now() + Duration::from_secs(5),
                reported: false,
                hotkey: true,
                session_only: false,
            },
        );
        m.fail_volume_once.set(true);
        c.confirm_scoped_results(&m, &mut ss);
        assert!(c.foreground_feedback.as_ref().unwrap().2.contains("再試行"));
        assert!(c.pending_volume_feedback.contains_key("a"));
        assert!(!c.session_override.contains_key("a"));
        c.confirm_scoped_results(&m, &mut ss);
        assert!(
            c.foreground_feedback
                .as_ref()
                .unwrap()
                .2
                .contains("再計測完了")
        );
        assert_eq!(c.session_override["a"], 0.4);
        assert_eq!(ss[0].volume, 0.4);
        assert!(!c.pending_volume_feedback.contains_key("a"));
    }

    #[test]
    fn toggle_commands_use_worker_state() {
        for initial in [false, true] {
            let mut c = state();
            c.cfg.show_tooltips = initial;
            c.cfg.hide_ignored = initial;
            c.cfg.auto_detect_dirs = initial;
            for expected in [!initial, initial] {
                for cmd in [
                    Command::ToggleTooltips,
                    Command::ToggleHideIgnored,
                    Command::ToggleAutoDetect,
                ] {
                    c.change(cmd, &[]);
                }
                assert_eq!(c.cfg.show_tooltips, expected);
                assert_eq!(c.cfg.hide_ignored, expected);
                assert_eq!(c.cfg.auto_detect_dirs, expected);
            }
        }
    }

    #[test]
    fn partial_inventory_protects_exact_mixer_and_persistence() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mixer = Mock::default();
        let mut ss = [session("a", false)];
        let pid = ss[0].pid;
        let initial = ss[0].volume;
        let before = c.cfg.games[&p].fixed_volume;
        for (uncertain_owner, expected_block) in
            [(Some(pid), true), (None, true), (Some(pid + 1), false)]
        {
            c.capture_uncertainty = HashSet::from([uncertain_owner]);
            assert_eq!(
                c.session_remeasure_block(&ss[0], &ss).is_some(),
                expected_block
            );
            c.pending_volume_feedback.insert(
                "a".into(),
                ScopedCandidate {
                    path: p.clone(),
                    pid,
                    volume: 0.4,
                    expected: initial,
                    lufs: -20.,
                    deadline: Instant::now() + Duration::from_secs(5),
                    session_only: false,
                    hotkey: true,
                    reported: false,
                },
            );
            c.confirm_scoped_results(&mixer, &mut ss);
            assert_eq!(
                c.cfg.games[&p].fixed_volume,
                if expected_block { before } else { Some(0.4) }
            );
            assert_eq!(ss[0].volume, if expected_block { initial } else { 0.4 });
        }
    }

    #[test]
    fn candidate_timeout_or_external_change_preserves_previous_profile() {
        for external in [false, true] {
            let mut c = state();
            let p = normalize_path(EXE);
            let mut ss = [session("a", false)];
            c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(0.8);
            c.pending_volume_feedback.insert(
                "a".into(),
                ScopedCandidate {
                    path: p.clone(),
                    pid: ss[0].pid,
                    volume: 0.4,
                    expected: ss[0].volume,
                    lufs: -20.,
                    deadline: Instant::now(),
                    reported: false,
                    hotkey: true,
                    session_only: false,
                },
            );
            if external {
                ss[0].volume = 0.55;
                c.confirm_scoped_results(&Mock::default(), &mut ss);
                assert_eq!(ss[0].volume, 0.55);
            } else {
                c.expire_remeasurements();
            }
            assert!(c.pending_volume_feedback.is_empty());
            assert_eq!(c.cfg.games[&p].manual_volume, Some(0.8));
            assert!(c.cfg.games[&p].measured_lufs.is_none());
            assert!(!c.dirty);
        }
    }

    #[test]
    fn sibling_edits_preserve_exact_pending_measurement() {
        let path = normalize_path(EXE);
        for edit in 0..3 {
            let mut c = state();
            let mut ss = [session("a", false), session("b", false)];
            ss[1].pid += 1;
            c.scanned(&ss);
            c.pending_volume_feedback.insert(
                "a".into(),
                ScopedCandidate {
                    path: path.clone(),
                    pid: ss[0].pid,
                    volume: 0.4,
                    expected: 0.8,
                    lufs: -20.,
                    hotkey: false,
                    session_only: false,
                    deadline: Instant::now() + Duration::from_secs(5),
                    reported: false,
                },
            );
            match edit {
                0 => c.change(Command::SetSessionVolume("b".into(), 0.6), &ss),
                1 => {
                    c.applied.insert("b".into(), 0.8);
                    c.undo
                        .insert(path.clone(), HashMap::from([("b".into(), (0.6, 0.8))]));
                    c.change(Command::UndoSession("b".into()), &ss);
                }
                _ => {
                    c.applied.insert("b".into(), 0.8);
                    ss[1].volume = 0.6;
                    c.scanned(&ss);
                }
            }
            let m = Mock::default();
            c.confirm_scoped_results(&m, &mut ss);
            if edit == 1 {
                assert!(c.pending_undo.contains_key("b"));
                assert!(!c.session_override.contains_key("b"));
            }
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].volume, 0.4);
            assert_eq!(c.session_override["b"], 0.6);
        }
    }

    #[test]
    fn disconnected_queued_session_does_not_block_later_sibling() {
        let mut c = state();
        let path = normalize_path(EXE);
        let mut ss = [
            session("a", false),
            session("b", false),
            session("c", false),
        ];
        ss[1].pid += 1;
        ss[1].device_id = "unplugged".into();
        ss[2].pid += 2;
        c.scanned(&ss);
        for key in ["a", "b", "c"] {
            c.change(Command::RemeasureSession(key.into()), &ss);
        }
        c.temporary.insert("b".into(), (0.2, 0.8, 0.8));
        c.active_endpoint_catalog = Some(HashSet::from(["device".into()]));
        let live = [ss[0].clone(), ss[2].clone()];
        c.scanned_with_coverage(&live, &HashSet::from(["device".into()]));
        assert!(c.session_devices.contains_key("b"));
        c.clear_measurement(&path);
        c.start_ready_measurements(&live);
        assert_eq!(c.scoped_remeasure[&path].1, "c");
        assert!(c.temporary.contains_key("b"));
    }

    #[test]
    fn stalled_scoped_request_expires_and_releases_next_without_unmuting() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut ss = [session("a", true), session("b", false)];
        ss[1].pid += 1;
        c.change(Command::RemeasureSession("a".into()), &ss);
        c.change(Command::RemeasureSession("b".into()), &ss);
        c.remeasure_deadlines.insert(p.clone(), Instant::now());
        c.expire_remeasurements();
        c.start_ready_measurements(&ss);
        assert_eq!(c.scoped_remeasure[&p].1, "b");
        assert!(ss[0].muted);
    }

    #[test]
    fn known_missing_active_output_blocks_measurement_until_coverage_is_complete() {
        let mut c = state();
        let mut ss = [session("a", false), session("b", false)];
        ss[1].device_id = "second-device".into();
        c.scanned(&ss);
        c.session_devices.get_mut("b").unwrap().1 = Instant::now() - Duration::from_secs(61);
        c.scanned_with_coverage(&ss[..1], &HashSet::from(["device".into()]));
        assert!(c.has_other_active_output(&ss[0], &ss[..1]));
        c.scanned_with_coverage(
            &ss[..1],
            &HashSet::from(["device".into(), "second-device".into()]),
        );
        assert!(!c.has_other_active_output(&ss[0], &ss[..1]));
    }

    #[test]
    fn session_fix_view_never_leaks_to_sibling_or_game() {
        let mut c = state();
        let a = session("a", false);
        let mut b = session("b", false);
        b.pid += 1;
        let p = normalize_path(EXE);
        let ss = [a, b];
        c.reasons.insert(p.clone(), "previous game reason".into());
        c.change(Command::SetSessionVolume("a".into(), 0.4), &ss);
        let view = c.view(&ss, &background());
        assert!(view.sessions[0].session_fixed);
        assert!(view.sessions[0].session_reason.is_some());
        assert!(!view.sessions[1].session_fixed);
        assert_eq!(view.sessions[1].session_reason, None);
        assert_eq!(view.reasons[&p], "previous game reason");
    }

    #[test]
    fn scoped_confirmation_persists_only_with_complete_singleton_inventory() {
        for complete_inventory in [false, true] {
            let mut c = state();
            let p = normalize_path(EXE);
            let mut a = session("a", false);
            let mut b = session("b", false);
            b.active = false;
            c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(a.volume);
            c.scanned(std::slice::from_ref(&a));
            c.dirty = false;
            c.pending_volume_feedback.insert(
                a.key.clone(),
                ScopedCandidate {
                    path: p.clone(),
                    pid: a.pid,
                    volume: 0.2,
                    expected: a.volume,
                    lufs: -20.,
                    hotkey: false,
                    session_only: false,
                    deadline: Instant::now() + Duration::from_secs(5),
                    reported: false,
                },
            );
            let m = Mock::default();
            c.record_inventory_coverage(complete_inventory);
            c.confirm_scoped_results(&m, std::slice::from_mut(&mut a));
            assert_eq!(*m.volumes.borrow(), vec![0.2]);
            assert_eq!(a.volume, 0.2);
            let g = &c.cfg.games[&p];
            if complete_inventory {
                assert_eq!(g.fixed_volume, Some(0.2));
                assert_eq!(g.measured_lufs, Some(-20.));
                assert!(c.dirty);
            } else {
                assert_eq!(g.manual_volume, Some(0.8));
                assert_eq!(g.fixed_volume, None);
                assert_eq!(g.measured_lufs, None);
                assert_eq!(c.session_override.get("a"), Some(&0.2));
                assert!(!c.dirty);
                let mut ss = [a, b];
                c.scanned(&ss);
                c.apply(&m, &mut ss, &fg(), false);
                assert_eq!(*m.volumes.borrow(), vec![0.2]);
                assert_eq!(ss[1].volume, 0.8);
            }
        }
    }

    #[test]
    fn scan_coverage_narrows_pending_result_before_write_confirmation() {
        for mode in ["skipped", "complete", "partial", "catalog absent", "error"] {
            let mut c = state();
            let p = normalize_path(EXE);
            let a = session("a", false);
            let device = a.device_id.clone();
            c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(a.volume);
            c.pending_volume_feedback.insert(
                a.key.clone(),
                ScopedCandidate {
                    path: p.clone(),
                    pid: a.pid,
                    session_only: false,
                    volume: 0.2,
                    expected: a.volume,
                    lufs: -20.,
                    hotkey: false,
                    deadline: Instant::now() + Duration::from_secs(5),
                    reported: false,
                },
            );
            let mock = Mock::default();
            let scan = |catalog, complete| ObservedScan {
                sessions: vec![a.clone()],
                complete,
                catalog,
                uncertainty: HashSet::new(),
                fresh_catalog: true,
            };
            let catalog = HashSet::from([device]);
            let first = match mode {
                "skipped" => None,
                "error" => Some(Err("device refresh failed".into())),
                "catalog absent" => Some(Ok(scan(None, catalog.clone()))),
                "partial" => Some(Ok(scan(Some(catalog.clone()), HashSet::new()))),
                _ => Some(Ok(scan(Some(catalog.clone()), catalog.clone()))),
            };
            if let Some(first) = first {
                let observed = observe_scan(first, &mut c);
                if mode == "error" {
                    assert!(observed.is_none());
                } else {
                    let (_, confirmed) = observed.unwrap();
                    assert_eq!(confirmed, mode != "catalog absent");
                }
            }
            assert!(mock.volumes.borrow().is_empty());
            let (mut live, confirmed) =
                observe_scan(Ok(scan(Some(catalog.clone()), catalog)), &mut c).unwrap();
            assert!(confirmed);
            c.confirm_scoped_results(&mock, &mut live);
            assert_eq!(*mock.volumes.borrow(), vec![0.2]);
            let session_only = matches!(mode, "partial" | "catalog absent" | "error");
            assert_eq!(
                c.cfg.games[&p].manual_volume,
                session_only.then_some(a.volume),
                "{mode}",
            );
            assert_eq!(
                c.session_override.get("a").copied(),
                session_only.then_some(0.2)
            );
        }
    }

    #[test]
    fn missing_exact_session_in_partial_scan_keeps_retry_session_local() {
        let mut c = state();
        let p = normalize_path(EXE);
        let a = session("a", false);
        c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(a.volume);
        c.pending_volume_feedback.insert(
            a.key.clone(),
            ScopedCandidate {
                path: p.clone(),
                pid: a.pid,
                session_only: false,
                volume: 0.2,
                expected: a.volume,
                lufs: -20.,
                hotkey: false,
                deadline: Instant::now() + Duration::from_secs(5),
                reported: false,
            },
        );
        let m = Mock::default();
        c.record_inventory_coverage(false);
        c.confirm_scoped_results(&m, &mut []);
        assert!(m.volumes.borrow().is_empty());
        assert!(c.pending_volume_feedback.contains_key("a"));

        let mut live = [a];
        c.confirm_scoped_results(&m, &mut live);
        assert_eq!(*m.volumes.borrow(), vec![0.2]);
        assert_eq!(live[0].volume, 0.2);
        assert_eq!(c.cfg.games[&p].manual_volume, Some(0.8));
        assert_eq!(c.session_override.get("a"), Some(&0.2));
    }

    #[test]
    fn scoped_retry_cannot_broaden_after_partial_inventory_or_sibling() {
        for (first_complete, sibling, session_only) in [
            (false, false, true),
            (true, true, true),
            (true, false, false),
        ] {
            let mut c = state();
            let p = normalize_path(EXE);
            let a = session("a", false);
            let mut b = session("b", false);
            b.pid += 1;
            c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(a.volume);
            c.pending_volume_feedback.insert(
                a.key.clone(),
                ScopedCandidate {
                    path: p.clone(),
                    pid: a.pid,
                    session_only: false,
                    volume: 0.2,
                    expected: a.volume,
                    lufs: -20.,
                    deadline: Instant::now() + Duration::from_secs(5),
                    reported: false,
                    hotkey: false,
                },
            );
            let m = Mock::default();
            m.fail_volume_once.set(true);
            let mut ss = vec![a];
            if sibling {
                ss.push(b);
            }
            c.record_inventory_coverage(first_complete);
            c.confirm_scoped_results(&m, &mut ss);
            assert!(c.pending_volume_feedback.contains_key("a"));
            assert_eq!(c.cfg.games[&p].manual_volume, Some(0.8));
            assert_eq!(ss[0].volume, 0.8);
            ss.truncate(1);
            c.confirm_scoped_results(&m, &mut ss);
            assert_eq!(ss[0].volume, 0.2);
            assert_eq!(*m.volumes.borrow(), vec![0.2]);
            assert!(!c.pending_volume_feedback.contains_key("a"));
            assert!(c.status.contains(if session_only {
                "この再生セッションのみ"
            } else {
                "ゲームの記憶音量に保存"
            }));
            let g = &c.cfg.games[&p];
            if session_only {
                assert_eq!(c.session_override.get("a"), Some(&0.2));
                assert_eq!(
                    (g.manual_volume, g.fixed_volume, g.measured_lufs),
                    (Some(0.8), None, None)
                );
            } else {
                assert!(!c.session_override.contains_key("a"));
                assert_eq!(
                    (g.manual_volume, g.fixed_volume, g.measured_lufs),
                    (None, Some(0.2), Some(-20.))
                );
            }
        }
    }

    #[test]
    fn active_session_measurement_scope_never_broadens_after_uncertain_observations() {
        for mode in [
            "start partial",
            "middle partial",
            "middle sibling",
            "complete",
        ] {
            let mut c = state();
            let a = session("a", false);
            let mut b = session("b", false);
            b.pid += 1;
            let p = normalize_path(EXE);
            c.scanned(std::slice::from_ref(&a));
            if mode == "start partial" {
                c.reference_inventory_complete = false;
            }
            c.begin_session_measurement(&a, std::slice::from_ref(&a), false, None);
            if mode == "middle partial" {
                c.record_inventory_coverage(false);
            }
            if mode == "middle sibling" {
                c.scanned(&[a.clone(), b]);
            }
            c.scanned(std::slice::from_ref(&a));
            c.record_inventory_coverage(true);
            assert_eq!(c.scoped_remeasure[&p].2, mode != "complete", "{mode}");
        }
    }

    #[test]
    fn queued_scope_keeps_intermediate_evidence() {
        for mode in ["sibling", "partial", "single"] {
            let mut c = state();
            let path = normalize_path(EXE);
            let a = session("a", false);
            let mut sibling = session("b", false);
            sibling.pid += 1;
            let single = std::slice::from_ref(&a);
            c.scanned(single);
            c.change(Command::Remeasure(path.clone()), single);
            c.begin_session_measurement(&a, single, false, None);
            assert!(c.remeasure_queue.has_path(&path));
            if mode == "sibling" {
                c.scanned(&[a.clone(), sibling]);
            } else if mode == "partial" {
                c.record_inventory_coverage(false);
            }
            c.scanned(single);
            c.record_inventory_coverage(true);
            c.clear_request(&path);
            c.start_ready_measurements(single);
            assert_eq!(c.scoped_remeasure[&path].2, mode != "single", "{mode}");
        }
    }

    #[test]
    fn queued_session_scope_does_not_broaden_after_sibling_ends() {
        let mut c = state();
        let p = normalize_path(EXE);
        c.cfg.games.get_mut(&p).unwrap().manual_volume = Some(0.3);
        let mut a = session("a", false);
        let mut b = session("b", false);
        b.pid += 1;
        let ss = [a.clone(), b.clone()];
        c.scanned(&ss);
        c.begin_session_measurement(&b, &ss, false, None);
        c.begin_session_measurement(&a, &ss, false, None);
        c.scanned(std::slice::from_ref(&a));
        c.start_ready_measurements(std::slice::from_ref(&a));
        let session_only = c.scoped_remeasure[&p].2;
        assert!(session_only);
        c.clear_request(&p);
        c.pending_volume_feedback.insert(
            a.key.clone(),
            ScopedCandidate {
                path: p.clone(),
                pid: a.pid,
                volume: 0.2,
                expected: a.volume,
                lufs: -20.,
                hotkey: false,
                session_only,
                deadline: Instant::now() + Duration::from_secs(5),
                reported: false,
            },
        );
        c.confirm_scoped_results(&Mock::default(), std::slice::from_mut(&mut a));
        assert_eq!(a.volume, 0.2);
        assert_eq!(c.cfg.games[&p].manual_volume, Some(0.3));
        assert_eq!(c.session_override["a"], 0.2);
    }

    #[test]
    fn scoped_adjustment_keeps_sibling_undo_and_guard_targets_exact_session() {
        let mut c = state();
        let p = normalize_path(EXE);
        let m = Mock::default();
        let mut ss = [session("a", false), session("b", false)];
        c.session_override.insert("a".into(), 0.8);
        c.undo
            .insert(p.clone(), HashMap::from([("a".into(), (0.9, 0.8))]));
        c.guard.insert(p.clone(), ("b".into(), 0.4));
        c.undo_retry.insert(p.clone(), HashSet::from(["b".into()]));
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!([ss[0].volume, ss[1].volume], [0.8, 0.4]);
        assert_eq!(c.undo[&p]["a"], (0.9, 0.8));
        assert_eq!(c.undo[&p]["b"], (0.8, 0.4));
    }

    #[test]
    fn scoped_remeasure_preserves_sibling_guard_across_start_and_timeout() {
        let mut c = state();
        let p = normalize_path(EXE);
        let m = Mock::default();
        let mut ss = [session("a", false), session("b", false)];
        ss[1].pid += 1;
        c.guard.insert(p.clone(), ("b".into(), 0.4));
        c.apply(&m, &mut ss, &fg(), false);
        c.change(Command::RemeasureSession("a".into()), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[1].volume, 0.4);
        c.remeasure_deadlines.insert(p.clone(), Instant::now());
        c.expire_remeasurements();
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[1].volume, 0.4);
        assert_eq!(m.volumes.borrow().as_slice(), &[0.4]);
    }

    #[test]
    fn newer_sibling_fix_supersedes_whole_game_remeasure_but_not_exact_remeasure() {
        for (exact, edit) in [false, true]
            .into_iter()
            .flat_map(|exact| (0..3).map(move |edit| (exact, edit)))
        {
            let mut c = state();
            let mut ss = [session("a", false), session("b", false)];
            ss[1].pid += 1;
            let path = normalize_path(EXE);
            c.scanned(&ss);
            if exact {
                c.change(Command::RemeasureSession("a".into()), &ss);
            } else {
                c.change(Command::Remeasure(path.clone()), &ss);
            }
            assert!(c.remeasure.contains(&path));
            // Exercise capture ownership without opening a live audio stream.
            c.game_capture_choice.insert(
                path.clone(),
                GameCaptureChoice {
                    key: "a".into(),
                    last_progress: Instant::now(),
                },
            );
            match edit {
                0 => c.change(Command::SetSessionVolume("b".into(), 0.1), &ss),
                1 => {
                    c.applied.insert("b".into(), ss[1].volume);
                    ss[1].volume = 0.1;
                    c.scanned(&ss);
                }
                _ => {
                    c.applied.insert("b".into(), ss[1].volume);
                    c.undo.insert(
                        path.clone(),
                        HashMap::from([("b".into(), (0.1, ss[1].volume))]),
                    );
                    c.change(Command::UndoSession("b".into()), &ss);
                }
            }
            c.apply(&Mock::default(), &mut ss, &fg(), false);
            assert_eq!(ss[1].volume, 0.1);
            assert_eq!(c.remeasure.contains(&path), exact);
        }
    }

    #[test]
    fn exact_fix_invalidates_job_and_guard_independently() {
        let p = normalize_path(EXE);
        for (target, keep_job, sibling_volume) in [("a", false, 0.4), ("b", true, 0.7)] {
            let mut c = state();
            let m = Mock::default();
            let mut ss = [session("a", false), session("b", false)];
            ss[1].pid += 1;
            c.guard.insert(p.clone(), ("b".into(), 0.4));
            c.apply(&m, &mut ss, &fg(), false);
            c.change(Command::RemeasureSession("a".into()), &ss);
            assert!(c.scoped_remeasure.contains_key(&p));
            c.change(Command::SetSessionVolume(target.into(), 0.7), &ss);
            assert_eq!(c.scoped_remeasure.contains_key(&p), keep_job);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[1].volume, sibling_volume);
        }
    }

    #[test]
    fn session_reference_requires_complete_inventory_only_for_game_fallback() {
        let mut c = state();
        let path = normalize_path(EXE);
        c.cfg.games.get_mut(&path).unwrap().measured_lufs = Some(-20.);
        let mut s = session("a", false);
        s.volume = 0.5;
        let observe = |c: &mut Controller, partial: bool| {
            let mut catalog = HashSet::from(["device".into()]);
            if partial {
                catalog.insert("other endpoint".into());
            }
            observe_scan(
                Ok(ObservedScan {
                    sessions: vec![s.clone()],
                    complete: HashSet::from(["device".into()]),
                    catalog: Some(catalog),
                    uncertainty: HashSet::new(),
                    fresh_catalog: false,
                }),
                c,
            )
            .unwrap()
            .0
        };
        let reference = Command::TargetFromSession("a".into());
        let before = c.cfg.target_lufs;
        let shown = |c: &Controller, ss: &[AudioSession]| {
            c.view(ss, &Foreground::default()).sessions[0].reference_lufs
        };
        let ss = observe(&mut c, true);
        assert_eq!(shown(&c, &ss), None);
        c.change(reference.clone(), &ss);
        assert_eq!(c.cfg.target_lufs, before);
        let ss = observe(&mut c, false);
        assert_eq!(shown(&c, &ss), Some(-20.));
        c.change(reference.clone(), &ss);
        assert_eq!(c.cfg.target_lufs, -26.);
        c.cfg.target_lufs = before;
        assert!(observe_scan(Err("scan failed".into()), &mut c).is_none());
        c.change(reference.clone(), &ss);
        assert_eq!(c.cfg.target_lufs, before);
        let ss = observe(&mut c, true);
        c.session_loudness.insert("a".into(), -30.);
        assert_eq!(shown(&c, &ss), Some(-30.));
        c.change(reference, &ss);
        assert_eq!(c.cfg.target_lufs, -36.);
    }

    #[test]
    fn reference_fallback_ignores_authoritatively_disconnected_sibling() {
        let mut c = state();
        let path = normalize_path(EXE);
        c.cfg.games.get_mut(&path).unwrap().measured_lufs = Some(-20.);
        let mut ss = [session("a", false), session("b", false)];
        ss[1].device_id = "unplugged".into();
        let before = c.cfg.target_lufs;
        c.scanned(&ss);
        c.temporary.insert("b".into(), (0.4, 0.8, 0.8));
        c.scanned_with_coverage(&ss[..1], &HashSet::from(["device".into()]));
        c.change(Command::TargetFromSession("a".into()), &ss[..1]);
        assert_eq!(c.cfg.target_lufs, before);
        c.active_endpoint_catalog = Some(HashSet::from(["device".into()]));
        c.scanned_with_coverage(&ss[..1], &HashSet::from(["device".into()]));
        c.change(Command::TargetFromSession("a".into()), &ss[..1]);
        assert_ne!(c.cfg.target_lufs, before);
        assert!(c.temporary.contains_key("b"));
    }

    #[test]
    fn unobservable_queued_session_expires_even_when_restoration_is_retained() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut ss = [
            session("a", false),
            session("b", false),
            session("c", false),
        ];
        ss[1].pid += 1;
        ss[1].device_id = "uncertain".into();
        ss[2].pid += 2;
        c.scanned(&ss);
        for key in ["a", "b", "c"] {
            c.change(Command::RemeasureSession(key.into()), &ss);
        }
        c.temporary.insert("b".into(), (0.4, 0.8, 0.8));
        c.session_devices.get_mut("b").unwrap().1 = Instant::now() - Duration::from_secs(6);
        c.clear_measurement(&p);
        c.start_ready_measurements(&[ss[0].clone(), ss[2].clone()]);
        assert_eq!(c.scoped_remeasure[&p].1, "c");
        assert!(c.temporary.contains_key("b"));
    }

    #[test]
    fn shutdown_scan_failure_without_owned_effects_needs_no_restoration() {
        let mut c = state();
        let mut m = Mock::default();
        let mut attempts = 0;
        restore_on_exit(&mut c, &mut m, |_| {
            attempts += 1;
            Err("unavailable".into())
        })
        .unwrap();
        assert_eq!(attempts, 1);
    }

    #[test]
    fn zero_volume_cannot_be_used_as_global_reference() {
        let mut c = state();
        let path = normalize_path(EXE);
        let original_target = c.cfg.target_lufs;
        let g = c.cfg.games.get_mut(&path).unwrap();
        g.measured_lufs = Some(-20.);
        g.manual_volume = Some(0.);
        let mut s = session("a", false);
        s.volume = 0.;
        c.change(Command::TargetFromGame(EXE.into()), &[]);
        assert_eq!(c.cfg.target_lufs, original_target);
        c.change(Command::TargetFromSession("a".into()), &[s]);
        assert_eq!(c.cfg.target_lufs, original_target);
        assert!(!c.dirty);
    }

    #[test]
    fn exact_row_set_and_undo_leave_sibling_guard_in_place() {
        let mut c = state();
        let p = normalize_path(EXE);
        let m = Mock::default();
        let mut ss = [session("a", false), session("b", false)];
        c.guard.insert(p.clone(), ("b".into(), 0.4));
        c.change(Command::SetSessionVolume("a".into(), 0.7), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[1].volume, 0.4);
        c.undo
            .insert(p.clone(), HashMap::from([("a".into(), (0.8, 0.7))]));
        c.change(Command::UndoSession("a".into()), &ss);
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.8);
        assert_eq!(ss[1].volume, 0.4);
        assert!(c.guard.contains_key(&p));
    }

    #[test]
    fn disconnected_exact_measurement_unblocks_queue_without_losing_restoration() {
        let mut c = state();
        let p = normalize_path(EXE);
        let a = session("a", false);
        let mut b = session("b", false);
        b.pid += 1;
        b.device_id = "other".into();
        c.scanned_with_coverage(&[a.clone(), b.clone()], &HashSet::new());
        c.begin_session_measurement(&a, &[a.clone(), b.clone()], false, None);
        c.begin_session_measurement(&b, &[a, b.clone()], false, None);
        c.temporary.insert("a".into(), (0.2, 0.8, 0.8));
        c.active_endpoint_catalog = Some(HashSet::from(["other".into()]));
        c.scanned_with_coverage(std::slice::from_ref(&b), &HashSet::new());
        c.start_ready_measurements(&[b]);
        assert_eq!(c.scoped_remeasure[&p].1, "b");
        assert_eq!(c.temporary["a"], (0.2, 0.8, 0.8));
    }

    #[test]
    fn removing_builtin_system_exclusion_does_not_require_exe_extension() {
        let mut c = state();
        c.cfg.exclude_exes = vec!["system".into(), "test.exe".into()];
        c.change(Command::RemoveIgnore("system".into()), &[]);
        assert_eq!(c.cfg.exclude_exes, vec!["test.exe"]);
        c.change(Command::AddIgnore("system".into()), &[]);
        assert_eq!(c.cfg.exclude_exes, vec!["test.exe"]);
    }

    #[test]
    fn removes_only_selected_exclusion_spelling_after_reload() {
        let first = r"C:\One\Game.exe";
        let second = "c:/one/game.exe";
        let mut c = state();
        c.cfg.exclude_exes = vec![first.into(), second.into()];
        let path = config::fixture_dir("exclude-spelling").join("config.json");
        config::save(&path, &c.cfg).unwrap();
        c.cfg = config::load(&path).unwrap();
        c.change(Command::RemoveIgnore(first.into()), &[]);
        config::save(&path, &c.cfg).unwrap();
        c.cfg = config::load(&path).unwrap();
        assert_eq!(c.cfg.exclude_exes, vec![second]);
        assert!(excluded(&c.cfg, &normalize_path(first)));
        c.change(Command::RemoveIgnore(second.into()), &[]);
        assert!(!excluded(&c.cfg, &normalize_path(first)));
    }

    #[test]
    fn removing_an_exclusion_keeps_the_same_basename_rule() {
        let mut c = state();
        c.cfg.exclude_exes = vec![EXE.into(), "example.exe".into()];
        c.change(Command::RemoveIgnore(EXE.into()), &[]);
        assert_eq!(c.cfg.exclude_exes, vec!["example.exe"]);
    }

    #[test]
    fn remeasure_all_requires_active_enabled_registered_game() {
        let mut c = state();
        let p = normalize_path(EXE);
        let mut s = session("a", false);
        for (active, enabled, pid) in [
            (false, true, 1234567),
            (true, false, 1234567),
            (true, true, 0),
        ] {
            s.active = active;
            s.pid = pid;
            c.cfg.games.get_mut(&p).unwrap().enabled = enabled;
            c.change(Command::RemeasureAll, std::slice::from_ref(&s));
            assert!(c.remeasure.is_empty());
        }
        s.pid = 1234567;
        c.change(Command::RemeasureAll, std::slice::from_ref(&s));
        assert!(c.remeasure.contains(&p));
        c.remeasure.clear();
        c.cfg.games.clear();
        c.change(Command::RemeasureAll, &[s]);
        assert!(c.remeasure.is_empty());
    }
}
