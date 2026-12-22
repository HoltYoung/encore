//! Playlists from elsewhere: public Apple Music and Spotify links, and the files
//! that exporters and the Music app write.

use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::catalog::{self, Song};
use crate::matching::{OTHER_VERSIONS, fold};
use crate::taste;

#[derive(Clone, Debug, Default, Serialize)]
pub struct List {
    pub name: String,
    pub from: String,
    pub songs: Vec<Song>,
    /// How many the list really has, if the page shows fewer.
    pub total: usize,
}

fn song(title: &str, artist: &str, album: &str, secs: u32, art: String) -> Option<Song> {
    let clean = |s: &str| s.replace(['\u{a0}', '\u{200e}'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title = clean(title);
    // "Sunflower - Spider-Man: Into the Spider-Verse" is shared as "Sunflower".
    if let Some(i) = title.find(" - ").filter(|i| *i > 0)
        && !fold(&title[i..]).split(' ').any(|w| OTHER_VERSIONS.contains(&w))
    {
        title.truncate(i);
    }
    // Exporters join names with ";" or a bare ",".
    let artist = clean(&artist.replace(';', ", ").replace(',', ", "));
    let album = clean(album);
    let album = album.trim_end_matches(" - Single").trim_end_matches(" - EP").to_string();
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    let key = catalog::key(&title, taste::lead(&artist));
    Some(Song { key, title, artist, album, secs, art, ..Default::default() })
}

fn list(name: &str, from: &str, songs: impl Iterator<Item = Song>) -> List {
    let mut seen = std::collections::HashSet::new();
    let songs: Vec<Song> = songs.filter(|s| seen.insert(s.key.clone())).collect();
    let name = name.replace('\u{200e}', "").trim().chars().take(80).collect::<String>();
    List { name: if name.is_empty() { "Imported".into() } else { name }, from: from.into(), total: songs.len(), songs }
}

// ---- Links ---------------------------------------------------------------

/// The page to read for a pasted link, and which service it is.
fn page(link: &str) -> Result<(&'static str, String), String> {
    let link = link.trim();
    let rest = link.strip_prefix("https://").or(link.strip_prefix("http://")).unwrap_or(link);
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let plain = |s: &&str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'));
    match parts.first().copied() {
        Some("open.spotify.com") => {
            let i = parts.iter().position(|p| matches!(*p, "playlist" | "album"));
            let id = i.and_then(|i| parts.get(i + 1)).filter(|s| plain(s));
            match (i, id) {
                (Some(i), Some(id)) => Ok(("Spotify", format!("https://open.spotify.com/embed/{}/{id}", parts[i]))),
                _ => Err("That Spotify link isn’t a playlist or album.".into()),
            }
        }
        Some("music.apple.com") => {
            let ends = parts.last().filter(|s| plain(s));
            match (parts.iter().any(|p| matches!(*p, "playlist" | "album")), ends) {
                _ if parts.contains(&"library") => Err("That link only works for you. In Apple Music, open the playlist, choose Share, then Copy Link.".into()),
                (true, Some(_)) => Ok(("Apple Music", format!("https://{path}"))),
                _ => Err("That Apple Music link isn’t a playlist or album.".into()),
            }
        }
        _ => Err("Paste a playlist or album link from Apple Music or Spotify.".into()),
    }
}

pub fn link(link: &str) -> Result<List, String> {
    let (from, url) = page(link)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent("Mozilla/5.0 (X11; Linux x86_64)")
        .build()
        .into();
    let gone = || format!("{from} didn’t show that playlist. Check that it’s public and that the link is complete.");
    let mut page = agent.get(url).call().map_err(|e| match e {
        ureq::Error::StatusCode(_) => gone(),
        _ => format!("{from} can’t be reached right now."),
    })?;
    let html = page.body_mut().with_config().limit(30_000_000).read_to_string().map_err(|e| e.to_string())?;
    let found = if from == "Spotify" { spotify(&html) } else { apple(&html) };
    found.filter(|l| !l.songs.is_empty()).ok_or_else(gone)
}

/// The data a page carries in a script with this id.
fn data(html: &str, id: &str) -> Option<Value> {
    let at = html.find(&format!("id=\"{id}\""))?;
    let start = at + html[at..].find('>')? + 1;
    let end = start + html[start..].find("</script>")?;
    serde_json::from_str(&html[start..end]).ok()
}

fn spotify(html: &str) -> Option<List> {
    let page = data(html, "__NEXT_DATA__")?;
    let e = &page["props"]["pageProps"]["state"]["data"]["entity"];
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let album = if e["type"] == "album" { text(&e["name"]) } else { String::new() };
    let songs = e["trackList"].as_array()?.iter().filter_map(|t| {
        // Names are joined with a no-break space, so "Tyler, The Creator" stays whole.
        let by = text(&t["subtitle"]);
        let lead = by.split(",\u{a0}").next().unwrap_or(&by).to_string();
        let mut s = song(&text(&t["title"]), &lead, &album, (t["duration"].as_u64().unwrap_or(0) / 1000) as u32, String::new())?;
        s.artist = lead;
        s.key = catalog::key(&s.title, taste::lead(&s.artist));
        s.explicit = t["isExplicit"].as_bool().unwrap_or(false);
        Some(s)
    });
    let mut l = list(&text(&e["name"]), "Spotify", songs);
    // The page stops at a hundred and does not say how many there are.
    if e["trackList"].as_array()?.len() >= 100 && album.is_empty() {
        l.total = 0;
    }
    Some(l)
}

fn apple(html: &str) -> Option<List> {
    let page = data(html, "serialized-server-data")?;
    let first = if page["data"].is_array() { &page["data"][0] } else { &page[0] };
    let sections = first["data"]["sections"].as_array()?;
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let mut songs = vec![];
    let (mut name, mut by, mut total) = (String::new(), String::new(), 0);
    for s in sections {
        let items = s["items"].as_array().cloned().unwrap_or_default();
        match s["itemKind"].as_str().unwrap_or_default() {
            "containerDetailHeaderLockup" => {
                name = text(&items.first()?["title"]);
                by = text(&items.first()?["subtitleLinks"][0]["title"]);
            }
            "trackLockup" => songs.extend(items),
            "containerDetailTracklistFooterLockup" => {
                let words = items.first().map(|i| i["description"].to_string()).unwrap_or_default();
                let words: Vec<&str> = words.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
                total = words.windows(2).find(|w| w[1].to_lowercase().starts_with("song")).and_then(|w| w[0].parse().ok()).unwrap_or(0);
            }
            _ => {}
        }
    }
    if name.is_empty() {
        let at = html.find("<title>")? + 7;
        name = html[at..].split(" - ").next()?.to_string();
    }
    let seen = songs.len();
    let songs = songs.iter().filter_map(|t| {
        let artist = Some(text(&t["artistName"])).filter(|a| !a.is_empty()).unwrap_or(by.clone());
        let album = Some(text(&t["tertiaryLinks"][0]["title"])).filter(|a| !a.is_empty()).unwrap_or_default();
        let art = text(&t["artwork"]["dictionary"]["url"]).replace("{w}x{h}", "250x250").replace("{f}", "jpg").replace("{c}", "");
        let mut s = song(&text(&t["title"]), &artist, &album, (t["duration"].as_u64().unwrap_or(0) / 1000) as u32, art)?;
        s.explicit = t["showExplicitBadge"].as_bool().unwrap_or(false);
        Some(s)
    });
    let mut l = list(&name, "Apple Music", songs);
    if total > seen {
        l.total = total;
    }
    Some(l)
}

// ---- Files ---------------------------------------------------------------

/// Read an exported file: a table, a Music or iTunes library, Spotify's own
/// account export, or plain "Artist - Title" lines.
pub fn text(name: &str, body: &str) -> Result<Vec<List>, String> {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let body = body.trim_start_matches('\u{feff}').trim();
    let lists = if body.starts_with("<?xml") || body.starts_with("<plist") {
        library(body)
    } else if body.starts_with('{') {
        account(body, stem)
    } else {
        table(body, stem).unwrap_or_else(|| lines(body, stem))
    };
    let lists: Vec<List> = lists.into_iter().filter(|l| !l.songs.is_empty()).collect();
    if lists.is_empty() { Err("No songs found in that file. A CSV with title and artist columns always works.".into()) } else { Ok(lists) }
}

fn lines(body: &str, name: &str) -> Vec<List> {
    let songs = body.lines().filter(|l| !l.starts_with('#')).filter_map(|l| {
        let (artist, title) = l.split_once(" - ").or(l.split_once(" – "))?;
        song(title, artist, "", 0, String::new())
    });
    vec![list(name, "File", songs)]
}

fn cells(body: &str, by: char) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut cell, mut quoted) = (vec![], vec![], String::new(), false);
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' if quoted || cell.is_empty() => quoted = !quoted,
            c if c == by && !quoted => row.push(std::mem::take(&mut cell)),
            '\n' | '\r' if !quoted => {
                row.push(std::mem::take(&mut cell));
                if row.iter().any(|c| !c.is_empty()) {
                    rows.push(std::mem::take(&mut row));
                }
                row.clear();
            }
            c => cell.push(c),
        }
    }
    row.push(cell);
    if row.iter().any(|c| !c.is_empty()) {
        rows.push(row);
    }
    rows
}

