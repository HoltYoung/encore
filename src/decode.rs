//! Turns any audio file into interleaved stereo f32. Symphonia (pure Rust) does
//! the work; whatever it cannot open (Opus, WMA, WavPack, DSD…) goes to ffmpeg.

use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;

pub const EXTENSIONS: &[&str] = &[
    "flac", "mp3", "m4a", "m4b", "mp4", "aac", "alac", "ogg", "oga", "opus", "wav", "aif", "aiff",
    "aifc", "caf", "wma", "ape", "wv", "tta", "mpc", "dsf", "dff", "mka", "webm", "mp2", "ac3", "tak",
];

pub fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

pub enum Source {
    Native(Box<Native>),
    Ffmpeg(Ffmpeg),
}

impl Source {
    /// Open `path` positioned at `start` seconds.
    pub fn open(path: &Path, start: f64, out_rate: u32) -> Result<Self, String> {
        match Native::open(path, start) {
            Ok(n) => Ok(Self::Native(Box::new(n))),
            Err(native) => Ffmpeg::open(path, start, out_rate)
                .map(Self::Ffmpeg)
                .map_err(|ff| format!("{native}; ffmpeg: {ff}")),
        }
    }

    pub fn rate(&self) -> u32 {
        match self {
            Self::Native(n) => n.rate,
            Self::Ffmpeg(f) => f.rate,
        }
    }

    /// Fill `out` with the next stretch of audio. `false` means the track is over.
    pub fn read(&mut self, out: &mut Vec<f32>) -> bool {
        out.clear();
        match self {
            Self::Native(n) => n.read(out),
            Self::Ffmpeg(f) => f.read(out),
        }
    }
}

pub struct Native {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    rate: u32,
    /// Frames still to drop to land exactly on the seek point.
    skip: usize,
    /// Frames left before the encoder's end padding starts.
    left: u64,
    raw: Vec<f32>,
    /// First decoded block, read while opening to prove the file decodes.
    first: Option<Vec<f32>>,
}

impl Native {
    fn open(path: &Path, start: f64) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let edit = mp4::edit(&mut file);
        file.rewind().map_err(|e| e.to_string())?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let mut format = symphonia::default::get_probe()
            .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
            .map_err(|e| e.to_string())?;
        let track = format.default_track(TrackType::Audio).ok_or("no audio track")?;
        let track_id = track.id;
        let time_base = track.time_base;
        let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("unknown codec")?;
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| e.to_string())?;

        let delay = edit.as_ref().map_or(0.0, |e| e.start);
        let mut behind = delay;
        if start > 0.0 {
            let time = Time::try_from_secs_f64(start + delay).ok_or("bad seek time")?;
            let to = format
                .seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(track_id) })
                .map_err(|e| e.to_string())?;
            decoder.reset();
            behind = 0.0;
            if let Some(tb) = time_base {
                let secs = |ts| tb.calc_time_saturating(ts).as_secs_f64();
                behind = (secs(to.required_ts) - secs(to.actual_ts)).max(0.0);
            }
        }

        let mut me = Self { format, decoder, track_id, rate: 0, skip: 0, left: u64::MAX, raw: vec![], first: None };
        let mut first = vec![];
        if !me.decode(&mut first) {
            return Err("nothing decodable".into());
        }
        me.skip = (behind * me.rate as f64).round() as usize;
        if let Some(e) = edit {
            me.left = ((e.length - start).max(0.0) * me.rate as f64).round() as u64;
        }
        me.first = Some(first);
        Ok(me)
    }

    fn read(&mut self, out: &mut Vec<f32>) -> bool {
        loop {
            if self.left == 0 {
                return false;
            }
            match self.first.take() {
                Some(f) => *out = f,
                None => {
                    if !self.decode(out) {
                        return false;
                    }
                }
            }
            let drop = self.skip.min(out.len() / 2);
            self.skip -= drop;
            out.drain(..drop * 2);
            out.truncate((self.left as usize).saturating_mul(2).min(out.len()));
            self.left -= out.len() as u64 / 2;
            if !out.is_empty() {
                return true;
            }
        }
    }

    fn decode(&mut self, out: &mut Vec<f32>) -> bool {
        let mut errors = 0;
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                _ => return false,
            };
            if packet.track_id != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(audio) => {
                    if audio.frames() == 0 {
                        continue;
                    }
                    self.rate = audio.spec().rate();
                    let channels = audio.samples_interleaved() / audio.frames();
                    audio.copy_to_vec_interleaved(&mut self.raw);
                    out.clear();
                    to_stereo(&self.raw, channels, out);
                    return true;
                }
                // A damaged packet is a skip, not the end of the song.
                Err(SymError::DecodeError(_) | SymError::IoError(_)) if errors < 200 => errors += 1,
                Err(_) => return false,
            }
        }
    }
}

