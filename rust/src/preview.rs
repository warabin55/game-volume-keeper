//! Calibration preview. All levels are target LUFS, never mixer percentages.
use crate::dsp::{LoudnessMeter, integrated_lufs};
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
    lufs: f64,
    peak: f64,
}

fn phase(midi: i32) -> f64 {
    TAU * 440. * 2f64.powf((midi - 69) as f64 / 12.)
}

// PCG64 XSL-RR initialized with the same state as numpy.default_rng(42).
fn ground_noise() -> Vec<f64> {
    let mut state = 274674114334540486603088602300644985544u128;
    let mut noise = vec![0.; FRAMES + 30];
    for sample in &mut noise[15..15 + FRAMES] {
        state = state
            .wrapping_mul(47026247687942121848144207491837523525)
            .wrapping_add(332724090758049132448979897138935081983);
        let bits = ((state >> 64) as u64 ^ state as u64).rotate_right((state >> 122) as u32);
        *sample = (bits >> 11) as f64 / (1u64 << 52) as f64 - 1.;
    }
    let kernel: [f64; 31] = std::array::from_fn(|i| (1. - (TAU * i as f64 / 30.).cos()) / 30.);
    noise
        .windows(31)
        .map(|w| w.iter().zip(&kernel).map(|(x, k)| x * k).sum())
        .collect()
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
        let swell = |a: f64| (a / 0.27).min(1.) * ((1.83 - a) / 0.43).clamp(0., 1.);
        let chords = [
            [45, 60, 64, 67],
            [41, 60, 65, 69],
            [48, 62, 64, 67],
            [43, 59, 62, 67],
        ];
        for (i, chord) in chords.iter().enumerate() {
            let start = 1.6 * i as f64;
            let bass = phase(chord[0]);
            add(start, 1.83, 0., &|a, _| {
                0.105 * swell(a) * ((bass * a).sin() + 0.25 * (2. * bass * a).sin())
            });
            for (j, &note) in chord[1..].iter().enumerate() {
                let j = j as f64;
                let freq = phase(note);
                add(start, 1.83, (j - 1.) * 0.58, &|a, _| {
                    let shimmer = 0.23 * (TAU * (0.33 + j * 0.11) * a + j).sin();
                    0.12 * swell(a) * ((freq * a + shimmer).sin() + 0.16 * (2. * freq * a).sin())
                });
            }
        }
        let melody = [
            (0.25, 72),
            (0.72, 76),
            (1.33, 79),
            (2.04, 77),
            (2.49, 76),
            (3.23, 74),
            (3.81, 76),
            (4.20, 79),
            (4.98, 74),
            (5.52, 72),
        ];
        for (i, (start, note)) in melody.into_iter().enumerate() {
            let freq = phase(note);
            add(
                start,
                6.4,
                if i % 2 == 0 { 0.32 } else { -0.32 },
                &|a, _| {
                    let p = freq * a;
                    let env = (a / 0.022).min(1.) * (-a / 0.26).exp();
                    0.29 * env
                        * (p.sin()
                            + 0.33 * (2. * p).sin()
                            + 0.17 * (3. * p).sin()
                            + 0.10 * (5. * p).sin())
                },
            );
        }
        let ground = ground_noise();
        for (start, pan) in [(1.07, -0.45), (1.64, 0.30), (2.21, -0.30), (3.67, 0.48)] {
            add(start, 6.4, pan, &|a, i| {
                let hit = (a / 0.016).min(1.) * (-a / 0.062).exp();
                0.28 * hit
                    * ((TAU * (78. * a + 2. * (1. - (-a / 0.07).exp()))).sin() + 2.9 * ground[i])
            });
        }
        for (i, note) in [79, 84, 88].into_iter().enumerate() {
            let freq = phase(note);
            add(
                4.52 + i as f64 * 0.094,
                6.4,
                0.47 - i as f64 * 0.23,
                &|a, _| {
                    let ring = (a / 0.014).min(1.) * (-a / 0.13).exp();
                    0.35 * ring * ((freq * a).sin() + 0.19 * (3. * freq * a).sin())
                },
            );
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
                ((FRAMES - 1 - i) as f64 / (0.38 * RATE as f64)).min(1.) * (t / 0.10).min(1.);
            pcm.extend(frame.map(|x| ((3.1 * x * phrase).tanh() * fade) as f32));
        }
        let peak = pcm.iter().map(|s| s.abs()).fold(0f32, f32::max) as f64;
        let mut meter = LoudnessMeter::new(RATE as u32, 2, 3).expect("valid stereo format");
        let lufs = integrated_lufs(&meter.feed(&pcm)).expect("non-silent reference");
        Self { pcm, lufs, peak }
    }

    fn gain(&self, target: f32) -> f64 {
        let target = if target.is_finite() {
            target.clamp(-60., MAX_AUDITION_LUFS)
        } else {
            -34.5
        };
        10f64
            .powf((target as f64 - self.lufs) / 20.)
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
    fn python_scene_reference() {
        let scene = Scene::reference();
        assert_eq!(scene.pcm.len(), 2 * 307200);
        assert!(
            (scene.lufs + 7.625344381589333).abs() < 1e-5,
            "{}",
            scene.lufs
        );
        assert!(
            (scene.peak - 0.9753523428089792).abs() < 1e-6,
            "{}",
            scene.peak
        );
        assert_eq!(scene.gain(0.), scene.gain(-15.));
        assert_eq!(scene.gain(-80.), scene.gain(-60.));
        assert_eq!(scene.gain(f32::NAN), scene.gain(-34.5));
        assert!(scene.gain(-15.) * scene.peak <= 0.5);
    }

    #[test]
    fn offline_loop_and_ramp() {
        let scene = Scene::reference();
        let mut render = Renderer::default();
        let mut block = [0; BLOCK * 2];
        let mut meter = LoudnessMeter::new(RATE as u32, 2, 3).unwrap();
        let mut levels = Vec::new();
        for _ in 0..FRAMES / BLOCK {
            render.render(scene, -34.5, &mut block);
            levels.extend(meter.feed(&block.map(|x| x as f32 / 32767.)));
        }
        assert!((integrated_lufs(&levels).unwrap() + 34.5).abs() < 0.001);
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
