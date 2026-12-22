//! Looks songs up in Deezer's public catalogue. It forgives typos and knows the
//! real title, artist and length, which is what makes matching files reliable.
//! Only the search text is sent.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::matching::{fold, squash, without_guests};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Song {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub secs: u32,
    pub explicit: bool,
    pub art: String,
    pub artist_id: u64,
    /// The catalogue's number for the song.
    pub id: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Album {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub art: String,
    pub count: u32,
    pub kind: String,
    /// Release day, "2026-11-12".
    pub date: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Artist {
    pub id: u64,
    pub name: String,
    pub art: String,
}

/// Everything on an artist's page.
#[derive(Serialize)]
pub struct Profile {
    pub artist: Artist,
    pub top: Vec<Song>,
    pub albums: Vec<Album>,
    pub related: Vec<Artist>,
}

#[derive(Default, Serialize)]
pub struct Found {
    pub songs: Vec<Song>,
    pub albums: Vec<Album>,
}

pub fn key(title: &str, artist: &str) -> String {
    format!("{}|{}", squash(&without_guests(title)), squash(artist))
}

/// Deezer allows 50 lookups in 5 seconds; wait rather than go over.
fn take_turn() {
    static RECENT: Mutex<VecDeque<Instant>> = Mutex::new(VecDeque::new());
    loop {
        let mut recent = RECENT.lock().unwrap();
        let now = Instant::now();
        while recent.front().is_some_and(|t| now - *t > Duration::from_secs(5)) {
            recent.pop_front();
        }
        if recent.len() < 42 {
            recent.push_back(now);
            return;
        }
        drop(recent);
        std::thread::sleep(Duration::from_millis(80));
    }
}

fn get(path: &str, query: &[(&str, &str)]) -> Result<Value, String> {
    take_turn();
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
        artist_id: v["artist"]["id"].as_u64().unwrap_or(0),
        id: v["id"].as_u64().unwrap_or(0),
        secs: v["duration"].as_u64().unwrap_or(0) as u32,
        explicit: v["explicit_lyrics"].as_bool().unwrap_or(false),
        title,
        artist,
    })
}

