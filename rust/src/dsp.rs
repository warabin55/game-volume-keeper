//! Streaming BS.1770 K-weighting, loudness gating and per-session calibration.
//! The two causal biquads retain their state across WASAPI packets. Unlike
//! the Python overlap-FFT implementation, this needs no 200 ms PCM buffer.

use crate::config::{
    DEFAULT_INITIAL_SAMPLE_COUNT, MAX_INITIAL_SAMPLE_COUNT, MIN_INITIAL_SAMPLE_COUNT,
};

pub const ABSOLUTE_GATE: f64 = -70.0;

#[derive(Debug)]
struct Filter {
    b: [f64; 3],
    a: [f64; 2],
}

impl Filter {
    fn apply(&self, state: &mut [f64; 2], x: f64) -> f64 {
        let y = self.b[0] * x + state[0];
        state[0] = self.b[1] * x - self.a[0] * y + state[1];
        state[1] = self.b[2] * x - self.a[1] * y;
        y
    }

    fn k_weighting(rate: u32) -> [Self; 2] {
        // BS.1770 Annex 1 coefficients at the native capture rate.
        if rate == 48_000 {
            return [
                Self {
                    b: [1.53512485958697, -2.69169618940638, 1.19839281085285],
                    a: [-1.69065929318241, 0.73248077421585],
                },
                Self {
                    b: [1., -2., 1.],
                    a: [-1.99004745483398, 0.99007225036621],
                },
            ];
        }
        // Bilinear transform of the same high shelf and RLB high pass.
        let section = |hz: f64, q: f64| {
            let k = (std::f64::consts::PI * hz / rate as f64).tan();
            let d = 1. + k / q + k * k;
            (
                k,
                k / q,
                d,
                [2. * (k * k - 1.) / d, (1. - k / q + k * k) / d],
            )
        };
        let (k, kq, d, a) = section(1681.974450955533, 0.7071752369554196);
        let high = 10f64.powf(3.999843853973347 / 20.);
        let mid = high.powf(0.4996667741545416);
        let b = [
            (high + mid * kq + k * k) / d,
            2. * (k * k - high) / d,
            (high - mid * kq + k * k) / d,
        ];
        let (_, _, _, hp) = section(38.13547087602444, 0.5003270373238773);
        [
            Self { b, a },
            Self {
                b: [1., -2., 1.],
                a: hp,
            },
        ]
    }
}

#[derive(Debug)]
struct Channel {
    weight: f64,
    shelf: [f64; 2],
    rlb: [f64; 2],
}

#[derive(Debug)]
pub struct LoudnessMeter {
    filters: [Filter; 2],
    channels: Vec<Channel>,
    rate: u32,
    ticks: u32,
    pending_energy: f64,
    pending_raw_energy: f64,
    recent_audible: bool,
    pending_frames: u32,
    hops: [f64; 4],
    filled: usize,
}

impl LoudnessMeter {
    pub fn new(sample_rate: u32, channels: u16, channel_mask: u32) -> Result<Self, String> {
        if !(8_000..=384_000).contains(&sample_rate) || !(1..=32).contains(&channels) {
            return Err("Invalid PCM sample rate or channel count".into());
        }
        let mask = if channel_mask != 0 {
            channel_mask
        } else {
            match channels {
                1 => 4,
                2 => 3,
                3 => 7,
                4 => 0x33,
                5 => 0x37,
                6 => 0x3f,
                7 => 0x70f,
                8 => 0x63f,
                _ => return Err("Missing speaker mask".into()),
            }
        };
        if mask.count_ones() != u32::from(channels) {
            return Err("PCM channel count does not match the speaker mask".into());
        }
        let channels = (0..32)
            .filter(|bit| mask & (1u32 << bit) != 0)
            .map(|bit| Channel {
                weight: match bit {
                    3 => 0.,
                    4 | 5 | 9 | 10 => 1.41,
                    _ => 1.,
                },
                shelf: [0.; 2],
                rlb: [0.; 2],
            })
            .collect();
        Ok(Self {
            filters: Filter::k_weighting(sample_rate),
            channels,
            rate: sample_rate,
            ticks: 0,
            pending_energy: 0.,
            pending_raw_energy: 0.,
            recent_audible: false,
            pending_frames: 0,
            hops: [0.; 4],
            filled: 0,
        })
    }

    /// Raw audibility of up to 20 ms at the end of the latest tagged read.
    pub fn recent_audible(&self) -> bool {
        self.recent_audible
    }

