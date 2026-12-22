//! Streaming stereo resampler: a polyphase Kaiser-windowed sinc running at the
//! exact rational ratio between the two rates, so it never drifts and can run
//! straight across a track change without a gap.

pub struct Resampler {
    pub in_rate: u32,
    up: usize,
    down: usize,
    taps: usize,
    table: Vec<f32>,
    buf: Vec<f32>,
    pos: usize,
    phase: usize,
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Zeroth-order modified Bessel function, for the Kaiser window.
fn bessel(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..50 {
        term *= (x / (2.0 * k as f64)).powi(2);
        sum += term;
        if term < 1e-12 * sum {
            break;
        }
    }
    sum
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let g = gcd(in_rate, out_rate);
        let (up, down) = ((out_rate / g) as usize, (in_rate / g) as usize);
        // Going down in rate, the filter has to cut lower and be longer.
        let ratio = (up as f64 / down as f64).min(1.0);
        let taps = (((64.0 / ratio) as usize) + 7) & !7;
        let cutoff = ratio * 0.955;
        let beta = 9.0;
        let half = taps as f64 / 2.0;
        let mut table = vec![0f32; up * taps];
        for p in 0..up {
            let row = &mut table[p * taps..(p + 1) * taps];
            let mut sum = 0.0;
            let mut vals = vec![0f64; taps];
            for (t, v) in vals.iter_mut().enumerate() {
                let x = t as f64 - (half - 1.0) - p as f64 / up as f64;
                let w = x / half;
                if w.abs() < 1.0 {
                    let px = std::f64::consts::PI * x * cutoff;
                    let sinc = if px.abs() < 1e-9 { 1.0 } else { px.sin() / px };
                    *v = sinc * bessel(beta * (1.0 - w * w).sqrt());
                }
                sum += *v;
            }
            for (r, v) in row.iter_mut().zip(vals) {
                *r = (v / sum) as f32;
            }
        }
        // Lead-in silence so the first output frame lines up with the first input frame.
        let buf = vec![0f32; (taps / 2 - 1) * 2];
        Self { in_rate, up, down, taps, table, buf, pos: 0, phase: 0 }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.up == self.down {
            out.extend_from_slice(input);
            return;
        }
        self.buf.extend_from_slice(input);
        let frames = self.buf.len() / 2;
        while self.pos + self.taps <= frames {
            let coeffs = &self.table[self.phase * self.taps..][..self.taps];
            let data = &self.buf[self.pos * 2..][..self.taps * 2];
            let mut acc = [0f32; 8];
            for (c, d) in coeffs.chunks_exact(4).zip(data.chunks_exact(8)) {
                for i in 0..4 {
                    acc[i * 2] += c[i] * d[i * 2];
                    acc[i * 2 + 1] += c[i] * d[i * 2 + 1];
                }
            }
            out.push(acc[0] + acc[2] + acc[4] + acc[6]);
            out.push(acc[1] + acc[3] + acc[5] + acc[7]);
            self.phase += self.down;
            self.pos += self.phase / self.up;
            self.phase %= self.up;
        }
        let used = self.pos.min(frames);
        self.buf.drain(..used * 2);
        self.pos -= used;
    }

    /// Push out the last half-filter of audio at the very end of playback.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if self.up != self.down {
            self.process(&vec![0f32; self.taps], out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, n: usize) -> Vec<f32> {
        (0..n)
            .flat_map(|i| {
                let s = (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin() as f32;
                [s, -s]
            })
            .collect()
    }

    fn check(from: u32, to: u32, hz: f64) {
        let input = tone(from, hz, from as usize);
        let mut r = Resampler::new(from, to);
        let mut out = vec![];
        // Uneven chunks, the way decoders deliver them.
        for c in input.chunks(2 * 1151) {
            r.process(c, &mut out);
        }
        r.finish(&mut out);
        let want = tone(to, hz, to as usize);
        let frames = out.len() / 2;
        assert!((frames as i64 - to as i64).abs() <= 2, "{from}->{to}: {frames} frames");
        let mid = to as usize / 4 * 2..to as usize / 4 * 6;
        let err = out[mid.clone()].iter().zip(&want[mid]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(err < 1e-3, "{from}->{to} at {hz} Hz: error {err}");
    }

    #[test]
    fn tones_survive_conversion() {
        check(44100, 48000, 997.0);
        check(44100, 48000, 15000.0);
        check(96000, 48000, 997.0);
        check(48000, 48000, 997.0);
        check(22050, 48000, 5000.0);
    }

    #[test]
    fn ultrasonics_do_not_alias() {
        let mut out = vec![];
        Resampler::new(96000, 48000).process(&tone(96000, 30000.0, 96000), &mut out);
        let peak = out[4000..out.len() - 4000].iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!(peak < 1e-3, "alias at {peak}");
    }
}
