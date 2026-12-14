//! One worker owns all Core Audio interfaces and serializes commands, polling and cleanup.
use crate::{
    audio::{AudioBackend, AudioSession},
    capture::Capture,
    config::{self, GameSettings, Settings, normalize_path},
    dsp::{LoudnessMeter, SessionCalibrator},
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::mpsc::{Receiver, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};

#[derive(Default, Debug, Clone, PartialEq)]
pub struct View {
    pub sessions: Vec<SessionView>,
    pub armed: bool,
    pub bypass: bool,
    pub chat: bool,
    pub status: String,
    pub overlay: Option<OverlayView>,
}
#[derive(Default, Debug, Clone, PartialEq)]
pub struct SessionView {
    pub key: String,
    pub exe_path: String,
    pub name: String,
    pub device: String,
    pub volume: f32,
    pub muted: bool,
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
}
#[derive(Clone, Debug)]
pub enum Command {
    Shutdown,
    ToggleBypass,
    ToggleChat,
    Remeasure(String),
    RemeasureForeground,
    Undo(String),
    SetEnabled(String, bool),
    SetMuteWhenInactive(String, bool),
    SetTarget(String, f64),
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
fn discovered(cfg: &Settings, path: &str) -> bool {
    let name = path.rsplit('\\').next().unwrap_or("");
    !cfg.exclude_exes
        .iter()
        .any(|ex| ex.trim().eq_ignore_ascii_case(name) || normalize_path(ex) == path)
        && cfg.game_dirs.iter().any(|dir| {
            let d = normalize_path(dir);
            let d = d.trim_end_matches('\\');
            d.len() > 2 && path.strip_prefix(d).is_some_and(|s| s.starts_with('\\'))
        })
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
    fn volume(&self, key: &str, value: f32) -> Result<(), String>;
    fn mute(&self, key: &str, value: bool) -> Result<bool, String>;
}
impl Mixer for AudioBackend {
    fn volume(&self, key: &str, value: f32) -> Result<(), String> {
        self.set_volume(key, value)
    }
    fn mute(&self, key: &str, value: bool) -> Result<bool, String> {
        self.set_mute(key, value)
    }
}
#[derive(Hash, Eq, PartialEq, Clone)]
struct Stable(String, String, String);
fn stable(s: &AudioSession) -> Option<Stable> {
    (!s.instance_id.is_empty() && !s.device_id.is_empty() && !s.session_id.is_empty()).then(|| {
        Stable(
            s.device_id.clone(),
            normalize_path(&s.exe_path),
            s.session_id.clone(),
        )
    })
}
#[derive(Default)]
struct Mutes {
    // Carry over only an unambiguous Windows-persisted mute previously set by us.
    owners: HashMap<Stable, HashSet<String>>,
    unique: HashSet<Stable>,
}
impl Mutes {
    fn reconcile(&mut self, sessions: &[AudioSession]) {
        let mut seen: HashMap<Stable, Vec<&AudioSession>> = HashMap::new();
        for s in sessions {
            if let Some(id) = stable(s) {
                seen.entry(id).or_default().push(s)
            }
        }
        self.owners.retain(|id, instances| {
            let Some(current) = seen.get(id) else {
                return self.unique.contains(id) && instances.len() == 1;
            };
            if current.len() == 1
                && self.unique.contains(id)
                && instances.len() == 1
                && current[0].muted
            {
                instances.clear();
                instances.insert(current[0].instance_id.clone());
            } else {
                instances.retain(|i| current.iter().any(|s| s.muted && s.instance_id == *i));
            }
            !instances.is_empty()
        });
        self.unique.retain(|id| self.owners.contains_key(id));
        for (id, ss) in seen {
            if ss.len() == 1 {
                self.unique.insert(id);
            } else {
                self.unique.remove(&id);
            }
        }
    }
    fn apply(&mut self, m: &impl Mixer, s: &mut AudioSession, want: bool) -> Result<(), String> {
        let Some(id) = stable(s) else { return Ok(()) };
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
struct Stream {
    key: String,
    pid: u32,
    cap: Capture,
    meter: LoudnessMeter,
    cal: SessionCalibrator,
}
impl Stream {
    fn new(s: &AudioSession, target: f64, total: usize) -> Result<Self, String> {
        let cap = Capture::new(s.pid)?;
        let meter = LoudnessMeter::new(cap.sample_rate(), cap.channels(), cap.channel_mask())?;
        Ok(Self {
            key: s.key.clone(),
            pid: s.pid,
            cap,
            meter,
            cal: SessionCalibrator::new(target, total, 0.005),
        })
    }
    fn levels(&mut self, target: f64, total: usize) -> Result<Vec<f64>, String> {
        let samples = self.cap.read()?;
        if self.cap.take_gap() {
            self.meter = LoudnessMeter::new(
                self.cap.sample_rate(),
                self.cap.channels(),
                self.cap.channel_mask(),
            )?;
            self.cal = SessionCalibrator::new(target, total, 0.005);
        }
        Ok(self.meter.feed(&samples))
    }
}

#[derive(Default)]
struct Controller {
    cfg: Settings,
    armed: bool,
    chat: bool,
    mutes: Mutes,
    // A temporary change may only be reverted while the exact mixer value is still ours.
    temporary: HashMap<String, (f32, f32)>,
    applied: HashMap<String, f32>,
    streams: HashMap<String, Stream>,
    retry: HashMap<String, Instant>,
    baseline: HashMap<String, f32>,
    guard: HashMap<String, f32>,
    remeasure: HashSet<String>,
    undo: HashMap<String, f32>,
    dirty: bool,
    status: String,
}
impl Controller {
    fn clear_measurement(&mut self, path: &str) {
        self.streams.remove(path);
        self.baseline.remove(path);
        self.guard.remove(path);
        self.remeasure.remove(path);
        self.retry.remove(path);
    }
    fn change(&mut self, c: Command, ss: &[AudioSession], fg: &Foreground) {
        if !self.armed {
            return;
        }
        let path = match &c {
            Command::ToggleBypass => {
                self.cfg.bypass = !self.cfg.bypass;
                self.dirty = true;
                self.streams.clear();
                self.guard.clear();
                self.baseline.clear();
                self.applied.clear();
                return;
            }
            Command::ToggleChat => {
                self.chat = !self.chat;
                return;
            }
            Command::RemeasureForeground => {
                let Some(s) = ss.iter().find(|s| {
                    foreground(s, fg)
                        && self
                            .cfg
                            .games
                            .get(&normalize_path(&s.exe_path))
                            .is_some_and(|g| g.enabled)
                }) else {
                    return;
                };
                normalize_path(&s.exe_path)
            }
            Command::Shutdown => return,
            Command::Remeasure(p)
            | Command::SetVolume(p, _)
            | Command::Undo(p)
            | Command::SetEnabled(p, _)
            | Command::SetTarget(p, _)
            | Command::SetMuteWhenInactive(p, _) => normalize_path(p),
        };
        let Some(s) = ss
            .iter()
            .find(|s| valid(s) && normalize_path(&s.exe_path) == path)
        else {
            return;
        };
        if let Command::SetEnabled(_, enabled) = c {
            self.cfg
                .games
                .entry(path.clone())
                .or_insert_with(|| GameSettings {
                    display_name: name(s),
                    ..Default::default()
                })
                .enabled = enabled;
            self.clear_measurement(&path);
        } else {
            let Some(g) = self.cfg.games.get_mut(&path) else {
                return;
            };
            if self.cfg.bypass || !g.enabled {
                return;
            }
            match c {
                Command::SetMuteWhenInactive(_, on) => {
                    g.mute_when_inactive = on;
                    self.dirty = true;
                    return;
                }
                Command::SetVolume(_, v) if v.is_finite() => {
                    g.manual_volume = Some(v.clamp(0.01, 1.));
                    g.fixed_volume = None;
                    g.measured_lufs = None;
                    self.undo.remove(&path);
                }
                Command::Undo(_) => {
                    let Some(v) = self.undo.remove(&path) else {
                        return;
                    };
                    g.manual_volume = Some(v);
                    g.fixed_volume = None;
                    g.measured_lufs = None;
                }
                Command::SetTarget(_, _) | Command::Remeasure(_) | Command::RemeasureForeground => {
                    if let Command::SetTarget(_, v) = c {
                        if !v.is_finite() {
                            return;
                        }
                        g.target_lufs = Some(v.clamp(-60., -1.));
                        self.dirty = true;
                        if g.manual_volume.is_some() {
                            return;
                        }
                    }
                    g.fixed_volume = None;
                    g.manual_volume = None;
                    g.measured_lufs = None;
                    self.clear_measurement(&path);
                    self.remeasure.insert(path.clone());
                    self.dirty = true;
                    return;
                }
                _ => return,
            }
            self.clear_measurement(&path);
        }
        self.dirty = true;
    }
    fn scanned(&mut self, ss: &[AudioSession]) {
        if !self.armed {
            return;
        }
        self.mutes.reconcile(ss);
        let live: HashSet<_> = ss.iter().map(|s| &s.key).collect();
        self.applied.retain(|k, _| live.contains(k));
        self.temporary.retain(|k, _| live.contains(k));
        for s in ss.iter().filter(|s| valid(s)) {
            let path = normalize_path(&s.exe_path);
            if !self.cfg.games.contains_key(&path)
                && self.cfg.auto_detect_dirs
                && discovered(&self.cfg, &path)
            {
                self.cfg.games.insert(
                    path.clone(),
                    GameSettings {
                        display_name: name(s),
                        ..Default::default()
                    },
                );
                self.dirty = true;
            }
            // A physical mixer adjustment outside GVK pins that user's choice.
            if !self.cfg.bypass
                && self
                    .applied
                    .get(&s.key)
                    .is_some_and(|v| (v - s.volume).abs() >= 0.008)
            {
                self.temporary.remove(&s.key);
                self.applied.remove(&s.key);
                if let Some(g) = self.cfg.games.get_mut(&path).filter(|g| g.enabled) {
                    g.manual_volume = Some(s.volume);
                    g.fixed_volume = None;
                    g.measured_lufs = None;
                    self.clear_measurement(&path);
                    self.undo.remove(&path);
                    self.dirty = true;
                }
            }
        }
    }
    fn apply(&mut self, m: &impl Mixer, ss: &mut [AudioSession], fg: &Foreground, exit: bool) {
        if !self.armed {
            return;
        }
        for s in ss.iter_mut().filter(|s| valid(s)) {
            let path = normalize_path(&s.exe_path);
            let game = self
                .cfg
                .games
                .get(&path)
                .filter(|g| g.enabled && !self.cfg.bypass && !exit);
            let mute =
                game.is_some_and(|g| g.mute_when_inactive) && fg.0 != 0 && !foreground(s, fg);
            if let Err(e) = self.mutes.apply(m, s, mute) {
                self.status = e;
            }
            let temp = self
                .temporary
                .get(&s.key)
                .copied()
                .filter(|(last, _)| (*last - s.volume).abs() < 0.008);
            let original = temp.map_or(s.volume, |(_, v)| v);
            let fixed = game.and_then(|g| g.manual_volume.or(g.fixed_volume));
            let base = fixed.unwrap_or(original);
            let guard = game.and_then(|_| self.guard.get(&path)).copied();
            let duck = game.is_some() && self.chat;
            let value = guard.unwrap_or(base).min(base)
                * if duck {
                    self.cfg.chat_factor.clamp(0., 1.)
                } else {
                    1.
                };
            if (value - s.volume).abs() >= 0.0001 {
                if let Err(e) = m.volume(&s.key, value) {
                    self.status = e;
                    continue;
                }
                s.volume = value;
            }
            if (duck || guard.is_some()) && value != base {
                self.temporary.insert(s.key.clone(), (s.volume, base));
            } else {
                self.temporary.remove(&s.key);
            }
            if game.is_some() {
                self.applied.insert(s.key.clone(), s.volume);
            } else {
                self.applied.remove(&s.key);
            }
        }
    }
    fn measure(&mut self, ss: &[AudioSession]) {
        if !self.armed || self.cfg.bypass {
            return;
        }
        let mut seen = HashSet::new();
        let total = self.cfg.sample_count.max(10);
        for s in ss
            .iter()
            .filter(|s| valid(s) && s.active && !s.muted && s.volume > 0.)
        {
            let p = normalize_path(&s.exe_path);
            let Some(g) = self
                .cfg
                .games
                .get_mut(&p)
                .filter(|g| g.enabled && g.manual_volume.is_none())
            else {
                continue;
            };
            if !seen.insert(p.clone()) || self.retry.get(&p).is_some_and(|t| *t > Instant::now()) {
                continue;
            }
            let target = g.target_lufs.unwrap_or(self.cfg.target_lufs);
            let monitoring = g.fixed_volume.is_some();
            if !self
                .streams
                .get(&p)
                .is_some_and(|st| st.key == s.key && st.pid == s.pid)
            {
                self.streams.remove(&p);
                match Stream::new(s, target, total) {
                    Ok(st) => {
                        self.streams.insert(p.clone(), st);
                    }
                    Err(e) => {
                        self.status = e;
                        self.retry
                            .insert(p, Instant::now() + Duration::from_secs(5));
                        continue;
                    }
                }
            }
            let st = self.streams.get_mut(&p).unwrap();
            let levels = match st.levels(target, total) {
                Ok(levels) => levels,
                Err(e) => {
                    self.status = e;
                    self.streams.remove(&p);
                    self.retry
                        .insert(p, Instant::now() + Duration::from_secs(5));
                    continue;
                }
            };
            let base = g
                .fixed_volume
                .unwrap_or_else(|| self.temporary.get(&s.key).map_or(s.volume, |(_, v)| *v));
            let original = *self.baseline.entry(p.clone()).or_insert(base);
            for level in levels {
                let (guard, result) = st.cal.feed(
                    level,
                    self.guard.get(&p).copied().unwrap_or(base),
                    monitoring,
                );
                if let Some(v) = guard {
                    self.guard.insert(p.clone(), v);
                    self.undo.insert(p.clone(), original);
                }
                if let Some(res) = result {
                    let v = original.min(res.volume);
                    if (v - original).abs() > 0.0001 {
                        self.undo.insert(p.clone(), original);
                    }
                    g.fixed_volume = Some(v);
                    g.measured_lufs = Some(res.measured_lufs);
                    self.dirty = true;
                    self.status = format!(
                        "{}: {:.1} LUFS → {:.0}%",
                        name(s),
                        res.measured_lufs,
                        v * 100.
                    );
                    self.clear_measurement(&p);
                    break;
                }
            }
        }
        self.streams.retain(|p, _| seen.contains(p));
        self.baseline.retain(|p, _| seen.contains(p));
        self.guard.retain(|p, _| seen.contains(p));
    }

    fn view(&self, ss: &[AudioSession], fg: &Foreground) -> View {
        let mut v = View {
            armed: self.armed,
            bypass: self.cfg.bypass,
            chat: self.chat,
            status: self.status.clone(),
            ..Default::default()
        };
        for s in ss.iter().filter(|s| valid(s)) {
            let p = normalize_path(&s.exe_path);
            let g = self.cfg.games.get(&p);
            let enabled = g.is_some_and(|g| g.enabled);
            let target_lufs = g
                .and_then(|g| g.target_lufs)
                .unwrap_or(self.cfg.target_lufs);
            let label = name(s);
            if enabled
                && foreground(s, fg)
                && s.active
                && !s.muted
                && g.is_some_and(|g| g.fixed_volume.is_none() && g.manual_volume.is_none())
                && let Some(st) = self.streams.get(&p).filter(|st| st.pid == s.pid)
            {
                v.overlay = Some(OverlayView {
                    pid: s.pid,
                    exe_path: s.exe_path.clone(),
                    name: label.clone(),
                    samples: st.cal.sample_count(),
                    total: self.cfg.sample_count.max(10),
                    target_lufs,
                    remeasuring: self.remeasure.contains(&p),
                });
            }
            v.sessions.push(SessionView {
                key: s.key.clone(),
                exe_path: s.exe_path.clone(),
                name: label,
                device: s.device_name.clone(),
                volume: s.volume,
                muted: s.muted,
                active: s.active,
                enabled,
                mute_when_inactive: g.is_some_and(|g| g.mute_when_inactive),
                target_lufs,
            });
        }
        v
    }
}

fn restore_on_exit<M: Mixer>(
    state: &mut Controller,
    mixer: &mut M,
    mut scan: impl FnMut(&mut M) -> Result<Vec<AudioSession>, String>,
) -> Result<(), String> {
    if !state.armed {
        return Ok(());
    }
    // Cached values can predate an external mixer change or a new session.
    // Never fall back to those values when a final scan is unavailable.
    let mut fresh = scan(mixer)
        .or_else(|_| {
            std::thread::sleep(Duration::from_millis(80));
            scan(mixer)
        })
        .map_err(|e| format!("終了時にミキサーを確認できないため復元を中止しました: {e}"))?;
    state.scanned(&fresh);
    state.status.clear();
    state.apply(mixer, &mut fresh, &Foreground::default(), true);
    if !state.status.is_empty() {
        return Err(format!(
            "終了時にミキサーを復元できませんでした: {}",
            state.status
        ));
    }
    Ok(())
}

pub fn run(
    path: PathBuf,
    armed: bool,
    cmd: Receiver<Command>,
    view: Sender<View>,
) -> Result<(), String> {
    let mut state = Controller {
        cfg: config::load(&path)?,
        armed,
        ..Default::default()
    };
    let mut audio = AudioBackend::new()?;
    let mut sessions = Vec::new();
    let mut scan_at = Instant::now();
    let mut publish_at = scan_at;
    let mut save_at = scan_at;
    let mut pending = None;
    let mut last = None;
    let mut healthy = false;
    'worker: loop {
        let now = Instant::now();
        let mut changed = pending.is_some();
        if now >= scan_at || changed {
            match audio.scan() {
                Ok(ss) => {
                    sessions = ss;
                    state.scanned(&sessions);
                    healthy = true;
                }
                Err(e) => {
                    healthy = false;
                    state.status = e;
                    state.streams.clear();
                }
            }
            scan_at = now + Duration::from_millis(if armed { 850 } else { 1500 });
        }
        let fg = audio.foreground();
        for c in pending.take().into_iter().chain(cmd.try_iter()) {
            if matches!(c, Command::Shutdown) {
                break 'worker;
            }
            changed = true;
            state.change(c, &sessions, &fg);
        }
        if healthy {
            state.apply(&audio, &mut sessions, &fg, false);
            state.measure(&sessions);
        }
        if state.dirty && now >= save_at {
            match config::save(&path, &state.cfg) {
                Ok(()) => state.dirty = false,
                Err(e) => state.status = e,
            }
            save_at = now + Duration::from_millis(500);
        }
        if now >= publish_at || changed {
            let next = state.view(&sessions, &fg);
            if last.as_ref() != Some(&next) {
                if view.send(next.clone()).is_err() {
                    break;
                }
                last = Some(next);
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
    let restored = restore_on_exit(&mut state, &mut audio, AudioBackend::scan);
    if state.dirty
        && let Err(e) = config::save(&path, &state.cfg)
    {
        return Err(match restored {
            Ok(()) => e,
            Err(r) => format!("{r}; {e}"),
        });
    }
    restored
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    #[derive(Default)]
    struct Mock {
        volumes: RefCell<Vec<f32>>,
        mutes: RefCell<Vec<bool>>,
    }
    impl Mixer for Mock {
        fn volume(&self, _: &str, v: f32) -> Result<(), String> {
            self.volumes.borrow_mut().push(v);
            Ok(())
        }
        fn mute(&self, _: &str, v: bool) -> Result<bool, String> {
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
        }
    }
    fn state() -> Controller {
        let mut c = Controller {
            armed: true,
            ..Default::default()
        };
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
    fn background() -> Foreground {
        (999, "other.exe".into(), false)
    }
    fn fg() -> Foreground {
        (1234567, EXE.into(), false)
    }
    #[test]
    fn shutdown_observes_last_moment_external_volume_and_retries() {
        let mut c = state();
        let mut m = Mock::default();
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.chat = true;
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
            Ok(vec![current])
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert!(m.volumes.borrow().is_empty());
    }
    #[test]
    fn shutdown_refuses_stale_snapshot_when_scan_fails() {
        let mut c = state();
        let mut m = Mock::default();
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.chat = true;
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
        c.change(Command::SetVolume(EXE.into(), 0.15), &ss, &fg());
        c.change(Command::ToggleChat, &ss, &fg());
        c.apply(&m, &mut ss, &background(), false);
        c.apply(&m, &mut ss, &fg(), true);
        assert!(m.mutes.borrow().is_empty() && m.volumes.borrow().is_empty() && !c.dirty);
    }
    #[test]
    fn only_owned_mute_is_released_after_restart() {
        for manual in [false, true] {
            let mut c = state();
            let m = Mock::default();
            let mut ss = [session("a", manual)];
            c.scanned(&ss);
            c.apply(&m, &mut ss, &background(), false);
            c.scanned(&[]);
            c.scanned(&[]);
            let mut ss = [session("b", true)];
            c.scanned(&ss);
            c.apply(&m, &mut ss, &fg(), false);
            assert_eq!(ss[0].muted, manual);
            assert_eq!(
                *m.mutes.borrow(),
                if manual { vec![] } else { vec![true, false] }
            );
        }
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
    fn bypass_restores_duck_only_when_still_owned() {
        for manual in [true, false] {
            let mut c = state();
            let m = Mock::default();
            let mut ss = [session("a", false)];
            c.scanned(&ss);
            c.change(Command::ToggleChat, &ss, &fg());
            c.apply(&m, &mut ss, &background(), false);
            assert!(ss[0].muted && ss[0].volume < 0.8);
            if manual {
                ss[0].volume = 0.33
            }
            c.scanned(&ss);
            c.change(Command::ToggleBypass, &ss, &fg());
            c.apply(&m, &mut ss, &background(), false);
            assert!(!ss[0].muted);
            assert_eq!(ss[0].volume, if manual { 0.33 } else { 0.8 });
        }
    }
    #[test]
    fn undo_is_pinned_until_remeasurement() {
        let mut c = state();
        let p = normalize_path(EXE);
        let ss = [session("a", false)];
        c.undo.insert(p.clone(), 0.42);
        c.change(Command::Undo(EXE.into()), &ss, &fg());
        assert_eq!(c.cfg.games[&p].manual_volume, Some(0.42));
        c.change(Command::RemeasureForeground, &ss, &fg());
        assert!(c.cfg.games[&p].manual_volume.is_none() && c.remeasure.contains(&p));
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
    fn unknown_app_requires_explicit_opt_in() {
        let mut c = Controller {
            armed: true,
            ..Default::default()
        };
        c.cfg.game_dirs.clear();
        let m = Mock::default();
        let mut ss = [session("a", false)];
        c.scanned(&ss);
        c.change(Command::SetVolume(EXE.into(), 0.4), &ss, &fg());
        c.apply(&m, &mut ss, &fg(), false);
        assert!(m.volumes.borrow().is_empty());
        c.change(Command::SetEnabled(EXE.into(), true), &ss, &fg());
        c.change(Command::SetVolume(EXE.into(), 0.4), &ss, &fg());
        c.apply(&m, &mut ss, &fg(), false);
        assert_eq!(ss[0].volume, 0.4);
    }
}
