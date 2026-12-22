//! Songs Soulseek does not have, from what artists put on YouTube and SoundCloud
//! themselves. Uses yt-dlp if it is installed, without any account.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use lofty::file::AudioFile;
use serde_json::Value;

use crate::matching::{OTHER_VERSIONS, Want, fold, plain_title, squash};

pub enum Step {
    /// Found one: where.
    Found(String),
    Progress { done: u64, size: u64, speed: u64 },
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Hit {
    site: &'static str,
    title: String,
    by: String,
    secs: u32,
    views: u64,
    url: String,
}

pub fn tool(home: &Path) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).chain([home.join(".local/bin")]).map(|d| d.join("yt-dlp")).find(|f| f.is_file())
}

/// Find `want` and save it as `<stem>.<ext>`. `None` if it is nowhere, or `stop` was set.
pub fn fetch(tool: &Path, want: &Want, stem: &Path, stop: &AtomicBool, mut tell: impl FnMut(Step)) -> Option<PathBuf> {
    let words = format!("{} {}", want.artist, plain_title(&want.title));
    let hits: Vec<Hit> = std::thread::scope(|s| {
        let sites = [("YouTube", "ytsearch8:"), ("SoundCloud", "scsearch8:")];
        let looks = sites.map(|(site, how)| s.spawn({ let what = format!("{how}{words}"); move || look(tool, site, &what) }));
        looks.into_iter().flat_map(|l| l.join().unwrap_or_default()).collect()
    });
    for hit in best(want, hits).into_iter().take(3) {
        if stop.load(Relaxed) {
            break;
        }
        tell(Step::Found(hit.site.into()));
        if let Some(file) = download(tool, &hit.url, stem, stop, &mut tell) {
            // Some sites hand out half a minute as a taster.
            let length = lofty::read_from_path(&file).map(|f| f.properties().duration().as_secs() as u32);
            if length.is_ok_and(|l| l > 0 && (want.secs == 0 || l.abs_diff(want.secs) <= 7)) {
                return Some(file);
            }
        }
        sweep(stem);
    }
    None
}

fn look(tool: &Path, site: &'static str, what: &str) -> Vec<Hit> {
    let out = Command::new(tool)
        .args(["--ignore-config", "--no-warnings", "--socket-timeout", "10", "--flat-playlist", "-J", "--", what])
        .stdin(Stdio::null())
        .output();
    let found: Value = out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default();
    let read = |v: &Value| {
        let text = |keys: &[&str]| keys.iter().find_map(|k| v[*k].as_str()).unwrap_or_default().to_string();
        Hit {
            site,
            title: text(&["title"]),
            by: text(&["channel", "uploader"]),
            secs: v["duration"].as_f64().unwrap_or(0.0).round() as u32,
            views: v["view_count"].as_u64().unwrap_or(0),
            url: text(&["webpage_url", "url"]),
        }
    };
    found["entries"].as_array().map(|e| e.iter().map(read).filter(|h| h.url.starts_with("https://")).collect()).unwrap_or_default()
}

/// The hits that are this very song, best first.
fn best(want: &Want, hits: Vec<Hit>) -> Vec<Hit> {
    let mut good: Vec<(f64, Hit)> = hits.into_iter().filter_map(|h| worth(want, &h).map(|w| (w, h))).collect();
    good.sort_by(|a, b| b.0.total_cmp(&a.0));
    good.into_iter().map(|(_, h)| h).collect()
}

fn worth(want: &Want, hit: &Hit) -> Option<f64> {
    let padded = |s: &str| format!(" {} ", fold(s));
    let title = fold(&plain_title(&want.title));
    let lead = want.artist.split([',', '&']).next().unwrap_or(&want.artist).trim();
    if title.is_empty() || lead.is_empty() {
        return None;
    }
    let (name, by) = (padded(&hit.title), padded(&hit.by));
    if !name.contains(&format!(" {title} ")) {
        return None;
    }
    let names = [padded(lead), padded(&lead.replace('$', " "))];
    let channel = by.trim().trim_end_matches(" topic").trim_end_matches(" official").trim_end_matches("vevo").replace(' ', "");
    let own = channel == squash(lead) || channel == squash(&lead.replace('$', ""));
    if !own && !names.iter().any(|n| n.trim() != "" && (by.contains(n) || name.contains(n))) {
        return None;
    }
    let known = padded(&format!("{} {} {}", want.title, want.artist, want.album));
    if name.split(' ').any(|w| OTHER_VERSIONS.contains(&w) && !known.contains(&format!(" {w} "))) {
        return None;
    }
    let mut total = match (want.secs, hit.secs) {
        (0, 1..=900) => 0.0,
        (w, h) if w > 0 && h > 0 && w.abs_diff(h) <= 3 => 30.0,
        (w, h) if w > 0 && h > 0 && w.abs_diff(h) <= 6 => 10.0,
        _ => return None,
    };
    // The label's own upload, then the artist's.
    total += if hit.by.ends_with(" - Topic") { 25.0 } else if own { 15.0 } else { 0.0 };
    if name.contains(" video ") {
        total -= 8.0;
    }
    Some(total + (hit.views as f64 + 1.0).log10())
}