    pub fn unsettled_lufs(&self) -> f64 {
        // Brief sound prior to a quiet tail may be in the not-yet-emitted
        // hop. Ignore immaterial partial frames and retire it at hop wrap.
        if self.pending_frames < self.rate / 100 {
            return f64::NEG_INFINITY;
        }
        -0.691 + 10. * (self.pending_energy / f64::from(self.pending_frames)).log10()
    }

    /// Input is a packet of complete interleaved frames. Emit one level at
    /// 400 ms and every subsequent 100 ms, including -infinity for silence.
    pub fn feed(&mut self, samples: &[f32]) -> Vec<f64> {
        let mut out = Vec::new();
        self.feed_with(samples, false, |hop| {
            if let Some(level) = hop.momentary_lufs {
                out.push(level);
            }
        });
        out
    }

    /// Report every 100 ms hop, including the first three and silent hops.
    pub fn feed_hops(&mut self, samples: &[f32]) -> Vec<LoudnessHop> {
        let mut out = Vec::new();
        self.feed_with(samples, true, |hop| out.push(hop));
        out
    }

    fn feed_with(&mut self, samples: &[f32], tagged: bool, mut emit: impl FnMut(LoudnessHop)) {
        let frame_count = samples.len() / self.channels.len();
        let tail_frames = frame_count.min((self.rate / 50) as usize);
        let mut tail_raw = 0.;
        for (index, frame) in samples.chunks_exact(self.channels.len()).enumerate() {
            for (ch, &x) in self.channels.iter_mut().zip(frame) {
                if ch.weight == 0. {
                    continue;
                }
                let x = if x.is_finite() { f64::from(x) } else { 0. };
                let y = self.filters[0].apply(&mut ch.shelf, x);
                let y = self.filters[1].apply(&mut ch.rlb, y);
                let energy = ch.weight * y * y;
                self.pending_energy += energy;
                if tagged {
                    let raw = ch.weight * x * x;
                    self.pending_raw_energy += raw;
                    if index >= frame_count - tail_frames {
                        tail_raw += raw;
                    }
                }
            }
            self.pending_frames += 1;
            self.ticks += 10;
            if self.ticks < self.rate {
                continue;
            }
            self.ticks -= self.rate;
            self.hops.rotate_left(1);
            self.hops[3] = self.pending_energy / f64::from(self.pending_frames);
            let audible = tagged
                && self.pending_raw_energy > f64::from(self.pending_frames) * 1e-7
                && self.hops[3] > 10f64.powf((ABSOLUTE_GATE + 0.691) / 10.);
            self.pending_raw_energy = 0.;
            self.pending_frames = 0;
            self.pending_energy = 0.;
            // Prevent denormal slowdown in long silent stretches.
            for ch in &mut self.channels {
                for v in ch.shelf.iter_mut().chain(&mut ch.rlb) {
                    if v.abs() < 1e-100 {
                        *v = 0.;
                    }
                }
            }
            self.filled = (self.filled + 1).min(4);
            if tagged || self.filled == 4 {
                emit(LoudnessHop {
                    momentary_lufs: (self.filled == 4)
                        .then(|| -0.691 + 10. * (self.hops.iter().sum::<f64>() / 4.).log10()),
                    audible,
                });
            }
        }
        self.recent_audible = tagged && tail_raw > tail_frames as f64 * 1e-7;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessHop {
    pub momentary_lufs: Option<f64>,
    pub audible: bool,
}

// Use fixed, 0.5 LU bins over -70..=+30 LUFS. Quantiles use the upper
// bin boundary so rounding never requests extra volume within that range.
const MINUTE_BINS: usize = 201;

#[derive(Debug)]
pub struct MinuteEstimator {
    required: usize,
    audible: usize,
    levels: usize,
    bins: [u16; MINUTE_BINS],
    peak: f64,
}

impl Default for MinuteEstimator {
    fn default() -> Self {
        Self::new(DEFAULT_INITIAL_SAMPLE_COUNT)
    }
}

impl MinuteEstimator {
    pub fn new(required: usize) -> Self {
        Self {
            required: required.clamp(MIN_INITIAL_SAMPLE_COUNT, MAX_INITIAL_SAMPLE_COUNT),
            audible: 0,
            levels: 0,
            bins: [0; MINUTE_BINS],
            peak: f64::NEG_INFINITY,
        }
    }

    pub fn push(&mut self, hop: LoudnessHop) {
        if self.complete() {
            return;
        }
        // Count non-overlapping audible time. Overlapping momentary windows
        // can retain a real transient even after the newest hop goes quiet.
        self.audible += usize::from(hop.audible);
        if let Some(level) = hop
            .momentary_lufs
            .filter(|l| l.is_finite() && *l > ABSOLUTE_GATE)
        {
            self.peak = self.peak.max(level);
            // Don't bias the percentile toward silence / overlap tails.
            if hop.audible {
                let bin = (((level - ABSOLUTE_GATE) * 2.).ceil() as usize).min(MINUTE_BINS - 1);
                self.bins[bin] += 1;
                self.levels += 1;
            }
        }
    }

    pub fn sample_count(&self) -> usize {
        self.audible
    }

    pub fn complete(&self) -> bool {
        self.audible >= self.required
    }

    pub fn reference_lufs(&self) -> Option<f64> {
        if self.levels == 0 {
            return self.peak.is_finite().then_some(self.peak);
        }
        let mut rank = (self.levels * 9).div_ceil(10);
        for (index, &count) in self.bins.iter().enumerate() {
            if rank <= usize::from(count) {
                let upper = ABSOLUTE_GATE + index as f64 * 0.5;
                return Some(self.peak.min(upper + 6.));
            }
            rank -= usize::from(count);
        }
        None
    }
}

pub fn integrated_lufs(levels: &[f64]) -> Option<f64> {
    let powers = levels
        .iter()
        .copied()
        .filter(|x| x.is_finite() && *x > ABSOLUTE_GATE)
        .map(|x| 10f64.powf(x / 10.));
    let mean = |iter: &mut dyn Iterator<Item = f64>| {
        let (sum, n) = iter.fold((0., 0usize), |(sum, n), value| (sum + value, n + 1));
        (n != 0).then(|| sum / n as f64)
    };
    let gate = mean(&mut powers.clone())? / 10.;
    Some(10. * mean(&mut powers.filter(|p| *p > gate))?.log10())
}

pub fn gain_for_target(measured: f64, target: f64, floor: f32) -> f32 {
    (10f64.powf((target - measured).min(0.) / 20.) as f32).max(floor.max(0.01))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalibrationResult {
    pub volume: f32,
    pub measured_lufs: f64,
}

#[derive(Debug)]
pub struct SessionCalibrator {
    target: f64,
    required: usize,
    floor: f32,
    levels: Vec<f64>,
    loud_run: Vec<f64>,
    guarded: bool,
}

impl SessionCalibrator {
    pub fn new(target: f64, measure_samples: usize, min_volume: f32) -> Self {
        Self {
            target,
            required: measure_samples.max(10),
            floor: min_volume.max(0.01),
            levels: Vec::new(),
            loud_run: Vec::new(),
            guarded: false,
        }
    }

    pub fn sample_count(&self) -> usize {
        self.levels.len()
    }

    fn result(&self, levels: &[f64]) -> Option<CalibrationResult> {
        // Calibrate to the loudest audible 400 ms window, not the average
        // across playback or the amplitude of one individual sample.
        let measured_lufs = levels
            .iter()
            .copied()
            .filter(|level| level.is_finite() && *level > ABSOLUTE_GATE)
            .reduce(f64::max)?;
        Some(CalibrationResult {
            volume: gain_for_target(measured_lufs, self.target, self.floor),
            measured_lufs,
        })
    }

    /// Returns (temporary guard volume, completed calibration). A guard
    /// never changes the baseline. Ongoing automatic monitoring only decreases.
    pub fn feed(
        &mut self,
        lufs: f64,
        volume: f32,
        monitoring: bool,
    ) -> (Option<f32>, Option<CalibrationResult>) {
        let audible = lufs
            + if volume > 1e-6 {
                20. * f64::from(volume).log10()
            } else {
                -80.
            };
        let margin = if monitoring { 3. } else { 6. };
        if lufs.is_finite() && audible > self.target + margin {
            self.loud_run.push(lufs);
        } else {
            self.loud_run.clear();
        }
        if monitoring {
            if self.loud_run.len() >= 30 {
                let result = self.result(&self.loud_run).filter(|r| r.volume < volume);
                self.loud_run.clear();
                return (None, result);
            }
        } else if lufs.is_finite() && lufs > ABSOLUTE_GATE {
            if self.levels.len() < self.required {
                self.levels.push(lufs);
            }
            if self.levels.len() >= self.required {
                self.loud_run.clear();
                return (None, self.result(&self.levels));
            }
            if self.loud_run.len() >= 3 && !self.guarded {
                self.guarded = true;
                let guard = (volume * 10f32.powf(-3. / 20.)).max(self.floor);
                return ((guard < volume).then_some(guard), None);
            }
        }
        (None, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    #[test]
    fn typed_floor_drives_gain_and_stream_calibration() {
        for floor in [0.005, 0.2] {
            assert_eq!(gain_for_target(0., -60., floor), floor.max(0.01));
            let mut cal = SessionCalibrator::new(-60., 10, floor);
            let mut result = None;
            for _ in 0..10 {
                result = cal.feed(0., 1., false).1;
            }
            assert_eq!(result.unwrap().volume, floor.max(0.01));
        }
    }

    #[test]
    fn python_reference_across_fragmented_packets() {
        // gvk.loudness.LoudnessMeter(3).feed on the same float32 PCM.
        let expected = [
            -22.04461872745573,
            -22.04371620833062,
            -22.04371620833062,
            -22.04371620833062,
            -22.623936128740368,
            -24.085336671594913,
            -26.30410461486402,
        ];
        let pcm: Vec<_> = (0..48000)
            .flat_map(|n| {
                let t = TAU * n as f64 / 48000.;
                let x = if n < 36000 {
                    (0.08 * (440. * t).sin() + 0.05 * (2150. * t).cos()) as f32
                } else {
                    0.
                };
                [x, x * 0.5]
            })
            .collect();
        let mut meter = LoudnessMeter::new(48000, 2, 3).unwrap();
        let levels: Vec<_> = pcm
            .chunks(1379 * 2)
            .flat_map(|chunk| meter.feed(chunk))
            .collect();
        assert_eq!(levels.len(), 7);
        for (&level, reference) in levels.iter().zip(expected) {
            assert!((level - reference).abs() < 1e-6, "{level} vs {reference}");
        }
        assert!((integrated_lufs(&levels).unwrap() + 22.804905752146446).abs() < 1e-6);
    }

    #[test]
    fn channel_weights_and_rates() {
        for (rate, hz, active, expected) in [
            (48000, 1000, 0, -23.004),
            (48000, 1000, 4, -21.51),
            (48000, 1000, 7, -21.51),
            (48000, 100, 0, -24.84),
            (48000, 4000, 0, -19.76),
            (44100, 1000, 0, -23.004),
            (96000, 1000, 0, -23.004),
        ] {
            let mut meter = LoudnessMeter::new(rate, 8, 0x63f).unwrap();
            let mut pcm = vec![0.; rate as usize * 8];
            for (i, frame) in pcm.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                frame[active] = (0.1 * (TAU * hz as f64 * i as f64 / rate as f64).sin()) as f32;
            }
            let levels = meter.feed(&pcm);
            assert_eq!(levels.len(), 7);
            assert!((integrated_lufs(&levels).unwrap() - expected).abs() < 0.06);
        }
    }

    #[test]
    fn timing_and_gates() {
        assert!(LoudnessMeter::new(48000, 2, 4).is_err());
        let mut meter = LoudnessMeter::new(48000, 6, 0).unwrap();
        assert!(meter.feed(&vec![0.; 19199 * 6]).is_empty());
        assert_eq!(meter.feed(&[0., 0., 0., 1., 0., 0.]), [f64::NEG_INFINITY]);
        assert_eq!(integrated_lufs(&[-75., -70., f64::NEG_INFINITY]), None);
        assert!((integrated_lufs(&[-18., -38., -80.]).unwrap() + 18.).abs() < 1e-9);
        assert!((integrated_lufs(&[-20., -26.]).unwrap() + 22.04).abs() < 0.01);
    }

    #[test]
    fn calibration_uses_a_single_loud_window_and_ignores_silence() {
        let mut c = SessionCalibrator::new(-30., 10, 0.01);
        for level in [f64::NEG_INFINITY, f64::NAN, -80., -70.] {
            assert!(c.feed(level, 1., false).1.is_none());
        }
        assert_eq!(c.sample_count(), 0);
        for _ in 0..8 {
            assert!(c.feed(-42., 1., false).1.is_none());
        }
        assert!(c.feed(-12., 1., false).1.is_none());
        let result = c.feed(-42., 1., false).1.unwrap();
        assert_eq!(result.measured_lufs, -12.);
        assert!((result.volume - 10f32.powf(-18. / 20.)).abs() < 1e-6);
    }

    #[test]
    fn ongoing_monitor_never_raises_for_sustained_quiet_sound() {
        let mut cal = SessionCalibrator::new(-30., 10, 0.01);
        for _ in 0..200 {
            assert_eq!(cal.feed(-43., 0.2, true), (None, None));
        }
    }

    #[test]
    fn guard_then_monitor() {
        assert_eq!(gain_for_target(5., -60., 0.01), 0.01);
        assert_eq!(gain_for_target(-50., -34.5, 0.01), 1.);
        let mut cal = SessionCalibrator::new(-30., 10, 0.005);
        for level in [-70., -12., -12.] {
            assert_eq!(cal.feed(level, 1., false), (None, None));
        }
        assert_eq!(cal.sample_count(), 2);
        let guard = cal.feed(-12., 1., false).0.unwrap();
        assert!((guard - 0.707946).abs() < 1e-6);
        for _ in 0..6 {
            assert_eq!(cal.feed(-12., guard, false), (None, None));
        }
        let base = cal.feed(-12., guard, false).1.unwrap().volume;
        for level in [-6.; 29].into_iter().chain([-12.]).chain([-6.; 29]) {
            assert_eq!(cal.feed(level, base, true), (None, None));
        }
        let lower = cal.feed(-6., base, true).1.unwrap();
        assert!((lower.volume - 10f32.powf(-24. / 20.)).abs() < 1e-6);
        for _ in 0..60 {
            assert_eq!(cal.feed(-40., lower.volume, true), (None, None));
        }
    }
}

#[cfg(test)]
mod minute_tests {
    use super::*;

    fn hop(level: Option<f64>, audible: bool) -> LoudnessHop {
        LoudnessHop {
            momentary_lufs: level,
            audible,
        }
    }

    #[test]
    fn tagged_meter_counts_initial_hops_and_ignores_silent_overlap_tail() {
        let mut pcm = vec![0.; 8_000];
        for (i, v) in pcm[..4_000].iter_mut().enumerate() {
            *v = (i as f32 * std::f32::consts::FRAC_PI_4).sin() * 0.2;
        }
        let meter = || LoudnessMeter::new(8_000, 1, 0).unwrap();
        let hops = meter().feed_hops(&pcm);
        let mut split = meter();
        let split_hops: Vec<_> = pcm.chunks(311).flat_map(|p| split.feed_hops(p)).collect();
        assert_eq!(hops, split_hops);
        assert_eq!(hops.len(), 10);
        assert!(hops[..5].iter().all(|h| h.audible));
        assert!(hops[5..].iter().all(|h| !h.audible));
        assert!(hops[..3].iter().all(|h| h.momentary_lufs.is_none()));
        assert!(hops[5].momentary_lufs.unwrap() > ABSOLUTE_GATE);
        assert_eq!(
            meter().feed(&pcm),
            hops.iter()
                .filter_map(|h| h.momentary_lufs)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn recent_silence_is_not_hidden_by_last_audible_hop() {
        let mut meter = LoudnessMeter::new(8_000, 1, 0).unwrap();
        let mut tone: Vec<f32> = (0..800)
            .map(|i| (i as f32 * std::f32::consts::FRAC_PI_4).sin() * 0.2)
            .collect();
        assert!(meter.feed_hops(&tone)[0].audible);
        assert!(meter.recent_audible());

        tone.extend([0.; 720]);
        let hops = meter.feed_hops(&tone);
        assert_eq!(hops.len(), 1);
        assert!(hops[0].audible);
        assert!(!meter.recent_audible());
        assert!(meter.feed_hops(&[]).is_empty());
        assert!(!meter.recent_audible());
    }

    #[test]
    fn minute_freezes_only_after_600_audible_hops_and_limits_single_peak() {
        let mut e = MinuteEstimator::default();
        for _ in 0..3 {
            e.push(hop(None, true));
        }
        for _ in 3..599 {
            e.push(hop(Some(-30.), true));
        }
        for _ in 0..600 {
            e.push(hop(None, false));
        }
        assert!(!e.complete());
        assert_eq!(e.sample_count(), 599);
        e.push(hop(Some(-1.), true));
        assert!(e.complete());
        assert_eq!(e.reference_lufs(), Some(-24.));
        e.push(hop(Some(0.), true));
        assert_eq!(e.sample_count(), DEFAULT_INITIAL_SAMPLE_COUNT);
        assert_eq!(e.reference_lufs(), Some(-24.));
    }

    #[test]
    fn sustained_loud_passage_determines_reference() {
        let mut e = MinuteEstimator::new(150);
        for _ in 0..125 {
            e.push(hop(Some(-30.), true));
        }
        for _ in 0..25 {
            e.push(hop(Some(-10.), true));
        }
        assert!(e.complete());
        assert_eq!(e.reference_lufs(), Some(-10.));
    }
}
