//! Finds songs in the music folder, reads their tags and prepares artwork.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, UNIX_EPOCH};

use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag};
use notify::Watcher;
use serde::{Deserialize, Serialize};

use crate::decode::is_audio;

/// Bump when Track gains fields or tag reading changes, to force a re-read.
const CACHE_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    /// Groups songs into albums. A song without an album is its own single.
    pub album_id: String,
    pub track: u32,
    pub disc: u32,
    pub year: String,
    pub genre: String,
    pub duration: f64,
    pub format: String,
    pub lossless: bool,
    pub explicit: bool,
    pub has_lyrics: bool,
    /// Artwork key, empty when there is none.
    pub art: String,
    /// Average artwork colour, "r,g,b".
    pub tint: String,
    pub added: u64,
    /// Fetched ahead of time by the DJ: playable, but not part of the library.
    #[serde(default)]
    pub stash: bool,
    /// The linked service it streams from, if it is not a file.
    #[serde(default)]
    pub from: String,
    /// Artwork on the web, for streamed songs.
    #[serde(default)]
    pub art_url: String,
    /// Streamed, but not saved in the account's library.
    #[serde(default)]
    pub loose: bool,
    mtime: u64,
    size: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    version: u32,
    tracks: Vec<Track>,
}

/// FNV-1a: ids must stay the same between runs, which std's hasher won't promise.
pub fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3))
}

fn hash(bytes: &[u8]) -> String {
    format!("{:016x}", fnv(bytes))
}

/// A song's id comes from where it sits in the music folder.
pub fn album_id(artist: &str, album: &str) -> String {
    hash(format!("{}\0{}", artist.to_lowercase(), album.to_lowercase()).as_bytes())
}

pub fn track_id(root: &Path, path: &Path) -> String {
    hash(path.strip_prefix(root).unwrap_or(path).as_os_str().as_encoded_bytes())
}