/// AAC encoders pad both ends of a song with silence and note the real extent
/// in the MP4 "edit list". Symphonia skips over that note, which would leave
/// an audible gap between album tracks, so we read it ourselves.
mod mp4 {
    use std::io::{Read, Seek, SeekFrom};

    pub struct Edit {
        /// Seconds of padding before the music.
        pub start: f64,
        /// Seconds of music.
        pub length: f64,
    }

    /// Boxes directly inside `data`, as (type, contents).
    fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
        std::iter::from_fn(move || {
            let size = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
            let kind = data.get(4..8)?;
            let body = data.get(8..size)?;
            data = &data[size..];
            Some((kind, body))
        })
    }

    fn find<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
        path.iter().try_fold(data, |d, name| boxes(d).find(|(k, _)| k == name).map(|(_, b)| b))
    }

    /// Big-endian number at `at`, 4 or 8 bytes wide.
    fn number(d: &[u8], at: usize, wide: bool) -> Option<u64> {
        let bytes = d.get(at..at + if wide { 8 } else { 4 })?;
        Some(bytes.iter().fold(0, |n, b| n << 8 | *b as u64))
    }

    fn timescale(header: &[u8]) -> Option<f64> {
        let wide = *header.first()? == 1;
        number(header, if wide { 20 } else { 12 }, false).filter(|t| *t > 0).map(|t| t as f64)
    }

    pub fn edit(file: &mut (impl Read + Seek)) -> Option<Edit> {
        let moov = load_moov(file)?;
        let trak = boxes(&moov)
            .filter(|(k, _)| k == b"trak")
            .map(|(_, t)| t)
            .find(|t| find(t, &[b"mdia", b"hdlr"]).and_then(|h| h.get(8..12)) == Some(b"soun"))?;
        let elst = find(trak, &[b"edts", b"elst"])?;
        // More than one entry means real editing, which is not our business.
        if number(elst, 4, false)? != 1 {
            return None;
        }
        let wide = elst[0] == 1;
        let length = number(elst, 8, wide)?;
        let start = number(elst, if wide { 16 } else { 12 }, wide)?;
        let empty = if wide { u64::MAX } else { u32::MAX as u64 };
        if start == empty || length == 0 {
            return None;
        }
        Some(Edit {
            start: start as f64 / timescale(find(trak, &[b"mdia", b"mdhd"])?)?,
            length: length as f64 / timescale(find(&moov, &[b"mvhd"])?)?,
        })
    }

    fn load_moov(file: &mut (impl Read + Seek)) -> Option<Vec<u8>> {
        let mut at = 0;
        loop {
            let mut head = [0u8; 16];
            file.seek(SeekFrom::Start(at)).ok()?;
            file.read_exact(&mut head).ok()?;
            if at == 0 && &head[4..8] != b"ftyp" {
                return None;
            }
            let (size, skip) = match number(&head, 0, false)? {
                1 => (number(&head, 8, true)?, 16),
                n => (n, 8),
            };
            if size < skip {
                return None;
            }
            if &head[4..8] == b"moov" {
                // Artwork lives in here too, but nothing sane reaches 64 MB.
                let mut body = Vec::new();
                file.seek(SeekFrom::Start(at + skip)).ok()?;
                file.take((size - skip).min(64 << 20)).read_to_end(&mut body).ok()?;
                return Some(body);
            }
            at = at.checked_add(size)?;
        }
    }
}

fn to_stereo(raw: &[f32], channels: usize, out: &mut Vec<f32>) {
    match channels {
        0 => {}
        1 => out.extend(raw.iter().flat_map(|&s| [s, s])),
        2 => out.extend_from_slice(raw),
        _ => {
            for f in raw.chunks_exact(channels) {
                // Usual order: front L/R, centre, LFE, then surrounds.
                let centre = f[2] * 0.707;
                let (mut l, mut r) = (f[0] + centre, f[1] + centre);
                for (i, s) in f.iter().enumerate().skip(4) {
                    if i % 2 == 0 { l += s * 0.707 } else { r += s * 0.707 }
                }
                out.push(l * 0.5);
                out.push(r * 0.5);
            }
        }
    }
}