/// Whether a title is karaoke, a tribute or similar.
pub fn is_junk(name: &str) -> bool {
    let name = format!(" {} ", fold(name));
    JUNK.iter().any(|j| name.contains(&format!(" {j} ")))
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

/// How well a result answers a search. The catalogue's own order puts covers that
/// name-drop an artist above the artist, so how much a song is played counts too.
fn fit(q: &str, s: &Song, place: usize, rank: f64) -> f64 {
    let name = squash(&format!("{} {}", s.title, s.artist));
    let asked = fold(q);
    let words: Vec<&str> = asked.split_whitespace().collect();
    let there = words.iter().filter(|w| name.contains(**w)).count() as f64 / words.len().max(1) as f64;
    // By the artist asked for, rather than about them.
    let by = squash(&s.artist);
    let theirs = !by.is_empty() && words.iter().any(|w| w.len() > 2 && by.contains(w));
    2.0 * there + rank / 1e6 + if theirs { 0.5 } else { 0.0 } - place as f64 * 0.02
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
    let mut fits: HashMap<String, f64> = HashMap::new();
    for (n, v) in songs["data"].as_array().into_iter().flatten().enumerate() {
        let Some(s) = song(v, None) else { continue };
        let f = fits.entry(s.key.clone()).or_insert(f64::MIN);
        *f = f.max(fit(q, &s, n, v["rank"].as_f64().unwrap_or(0.0)));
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
    out.songs.sort_by(|a, b| fits[&b.key].total_cmp(&fits[&a.key]));
    out.songs.truncate(12);
    let mut titles = std::collections::HashSet::new();
    for v in albums.ok().iter().flat_map(|a| a["data"].as_array()).flatten() {
        let a = one_album(v, "");
        if a.count > 1 && titles.insert(format!("{} {}", fold(&a.title), fold(&a.artist))) {
            out.albums.push(a);
        }
    }
    tidy(q, &mut out.albums, |a| format!("{} {}", a.title, a.artist));
    Ok(out)
}

fn one_album(v: &Value, artist: &str) -> Album {
    Album {
        id: v["id"].as_u64().unwrap_or(0),
        title: text(&v["title"]),
        artist: v["artist"]["name"].as_str().unwrap_or(artist).to_string(),
        art: text(&v["cover_medium"]),
        count: v["nb_tracks"].as_u64().unwrap_or(0) as u32,
        kind: text(&v["record_type"]),
        date: text(&v["release_date"]),
    }
}

fn one_artist(v: &Value) -> Artist {
    Artist { id: v["id"].as_u64().unwrap_or(0), name: text(&v["name"]), art: text(&v["picture_medium"]) }
}

fn songs(v: &Value) -> Vec<Song> {
    v["data"].as_array().into_iter().flatten().filter_map(|t| song(t, None)).collect()
}

/// The artist with exactly this name; of several, the best known.
pub fn artist(name: &str) -> Result<Option<Artist>, String> {
    let v = get("search/artist", &[("q", name), ("limit", "8")])?;
    let same = v["data"].as_array().into_iter().flatten().filter(|a| squash(&text(&a["name"])) == squash(name));
    Ok(same.max_by_key(|a| a["nb_fan"].as_u64().unwrap_or(0)).map(one_artist))
}

pub fn artist_by_id(id: u64) -> Result<Artist, String> {
    get(&format!("artist/{id}"), &[]).map(|v| one_artist(&v))
}

pub fn related(id: u64) -> Result<Vec<Artist>, String> {
    let v = get(&format!("artist/{id}/related"), &[("limit", "25")])?;
    Ok(v["data"].as_array().into_iter().flatten().map(one_artist).filter(|a| !a.name.is_empty()).collect())
}

pub fn top(id: u64) -> Result<Vec<Song>, String> {
    get(&format!("artist/{id}/top"), &[("limit", "25")]).map(|v| songs(&v))
}

/// Songs that go with an artist: some of theirs, some by others.
pub fn radio(id: u64) -> Result<Vec<Song>, String> {
    get(&format!("artist/{id}/radio"), &[]).map(|v| songs(&v))
}

/// An artist's albums, newest first.
pub fn releases(a: &Artist) -> Result<Vec<Album>, String> {
    let v = get(&format!("artist/{}/albums", a.id), &[("limit", "100")])?;
    let mut all: Vec<Album> = v["data"].as_array().into_iter().flatten().map(|v| one_album(v, &a.name)).collect();
    all.sort_by(|a, b| b.date.cmp(&a.date));
    Ok(all)
}

/// Playlists other people made and named with these words, as lists of songs.
pub fn playlists(q: &str) -> Result<Vec<Vec<Song>>, String> {
    let v = get("search/playlist", &[("q", q), ("limit", "40")])?;
    let words = fold(q);
    let named = |p: &&Value| {
        let title = fold(&text(&p["title"]));
        words.split(' ').all(|w| title.contains(w)) && p["nb_tracks"].as_u64().is_some_and(|n| n >= 8)
    };
    let ids: Vec<u64> = v["data"].as_array().into_iter().flatten().filter(named).filter_map(|p| p["id"].as_u64()).take(20).collect();
    Ok(std::thread::scope(|s| {
        let all: Vec<_> = ids
            .iter()
            .map(|id| s.spawn(move || get(&format!("playlist/{id}/tracks"), &[("limit", "100")]).map(|v| songs(&v))))
            .collect();
        all.into_iter().filter_map(|t| t.join().ok()?.ok()).collect()
    }))
}

/// The real song behind a title and artist, if there is one.
pub fn exact(title: &str, artist: &str) -> Option<Song> {
    let found = get("search", &[("q", &format!("{artist} {}", without_guests(title))), ("limit", "10")]).ok()?;
    let (t, a) = (squash(&without_guests(title)), squash(artist));
    songs(&found).into_iter().find(|s| {
        let (st, sa) = (squash(&without_guests(&s.title)), squash(&s.artist));
        st == t && (sa == a || sa.contains(&a) || a.contains(&sa))
    })
}

/// Half a minute of a song, as MP3.
pub fn preview(id: u64) -> Option<Vec<u8>> {
    // These addresses expire within minutes, so ask for a fresh one each time.
    let url = text(&get(&format!("track/{id}"), &[]).ok()?["preview"]);
    let host = url.strip_prefix("https://")?.split('/').next()?;
    if !host.ends_with(".dzcdn.net") {
        return None;
    }
    let mut r = ureq::get(url).call().ok()?;
    r.body_mut().with_config().limit(3_000_000).read_to_vec().ok()
}

/// Cover art, for songs that arrive without any.
pub fn picture(url: &str) -> Option<Vec<u8>> {
    let big = url.strip_prefix("https://cdn-images.dzcdn.net/").map(|p| p.replace("/250x250-", "/600x600-"))?;
    take_turn();
    let mut r = ureq::get(format!("https://cdn-images.dzcdn.net/{big}")).call().ok()?;
    r.body_mut().with_config().limit(5_000_000).read_to_vec().ok()
}

pub fn album(a: &Album) -> Result<Vec<Song>, String> {
    let v = get(&format!("album/{}/tracks", a.id), &[("limit", "200")])?;
    Ok(v["data"].as_array().into_iter().flatten().filter_map(|t| song(t, Some(a))).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_real_song_comes_first() {
        let s = |title: &str, artist: &str| super::Song { title: title.into(), artist: artist.into(), ..Default::default() };
        let order = |q: &str, all: &[(super::Song, f64)]| {
            let mut all: Vec<(f64, &str)> = all.iter().enumerate().map(|(n, (s, r))| (super::fit(q, s, n, *r), s.artist.as_str())).collect();
            all.sort_by(|a, b| b.0.total_cmp(&a.0));
            all[0].1.to_string()
        };
        let again = [(s("See You Again (Remix)", "Alexandre A."), 2472.0), (s("See You Again Tyler The Creator", "Lee Sang Gul"), 18474.0), (s("Until I See You Again", "Tyler Garrett"), 1623.0), (s("See You Again (feat. Kali Uchis)", "Tyler, The Creator"), 885558.0)];
        assert_eq!(order("tyler see you again", &again), "Tyler, The Creator");
        // Little known is fine when it is what was asked for.
        assert_eq!(order("florida now candido", &[(s("Florida!!!", "Taylor Swift"), 900000.0), (s("Florida", "$now Candido"), 900.0)]), "$now Candido");
    }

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
