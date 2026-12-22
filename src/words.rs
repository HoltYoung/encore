//! Lyrics for songs whose files have none, from lrclib.net. Asked only while
//! lyrics are on screen, and remembered.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::library::Track;
use crate::matching::{plain_title, squash};
use crate::taste::{DAY, lead};

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    at: u64,
    text: String,
}

fn ask(path: &str, query: &[(&str, &str)]) -> Result<Value, bool> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(10))).user_agent("music-player").build().into();
    let mut req = agent.get(format!("https://lrclib.net/api/{path}"));
    for (k, v) in query {
        req = req.query(*k, *v);
    }
    // `true`: it answered, and has none.
    req.call().map_err(|e| matches!(e, ureq::Error::StatusCode(404)))?.body_mut().read_json().map_err(|_| false)
}

/// Lyrics for `t`, timed ones if there are any. `None` if there are none.
pub fn find(t: &Track, folder: &Path) -> Option<String> {
    let file = folder.join(format!("{}.json", t.id));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if file.exists() {
        let kept: Kept = crate::store::load(&file);
        if !kept.text.is_empty() || now.saturating_sub(kept.at) < 7 * DAY {
            return Some(kept.text).filter(|t| !t.is_empty());
        }
    }
    let (title, artist) = (plain_title(&t.title), lead(&t.artist));
    let found = ask("search", &[("track_name", &title), ("artist_name", artist)]);
    let text = match found {
        Ok(v) => best(&v, &title, artist, t.duration),
        Err(true) => None,
        // Could not be reached: ask again next time.
        Err(false) => return None,
    };
    let _ = std::fs::create_dir_all(folder);
    crate::store::save(&file, &Kept { at: now, text: text.clone().unwrap_or_default() });
    text
}

fn best(found: &Value, title: &str, artist: &str, secs: f64) -> Option<String> {
    let text = |v: &Value| v.as_str().map(str::to_string).filter(|t| !t.trim().is_empty());
    let same = |v: &&Value| {
        let (t, a) = (squash(&plain_title(v["trackName"].as_str().unwrap_or_default())), squash(v["artistName"].as_str().unwrap_or_default()));
        t == squash(title) && a.contains(&squash(artist))
    };
    let mut all: Vec<(f64, &Value)> = found.as_array()?.iter().filter(same).map(|v| ((v["duration"].as_f64().unwrap_or(0.0) - secs).abs(), v)).collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Timing only fits the same recording; the words fit any.
    all.iter().filter(|(gap, _)| *gap <= 3.0).find_map(|(_, v)| text(&v["syncedLyrics"])).or_else(|| all.iter().find_map(|(_, v)| text(&v["plainLyrics"])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timed_words_only_for_the_same_recording() {
        let v = serde_json::json!([
            {"trackName": "poster boy", "artistName": "2hollis", "duration": 159, "syncedLyrics": "[00:01.00] wrong", "plainLyrics": "words"},
            {"trackName": "poster boy", "artistName": "Else", "duration": 121, "syncedLyrics": "[00:01.00] other"},
            {"trackName": "Poster Boy", "artistName": "2hollis", "duration": 121, "syncedLyrics": "[00:01.00] right"},
        ]);
        assert_eq!(best(&v, "poster boy", "2hollis", 121.4).unwrap(), "[00:01.00] right");
        assert_eq!(best(&v, "poster boy", "2hollis", 140.0).unwrap(), "words");
        assert_eq!(best(&v, "nothing", "2hollis", 121.0), None);
    }
}