pub struct Ffmpeg {
    child: Child,
    stdout: ChildStdout,
    rate: u32,
    first: Option<Vec<f32>>,
}

impl Ffmpeg {
    pub fn open(path: &Path, start: f64, rate: u32) -> Result<Self, String> {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-nostdin", "-v", "error"]);
        if start > 0.0 {
            cmd.args(["-ss", &format!("{start:.3}")]);
        }
        // `file:` keeps names containing colons from being read as a protocol.
        let mut input = std::ffi::OsString::from("file:");
        input.push(path);
        let mut child = cmd
            .arg("-i")
            .arg(input)
            .args(["-map", "0:a:0", "-f", "f32le", "-ac", "2", "-ar", &rate.to_string(), "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let stdout = child.stdout.take().ok_or("no output")?;
        let mut me = Self { child, stdout, rate, first: None };
        let mut first = vec![];
        if !me.read(&mut first) {
            return Err("cannot decode this file".into());
        }
        me.first = Some(first);
        Ok(me)
    }

    fn read(&mut self, out: &mut Vec<f32>) -> bool {
        if let Some(f) = self.first.take() {
            *out = f;
            return true;
        }
        let mut bytes = [0u8; 4096 * 8];
        let mut n = 0;
        while n < bytes.len() {
            match self.stdout.read(&mut bytes[n..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
        }
        out.extend(bytes[..n / 8 * 8].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        !out.is_empty()
    }
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(mut s: Source) -> (Vec<f32>, u32) {
        let (mut out, mut buf) = (vec![], vec![]);
        let rate = s.rate();
        while s.read(&mut buf) {
            out.extend_from_slice(&buf);
        }
        (out, rate)
    }

    /// Decode every song in $ENCORE_TEST_LIBRARY and compare it with ffmpeg:
    /// same length, same samples, and a seek must land on the same audio.
    #[test]
    fn library_matches_ffmpeg() {
        let Ok(dir) = std::env::var("ENCORE_TEST_LIBRARY") else { return };
        let files: Vec<_> = walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .map(|e| e.into_path())
            .filter(|p| is_audio(p))
            .collect();
        assert!(!files.is_empty());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let bad = std::sync::Mutex::new(vec![]);
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    while let Some(p) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        if let Err(e) = compare(p) {
                            bad.lock().unwrap().push(format!("{}: {e}", p.display()));
                        }
                    }
                });
            }
        });
        let bad = bad.into_inner().unwrap();
        assert!(bad.is_empty(), "{} of {}:\n{}", bad.len(), files.len(), bad.join("\n"));
    }

    fn rms_diff(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len()).max(1);
        (a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum::<f32>() / n as f32).sqrt()
    }

    fn compare(p: &Path) -> Result<(), String> {
        let native = Native::open(p, 0.0).map_err(|e| format!("needs ffmpeg ({e})"))?;
        let (ours, rate) = all(Source::Native(Box::new(native)));
        let (theirs, _) = all(Source::Ffmpeg(Ffmpeg::open(p, 0.0, rate)?));
        let (a, b) = (ours.len() / 2, theirs.len() / 2);
        let d = rms_diff(&ours, &theirs);
        let mid = (a / 2) as f64 / rate as f64;
        let mut s = Source::open(p, mid, rate)?;
        let mut buf = vec![];
        let mut got = vec![];
        while got.len() < rate as usize && s.read(&mut buf) {
            got.extend_from_slice(&buf);
        }
        // Two samples of rounding is inaudible. The first AAC packet after a
        // seek has nothing to overlap with, so leave it out.
        let from = (mid * rate as f64).round() as usize;
        let seek = (from - 2..=from + 2)
            .map(|f| rms_diff(&got[8192..], &ours[f * 2 + 8192..]))
            .fold(f32::MAX, f32::min);
        if (a as i64 - b as i64).abs() > 64 || d > 0.01 || seek > 0.01 {
            return Err(format!("frames {a} vs {b}, difference {d:.4}, after seek {seek:.4}"));
        }
        Ok(())
    }
}
