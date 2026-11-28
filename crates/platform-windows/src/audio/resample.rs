//! Streaming downmix to mono and resample to 16 kHz with a Blackman-windowed
//! sinc low-pass. The pass band reaches about 6.5 kHz and everything from
//! about 7.8 kHz up is removed before it can alias, so the 4-8 kHz band that
//! carries "s", "f" and "t" stays clean.

pub const TARGET_RATE: u32 = 16_000;

/// Filter cutoff and transition width as fractions of the lower Nyquist rate.
const CUTOFF: f64 = 0.45;
const TRANSITION: f64 = 0.08;
/// A Blackman window's transition is about 5.5 / taps wide.
const BLACKMAN_WIDTH: f64 = 5.5;
/// Kernel table resolution: steps per input sample (linearly interpolated).
const PHASES: usize = 256;

pub struct Resampler {
    channels: usize,
    input_rate: u32,
    /// Input frames per output sample.
    step: f64,
    /// Position (in mono input frames, relative to `pending`) of the next output sample.
    pos: f64,
    pending: Vec<f32>,
    /// Kernel half-width in input frames.
    half: f64,
    /// The kernel from 0 to `half`, `PHASES` entries per input frame.
    kernel: Vec<f64>,
}

impl Resampler {
    pub fn new(input_rate: u32, channels: u16) -> Self {
        let step = input_rate as f64 / TARGET_RATE as f64;
        // Downsampling filters at the output's Nyquist; upsampling at the input's.
        let scale = (1.0 / step).min(1.0);
        let fc = 0.5 * CUTOFF * 2.0 * scale; // cycles per input frame
        let half = BLACKMAN_WIDTH / (TRANSITION * scale) / 2.0;
        let n = (half * PHASES as f64).ceil() as usize + 2;
        let kernel = (0..n)
            .map(|j| {
                let x = j as f64 / PHASES as f64;
                if x >= half {
                    return 0.0;
                }
                let sinc = if x == 0.0 {
                    1.0
                } else {
                    let a = std::f64::consts::PI * 2.0 * fc * x;
                    a.sin() / a
                };
                // Blackman over [-half, half], centred on 0.
                let t = std::f64::consts::PI * (x / half + 1.0);
                let w = 0.42 - 0.5 * t.cos() + 0.08 * (2.0 * t).cos();
                sinc * w
            })
            .collect();
        Self {
            channels: channels.max(1) as usize,
            input_rate,
            step,
            pos: 0.0,
            pending: Vec::new(),
            half,
            kernel,
        }
    }

    pub fn input_rate(&self) -> u32 {
        self.input_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels as u16
    }

    /// Feed interleaved frames; returns the newly available 16 kHz mono samples.
    /// Output trails input by the kernel's half-width (about 2 ms at 48 kHz).
    pub fn process(&mut self, interleaved: &[f32]) -> Vec<f32> {
        let mono = interleaved
            .chunks_exact(self.channels)
            .map(|frame| frame.iter().sum::<f32>() / self.channels as f32);
        if self.input_rate == TARGET_RATE {
            return mono.collect();
        }
        self.pending.extend(mono);
        let mut out = Vec::new();
        while self.pos + self.half < self.pending.len() as f64 {
            out.push(self.filtered(self.pos));
            self.pos += self.step;
        }
        // Keep the history the next output's kernel still reaches back into.
        let drop = ((self.pos - self.half).floor().max(0.0) as usize).min(self.pending.len());
        self.pending.drain(..drop);
        self.pos -= drop as f64;
        out
    }

