//! What a song sounds like, in a handful of numbers: how loud and busy it is, its
//! tempo, how dark or bright, how much bass, and its tone colour. Enough to put
//! songs that go together next to each other. Runs entirely on this computer.

use std::collections::HashMap;
use std::f32::consts::PI;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::decode::Source;

const N: usize = 2048;
const BANDS: usize = 14;
/// Listen to this many seconds from the middle of the song.
const WINDOW: f64 = 45.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sound {
    /// Average level in dB.
    pub loud: f32,
    /// How much changes from moment to moment.
    pub busy: f32,
    pub tempo: f32,
    /// Centre of the spectrum, in octaves.
    pub bright: f32,
    /// Share of energy below 150 Hz.
    pub bass: f32,
    /// Tone colour: the shape of the spectrum, whatever the volume.
    pub tone: Vec<f32>,
}

/// In-place radix-2 FFT.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let (s, c) = (-2.0 * PI / len as f32).sin_cos();
        for start in (0..n).step_by(len) {
            let (mut wr, mut wi) = (1.0f32, 0.0f32);
            for k in start..start + len / 2 {
                let m = k + len / 2;
                let (xr, xi) = (re[m] * wr - im[m] * wi, re[m] * wi + im[m] * wr);
                (re[m], im[m]) = (re[k] - xr, im[k] - xi);
                (re[k], im[k]) = (re[k] + xr, im[k] + xi);
                (wr, wi) = (wr * c - wi * s, wr * s + wi * c);
            }
        }
        len <<= 1;
    }
}

pub fn listen(path: &Path, length: f64) -> Option<Sound> {
    let start = ((length - WINDOW) / 2.0).max(0.0);
    let mut source = Source::open(path, start, 44_100).ok()?;
    let rate = source.rate() as f32;
    let want = (WINDOW * rate as f64) as usize;
    let (mut mono, mut buf) = (Vec::with_capacity(want), vec![]);
    while mono.len() < want && source.read(&mut buf) {
        mono.extend(buf.chunks_exact(2).map(|f| (f[0] + f[1]) * 0.5));
    }
    analyse(&mono, rate)
}

fn analyse(mono: &[f32], rate: f32) -> Option<Sound> {
    let hop = N / 4;
    if mono.len() < N * 8 {
        return None;
    }
    let window: Vec<f32> = (0..N).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / N as f32).cos()).collect();
    // Bands spaced evenly by ear, 40 Hz to 14 kHz.
    let edge = |b: usize| 40.0 * (14_000.0f32 / 40.0).powf(b as f32 / BANDS as f32);
    let band_of: Vec<Option<usize>> =
        (0..N / 2).map(|i| (0..BANDS).find(|b| (edge(*b)..edge(b + 1)).contains(&(i as f32 * rate / N as f32)))).collect();

    let mut sums = [0f64; BANDS];
    let (mut centre, mut weight, mut low, mut all) = (0f64, 0f64, 0f64, 0f64);
    let mut onsets = vec![];
    let mut last: Option<[f32; BANDS]> = None;
    let mut frames = 0;
    let (mut re, mut im) = (vec![0f32; N], vec![0f32; N]);
    for frame in mono.windows(N).step_by(hop) {
        for i in 0..N {
            re[i] = frame[i] * window[i];
            im[i] = 0.0;
        }
        fft(&mut re, &mut im);
        let mut bands = [0f32; BANDS];
        for i in 1..N / 2 {
            let p = re[i] * re[i] + im[i] * im[i];
            let hz = i as f32 * rate / N as f32;
            all += p as f64;
            if hz < 150.0 {
                low += p as f64;
            }
            if let Some(b) = band_of[i] {
                bands[b] += p;
            }
            // Square root, so one loud bass note does not decide everything.
            let a = p.sqrt() as f64;
            centre += a * (hz as f64).log2();
            weight += a;
        }
        let logs = bands.map(|b| (b + 1e-3).ln());
        for (s, l) in sums.iter_mut().zip(logs) {
            *s += l as f64;
        }
        onsets.push(last.map_or(0.0, |p| logs.iter().zip(p).map(|(a, b)| (a - b).max(0.0)).sum::<f32>() / BANDS as f32));
        last = Some(logs);
        frames += 1;
    }
    if all <= 0.0 || weight <= 0.0 {
        return None;
    }
    let rms = (mono.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / mono.len() as f64).sqrt();
    let means = sums.map(|s| (s / frames as f64) as f32);
    let middle = means.iter().sum::<f32>() / BANDS as f32;
    Some(Sound {
        loud: 20.0 * (rms.max(1e-6)).log10() as f32,
        busy: onsets.iter().sum::<f32>() / frames as f32,
        tempo: tempo(&onsets, rate / hop as f32),
        bright: (centre / weight) as f32,
        bass: (low / all) as f32,
        tone: means.iter().map(|m| m - middle).collect(),
    })
}

