//! Calibration preview. All levels are target LUFS, never mixer percentages.
use crate::dsp::{LoudnessMeter, MinuteEstimator};
use std::{
    f64::consts::TAU,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const MAX_AUDITION_LUFS: f32 = -15.;

const RATE: usize = 48_000;
const BPM: f64 = 148.;
const BEAT: f64 = 60. / BPM;
const BAR: f64 = BEAT * 4.;
const DROP: f64 = BAR * 4.;
const FRAMES: usize = (BAR * 8. * RATE as f64) as usize;
const BLOCK: usize = RATE / 50;
type Pcm = [i16; BLOCK * 2];

struct Scene {
    pcm: Vec<f32>,
    reference_lufs: f64,
    peak: f64,
}

fn phase(midi: i32) -> f64 {
    TAU * 440. * 2f64.powf((midi - 69) as f64 / 12.)
}

fn smooth_unit(x: f64) -> f64 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

const CHORDS: [(i32, [i32; 4]); 4] = [
    (43, [55, 59, 62, 66]),
    (45, [57, 61, 64, 69]),
    (42, [54, 57, 61, 64]),
    (47, [59, 62, 66, 69]),
];

// 各セクションの先頭からの拍、拍長、MIDI ノート番号。
type Note = (f64, f64, i32);
const TEASER: [Note; 16] = [
    (0., 1., 66),
    (1., 1., 69),
    (2., 1.5, 71),
    (3.5, 0.5, 69),
    (4., 1., 68),
    (5., 1., 73),
    (6., 1.5, 76),
    (7.5, 0.5, 74),
    (8., 0.75, 73),
    (8.75, 0.75, 74),
    (9.5, 0.5, 76),
    (10., 2., 78),
    (12., 0.75, 74),
    (12.75, 0.75, 76),
    (13.5, 0.75, 78),
    (14.25, 0.75, 81),
];
const LEAD: [Note; 23] = [
    (0., 0.5, 74),
    (0.5, 0.5, 78),
    (1., 1., 81),
    (2., 0.5, 79),
    (2.5, 0.5, 78),
    (3., 1., 74),
    (4., 0.5, 73),
    (4.5, 0.5, 76),
    (5., 1., 81),
    (6., 0.5, 83),
    (6.5, 0.5, 81),
    (7., 1., 76),
    (8., 0.5, 78),
    (8.5, 0.5, 81),
    (9., 1., 85),
    (10., 0.5, 83),
    (10.5, 0.5, 81),
    (11., 1., 78),
    (12., 0.75, 79),
    (12.75, 0.25, 81),
    (13., 1., 83),
    (14., 1., 81),
    (15., 0.95, 78),
];

fn envelope(t: f64, length: f64, attack: f64, release: f64) -> f64 {
    smooth_unit(t / attack) * smooth_unit((length - t) / release)
}

// 位相の折り返しを前後 1 サンプルで丸めて鋸歯状波の折り返し雑音を抑える。
fn saw(cycles: f64, step: f64) -> f64 {
    let x = cycles.fract();
    let edge = if x < step {
        (1. - x / step).powi(2)
    } else if x > 1. - step {
        -(1. - (1. - x) / step).powi(2)
    } else {
        0.
    };
    2. * x - 1. + edge
}

struct Mix(Vec<[f64; 2]>);
impl Mix {
    fn add(&mut self, start: f64, duration: f64, pan: f64, mut signal: impl FnMut(f64) -> f64) {
        let l = ((1. - pan) * 0.5).sqrt();
        let r = ((1. + pan) * 0.5).sqrt();
        let index = |t: f64| ((t * RATE as f64).round() as usize).min(FRAMES);
        for (i, frame) in self.0[index(start)..index(start + duration)]
            .iter_mut()
            .enumerate()
        {
            let value = signal(i as f64 / RATE as f64);
            frame[0] += l * value;
            frame[1] += r * value;
        }
    }

    fn harmony(&mut self, bar: usize, root: i32, chord: [i32; 4]) {
        let start = bar as f64 * BAR;
        let chorus = bar >= 4;
        for (j, note) in chord.into_iter().enumerate() {
            let w = phase(note);
            if chorus {
                for side in [-1., 1.] {
                    let hz = w / TAU * (1. + side * 0.003);
                    self.add(start, BAR, side * 0.82, |t| {
                        let duck = 0.56 + 0.44 * (t % BEAT / (0.65 * BEAT)).min(1.);
                        let p = hz * t + j as f64 * 0.23;
                        0.075
                            * envelope(t, BAR, 0.025, 0.05)
                            * duck
                            * (0.65 * saw(p, hz / RATE as f64) - 0.35 * (TAU * p).sin())
                    });
                }
            } else {
                self.add(start, BAR, (j as f64 - 1.5) * 0.42, |t| {
                    let x = (start + t) / DROP;
                    let amp = 0.09 + 0.12 * x;
                    let bright = 0.35 + 0.24 * x;
                    let p = w * t;
                    amp * 0.5
                        * envelope(t, BAR, 0.11, 0.18)
                        * (p.sin() + bright * (0.6 * (2. * p).sin() + 0.4 * (p * 1.004).sin()))
                });
            }
        }
        let arp: &[usize] = match bar {
            0..=2 => &[0, 1, 2, 3, 2, 3, 1, 2],
            3 => &[0, 1, 2, 3, 2, 3],
            _ => &[0, 2, 1, 3, 2, 3, 1, 2, 0, 1, 3, 2, 3, 2, 1, 3],
        };
        let spacing = if chorus { BEAT / 4. } else { BEAT / 2. };
        for (i, &j) in arp.iter().enumerate() {
            let w = phase(chord[j] + 12);
            let pan = if i % 2 == 0 { -0.67 } else { 0.67 };
            self.add(start + i as f64 * spacing, 0.42, pan, |t| {
                let p = w * t;
                let bell = p.sin() + 0.31 * (2.01 * p).sin() + 0.16 * (4.08 * p).sin();
                0.08 * envelope(t, 0.42, 0.003, 0.06) * (-t / spacing).exp() * bell
            });
        }
        if bar > 0 {
            let length = if chorus { BEAT * 0.47 } else { BEAT };
            for i in 0..if chorus { 8 } else { 4 } {
                let w = phase(root + if chorus && i % 2 == 1 { 12 } else { 0 });
                let amp = if chorus { 0.21 } else { 0.065 };
                self.add(
                    start + i as f64 * BAR / if chorus { 8. } else { 4. },
                    length,
                    0.,
                    |t| {
                        let p = w * t;
                        amp * envelope(t, length, 0.009, 0.055) * (p.sin() + 0.35 * (2. * p).sin())
                    },
                );
            }
        }
    }

    fn rhythm(&mut self) {
        // 固定シードで毎回同じ波形を作り、試聴時の基準音量を安定させる。
        let mut seed = 0x6d2b_79f5u32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            f64::from(seed) / 2147483648. - 1.
        };
        let riser = 1.82 * BAR;
        let mut phase = 0.;
        self.add(2. * BAR, riser, 0., |t| {
            let x = t / riser;
            phase += TAU * 220. * (3.2 * x).exp2() / RATE as f64;
            x * x * smooth_unit((riser - t) / 0.08) * (0.09 * noise() + 0.045 * phase.sin())
        });
        for bar in 2..8 {
            let chorus = bar >= 4;
            for beat in 0..if bar == 3 { 3 } else { 4 } {
                let start = bar as f64 * BAR + beat as f64 * BEAT;
                self.add(start, 0.31, 0., |t| {
                    // 瞬時周波数 48 + 115 exp(-t/0.029) を積分する。
                    let p = TAU * (48. * t + 115. * 0.029 * (1. - (-t / 0.029).exp()));
                    let amp = if chorus { 0.64 } else { 0.19 };
                    amp * envelope(t, 0.31, 0.001, 0.05) * (-t / 0.105).exp() * p.sin()
                });
                if bar != 3 {
                    let mut last = 0.;
                    self.add(start + BEAT * 0.5, 0.19, 0.4, |t| {
                        let high = noise() - last;
                        last += high;
                        let amp = if chorus { 0.085 } else { 0.038 };
                        amp * envelope(t, 0.19, 0.002, 0.04) * (-t / 0.062).exp() * high
                    });
                }
            }
            let hits = match bar {
                2 => 0,
                3 => 14,
                _ => 2,
            };
            for i in 0..hits {
                let (beat, amp) = if chorus {
                    (1. + 2. * i as f64, 0.31)
                } else {
                    (i as f64 / 4., 0.04 + 0.014 * i as f64)
                };
                self.add(bar as f64 * BAR + beat * BEAT, 0.22, 0., |t| {
                    amp * envelope(t, 0.22, 0.001, 0.045)
                        * (-t / 0.065).exp()
                        * (noise() + 0.58 * (TAU * 195. * t).sin())
                });
            }
        }
        let mut last = 0.;
        self.add(DROP, 1.4, -0.32, |t| {
            let high = noise() - last;
            last += high;
            0.19 * envelope(t, 1.4, 0.002, 0.25) * (-t / 0.34).exp() * high
        });
    }

    fn melody(&mut self) {
        for (beat, beats, note) in TEASER {
            let w = phase(note);
            let len = beats * BEAT;
            self.add(beat * BEAT, len, 0., |t| {
                0.075 * envelope(t, len, 0.022, 0.065) * ((w * t).sin() + 0.2 * (2. * w * t).sin())
            });
        }
        for (beat, beats, note) in LEAD {
            let w = phase(note);
            let len = beats * BEAT;
            for (echo, pan, level) in [(0., 0., 1.), (0.75, -0.72, 0.24), (1.5, 0.72, 0.13)] {
                self.add(DROP + (beat + echo) * BEAT, len, pan, |t| {
                    let p = w * t + 0.24 * (TAU * 5.2 * t).sin();
                    let voices = [0.996, 1., 1.004]
                        .into_iter()
                        .map(|detune| {
                            let a = p * detune;
                            a.sin() + 0.31 * (2. * a).sin() + 0.18 * (3. * a).sin()
                        })
                        .sum::<f64>();
                    0.086 * level * envelope(t, len, 0.008, 0.036) * voices
                });
            }
        }
    }
}

