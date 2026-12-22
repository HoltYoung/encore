//! Looks songs up in Deezer's public catalogue. It forgives typos and knows the
//! real title, artist and length, which is what makes matching files reliable.
//! Only the search text is sent.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::matching::{fold, squash, without_guests};

#[derive(Clone, Debug, Serialize)]
pub struct Song {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub secs: u32,
    pub explicit: bool,
    pub art: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Album {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub art: String,
    pub count: u32,
    pub kind: String,
}

#[derive(Default, Serialize)]
pub struct Found {
    pub songs: Vec<Song>,
    pub albums: Vec<Album>,
}

pub fn key(title: &str, artist: &str) -> String {
    format!("{}|{}", squash(&without_guests(title)), squash(artist))
}

fn get(path: &str, query: &[(&str, &str)]) -> Result<Value, String> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| {
        ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(8))).user_agent("music-player").build().into()
    });
    let mut req = agent.get(format!("https://api.deezer.com/{path}"));
    for (k, v) in query {
        req = req.query(*k, *v);
    }
    let v: Value = req.call().map_err(|e| e.to_string())?.body_mut().read_json().map_err(|e| e.to_string())?;
    match v["error"]["message"].as_str() {
        Some(e) => Err(e.into()),
        None => Ok(v),
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn song(v: &Value, album: Option<&Album>) -> Option<Song> {
    let (title, artist) = (text(&v["title"]), text(&v["artist"]["name"]));
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    Some(Song {
        key: key(&title, &artist),
        album: album.map_or_else(|| text(&v["album"]["title"]), |a| a.title.clone()),
        art: album.map_or_else(|| text(&v["album"]["cover_medium"]), |a| a.art.clone()),
        secs: v["duration"].as_u64().unwrap_or(0) as u32,
        explicit: v["explicit_lyrics"].as_bool().unwrap_or(false),
        title,
        artist,
    })
}

/// Karaoke tracks, "reviews" and the like, which crowd out the real song.
const JUNK: &[&str] = &[
    "karaoke", "tribute", "originally performed", "made famous", "in the style of", "review", "reviews", "ringtone",
    "ringtones", "instrumental version", "cover version", "backing track", "as made popular",
];

/// Keep what was asked for. `names` gives everything known about a result, as one text.
/// If something has every word of the search, results that merely resemble it go.
fn tidy<T>(q: &str, items: &mut Vec<T>, names: impl Fn(&T) -> String) {
    let padded = |s: &str| format!(" {} ", fold(s));
    let asked = padded(q);
    let junk = |s: &str| JUNK.iter().any(|j| s.contains(&format!(" {j} ")));
    if !junk(&asked) {
        items.retain(|i| !junk(&padded(&names(i))));
    }
    let whole = |i: &T| {
        let name = squash(&names(i));
        asked.split_whitespace().all(|w| name.contains(w))
    };
    if items.iter().any(whole) {
        items.retain(whole);
    }
}

pub fn search(q: &str) -> Result<Found, String> {
    let (songs, albums) = std::thread::scope(|s| {
        let albums = s.spawn(|| get("search/album", &[("q", q), ("limit", "12")]));
        (get("search", &[("q", q), ("limit", "40")]), albums.join().unwrap_or_else(|_| Err("lookup failed".into())))
    });
    let songs = songs?;
    let mut out = Found::default();
    // The same recording is listed once per compilation it appears on.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for s in songs["data"].as_array().into_iter().flatten().filter_map(|v| song(v, None)) {
        match seen.get(&s.key) {
            Some(i) if s.explicit && !out.songs[*i].explicit => out.songs[*i] = s,
            Some(_) => {}
            None => {
                seen.insert(s.key.clone(), out.songs.len());
                out.songs.push(s);
            }
        }
    }
    tidy(q, &mut out.songs, |s| format!("{} {} {}", s.title, s.artist, s.album));
    out.songs.truncate(12);
    let mut titles = std::collections::HashSet::new();
    for v in albums.ok().iter().flat_map(|a| a["data"].as_array()).flatten() {
        let a = Album {
            id: v["id"].as_u64().unwrap_or(0),
            title: text(&v["title"]),
            artist: text(&v["artist"]["name"]),
            art: text(&v["cover_medium"]),
            count: v["nb_tracks"].as_u64().unwrap_or(0) as u32,
            kind: text(&v["record_type"]),
        };
        if a.count > 1 && titles.insert(format!("{} {}", fold(&a.title), fold(&a.artist))) {
            out.albums.push(a);
        }
    }
    tidy(q, &mut out.albums, |a| format!("{} {}", a.title, a.artist));
    Ok(out)
}

pub fn album(a: &Album) -> Result<Vec<Song>, String> {
    let v = get(&format!("album/{}/tracks", a.id), &[("limit", "200")])?;
    Ok(v["data"].as_array().into_iter().flatten().filter_map(|t| song(t, Some(a))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tidied(q: &str, items: &[&'static str]) -> Vec<&'static str> {
        let mut v = items.to_vec();
        tidy(q, &mut v, |s| s.to_string());
        v
    }

    #[test]
    fn keeps_the_song_and_drops_the_noise() {
        let all = [
            "Magnolia Playboi Carti",
            "Review of Magnolia by Playboi Carti JT Lavoe",
            "Magnolia (Originally Performed by Playboi Carti) Karaoke Pro",
            "Magnolia Nimbaso Villa Corti",
        ];
        assert_eq!(tidied("carti magnolia", &all), [all[0]]);
        assert_eq!(tidied("carti magnolia karaoke", &all), [all[2]]);
        // A typo matches nothing fully, so the catalogue's guesses stay.
        assert_eq!(tidied("pyscho boost jane", &["Psychoboost Jane Remover"]), ["Psychoboost Jane Remover"]);
        assert_eq!(tidied("posterboy", &["poster boy 2hollis", "Poster Girl"]), ["poster boy 2hollis"]);
    }
}