    /// The filter at input position `t`, normalised by the weights used so a
    /// constant (and the start of the stream, with no history) keeps its level.
    fn filtered(&self, t: f64) -> f32 {
        let first = (t - self.half).ceil().max(0.0) as usize;
        let last = ((t + self.half).floor() as usize).min(self.pending.len() - 1);
        let (mut acc, mut sum) = (0.0f64, 0.0f64);
        for i in first..=last {
            let x = (i as f64 - t).abs() * PHASES as f64;
            let j = x as usize;
            let frac = x - j as f64;
            let w = self.kernel[j] * (1.0 - frac) + self.kernel[j + 1] * frac;
            acc += self.pending[i] as f64 * w;
            sum += w;
        }
        if sum == 0.0 {
            0.0
        } else {
            (acc / sum) as f32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f32, n: usize) -> Vec<f32> {
        (0..n)
            // f64 phase: in f32 a phase of thousands of radians is noisy enough
            // to swamp the stop band being measured.
            .map(|i| {
                ((2.0 * std::f64::consts::PI * hz as f64 * i as f64 / rate as f64).sin() * 0.5)
                    as f32
            })
            .collect()
    }

    #[test]
    fn sixteen_k_mono_passes_through() {
        let mut r = Resampler::new(16_000, 1);
        let input = [0.1, -0.2, 0.3, 0.4];
        assert_eq!(r.process(&input), input.to_vec());
    }

    #[test]
    fn forty_eight_k_yields_one_third_the_samples() {
        let mut r = Resampler::new(48_000, 1);
        let out = r.process(&vec![0.25; 4800]);
        // One third, less the ~2 ms the filter waits for.
        assert!((1560..=1600).contains(&out.len()), "got {}", out.len());
        assert!(out.iter().all(|s| (s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn stereo_is_averaged_to_mono() {
        let mut r = Resampler::new(16_000, 2);
        assert_eq!(r.process(&[1.0, 0.0, 0.5, 0.5]), vec![0.5, 0.5]);
    }

    #[test]
    fn non_integer_ratio_44100_produces_expected_count() {
        let mut r = Resampler::new(44_100, 1);
        let out = r.process(&vec![0.1; 44_100]);
        assert!((15_950..=16_000).contains(&out.len()), "got {}", out.len());
    }

    #[test]
    fn chunking_does_not_change_the_output() {
        let input = sine(44_100, 440.0, 8820);
        let whole = Resampler::new(44_100, 1).process(&input);
        let mut r = Resampler::new(44_100, 1);
        let mut parts = Vec::new();
        for c in input.chunks(441) {
            parts.extend(r.process(c));
        }
        assert_eq!(whole.len(), parts.len());
        for (a, b) in whole.iter().zip(&parts) {
            assert!((a - b).abs() < 1e-5);
        }
    }

    /// Peak of a 0.5-amplitude tone after resampling, past the start-up.
    fn peak_after(rate: u32, hz: f32) -> f32 {
        let out = Resampler::new(rate, 1).process(&sine(rate, hz, rate as usize));
        out.iter().skip(200).map(|s| s.abs()).fold(0.0, f32::max)
    }

    #[test]
    fn speech_band_tones_keep_their_amplitude() {
        for rate in [48_000, 44_100] {
            for hz in [300.0, 1000.0, 4000.0, 6000.0] {
                let p = peak_after(rate, hz);
                assert!(p > 0.48 && p < 0.52, "{hz} Hz at {rate}: peak {p}");
            }
        }
    }

    #[test]
    fn tones_above_eight_khz_do_not_alias_into_the_output() {
        for rate in [48_000, 44_100] {
            // Just past the band edge -50 dB, well past it -70 dB (of the 0.5 input).
            for (hz, max) in [(8_500.0, 0.0016), (12_000.0, 0.00016), (20_000.0, 0.00016)] {
                let p = peak_after(rate, hz);
                assert!(p < max, "{hz} Hz at {rate}: aliased peak {p}");
            }
        }
    }

    #[test]
    fn eight_k_input_is_upsampled_without_losing_level() {
        let out = Resampler::new(8_000, 1).process(&vec![0.25; 8_000]);
        assert!((15_900..=16_000).contains(&out.len()), "got {}", out.len());
        assert!(out.iter().all(|s| (s - 0.25).abs() < 1e-6));
        let p = peak_after(8_000, 1000.0);
        assert!(p > 0.48 && p < 0.52, "peak {p}");
    }
}