/// Beats per minute, from how the onsets line up with themselves.
fn tempo(onsets: &[f32], per_sec: f32) -> f32 {
    let mean = onsets.iter().sum::<f32>() / onsets.len() as f32;
    let x: Vec<f32> = onsets.iter().map(|o| o - mean).collect();
    let score = |lag: f32| {
        let (whole, part) = (lag as usize, lag.fract());
        let n = x.len().saturating_sub(whole + 1);
        (0..n).map(|i| x[i] * (x[i + whole] * (1.0 - part) + x[i + whole + 1] * part)).sum::<f32>() / n.max(1) as f32
    };
    let mut best = (f32::MIN, 120.0);
    for bpm in (60..=190).map(|b| b as f32) {
        let lag = per_sec * 60.0 / bpm;
        // Tempos people tap along to; settles half and double time.
        let taste = (-0.5 * ((bpm / 122.0).log2() / 0.7).powi(2)).exp();
        let s = (score(lag) + 0.5 * score(lag * 2.0)) * taste;
        if s > best.0 {
            best = (s, bpm);
        }
    }
    best.1
}

/// Compares songs relative to everything else around, since "loud" for one
/// collection is quiet for another.
pub struct Ear {
    middle: Vec<f32>,
    spread: Vec<f32>,
    /// Each quality's values in order, to say how a song ranks.
    ranked: [Vec<f32>; 5],
}

impl Sound {
    fn numbers(&self) -> Vec<f32> {
        // Double time feels like the same pulse, so tempo goes round in octaves.
        let turn = 2.0 * PI * self.tempo.max(1.0).log2();
        let mut v = vec![self.loud, self.busy, self.bright, self.bass, turn.sin(), turn.cos()];
        v.extend(&self.tone);
        v
    }
}

impl Ear {
    pub fn new<'a>(all: impl Iterator<Item = &'a Sound>) -> Self {
        let sounds: Vec<&Sound> = all.collect();
        let rows: Vec<Vec<f32>> = sounds.iter().map(|s| s.numbers()).collect();
        let n = rows.len().max(1) as f32;
        let width = 6 + BANDS;
        let middle: Vec<f32> = (0..width).map(|i| rows.iter().map(|r| r[i]).sum::<f32>() / n).collect();
        let spread = (0..width)
            .map(|i| (rows.iter().map(|r| (r[i] - middle[i]).powi(2)).sum::<f32>() / n).sqrt().max(0.05))
            .collect();
        let sorted = |f: fn(&Sound) -> f32| {
            let mut v: Vec<f32> = sounds.iter().map(|s| f(s)).collect();
            v.sort_by(f32::total_cmp);
            v
        };
        let ranked = [sorted(|s| s.loud), sorted(|s| s.busy), sorted(|s| s.tempo), sorted(|s| s.bright), sorted(|s| s.bass)];
        Self { middle, spread, ranked }
    }

    /// 1 for the same sound, falling towards 0.
    pub fn alike(&self, a: &Sound, b: &Sound) -> f64 {
        let (a, b) = (a.numbers(), b.numbers());
        let far: f32 = (0..a.len().min(b.len()))
            .map(|i| {
                // The tone bands describe one thing between them.
                let weight = if i < 4 { 1.0 } else if i < 6 { 0.4 } else { 3.0 / BANDS as f32 };
                weight * ((a[i] - b[i]) / self.spread[i]).clamp(-4.0, 4.0).powi(2)
            })
            .sum();
        debug_assert_eq!(self.middle.len(), 6 + BANDS);
        (-far as f64 / 14.0).exp()
    }

    /// How energetic and how bright a song is among all others, 0 to 1.
    pub fn feel(&self, s: &Sound) -> (f64, f64) {
        let rank = |i: usize, x: f32| {
            let v = &self.ranked[i];
            v.partition_point(|y| *y < x) as f64 / v.len().max(1) as f64
        };
        let energy = 0.35 * rank(0, s.loud) + 0.4 * rank(1, s.busy) + 0.25 * rank(2, s.tempo);
        (energy, 0.7 * rank(3, s.bright) + 0.3 * (1.0 - rank(4, s.bass)))
    }
}