fn download(tool: &Path, url: &str, stem: &Path, stop: &AtomicBool, tell: &mut impl FnMut(Step)) -> Option<PathBuf> {
    std::fs::create_dir_all(stem.parent()?).ok()?;
    let mut child = Command::new(tool)
        .args(["--ignore-config", "--no-warnings", "--no-playlist", "--socket-timeout", "15", "--retries", "3", "-q", "--progress", "--newline"])
        // Kinds that need no converting and that everything can label.
        .args(["-f", "ba[ext=m4a][protocol^=http]/ba[ext=mp3][protocol^=http]/ba[ext=mp3]/ba[ext=m4a]"])
        .args(["--progress-template", "download:encore %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s %(progress.speed)s"])
        .arg("-o")
        .arg(format!("{}.%(ext)s", stem.display().to_string().replace('%', "%%")))
        .args(["--", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    for line in BufReader::new(child.stdout.take()?).lines().map_while(Result::ok) {
        if stop.load(Relaxed) {
            let _ = child.kill();
            break;
        }
        if let Some((done, size, speed)) = progress(&line) {
            tell(Step::Progress { done, size, speed });
        }
    }
    let fine = child.wait().is_ok_and(|s| s.success()) && !stop.load(Relaxed);
    let file = ["m4a", "mp3"].map(|e| PathBuf::from(format!("{}.{e}", stem.display()))).into_iter().find(|f| f.is_file());
    file.filter(|_| fine)
}

/// "encore <done> <size> <estimate> <speed>", any of them possibly "NA".
fn progress(line: &str) -> Option<(u64, u64, u64)> {
    let mut n = line.trim().strip_prefix("encore ")?.split(' ').map(|w| w.parse::<f64>().ok().map(|f| f as u64));
    let (done, size, guess, speed) = (n.next()?, n.next()?, n.next()?, n.next()?);
    Some((done?, size.or(guess).unwrap_or(0), speed.unwrap_or(0)))
}

/// Remove whatever an attempt left behind.
pub fn sweep(stem: &Path) {
    let (Some(folder), Some(name)) = (stem.parent(), stem.file_name()) else { return };
    let start = format!("{}.", name.to_string_lossy());
    for f in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if f.file_name().to_string_lossy().starts_with(&start) {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(title: &str, by: &str, secs: u32) -> Hit {
        Hit { site: "YouTube", title: title.into(), by: by.into(), secs, url: "https://x".into(), ..Default::default() }
    }

    #[test]
    fn takes_the_song_itself_and_nothing_else() {
        let want = Want { title: "Florida".into(), artist: "$now Candido".into(), album: "Florida".into(), secs: 208 };
        let found = best(&want, vec![
            hit("$now Candido - Florida (Official Music Video)", "Some Channel", 210),
            hit("Florida", "$now Candido - Topic", 209),
            hit("$now Candido - Hit A Wall (Official Music Video)", "$now Candido", 208),
            hit("Florida (slowed + reverb)", "$now Candido", 208),
            hit("$now Candido - Florida (1 hour)", "loops", 3600),
            hit("Florida Snow", "OKWONTON", 208),
            hit("Florida", "Somebody Else", 208),
            hit("Florida", "$now Candido", 30),
        ]);
        assert_eq!(found.iter().map(|h| h.by.as_str()).collect::<Vec<_>>(), ["$now Candido - Topic", "Some Channel"]);
    }

    #[test]
    fn a_short_name_must_be_a_whole_word() {
        let want = Want { title: "Agenda".into(), artist: "Che".into(), album: String::new(), secs: 100 };
        assert!(worth(&want, &hit("Agenda", "Cherry Lane", 100)).is_none());
        assert!(worth(&want, &hit("Agenda", "Che", 100)).is_some());
    }

    #[test]
    fn reads_progress() {
        assert_eq!(progress("encore 1024 4096 NA 2048.5"), Some((1024, 4096, 2048)));
        assert_eq!(progress("encore 1024 NA 5000.2 NA"), Some((1024, 5000, 0)));
        assert_eq!(progress("[download] 5%"), None);
    }
}