fn table(body: &str, name: &str) -> Option<Vec<List>> {
    let head = body.lines().next()?;
    let by = ['\t', ';', ','].into_iter().max_by_key(|c| (head.matches(*c).count(), *c == ','))?;
    let mut rows = cells(body, by).into_iter();
    let head: Vec<String> = rows.next()?.iter().map(|h| h.trim().to_lowercase()).collect();
    let column = |names: &[&str]| names.iter().find_map(|n| head.iter().position(|h| h == n));
    let title = column(&["track name", "title", "track title", "song", "song name", "name", "track"])?;
    let artist = column(&["artist name(s)", "artist name", "artist", "artists", "artist names"])?;
    let album = column(&["album name", "album", "album title"]);
    let length = column(&["duration (ms)", "track duration (ms)", "duration_ms", "duration", "time", "length", "total time"]);
    let group = column(&["playlist name", "playlist"]);
    let mut lists: Vec<(String, Vec<Song>)> = vec![];
    for r in rows {
        let get = |i: Option<usize>| i.and_then(|i| r.get(i)).map_or("", |s| s.trim());
        let Some(s) = song(get(Some(title)), get(Some(artist)), get(album), seconds(get(length)), String::new()) else { continue };
        let g = Some(get(group)).filter(|g| !g.is_empty()).unwrap_or(name);
        match lists.iter_mut().find(|(n, _)| n == g) {
            Some((_, songs)) => songs.push(s),
            None => lists.push((g.into(), vec![s])),
        }
    }
    Some(lists.into_iter().map(|(n, s)| list(&n, "File", s.into_iter())).collect())
}

