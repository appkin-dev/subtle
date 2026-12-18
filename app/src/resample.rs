//! A streaming band-limited resampler (windowed sinc, a table of phases): any rate a
//! device has to the 16 kHz the speech models take, chunk by chunk.

const PHASES: usize = 512;
/// Zero crossings of the sinc on each side, at the narrower of the two rates.
const CROSSINGS: f64 = 16.0;
/// The pass band ends a little short of the output's Nyquist frequency.
const ROLLOFF: f64 = 0.95;

pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Taps on each side of an output sample, in input samples.
    half: usize,
    /// PHASES rows of 2 * half taps: the kernel for each fraction of a sample.
    table: Vec<f32>,
    /// Input not yet used up, `half` samples of history before `pos`.
    buf: Vec<f32>,
    /// Where the next output sample falls, in `buf`'s samples.
    pos: f64,
    same: bool,
}

impl Resampler {
    pub fn new(input_rate: u32, output_rate: u32) -> Resampler {
        let step = input_rate as f64 / output_rate.max(1) as f64;
        // Cutoff as a fraction of the input's sample rate.
        let cutoff = 0.5 * ROLLOFF * (1.0 / step).min(1.0);
        let half = (CROSSINGS / (2.0 * cutoff)).ceil() as usize;
        let taps = 2 * half;
        let mut table = vec![0f32; PHASES * taps];
        for phase in 0..PHASES {
            let frac = phase as f64 / PHASES as f64;
            let row = &mut table[phase * taps..(phase + 1) * taps];
            let mut sum = 0.0;
            for (k, tap) in row.iter_mut().enumerate() {
                // tap k is input sample (center - half + 1 + k); t is its distance from the output
                let t = (k as f64 - half as f64 + 1.0) - frac;
                let x = 2.0 * cutoff * t;
                let sinc = if x.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
                let w = t / half as f64; // -1..1 over the window
                let blackman = if w.abs() >= 1.0 {
                    0.0
                } else {
                    0.42 + 0.5 * (std::f64::consts::PI * w).cos() + 0.08 * (2.0 * std::f64::consts::PI * w).cos()
                };
                let v = 2.0 * cutoff * sinc * blackman;
                *tap = v as f32;
                sum += v;
            }
            if sum.abs() > 1e-9 {
                for tap in row.iter_mut() {
                    *tap = (*tap as f64 / sum) as f32; // unity gain at DC for every phase
                }
            }
        }
        Resampler { step, half, table, buf: vec![0.0; half], pos: half as f64, same: input_rate == output_rate }
    }

    /// The output for `input`; `last` flushes what the filter still holds.
    pub fn process(&mut self, input: &[f32], last: bool) -> Vec<f32> {
        if self.same {
            return input.to_vec();
        }
        self.buf.extend_from_slice(input);
        let end = self.buf.len(); // the real input ends here
        if last {
            self.buf.extend(std::iter::repeat_n(0.0, self.half));
        }
        let taps = 2 * self.half;
        let mut out = Vec::with_capacity((input.len() as f64 / self.step) as usize + 2);
        loop {
            let center = self.pos.floor() as usize;
            if center + self.half >= self.buf.len() || (last && center >= end) {
                break;
            }
            let frac = self.pos - center as f64;
            let phase = ((frac * PHASES as f64) as usize).min(PHASES - 1);
            let row = &self.table[phase * taps..(phase + 1) * taps];
            let first = center + 1 - self.half;
            let window = &self.buf[first..first + taps];
            let sample: f32 = window.iter().zip(row).map(|(x, w)| x * w).sum();
            out.push(sample);
            self.pos += self.step;
        }
        let drop = (self.pos.floor() as usize).saturating_sub(self.half).min(self.buf.len());
        self.buf.drain(..drop);
        self.pos -= drop as f64;
        if last {
            self.buf = vec![0.0; self.half];
            self.pos = self.half as f64;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::Resampler;

    fn tone(rate: u32, hz: f64, seconds: f64) -> Vec<f32> {
        (0..(rate as f64 * seconds) as usize).map(|i| (2.0 * std::f64::consts::PI * hz * i as f64 / rate as f64).sin() as f32 * 0.5).collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    #[test]
    fn lengths_follow_the_ratio_in_any_chunks() {
        for (from, to) in [(48000, 16000), (44100, 16000), (8000, 16000), (16000, 16000)] {
            let input = tone(from, 440.0, 2.0);
            let mut r = Resampler::new(from, to);
            let mut out = Vec::new();
            for chunk in input.chunks(731) {
                out.extend(r.process(chunk, false));
            }
            out.extend(r.process(&[], true));
            let want = (input.len() as f64 * to as f64 / from as f64) as i64;
            assert!((out.len() as i64 - want).abs() <= 2, "{from}->{to}: {} vs {want}", out.len());
        }
    }

    #[test]
    fn speech_band_passes_and_what_cannot_be_kept_is_cut() {
        let mut r = Resampler::new(48000, 16000);
        let kept = r.process(&tone(48000, 1000.0, 1.0), true);
        assert!((rms(&kept[200..kept.len() - 200]) - 0.3535).abs() < 0.01);
        let mut r = Resampler::new(48000, 16000);
        let cut = r.process(&tone(48000, 12000.0, 1.0), true);
        assert!(rms(&cut[200..cut.len() - 200]) < 0.01);
    }
}