/// Energy and brightness that words ask for, where they say anything about it.
pub fn mood(words: &str) -> (Option<f64>, Option<f64>) {
    const ENERGY: &[(&str, f64)] = &[
        ("aggressive", 0.95), ("angry", 0.95), ("rage", 1.0), ("hype", 0.95), ("hard", 0.9), ("gym", 0.95),
        ("workout", 0.95), ("party", 0.9), ("energetic", 0.9), ("fast", 0.9), ("loud", 0.9), ("run", 0.85),
        ("running", 0.85), ("dance", 0.8), ("upbeat", 0.8), ("happy", 0.7), ("drive", 0.6), ("driving", 0.6),
        ("night", 0.45), ("chill", 0.2), ("calm", 0.1), ("relax", 0.15), ("relaxing", 0.15), ("sad", 0.2), ("study", 0.2),
        ("focus", 0.3), ("sleep", 0.0), ("sleepy", 0.0), ("soft", 0.1), ("slow", 0.1), ("floaty", 0.25),
        ("dreamy", 0.25), ("rainy", 0.2), ("rain", 0.2), ("heartbreak", 0.2), ("crying", 0.15), ("summer", 0.7), ("mellow", 0.2), ("quiet", 0.05), ("cozy", 0.15),
    ];
    const BRIGHT: &[(&str, f64)] = &[
        ("dark", 0.1), ("night", 0.25), ("late", 0.3), ("moody", 0.2), ("bass", 0.1), ("heavy", 0.2), ("sad", 0.35),
        ("rainy", 0.3), ("rain", 0.3), ("heartbreak", 0.35), ("warm", 0.35), ("bright", 0.9), ("summer", 0.8), ("sunny", 0.9), ("happy", 0.8),
        ("sparkly", 0.95), ("glittery", 0.95), ("morning", 0.7), ("floaty", 0.7),
    ];
    let words = crate::matching::fold(words);
    let average = |table: &[(&str, f64)]| {
        let hits: Vec<f64> = words.split(' ').filter_map(|w| table.iter().find(|(t, _)| *t == w)).map(|(_, v)| *v).collect();
        // The strongest wish wins over in-between ones: "late night drive but aggressive".
        hits.iter().copied().max_by(|a, b| (a - 0.5).abs().total_cmp(&(b - 0.5).abs()))
    };
    (average(ENERGY), average(BRIGHT))
}

pub type Sounds = HashMap<String, Sound>;

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 44_100.0;

    /// Drum hits at a tempo over a held note.
    fn beat(bpm: f32, hz: f32, level: f32) -> Vec<f32> {
        let gap = RATE * 60.0 / bpm;
        let mut seed = 1u32;
        (0..RATE as usize * 20)
            .map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = seed as f32 / u32::MAX as f32 * 2.0 - 1.0;
                let hit = (-(i as f32 % gap) / 1500.0).exp();
                level * (0.6 * hit * noise + 0.3 * (2.0 * PI * hz * i as f32 / RATE).sin())
            })
            .collect()
    }

    #[test]
    fn hears_the_tempo() {
        for bpm in [90.0, 120.0, 140.0, 160.0] {
            let t = analyse(&beat(bpm, 200.0, 0.5), RATE).unwrap().tempo;
            assert!((t - bpm).abs() <= 2.0, "{bpm} heard as {t}");
        }
    }

    #[test]
    fn tells_songs_apart() {
        let s = |b, h, l| analyse(&beat(b, h, l), RATE).unwrap();
        let (loud, near, dark) = (s(140.0, 2000.0, 0.9), s(142.0, 1900.0, 0.85), s(80.0, 70.0, 0.1));
        assert!(loud.loud > dark.loud + 10.0 && loud.bright > dark.bright && dark.bass > loud.bass);
        let all = [loud.clone(), near.clone(), dark.clone()];
        let ear = Ear::new(all.iter());
        assert!(ear.alike(&loud, &near) > ear.alike(&loud, &dark) * 2.0);
        assert!(ear.alike(&loud, &loud) > 0.999);
        assert!(ear.feel(&loud).0 > ear.feel(&dark).0);
        assert_eq!(analyse(&vec![0.0; 100_000], RATE), None);
    }

    #[test]
    fn reads_moods() {
        let (energy, bright) = mood("late night drive but AGGRESSIVE");
        assert!(energy.unwrap() > 0.9 && bright.unwrap() < 0.4);
        assert_eq!(mood("weezer"), (None, None));
    }
}