/// "3:28", "208", or "208000" thousandths.
fn seconds(s: &str) -> u32 {
    if s.contains(':') {
        return s.split(':').fold(0, |t, p| t * 60 + p.trim().parse::<f64>().unwrap_or(0.0) as u32);
    }
    let n = s.parse::<f64>().unwrap_or(0.0);
    (if n > 10_000.0 { n / 1000.0 } else { n }) as u32
}

fn account(body: &str, name: &str) -> Vec<List> {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let read = |t: &Value| {
        let one = |keys: [&str; 2]| keys.iter().find_map(|k| t[*k].as_str()).unwrap_or_default().to_string();
        song(&one(["trackName", "track"]), &one(["artistName", "artist"]), &one(["albumName", "album"]), 0, String::new())
    };
    let mut out: Vec<List> = (v["playlists"].as_array().into_iter().flatten())
        .map(|p| list(p["name"].as_str().unwrap_or(name), "Spotify", p["items"].as_array().into_iter().flatten().filter_map(|i| read(&i["track"]))))
        .collect();
    if let Some(all) = v["tracks"].as_array() {
        out.push(list("Liked Songs", "Spotify", all.iter().filter_map(read)));
    }
    out
}

/// A library exported by Music or iTunes.
fn library(body: &str) -> Vec<List> {
    let v = plist(body);
    let read = |id: &str| {
        let t = &v["Tracks"][id];
        let text = |k: &str| t[k].as_str().unwrap_or_default();
        song(text("Name"), text("Artist"), text("Album"), (t["Total Time"].as_u64().unwrap_or(0) / 1000) as u32, String::new())
    };
    let ids = |p: &Value| p["Playlist Items"].as_array().into_iter().flatten().map(|i| i["Track ID"].to_string()).collect::<Vec<_>>();
    (v["Playlists"].as_array().into_iter().flatten())
        .filter(|p| p["Folder"] != true && p["Distinguished Kind"].is_null())
        .map(|p| list(if p["Master"] == true { "My Library" } else { p["Name"].as_str().unwrap_or_default() }, "Apple Music", ids(p).iter().filter_map(|i| read(i))))
        .collect()
}