// Meter one complete cycle without giving the beginning of the repeating
// sample fewer 400 ms windows. A 400 ms warm-up also settles K-weighting.
fn loop_reference(pcm: &[f32]) -> Option<f64> {
    let mut meter = LoudnessMeter::new(RATE as u32, 2, 3).expect("valid stereo format");
    let warmup = 2 * RATE * 4 / 10;
    meter.feed_hops(&pcm[pcm.len() - warmup..]);
    let mut estimator = MinuteEstimator::default();
    for hop in meter.feed_hops(pcm) {
        estimator.push(hop);
    }
    estimator.reference_lufs()
}

impl Scene {
    fn reference() -> &'static Self {
        static SCENE: OnceLock<Scene> = OnceLock::new();
        SCENE.get_or_init(Self::synthesize)
    }

    fn synthesize() -> Self {
        let mut mix = Mix(vec![[0.; 2]; FRAMES]);
        for bar in 0..8 {
            let (root, chord) = CHORDS[bar % CHORDS.len()];
            mix.harmony(bar, root, chord);
        }
        mix.rhythm();
        mix.melody();
        let mut pcm = Vec::with_capacity(2 * FRAMES);
        for (i, frame) in mix.0.into_iter().enumerate() {
            let t = i as f64 / RATE as f64;
            // スネアの最後の打音を残し、サビ直前は全パートを休ませる。
            let gain = if i < FRAMES / 2 {
                0.746 * smooth_unit((DROP - t - 0.095) / 0.065)
            } else {
                1.030
            };
            let fade = smooth_unit(t / 0.004)
                * smooth_unit((FRAMES - 1 - i) as f64 / (0.012 * RATE as f64));
            pcm.extend(frame.map(|x| ((gain * x).tanh() * fade) as f32));
        }
        let peak = pcm.iter().map(|s| s.abs()).fold(0f32, f32::max) as f64;
        let reference_lufs = loop_reference(&pcm).expect("non-silent reference");
        Self {
            pcm,
            reference_lufs,
            peak,
        }
    }

    fn gain(&self, target: f32) -> f64 {
        let target = if target.is_finite() {
            target.clamp(-60., MAX_AUDITION_LUFS)
        } else {
            -34.5
        };
        10f64
            .powf((target as f64 - self.reference_lufs) / 20.)
            .min(0.5 / self.peak)
    }
}

