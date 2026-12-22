//! Deciding which shared file is the song someone wants, and which copy is best.
//! File names on Soulseek follow no rules, so everything is compared loosely.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::library::guess_from_name;

/// One file someone is sharing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct File {
    pub user: String,
    /// Windows-style path, exactly as shared.
    pub path: String,
    pub size: u64,
    pub kbps: Option<u32>,
    pub secs: Option<u32>,
    pub hz: Option<u32>,
    pub bits: Option<u32>,
    pub free: bool,
    /// Bytes per second.
    pub speed: u64,
    pub queue: u32,
    /// Attributes as received, handed back when downloading.
    pub attrs: serde_json::Value,
}

/// The song someone wants, as the catalogue describes it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Want {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub secs: u32,
}

/// Lower case, no accents or punctuation, single spaces.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.nfkd().flat_map(char::to_lowercase) {
        match c {
            '\'' | '’' | '‘' | '`' | '.' => {}
            '$' => out.push('s'),
            '&' => out.push_str(" and "),
            c if c.is_alphanumeric() => out.push(c),
            c if unicode_normalization::char::is_combining_mark(c) => {}
            _ => out.push(' '),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn squash(s: &str) -> String {
    fold(s).replace(' ', "")
}

/// "Psychoboost (feat. Danny Brown)" is shared as plain "Psychoboost" just as often.
pub fn without_guests(title: &str) -> String {
    let lower = title.to_lowercase();
    // Lower-casing can change byte lengths outside ASCII; then leave the title be.
    if lower.len() != title.len() {
        return title.to_string();
    }
    for mark in ["(feat", "[feat", "(ft", "[ft", "(with ", "[with "] {
        if let Some(i) = lower.find(mark) {
            let close = if mark.starts_with('(') { ')' } else { ']' };
            let end = title[i..].find(close).map_or(title.len(), |e| i + e + 1);
            return format!("{} {}", title[..i].trim(), title[end..].trim()).trim().to_string();
        }
    }
    for mark in [" feat. ", " feat ", " ft. ", " ft "] {
        if let Some(i) = lower.find(mark) {
            return title[..i].trim().to_string();
        }
    }
    title.to_string()
}

/// Words that say which release a song is from, not that it is another song.
const SAME_SONG: &[&str] = &[
    "original", "remaster", "remastered", "version", "explicit", "deluxe", "mono", "stereo", "bonus", "from", "theme",
    "edit", "mastered", "anniversary",
];

/// "Say It Ain't So (Original Mix)" and "Dreams - 2004 Remaster" are shared under
/// their plain names. "Umbrella (Remix)" is another song and stays as it is.
pub fn plain_title(title: &str) -> String {
    let title = without_guests(title);
    let label = |part: &str| {
        let part = fold(part);
        let mut words = part.split(' ');
        part.split(' ').any(|w| SAME_SONG.contains(&w)) && !words.any(|w| OTHER_VERSIONS.contains(&w))
    };
    let mut out = title.clone();
    for (open, close) in [('(', ')'), ('[', ']')] {
        let mut from = 0;
        while let Some(a) = out[from..].find(open).map(|i| i + from) {
            let b = out[a..].find(close).map_or(out.len(), |i| a + i + 1);
            if label(&out[a..b]) {
                out.replace_range(a..b, "");
            } else {
                from = b;
            }
        }
    }
    if let Some(i) = out.rfind(" - ").filter(|i| label(&out[*i..])) {
        out.truncate(i);
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if squash(&out).is_empty() { title } else { out }
}

/// A different recording altogether, unless the wanted title says so too.
pub const OTHER_VERSIONS: &[&str] = &[
    "remix", "rmx", "karaoke", "instrumental", "instrumentals", "acapella", "acappella", "nightcore", "slowed",
    "sped", "reverb", "8d", "cover", "tribute", "snippet", "stem", "stems", "demo", "live", "bootleg", "mashup",
    "hardtekk", "ringtone", "reprise", "interview", "reaction", "chopped", "screwed", "teaser", "type",
];
/// Probably still fine, but not first choice.
const LESSER_VERSIONS: &[&str] = &["edit", "clean", "censored", "mix", "extended", "radio", "alternate", "version", "tagged"];

impl File {
    fn name(&self) -> &str {
        self.path.rsplit('\\').next().unwrap_or(&self.path)
    }
    pub fn stem(&self) -> &str {
        self.name().rsplit_once('.').map_or(self.name(), |(s, _)| s)
    }
    pub fn ext(&self) -> String {
        self.name().rsplit_once('.').map_or(String::new(), |(_, e)| e.to_lowercase())
    }
    pub fn folder(&self) -> &str {
        self.path.rsplit_once('\\').map_or("", |(f, _)| f)
    }

    /// Real bitrate: as reported, or worked out from size and length.
    fn rate(&self) -> Option<u32> {
        match (self.kbps.filter(|k| *k > 0), self.secs.filter(|s| *s > 0)) {
            (_, Some(s)) if self.size > 0 => Some((self.size * 8 / 1000 / s as u64) as u32),
            (k, _) => k,
        }
    }

    pub fn lossless(&self) -> bool {
        match self.ext().as_str() {
            "flac" | "wav" | "aif" | "aiff" | "ape" | "wv" | "alac" => true,
            "m4a" => self.rate().is_some_and(|r| r > 500),
            _ => false,
        }
    }

    pub fn label(&self) -> String {
        if self.lossless() {
            return match (self.bits, self.hz) {
                (Some(b), Some(h)) if b > 16 || h > 48000 => format!("Hi-Res {b}/{}", h as f64 / 1000.0),
                _ => "Lossless".into(),
            };
        }
        let ext = self.ext().to_uppercase();
        match self.kbps.filter(|k| *k > 0).or(self.rate()) {
            Some(k) => format!("{ext} {k}"),
            None => ext,
        }
    }

    fn quality(&self) -> f64 {
        let rate = self.rate();
        if self.lossless() {
            // A "lossless" file this small was usually made from an MP3.
            return match rate {
                Some(r) if r < 400 => 4.0,
                _ if self.bits.is_some_and(|b| b > 16) || self.hz.is_some_and(|h| h > 48000) => 23.0,
                _ => 25.0,
            };
        }
        let bonus = if matches!(self.ext().as_str(), "m4a" | "aac" | "opus" | "ogg") { 40 } else { 0 };
        match rate.map(|r| r + bonus) {
            Some(r) if r >= 300 => 18.0,
            Some(r) if r >= 230 => 15.0,
            Some(r) if r >= 185 => 8.0,
            Some(r) if r >= 150 => 0.0,
            Some(_) => -15.0,
            None => 2.0,
        }
    }

    /// How soon it would arrive.
    fn readiness(&self) -> f64 {
        let queue = ((self.queue as f64).ln_1p() * 4.0).min(24.0);
        let speed = (self.speed as f64 / 100_000.0).max(0.01).log2().clamp(-4.0, 6.0);
        if self.free { 15.0 + speed } else { speed - queue }
    }

    /// Which copy to prefer when both are known to be the right song.
    pub fn worth(&self) -> f64 {
        self.quality() + self.readiness()
    }
}

fn length_gap(a: Option<u32>, b: u32) -> Option<u32> {
    a.filter(|a| *a > 0 && b > 0).map(|a| a.abs_diff(b))
}

/// Score a file as a copy of `want`; `None` if it is some other song.
pub fn score(want: &Want, file: &File) -> Option<f64> {
    let title = fold(&plain_title(&want.title));
    if title.is_empty() {
        return None;
    }
    let stem = fold(file.stem());
    let in_stem: HashSet<&str> = stem.split(' ').collect();
    let path = squash(&file.path);
    let tight = title.replace(' ', "");
    let named = title.split(' ').all(|w| in_stem.contains(w))
        || (tight.chars().count() >= 5 && stem.replace(' ', "").contains(&tight));
    if !named {
        return None;
    }

    let gap = length_gap(file.secs, want.secs);
    if gap.is_some_and(|g| g > 12.max(want.secs / 20)) {
        return None;
    }
    let mut total = match gap {
        Some(0..=2) => 20.0,
        Some(3..=5) => 12.0,
        _ => 0.0,
    };
    let full = fold(&without_guests(&want.title));
    if full != title && !full.split(' ').all(|w| in_stem.contains(w)) {
        // The file doesn't say which version it is, so its length has to.
        if gap.is_some_and(|g| g > 5) {
            return None;
        }
        total -= 6.0;
    }

    let artist = squash(&want.artist);
    let bare = squash(&want.artist.replace('$', ""));
    if !artist.is_empty() && !path.contains(&artist) && (bare.chars().count() < 5 || !path.contains(&bare)) {
        // Without the artist's name, only an exact length and a distinctive title will do.
        if gap.is_none_or(|g| g > 2) || title.split(' ').count() < 3 {
            return None;
        }
        total -= 25.0;
    }

    let known = fold(&format!("{} {} {}", want.title, want.artist, want.album));
    let known: HashSet<&str> = known.split(' ').collect();
    let mut extra = 0;
    for w in &in_stem {
        if known.contains(w) || w.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if OTHER_VERSIONS.contains(w) {
            return None;
        }
        extra += 1;
        if LESSER_VERSIONS.contains(w) {
            total -= 14.0;
        }
    }
    total -= (extra as f64 * 2.0).min(16.0);

    let folders = fold(file.folder());
    for w in folders.split(' ') {
        if matches!(w, "karaoke" | "tribute" | "instrumentals" | "remixes" | "live") && !known.contains(w) {
            total -= 20.0;
        }
    }
    let album = squash(&want.album);
    if !album.is_empty() && folders.replace(' ', "").contains(&album) {
        total += 6.0;
    }
    if squash(&plain_title(&guess_from_name(file.stem()).title)) == tight {
        total += 12.0;
    }
    Some(total + file.worth())
}

/// Every copy of one song found by a free-form search, folded into one line.
#[derive(Clone, Debug, Serialize)]
pub struct Group {
    pub key: String,
    pub title: String,
    pub artist: String,
    /// Folder of the best copy: often the album, and a hint when names are vague.
    pub folder: String,
    pub secs: u32,
    pub label: String,
    pub copies: usize,
    #[serde(skip)]
    pub files: Vec<File>,
}

/// Fold thousands of files into songs, most relevant first.
pub fn group(query: &str, files: &[File]) -> Vec<Group> {
    struct Bin<'a> {
        secs: Option<u32>,
        files: Vec<&'a File>,
    }
    let wanted = fold(query);
    let wanted: Vec<&str> = wanted.split(' ').filter(|w| !w.is_empty()).collect();
    let mut songs: HashMap<String, Vec<Bin>> = HashMap::new();
    for f in files {
        let key = squash(&without_guests(&guess_from_name(f.stem()).title));
        if key.is_empty() {
            continue;
        }
        // The same title at clearly different lengths is a different song or version.
        let bins = songs.entry(key).or_default();
        let fits = bins.iter_mut().find(|b| match (b.secs, f.secs) {
            (Some(a), Some(b)) => a.abs_diff(b) <= 4,
            _ => true,
        });
        match fits {
            Some(b) => {
                b.secs = b.secs.or(f.secs);
                b.files.push(f);
            }
            None => bins.push(Bin { secs: f.secs, files: vec![f] }),
        }
    }

    let mut out: Vec<(f64, Group)> = vec![];
    for (key, bins) in songs {
        for bin in bins {
            let mut copies = bin.files;
            copies.sort_by(|a, b| b.worth().total_cmp(&a.worth()).then_with(|| a.path.cmp(&b.path)));
            let best = copies[0];
            // Names vary between copies: use the most common spelling.
            let guesses: Vec<_> = copies.iter().map(|f| guess_from_name(f.stem())).collect();
            let common = |pick: &dyn Fn(&crate::library::Guess) -> &str| {
                let mut count: HashMap<&str, usize> = HashMap::new();
                for g in guesses.iter().map(pick).filter(|s| !s.is_empty()) {
                    *count.entry(g).or_default() += 1;
                }
                count.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0))).map(|(s, _)| s.to_string())
            };
            let title = common(&|g| &g.title).unwrap_or_default();
            let artist = common(&|g| &g.artist).unwrap_or_default();
            let named = fold(&format!("{title} {artist}"));
            let named: HashSet<&str> = named.split(' ').collect();
            let hits = wanted.iter().filter(|w| named.contains(*w)).count() as f64 / wanted.len().max(1) as f64;
            let other = named.iter().any(|w| OTHER_VERSIONS.contains(w) && !wanted.contains(w));
            let people = copies.iter().map(|f| &f.user).collect::<HashSet<_>>().len();
            let rank = hits * 60.0 + (people as f64).ln_1p() * 10.0 + best.worth() * 0.3 - if other { 25.0 } else { 0.0 };
            let folder = best.folder().rsplit('\\').next().unwrap_or_default().to_string();
            let secs = bin.secs.unwrap_or(0);
            out.push((rank, Group {
                key: format!("{key}-{}", secs / 5),
                title,
                artist,
                folder,
                secs,
                label: best.label(),
                copies: people,
                files: copies.into_iter().cloned().collect(),
            }));
        }
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.key.cmp(&b.1.key)));
    out.truncate(60);
    out.into_iter().map(|(_, g)| g).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, secs: u32, kbps: u32) -> File {
        let secs = Some(secs).filter(|s| *s > 0);
        let size = secs.unwrap_or(200) as u64 * kbps as u64 * 125;
        File { user: path.into(), path: path.into(), size, secs, kbps: Some(kbps), free: true, speed: 1_000_000, ..Default::default() }
    }
    fn want(title: &str, artist: &str, album: &str, secs: u32) -> Want {
        Want { title: title.into(), artist: artist.into(), album: album.into(), secs }
    }

    #[test]
    fn recognises_a_song_however_it_is_named() {
        let w = want("Psychoboost (feat. Danny Brown)", "Jane Remover", "Revengeseekerz", 244);
        for p in [
            "Music\\Jane Remover\\Revengeseekerz\\02 Psychoboost.flac",
            "x\\Jane Remover - Psychoboost (feat. Danny Brown).mp3",
            "x\\jane_remover-psychoboost.mp3",
            "JANE REMOVER (2025) Revengeseekerz\\02. PSYCHOBOOST.m4a",
        ] {
            assert!(score(&w, &file(p, 244, 320)).is_some(), "{p}");
        }
        let accents = want("Déjà Vu", "Beyoncé", "", 240);
        assert!(score(&accents, &file("Beyonce\\Deja vu.mp3", 240, 320)).is_some());
        assert!(score(&want("poster boy", "2hollis", "2", 121), &file("2hollis\\posterboy.mp3", 121, 320)).is_some());
        assert!(score(&want("Praise the Lord", "A$AP Rocky", "", 205), &file("ASAP Rocky - Praise The Lord.mp3", 205, 320)).is_some());
    }

    #[test]
    fn release_labels_do_not_hide_a_song() {
        for (full, plain) in [
            ("Say It Ain't So (Original Mix)", "Say It Ain't So"),
            ("Dreams - 2004 Remaster", "Dreams"),
            ("I'm Alright (Theme from \"Caddyshack\")", "I'm Alright"),
            ("Telephone (feat. Beyoncé) [Radio Edit]", "Telephone"),
            ("Umbrella (Remix)", "Umbrella (Remix)"),
            ("Creep (Live Version)", "Creep (Live Version)"),
            ("Runaway (Part 2)", "Runaway (Part 2)"),
            ("(Original)", "(Original)"),
        ] {
            assert_eq!(plain_title(full), plain);
        }
        let want = Want { title: "Say It Ain't So (Original Mix)".into(), artist: "Weezer".into(), album: String::new(), secs: 258 };
        let file = |path: &str, secs| File { path: path.into(), secs: Some(secs), size: 9_000_000, free: true, ..Default::default() };
        let plain = score(&want, &file("Weezer\\04 Say It Ain't So.mp3", 258)).unwrap();
        assert!(score(&want, &file("Weezer\\Say It Ain't So (Original Mix).mp3", 258)).unwrap() > plain);
        assert!(score(&want, &file("Weezer\\Say It Ain't So.mp3", 268)).is_none());
        assert!(score(&want, &file("Weezer\\Say It Ain't So (Live).mp3", 258)).is_none());
    }

    #[test]
    fn turns_down_lookalikes() {
        let w = want("Magnolia", "Playboi Carti", "Playboi Carti", 182);
        for (p, s) in [
            ("Playboi Carti - Magnolia (Slowed + Reverb).mp3", 215),
            ("Playboi Carti - Magnolia (Remix).mp3", 182),
            ("Playboi Carti - Magnolia (Instrumental).flac", 182),
            ("Playboi Carti - Magnolia.mp3", 320),
            ("J.J. Cale - Magnolia.flac", 203),
            ("Playboi Carti\\Playboi Carti\\03 Wokeuplikethis.flac", 235),
        ] {
            assert_eq!(score(&w, &file(p, s, 320)), None, "{p}");
        }
        // …unless that version is the one asked for.
        assert!(score(&want("Live Forever", "Oasis", "", 276), &file("Oasis - Live Forever.flac", 276, 900)).is_some());
    }

    #[test]
    fn prefers_the_better_copy() {
        let w = want("Magnolia", "Playboi Carti", "Playboi Carti", 182);
        let s = |f: &File| score(&w, f).unwrap();
        let flac = file("Playboi Carti\\Playboi Carti\\02 Magnolia.flac", 182, 950);
        let mp3 = file("Playboi Carti\\Playboi Carti\\02 Magnolia.mp3", 182, 320);
        let low = file("Playboi Carti\\Playboi Carti\\02 Magnolia.mp3", 182, 128);
        let fake = file("Playboi Carti\\Playboi Carti\\02 Magnolia.flac", 182, 300);
        assert!(s(&flac) > s(&mp3) && s(&mp3) > s(&low) && s(&mp3) > s(&fake));
        // A good MP3 now beats a FLAC behind a long queue.
        let busy = File { free: false, queue: 400, ..flac.clone() };
        assert!(s(&mp3) > s(&busy));
    }

    #[test]
    fn a_thousand_copies_become_one_line() {
        let mut files: Vec<File> = (0..1000)
            .map(|i| File { user: format!("u{i}"), ..file(&format!("m{i}\\Playboi Carti - Magnolia{}", [".mp3", ".flac"][i % 2]), 181 + i as u32 % 3, 320) })
            .collect();
        files.push(file("x\\Playboi Carti - Magnolia (Slowed).mp3", 214, 320));
        files.push(file("Playboi Carti - Magnolia Sessions\\01 Intro.mp3", 60, 320));
        let g = group("carti magnolia", &files);
        assert_eq!((g[0].title.as_str(), g[0].artist.as_str(), g[0].copies), ("Magnolia", "Playboi Carti", 1000));
        assert_eq!(g.len(), 3);
    }
}