/// Just enough of Apple's property lists: nested dicts and arrays of simple values.
fn plist(body: &str) -> Value {
    enum Open {
        Dict(Map<String, Value>, String),
        Array(Vec<Value>),
    }
    let unescape = |s: &str| {
        s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&#38;", "&").replace("&amp;", "&")
    };
    let mut open: Vec<Open> = vec![];
    let mut rest = body;
    while let Some(i) = rest.find('<') {
        let Some(end) = rest[i..].find('>').map(|e| i + e) else { break };
        let tag = &rest[i + 1..end];
        rest = &rest[end + 1..];
        let content = rest.split('<').next().unwrap_or_default();
        let value = match tag {
            "dict" => {
                open.push(Open::Dict(Map::new(), String::new()));
                continue;
            }
            "array" => {
                open.push(Open::Array(vec![]));
                continue;
            }
            "key" => {
                if let Some(Open::Dict(_, k)) = open.last_mut() {
                    *k = unescape(content);
                }
                continue;
            }
            "string" | "date" => json!(unescape(content)),
            "integer" | "real" => serde_json::from_str(content.trim()).unwrap_or_default(),
            "true/" => json!(true),
            "false/" => json!(false),
            "dict/" => json!({}),
            "array/" => json!([]),
            "/dict" | "/array" => match open.pop() {
                Some(Open::Dict(m, _)) => Value::Object(m),
                Some(Open::Array(a)) => Value::Array(a),
                None => return Value::Null,
            },
            _ => continue,
        };
        match open.last_mut() {
            Some(Open::Dict(m, k)) => drop(m.insert(std::mem::take(k), value)),
            Some(Open::Array(a)) => a.push(value),
            None => return value,
        }
    }
    Value::Null
}

