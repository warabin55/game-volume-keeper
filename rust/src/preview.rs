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
const FRAMES: usize = RATE * 32 / 5;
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

// Deterministic band-limited texture, not an audio asset. Two low-pass
// stages remove hiss; subtracting a slow follower removes the rumble.
fn ground_noise() -> Vec<f64> {
    let mut state = 0x6d2b_79f5u32;
    let (mut fast, mut rounded, mut slow) = (0., 0., 0.);
    (0..FRAMES)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let raw = f64::from(state) / 2147483648. - 1.;
            fast += 0.12 * (raw - fast);
            rounded += 0.12 * (fast - rounded);
            slow += 0.018 * (rounded - slow);
            rounded - slow
        })
        .collect()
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
        let mut mix = vec![[0f64; 2]; FRAMES];
        let mut add = |start: f64, duration: f64, pan: f64, signal: &dyn Fn(f64, usize) -> f64| {
            let l = ((1. - pan) * 0.5).sqrt();
            let r = ((1. + pan) * 0.5).sqrt();
            let from = (start * RATE as f64).round() as usize;
            let end = (((start + duration) * RATE as f64).ceil() as usize).min(FRAMES);
            for (offset, frame) in mix[from..end].iter_mut().enumerate() {
                let i = from + offset;
                let value = signal((i as f64 / RATE as f64 - start).max(0.), i);
                frame[0] += l * value;
                frame[1] += r * value;
            }
        };
        // Low mids carry the weight when the sub-bass can't be reproduced.
        // Gently overlapping voices, with fundamentals about 110-294 Hz.
        let chords = [
            [45, 52, 57, 60],
            [41, 53, 57, 60],
            [48, 55, 60, 64],
            [43, 55, 59, 62],
        ];
        for (i, chord) in chords.into_iter().enumerate() {
            let start = 1.6 * i as f64;
            let bass = phase(chord[0]);
            let body = |a: f64| smooth_unit(a / 0.24) * smooth_unit((1.95 - a) / 0.53);
            add(start, 1.95, 0., &|a, _| {
                let p = bass * a;
                body(a) * (0.10 * p.sin() + 0.18 * (2. * p).sin() + 0.06 * (3. * p).sin())
            });
            for (j, note) in chord[1..].iter().enumerate() {
                let j = j as f64;
                let w = phase(*note);
                add(start, 1.95, (j - 1.) * 0.52, &|a, _| {
                    let p = w * a + 0.28 * (TAU * (0.36 + j * 0.09) * a + j).sin();
                    let chorus = (w * 1.0025 * a + j).sin();
                    body(a) * (0.10 * p.sin() + 0.042 * chorus + 0.021 * (2. * p).sin())
                });
            }
        }

        // Short, rounded action cues: downward resonance plus a softer,
        // wider pair of reflections. Bright details are lower in the mix.
        let ground = ground_noise();
        for (start, pan, strength) in [
            (0.58, -0.22, 0.80),
            (1.55, 0.36, 1.0),
            (3.22, -0.35, 0.78),
            (4.46, 0.22, 1.15),
        ] {
            add(start, 0.78, pan, &|a, i| {
                let hit =
                    smooth_unit(a / 0.019) * (-a / 0.15).exp() * smooth_unit((0.78 - a) / 0.15);
                let p = TAU * (104. * a + 4.4 * (1. - (-a / 0.052).exp()));
                strength
                    * hit
                    * (0.26 * p.sin()
                        + 0.14 * (1.84 * p).sin()
                        + 0.9 * ground[i] * (-a / 0.095).exp())
            });
            for (delay, side) in [(0.056, -0.65), (0.091, 0.65)] {
                add(start + delay, 0.73, side, &|a, i| {
                    let air =
                        smooth_unit(a / 0.055) * (-a / 0.21).exp() * smooth_unit((0.73 - a) / 0.19);
                    // A short, soft upper-mid reflection gives small speakers
                    // an audible edge without making the low-mid bed brighter.
                    let edge = smooth_unit(a / 0.010) * (-a / 0.078).exp();
                    let detail =
                        (TAU * (1880. * a + side)).sin() + 0.57 * (TAU * (2710. * a - side)).sin();
                    strength
                        * (air * (0.045 * (TAU * 177. * a).sin() + 0.27 * ground[i])
                            + 0.14 * edge * detail)
                });
            }
        }
        for (start, note, pan) in [
            (0.32, 60, 0.24),
            (1.99, 64, -0.26),
            (3.72, 62, 0.34),
            (4.67, 67, -0.24),
            (5.37, 60, 0.28),
        ] {
            let w = phase(note);
            add(start, 0.83, pan, &|a, _| {
                let env =
                    smooth_unit(a / 0.055) * (-a / 0.25).exp() * smooth_unit((0.83 - a) / 0.22);
                let p = w * a;
                env * (0.12 * p.sin() + 0.044 * (2. * p).sin() + 0.014 * (3. * p).sin())
            });
        }
        let shape = [
            (0., 0.60),
            (1.1, 1.08),
            (2., 0.87),
            (2.65, 0.30),
            (3.55, 0.85),
            (4.6, 1.24),
            (5.15, 0.77),
            (6.4, 0.55),
        ];
        let mut k = 0;
        let mut pcm = Vec::with_capacity(2 * FRAMES);
        for (i, frame) in mix.into_iter().enumerate() {
            let t = i as f64 / RATE as f64;
            while t > shape[k + 1].0 {
                k += 1;
            }
            let (t0, v0) = shape[k];
            let (t1, v1) = shape[k + 1];
            let phrase = v0 + (v1 - v0) * (t - t0) / (t1 - t0);
            let fade =
                smooth_unit((FRAMES - 1 - i) as f64 / (0.38 * RATE as f64)) * smooth_unit(t / 0.10);
            pcm.extend(frame.map(|x| ((2.4 * x * phrase).tanh() * fade) as f32));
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
            return Err("Preview worker is still active".into());
        }
        let slot = PlaybackSlot::reserve().ok_or("Previous preview is still stopping")?;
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
                            return Err("WinMM output timed out".into());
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
    fn scene_has_low_mid_body_dynamic_contrast_and_safe_level() {
        let scene = Scene::reference();
        assert_eq!(scene.pcm.len(), 2 * FRAMES);
        assert_eq!(&scene.pcm[..2], &[0.; 2]);
        assert_eq!(&scene.pcm[2 * FRAMES - 2..], &[0.; 2]);
        let rms = |start: usize, end: usize| {
            let section = &scene.pcm[2 * start..2 * end];
            (section.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / section.len() as f64)
                .sqrt()
        };
        let quiet = rms(RATE * 26 / 10, RATE * 29 / 10);
        let loud = rms(RATE * 45 / 10, RATE * 48 / 10);
        assert!(
            quiet > 0.025 && (1.7..7.).contains(&(loud / quiet)),
            "{quiet} {loud}"
        );

        // Spectral check on a settled 0.25-s bed section with three 100-320 Hz voices.
        let n = RATE / 4;
        let frames = &scene.pcm[RATE * 2..2 * (RATE + n)];
        let power = |hz: usize| {
            let (re, im) = frames
                .chunks_exact(2)
                .enumerate()
                .fold((0., 0.), |(re, im), (i, x)| {
                    let a = TAU * i as f64 / n as f64;
                    let y = 0.25 * (1. - a.cos()) * f64::from(x[0] + x[1]);
                    let (sin, cos) = (TAU * i as f64 * hz as f64 / RATE as f64).sin_cos();
                    (re + y * cos, im + y * sin)
                });
            re * re + im * im
        };
        let body = (100..=320).step_by(4).map(power).sum::<f64>();
        let other = (20..100)
            .step_by(4)
            .chain((324..=1996).step_by(4))
            .map(power)
            .sum::<f64>();
        assert!(body > 2. * other, "low-mid/body ratio {}", body / other);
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
        for _ in 0..FRAMES / BLOCK {
            render.render(scene, -50., &mut block);
            pcm.extend(block.map(|x| x as f32 / 32767.));
        }
        let reference = loop_reference(&pcm).unwrap();
        assert!((reference + 50.).abs() < 0.51, "{reference}");

        let mut render = Renderer::default();
        for _ in 0..FRAMES / BLOCK {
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
        for _ in 0..FRAMES / BLOCK {
            render.render(scene, -34.5, &mut block);
            pcm.extend(block.map(|x| x as f32 / 32767.));
        }
        // The 0.5 LU histogram bins can reround the percentile after a
        // gain change; allow that quantization in addition to PCM rounding.
        let reference = loop_reference(&pcm).unwrap();
        assert!((reference + 34.5).abs() < 0.51, "{reference}");
        assert_eq!(render.cursor, 0);
        render.render(scene, -34.5, &mut block);
        let mut unchanged = Renderer {
            cursor: render.cursor,
            last: render.last,
        };
        let mut reference = block;
        unchanged.render(scene, -34.5, &mut reference);
        render.render(scene, -15., &mut block);
        assert_eq!(block[..2], reference[..2]);
        assert_eq!(render.cursor, 4 * BLOCK);
        assert_ne!(block[2 * BLOCK - 2..], reference[2 * BLOCK - 2..]);
    }
}