pub struct Library {
    pub root: PathBuf,
    pub art_dir: PathBuf,
    /// Songs fetched ahead of time wait here until kept or cleaned up.
    pub stash: PathBuf,
    cache_file: PathBuf,
    /// Artwork being made right now, so songs of one album do not each unpack it.
    making: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl Library {
    pub fn new(root: PathBuf, stash: PathBuf, cache_dir: &Path) -> Self {
        let art_dir = cache_dir.join("art");
        let _ = std::fs::create_dir_all(&art_dir);
        Self { root, art_dir, stash, cache_file: cache_dir.join("library.json"), making: Default::default() }
    }

    /// Bring the library up to date. Only new or changed files are opened.
    pub fn scan(&self) -> Vec<Track> {
        let cache: Cache = crate::store::load(&self.cache_file);
        let fresh = cache.version == CACHE_VERSION;
        let known: HashMap<PathBuf, Track> =
            cache.tracks.into_iter().filter(|_| fresh).map(|t| (t.path.clone(), t)).collect();
        // Only the top of the stash: half-arrived songs sit in a folder inside it.
        let files: Vec<PathBuf> = walkdir::WalkDir::new(&self.root)
            .follow_links(true)
            .into_iter()
            .chain(walkdir::WalkDir::new(&self.stash).max_depth(1))
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file() && is_audio(e.path()))
            .map(|e| e.into_path())
            .collect();

        let next = AtomicUsize::new(0);
        let found = Mutex::new(Vec::with_capacity(files.len()));
        let reread = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..files.len().min(6) {
                s.spawn(|| {
                    while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let Ok(meta) = path.metadata() else { continue };
                        let mtime = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map_or(0, |d| d.as_secs());
                        let track = match known.get(path) {
                            Some(t) if t.mtime == mtime && t.size == meta.len() && self.has_art(&t.art) => t.clone(),
                            _ => {
                                reread.fetch_add(1, Ordering::Relaxed);
                                let mut t = self.read(path);
                                (t.mtime, t.size) = (mtime, meta.len());
                                t.added = known.get(path).map_or(mtime, |k| k.added);
                                t
                            }
                        };
                        // No length means nothing in it could be read as audio.
                        if track.duration > 0.0 {
                            found.lock().unwrap().push(track);
                        }
                    }
                });
            }
        });
        let mut tracks = found.into_inner().unwrap();
        tracks.sort_by(|a, b| {
            let key = |t: &Track| (t.album_artist.to_lowercase(), t.album_id.clone(), t.disc, t.track);
            key(a).cmp(&key(b)).then_with(|| a.path.cmp(&b.path))
        });
        if reread.into_inner() > 0 || tracks.len() != known.len() {
            crate::store::save(&self.cache_file, &Cache { version: CACHE_VERSION, tracks: tracks.clone() });
        }
        tracks
    }

    fn has_art(&self, key: &str) -> bool {
        key.is_empty() || self.art_dir.join(format!("{key}-s.jpg")).exists()
    }

    fn read(&self, path: &Path) -> Track {
        // Named from inside its folder, so a song keeps its id when it moves from
        // the stash to the library.
        let stash = path.starts_with(&self.stash);
        let id = track_id(if stash { &self.stash } else { &self.root }, path);
        let mut t = Track { id, path: path.into(), stash, ..Default::default() };
        let ext = path.extension().unwrap_or_default().to_string_lossy().to_uppercase();
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let mut picture = None;

        if let Ok(file) = lofty::read_from_path(path) {
            let p = file.properties();
            t.duration = p.duration().as_secs_f64();
            t.lossless = p.bit_depth().is_some() && !matches!(ext.as_str(), "MP3" | "OPUS" | "OGG" | "AAC");
            let khz = p.sample_rate().unwrap_or(0) as f64 / 1000.0;
            t.format = match (t.lossless, p.bit_depth(), p.audio_bitrate()) {
                (true, Some(bits), _) => format!("{ext} · {bits}-bit/{khz} kHz"),
                (_, _, Some(kbps)) if kbps > 0 => format!("{ext} · {kbps} kbps"),
                _ => ext.clone(),
            };
            // A file can carry several tag blocks; take each field from the first that has it.
            let mut tags: Vec<&Tag> = file.primary_tag().into_iter().collect();
            tags.extend(file.tags().iter());
            let get = |keys: &[ItemKey]| -> String {
                keys.iter()
                    .flat_map(|k| tags.iter().filter_map(|t| t.get_string(*k)))
                    .map(|s| s.trim())
                    .find(|s| !s.is_empty())
                    .unwrap_or_default()
                    .to_string()
            };
            let number = |s: String| s.split('/').next().and_then(|n| n.trim().parse().ok()).unwrap_or(0);
            t.title = get(&[ItemKey::TrackTitle]);
            t.artist = get(&[ItemKey::TrackArtist]);
            t.album = get(&[ItemKey::AlbumTitle]);
            t.album_artist = get(&[ItemKey::AlbumArtist]);
            t.track = number(get(&[ItemKey::TrackNumber]));
            t.disc = number(get(&[ItemKey::DiscNumber]));
            let date = get(&[ItemKey::RecordingDate, ItemKey::Year, ItemKey::ReleaseDate, ItemKey::OriginalReleaseDate]);
            t.year = date.get(..4).filter(|y| y.bytes().all(|b| b.is_ascii_digit())).unwrap_or_default().into();
            t.genre = get(&[ItemKey::Genre]).split([';', '/', ',', '\0']).next().unwrap_or_default().trim().into();
            t.explicit = get(&[ItemKey::ParentalAdvisory]) == "1";
            t.has_lyrics = !get(&[ItemKey::Lyrics, ItemKey::UnsyncLyrics]).is_empty();
            picture = tags.iter().flat_map(|t| t.pictures()).next().map(|p| p.data().to_vec());
        }
        if t.duration <= 0.0 {
            t.duration = ffprobe_duration(path);
            if t.format.is_empty() {
                t.format = ext;
            }
        }

        let guess = guess_from_name(&stem);
        t.explicit |= guess.explicit;
        for (field, value) in [(&mut t.title, guess.title), (&mut t.artist, guess.artist), (&mut t.album, guess.album)] {
            if field.is_empty() {
                *field = value;
            }
        }
        if t.track == 0 {
            t.track = guess.track;
        }
        if t.artist.is_empty() {
            t.artist = if t.album_artist.is_empty() { "Unknown Artist".into() } else { t.album_artist.clone() };
        }
        if t.album_artist.is_empty() {
            t.album_artist = t.artist.clone();
        }
        t.has_lyrics |= path.with_extension("lrc").exists();
        t.album_id = if t.album.is_empty() {
            t.id.clone()
        } else {
            album_id(&t.album_artist, &t.album)
        };

        // Loose covers only count inside an album's own folder: in the shared
        // top folder a cover.jpg belongs to just one of many albums.
        let dir = path.parent().filter(|d| *d != self.root);
        let picture = picture.or_else(|| {
            let dir = dir?;
            ["cover", "folder", "front", "Cover", "Folder"]
                .iter()
                .flat_map(|n| ["jpg", "jpeg", "png", "webp"].map(|e| dir.join(format!("{n}.{e}"))))
                .find_map(|p| std::fs::read(p).ok())
        });
        if let Some((key, tint)) = picture.and_then(|p| self.save_art(&p)) {
            (t.art, t.tint) = (key, tint);
        }
        t
    }

    /// Store artwork in three sizes: large, small, and a blurred one for backdrops.
    fn save_art(&self, data: &[u8]) -> Option<(String, String)> {
        let key = hash(data);
        let turn = self.making.lock().unwrap().entry(key.clone()).or_default().clone();
        let made = {
            let _turn = turn.lock().unwrap();
            self.make_art(&key, data)
        };
        self.making.lock().unwrap().remove(&key);
        made.map(|tint| (key, tint))
    }

    fn make_art(&self, key: &str, data: &[u8]) -> Option<String> {
        let file = |suffix: &str| self.art_dir.join(format!("{key}-{suffix}"));
        if let (Ok(tint), true) = (std::fs::read_to_string(file("tint")), self.has_art(key)) {
            return Some(tint);
        }
        let fit = |img: image::DynamicImage, size: u32| {
            if img.width().max(img.height()) > size { img.resize(size, size, image::imageops::FilterType::Lanczos3) } else { img }
        };
        // The original can be huge; everything after this works from the large size.
        let img = fit(image::DynamicImage::ImageRgb8(image::load_from_memory(data).ok()?.into_rgb8()), 1200);
        let write = |img: &image::DynamicImage, suffix: &str| {
            let mut bytes = vec![];
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90);
            img.write_with_encoder(enc).ok()?;
            // Songs of one album are read in parallel; never expose half a file.
            let tmp = file(&format!("{suffix}.{:?}", std::thread::current().id()));
            std::fs::write(&tmp, bytes).ok()?;
            std::fs::rename(tmp, file(suffix)).ok()
        };
        write(&img, "l.jpg")?;
        write(&backdrop(&img), "b.jpg")?;
        let px = img.resize_exact(1, 1, image::imageops::FilterType::Triangle).to_rgb8();
        let [r, g, b] = px.get_pixel(0, 0).0;
        let tint = format!("{r},{g},{b}");
        std::fs::write(file("tint"), &tint).ok()?;
        write(&fit(img, 400), "s.jpg")?;
        Some(tint)
    }

    /// Call `on_change` after files in the music folder settle down.
    pub fn watch(&self, on_change: impl Fn() + Send + 'static) {
        let root = self.root.clone();
        std::thread::spawn(move || {
            loop {
                // The folder may not exist yet, or be deleted and made again.
                while !root.is_dir() {
                    std::thread::sleep(Duration::from_secs(3));
                }
                let (tx, rx) = mpsc::channel();
                let handler = move |e: notify::Result<notify::Event>| {
                    if e.is_ok_and(|e| !e.kind.is_access()) {
                        let _ = tx.send(());
                    }
                };
                let Ok(mut watcher) = notify::recommended_watcher(handler) else { return };
                if watcher.watch(&root, notify::RecursiveMode::Recursive).is_err() {
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
                on_change();
                while root.is_dir() {
                    if rx.recv_timeout(Duration::from_secs(5)).is_ok() {
                        // Wait for a quiet moment, but not forever during a long batch.
                        let start = std::time::Instant::now();
                        while start.elapsed() < Duration::from_secs(5)
                            && rx.recv_timeout(Duration::from_millis(700)).is_ok()
                        {}
                        on_change();
                    }
                }
                on_change();
            }
        });
    }
}