/// The same song in the catalogue, whose names Soulseek users tend to follow.
pub fn resolve(s: &Song) -> Song {
    let lead = taste::lead(&s.artist);
    let found = catalog::exact(&s.title, &s.artist).or_else(|| (lead != s.artist).then(|| catalog::exact(&s.title, lead)).flatten());
    // A different length means a different recording; then trust the playlist.
    match found.filter(|f| s.secs == 0 || f.secs == 0 || f.secs.abs_diff(s.secs) <= 8) {
        Some(f) => Song { secs: if s.secs > 0 { s.secs } else { f.secs }, ..f },
        None => Song { artist: if s.artist.contains(" & ") || s.artist.contains(", ") { lead.into() } else { s.artist.clone() }, ..s.clone() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brief(l: &List) -> Vec<String> {
        l.songs.iter().map(|s| format!("{} / {} / {} / {}", s.title, s.artist, s.album, s.secs)).collect()
    }

    #[test]
    fn knows_links() {
        assert_eq!(page("https://open.spotify.com/intl-de/playlist/37i9dQ?si=1").unwrap().1, "https://open.spotify.com/embed/playlist/37i9dQ");
        assert_eq!(page("music.apple.com/us/playlist/my-mix/pl.u-abc123").unwrap().1, "https://music.apple.com/us/playlist/my-mix/pl.u-abc123");
        for bad in ["https://music.apple.com/library/playlist/p.abc", "https://open.spotify.com/track/1", "https://music.apple.com.evil.org/playlist/pl.1", "hello"] {
            assert!(page(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_tables() {
        let csv = "\u{feff}\"Track Name\",\"Album Name\",\"Artist Name(s)\",\"Duration (ms)\"\n\"Say \"\"Hi\"\"\",\"A, B\",\"One;Two\",\"208000\"\n\nSunflower - Spider-Man: Into the Spider-Verse,X,Post Malone,158000\nPoster Boy - Live,,2hollis,1000000\n";
        let l = text("mix.csv", csv).unwrap();
        assert_eq!((l.len(), l[0].name.as_str()), (1, "mix"));
        assert_eq!(brief(&l[0]), ["Say \"Hi\" / One, Two / A, B / 208", "Sunflower / Post Malone / X / 158", "Poster Boy - Live / 2hollis /  / 1000"]);
        let many = text("x.csv", "Track name,Artist name,Album,Playlist name\na,b,c,One\nd,e,f,Two\n").unwrap();
        assert_eq!(many.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["One", "Two"]);
        assert_eq!(brief(&text("Party.txt", "Name\tArtist\tAlbum\tTime\nA\tB\tC\t3:28\n").unwrap()[0]), ["A / B / C / 208"]);
        assert_eq!(brief(&text("l.txt", "2hollis - poster boy\nnonsense\n").unwrap()[0]), ["poster boy / 2hollis /  / 0"]);
        assert!(text("x.txt", "nothing here").is_err());
    }

    #[test]
    fn reads_a_music_library() {
        let xml = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>Tracks</key><dict><key>12</key><dict><key>Track ID</key><integer>12</integer><key>Name</key><string>Rock &#38; Roll</string><key>Artist</key><string>Led Zeppelin</string><key>Total Time</key><integer>220000</integer></dict></dict><key>Playlists</key><array><dict><key>Name</key><string>Library</string><key>Master</key><true/><key>Playlist Items</key><array><dict><key>Track ID</key><integer>12</integer></dict></array></dict><dict><key>Name</key><string>Empty</string></dict></array></dict></plist>";
        let l = text("Library.xml", xml).unwrap();
        assert_eq!((l.len(), l[0].name.as_str()), (1, "My Library"));
        assert_eq!(brief(&l[0]), ["Rock & Roll / Led Zeppelin /  / 220"]);
    }

    #[test]
    fn reads_pages() {
        let s = "<script id=\"__NEXT_DATA__\" type=\"application/json\">{\"props\":{\"pageProps\":{\"state\":{\"data\":{\"entity\":{\"type\":\"playlist\",\"name\":\"P\",\"trackList\":[{\"title\":\"See You Again\",\"subtitle\":\"Tyler, The Creator,\u{a0}Kali Uchis\",\"duration\":180387}]}}}}}}</script>";
        assert_eq!(brief(&spotify(s).unwrap()), ["See You Again / Tyler, The Creator /  / 180"]);
        let a = "<script type=\"application/json\" id=\"serialized-server-data\">{\"data\":[{\"data\":{\"sections\":[{\"itemKind\":\"containerDetailHeaderLockup\",\"items\":[{\"title\":\"My Mix\"}]},{\"itemKind\":\"trackLockup\",\"items\":[{\"title\":\"Housewife\",\"artistName\":\"Tate McRae\",\"duration\":208810,\"tertiaryLinks\":[{\"title\":\"Housewife - Single\"}]}]},{\"itemKind\":\"containerDetailTracklistFooterLockup\",\"items\":[{\"description\":\"140 Songs, 8 hours\"}]}]}}]}</script>";
        let l = apple(a).unwrap();
        assert_eq!((l.name.as_str(), l.total), ("My Mix", 140));
        assert_eq!(brief(&l), ["Housewife / Tate McRae / Housewife / 208"]);
    }
}