#[derive(Default)]
struct Renderer {
    cursor: usize,
    last: Option<f64>,
}

impl Renderer {
    fn render(&mut self, scene: &Scene, target: f32, pcm: &mut Pcm) {
        let gain = scene.gain(target);
        let old = self.last.replace(gain).unwrap_or(gain);
        for (i, frame) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let g = old + (gain - old) * i as f64 / (BLOCK - 1) as f64;
            for (x, &s) in frame.iter_mut().zip(&scene.pcm[self.cursor..]) {
                *x = (s as f64 * g * 32767.).round_ties_even() as i16;
            }
            self.cursor = (self.cursor + 2) % scene.pcm.len();
        }
    }
}

#[derive(Default)]
struct Control {
    stop: AtomicBool,
    ready: AtomicBool,
    target: AtomicU32,
}

// A cancelled device open/reset may still be in progress. Keep one worker
// across dialog lifetimes so a stalled driver cannot pile up audio threads.
static PLAYBACK_RESERVED: AtomicBool = AtomicBool::new(false);
struct PlaybackSlot;
impl PlaybackSlot {
    fn reserve() -> Option<Self> {
        PLAYBACK_RESERVED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}
impl Drop for PlaybackSlot {
    fn drop(&mut self) {
        PLAYBACK_RESERVED.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Playback {
    Idle,
    Starting,
    Playing,
    Stopping,
}

#[derive(Default)]
pub struct Preview {
    control: Arc<Control>,
    worker: Option<JoinHandle<()>>,
}

impl Preview {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_volume(&mut self, volume: f32) {
        self.control
            .target
            .store(volume.to_bits(), Ordering::Relaxed);
    }
    pub fn playback(&self) -> Playback {
        if self.worker.as_ref().is_none_or(|w| w.is_finished()) {
            Playback::Idle
        } else if self.control.stop.load(Ordering::Relaxed) {
            Playback::Stopping
        } else if self.control.ready.load(Ordering::Relaxed) {
            Playback::Playing
        } else {
            Playback::Starting
        }
    }
    pub fn stop(&mut self) {
        self.control.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }
    pub fn play(&mut self, volume: f32) -> Result<(), String> {
        if self.playback() != Playback::Idle {
            return Err(
                crate::i18n::tr("試聴処理が動作中です", "Preview worker is still active").into(),
            );
        }
        let slot = PlaybackSlot::reserve().ok_or(crate::i18n::tr(
            "前の試聴を停止中です",
            "Previous preview is still stopping",
        ))?;
        let control = Arc::new(Control::default());
        control.target.store(volume.to_bits(), Ordering::Relaxed);
        self.control = control.clone();
        self.worker = Some(
            thread::Builder::new()
                .name("gvk-preview".into())
                .spawn(move || {
                    let _slot = slot;
                    if control.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let result = winmm::Output::open().and_then(|mut output| output.run(&control));
                    if let Err(err) = result {
                        eprintln!("{err}");
                    }
                })
                .map_err(|err| err.to_string())?,
        );
        Ok(())
    }
}
impl Drop for Preview {
    fn drop(&mut self) {
        self.stop();
    }
}

mod winmm {
    use super::*;
    use std::ptr::{self, NonNull};
    #[repr(C, packed)]
    struct Format {
        tag: u16,
        channels: u16,
        rate: u32,
        bytes: u32,
        align: u16,
        bits: u16,
        extra: u16,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Header {
        data: *mut i16,
        length: u32,
        recorded: u32,
        user: usize,
        flags: u32,
        loops: u32,
        next: *mut Header,
        reserved: usize,
    }
    const SIZE: u32 = size_of::<Header>() as u32;
    const STILL_PLAYING: u32 = 33;
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn waveOutOpen(
            out: *mut usize,
            id: u32,
            fmt: *const Format,
            callback: usize,
            user: usize,
            flags: u32,
        ) -> u32;
        fn waveOutPrepareHeader(out: usize, h: *mut Header, size: u32) -> u32;
        fn waveOutWrite(out: usize, h: *mut Header, size: u32) -> u32;
        fn waveOutUnprepareHeader(out: usize, h: *mut Header, size: u32) -> u32;
        fn waveOutReset(out: usize) -> u32;
        fn waveOutClose(out: usize) -> u32;
    }

    fn check(action: &str, code: u32) -> Result<(), String> {
        if code == 0 {
            Ok(())
        } else {
            Err(format!("{action}: WinMM {code}"))
        }
    }

    // The driver owns each submitted buffer until Unprepare succeeds. Keep
    // pointers stable and never inspect the flags while WinMM writes them.
    struct Buffer {
        header: Header,
        pcm: Pcm,
    }
    pub(super) struct Output {
        handle: usize,
        queued: [Option<NonNull<Buffer>>; 3],
    }
    impl Output {
        pub(super) fn open() -> Result<Self, String> {
            let fmt = Format {
                tag: 1,
                channels: 2,
                rate: RATE as u32,
                bytes: 4 * RATE as u32,
                align: 4,
                bits: 16,
                extra: 0,
            };
            let mut handle = 0;
            // SAFETY: PCM format and output handle remain valid for the call.
            check("waveOutOpen", unsafe {
                waveOutOpen(&mut handle, u32::MAX, &fmt, 0, 0, 0)
            })?;
            Ok(Self {
                handle,
                queued: [None; 3],
            })
        }
        pub(super) fn run(&mut self, c: &Control) -> Result<(), String> {
            if c.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let scene = Scene::reference();
            let mut render = Renderer::default();
            let mut last = Instant::now();
            let mut index = 0;
            while !c.stop.load(Ordering::Relaxed) {
                let slot = &mut self.queued[index];
                let mut buffer = if let Some(p) = *slot {
                    // SAFETY: queue entries are stable boxed allocations.
                    let code = unsafe {
                        waveOutUnprepareHeader(
                            self.handle,
                            ptr::addr_of_mut!((*p.as_ptr()).header),
                            SIZE,
                        )
                    };
                    if code == STILL_PLAYING {
                        if last.elapsed() > Duration::from_secs(2) {
                            return Err(crate::i18n::tr(
                                "WinMM の出力がタイムアウトしました",
                                "WinMM output timed out",
                            )
                            .into());
                        }
                        thread::park_timeout(Duration::from_millis(5));
                        continue;
                    }
                    check("waveOutUnprepareHeader", code)?;
                    *slot = None;
                    // SAFETY: unprepared, no outstanding driver access.
                    unsafe { Box::from_raw(p.as_ptr()) }
                } else {
                    Box::new(Buffer {
                        header: Header::default(),
                        pcm: [0; BLOCK * 2],
                    })
                };
                render.render(
                    scene,
                    f32::from_bits(c.target.load(Ordering::Relaxed)),
                    &mut buffer.pcm,
                );
                buffer.header = Header {
                    data: buffer.pcm.as_mut_ptr(),
                    length: size_of::<Pcm>() as u32,
                    ..Default::default()
                };
                let raw = Box::into_raw(buffer);
                // SAFETY: header and PCM storage remain allocated through unprepare.
                unsafe {
                    let h = ptr::addr_of_mut!((*raw).header);
                    let code = waveOutPrepareHeader(self.handle, h, SIZE);
                    if code != 0 {
                        drop(Box::from_raw(raw));
                        return check("waveOutPrepareHeader", code);
                    }
                    *slot = NonNull::new(raw);
                    check("waveOutWrite", waveOutWrite(self.handle, h, SIZE))?;
                    c.ready.store(true, Ordering::Relaxed);
                }
                index = (index + 1) % self.queued.len();
                last = Instant::now();
            }
            Ok(())
        }
    }
    impl Drop for Output {
        fn drop(&mut self) {
            // SAFETY: never free a buffer that a failing driver didn't release.
            unsafe {
                waveOutReset(self.handle);
                for p in self.queued.iter().flatten() {
                    if waveOutUnprepareHeader(
                        self.handle,
                        ptr::addr_of_mut!((*p.as_ptr()).header),
                        SIZE,
                    ) == 0
                    {
                        drop(Box::from_raw(p.as_ptr()));
                    }
                }
                waveOutClose(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stop_does_not_join_a_worker_waiting_on_device_cleanup() {
        let slot = PlaybackSlot::reserve().expect("free preview slot");
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let _slot = slot;
            let _ = finish_rx.recv_timeout(Duration::from_secs(5));
        });
        let mut preview = Preview {
            control: Arc::new(Control::default()),
            worker: Some(worker),
        };
        assert!(preview.playback() == Playback::Starting);
        preview.control.ready.store(true, Ordering::Relaxed);
        assert!(preview.playback() == Playback::Playing);
        preview.stop();
        assert!(preview.playback() == Playback::Stopping);
        assert!(PlaybackSlot::reserve().is_none());
        let worker = preview.worker.take().unwrap();
        drop(preview);
        finish_tx.send(()).unwrap();
        worker.join().unwrap();
        assert!(PlaybackSlot::reserve().is_some());
    }

    #[test]
    fn scene_has_eight_bars_dynamic_chorus_and_safe_level() {
        let scene = Scene::reference();
        assert_eq!(FRAMES, 622_702);
        assert_eq!(scene.pcm.len(), 2 * FRAMES);
        assert!(scene.pcm.iter().all(|s| s.is_finite() && s.abs() < 1.));
        assert!(scene.pcm.as_chunks::<2>().0.iter().any(|x| x[0] != x[1]));
        assert_eq!(&scene.pcm[..2], &[0.; 2]);
        assert_eq!(&scene.pcm[2 * FRAMES - 2..], &[0.; 2]);
        assert!(
            scene.pcm[FRAMES - RATE / 10..FRAMES]
                .iter()
                .all(|&s| s == 0.)
        );
        let rms_db = |samples: &[f32]| {
            10. * (samples.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>()
                / samples.len() as f64)
                .log10()
        };
        let (pre, chorus) = scene.pcm.split_at(FRAMES);
        let (pre, chorus) = (rms_db(pre), rms_db(chorus));
        let delta = chorus - pre;
        println!(
            "frames={FRAMES} duration={:.9}s pre={pre:.9}dB chorus={chorus:.9}dB delta={delta:.9}dB peak={:.9} reference={:.9}LUFS",
            FRAMES as f64 / RATE as f64,
            scene.peak,
            scene.reference_lufs
        );
        assert!((pre + 22.4).abs() < 0.5);
        assert!((chorus + 14.7).abs() < 0.5);
        assert!(delta >= 5.);
        assert_eq!(scene.gain(0.), scene.gain(-15.));
        assert_eq!(scene.gain(-80.), scene.gain(-60.));
        assert_eq!(scene.gain(f32::NAN), scene.gain(-34.5));
        assert!(scene.gain(-15.) * scene.peak <= 0.5);
    }

    #[test]
    fn game_reference_holds_at_minus_50_and_peak_is_bounded_at_maximum() {
        let scene = Scene::reference();
        let mut pcm = Vec::with_capacity(2 * FRAMES);
        let mut block = [0; BLOCK * 2];
        let mut render = Renderer::default();
        for _ in 0..FRAMES.div_ceil(BLOCK) {
            render.render(scene, -50., &mut block);
            pcm.extend(block.map(|x| x as f32 / 32767.));
        }
        pcm.truncate(2 * FRAMES);
        let reference = loop_reference(&pcm).unwrap();
        assert!((reference + 50.).abs() < 0.51, "{reference}");

        let mut render = Renderer::default();
        for _ in 0..FRAMES.div_ceil(BLOCK) {
            render.render(scene, MAX_AUDITION_LUFS, &mut block);
            // Half-scale rounded to the nearest representable PCM sample.
            assert!(block.iter().all(|x| x.unsigned_abs() <= 16_384));
        }
    }

    #[test]
    fn offline_loop_and_ramp() {
        let scene = Scene::reference();
        let mut render = Renderer::default();
        let mut block = [0; BLOCK * 2];
        let mut pcm = Vec::with_capacity(2 * FRAMES);
        for _ in 0..FRAMES.div_ceil(BLOCK) {
            render.render(scene, -34.5, &mut block);
            pcm.extend(block.map(|x| x as f32 / 32767.));
        }
        // The 0.5 LU histogram bins can reround the percentile after a
        // gain change; allow that quantization in addition to PCM rounding.
        pcm.truncate(2 * FRAMES);
        let reference = loop_reference(&pcm).unwrap();
        assert!((reference + 34.5).abs() < 0.51, "{reference}");
        let wrapped = FRAMES.next_multiple_of(BLOCK) - FRAMES;
        assert_eq!(render.cursor, 2 * wrapped);
        let mut first = [0; BLOCK * 2];
        Renderer::default().render(scene, -34.5, &mut first);
        assert_eq!(block[2 * (BLOCK - wrapped)..], first[..2 * wrapped]);
        render.render(scene, -34.5, &mut block);
        let mut unchanged = Renderer {
            cursor: render.cursor,
            last: render.last,
        };
        let mut reference = block;
        unchanged.render(scene, -34.5, &mut reference);
        render.render(scene, -15., &mut block);
        assert_eq!(block[..2], reference[..2]);
        assert_eq!(render.cursor, 2 * wrapped + 4 * BLOCK);
        assert_ne!(block[2 * BLOCK - 2..], reference[2 * BLOCK - 2..]);
    }
}