/// A soft, saturated wash of the artwork. Blurring here once means the
/// interface never has to blur a window-sized layer while it moves.
fn backdrop(img: &image::DynamicImage) -> image::DynamicImage {
    let mut soft = img.resize_exact(160, 160, image::imageops::FilterType::Triangle).blur(9.0).to_rgb8();
    for px in soft.pixels_mut() {
        let grey = px.0.iter().map(|c| *c as f32).sum::<f32>() / 3.0;
        px.0 = px.0.map(|c| (grey + (c as f32 - grey) * 1.6).clamp(0.0, 255.0) as u8);
    }
    soft.into()
}

pub fn lyrics(path: &Path) -> Option<String> {
    if let Ok(text) = std::fs::read_to_string(path.with_extension("lrc")) {
        return Some(text);
    }
    let file = lofty::read_from_path(path).ok()?;
    let found = file
        .tags()
        .iter()
        .flat_map(|t| [ItemKey::Lyrics, ItemKey::UnsyncLyrics].map(|k| t.get_string(k)))
        .flatten()
        .find(|s| !s.trim().is_empty())
        .map(str::to_string);
    found
}

fn ffprobe_duration(path: &Path) -> f64 {
    let mut input = std::ffi::OsString::from("file:");
    input.push(path);
    Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "a:0", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(input)
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(0.0)
}

#[derive(Debug, Default, PartialEq)]
pub struct Guess {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track: u32,
    pub explicit: bool,
}

/// Untagged files: make sense of "01. Artist - Title", "Artist - Album - 03 - Title"…
pub fn guess_from_name(stem: &str) -> Guess {
    let mut g = Guess::default();
    let mut name = stem.replace('_', " ");
    for mark in ["(Explicit)", "[Explicit]", "(explicit)"] {
        if name.contains(mark) {
            g.explicit = true;
            name = name.replace(mark, "");
        }
    }
    let mut rest = name.trim();
    // Leading track number: one to three digits followed by a separator.
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let after = &rest[digits..];
    if (1..=3).contains(&digits) && after.starts_with(['.', ' ', '-', ')']) {
        let tail = after.trim_start_matches(['.', ' ', '-', ')']);
        if !tail.is_empty() {
            g.track = rest[..digits].parse().unwrap_or(0);
            rest = tail;
        }
    }
    let mut parts: Vec<&str> = rest.split(" - ").map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.len() > 2
        && let Some(i) = parts.iter().rposition(|p| p.len() <= 3 && p.parse::<u32>().is_ok())
        && i > 0
        && i + 1 < parts.len()
    {
        g.track = parts.remove(i).parse().unwrap_or(0);
    }
    match parts.as_slice() {
        [artist, album, title @ ..] if !title.is_empty() => {
            (g.artist, g.album, g.title) = (artist.to_string(), album.to_string(), title.join(" - "));
        }
        [artist, title] => (g.artist, g.title) = (artist.to_string(), title.to_string()),
        _ => g.title = rest.to_string(),
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_without_tags() {
        let g = |s| {
            let g = guess_from_name(s);
            (g.track, g.artist, g.album, g.title, g.explicit)
        };
        let s = String::from;
        assert_eq!(g("01. 2hollis - all 2s (Explicit)"), (1, s("2hollis"), s(""), s("all 2s"), true));
        assert_eq!(g("2hollis - star - 03 - cope"), (3, s("2hollis"), s("star"), s("cope"), false));
        assert_eq!(g("04 Experimental Skin"), (4, s(""), s(""), s("Experimental Skin"), false));
        assert_eq!(g("Playboi Carti - Rockstar Shit v2"), (0, s("Playboi Carti"), s(""), s("Rockstar Shit v2"), false));
        assert_eq!(g("1999"), (0, s(""), s(""), s("1999"), false));
        assert_eq!(g("7 rings"), (7, s(""), s(""), s("rings"), false));
    }
}
