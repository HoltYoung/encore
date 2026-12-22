//! What someone likes, and what they might like next. Pure rules: no network, no
//! files, so every decision can be tested.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::catalog::{Artist, Song, is_junk};
use crate::library::fnv;
use crate::matching::{fold, squash};

pub const DAY: u64 = 86_400;

/// A song someone moved on from.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Listen {
    pub at: u64,
    pub id: String,
    pub artist: String,
    pub part: f64,
    pub skipped: bool,
}

/// What the catalogue says about an artist, kept for a while.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Known {
    pub artist: Artist,
    /// Closest first.
    pub related: Vec<Artist>,
    pub radio: Vec<Song>,
    pub top: Vec<Song>,
    pub at: u64,
    /// Whether related and radio were looked up, or only top songs.
    pub full: bool,
}

/// A song worth hearing, and why.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Pick {
    #[serde(flatten)]
    pub song: Song,
    pub why: String,
    #[serde(default)]
    pub score: f64,
    /// By an artist already listened to.
    #[serde(default)]
    pub familiar: bool,
}

/// The first of several credited artists.
pub fn lead(artist: &str) -> &str {
    let cut = [", ", " & ", " feat", " ft.", " x ", ";", "/"].iter().filter_map(|m| artist.find(m)).min();
    artist[..cut.unwrap_or(artist.len())].trim()
}

/// Halves every `half` days.
pub fn fade(now: u64, at: u64, half: f64) -> f64 {
    0.5f64.powf(now.saturating_sub(at) as f64 / DAY as f64 / half)
}

/// One song's part in someone's taste.
pub struct Evidence<'a> {
    pub artist: &'a str,
    pub plays: u32,
    pub last: u64,
    pub loved: bool,
    pub owned: bool,
}

#[derive(Clone, Debug)]
pub struct Liked {
    pub key: String,
    pub name: String,
    /// 0 to 1, relative to the favourite.
    pub weight: f64,
}

/// Artists by how much they are liked right now, most first.
pub fn liked<'a>(songs: impl Iterator<Item = Evidence<'a>>, listens: &[Listen], now: u64) -> Vec<Liked> {
    struct Sum {
        name: String,
        plays: f64,
        owned: f64,
        loved: f64,
        skips: f64,
    }
    let mut sums: HashMap<String, Sum> = HashMap::new();
    for e in songs {
        let name = lead(e.artist);
        let key = squash(name);
        if key.is_empty() || matches!(key.as_str(), "unknownartist" | "variousartists" | "various") {
            continue;
        }
        let s = sums.entry(key).or_insert_with(|| Sum { name: name.into(), plays: 0.0, owned: 0.0, loved: 0.0, skips: 0.0 });
        // The tenth play says less than the second.
        s.plays += (1.0 + e.plays as f64).ln() * (0.3 + 0.7 * fade(now, e.last, 30.0));
        s.owned += e.owned as u32 as f64;
        s.loved += e.loved as u32 as f64;
    }
    for l in listens.iter().filter(|l| l.skipped) {
        if let Some(s) = sums.get_mut(&squash(lead(&l.artist))) {
            s.skips += (1.0 - l.part) * fade(now, l.at, 20.0);
        }
    }
    let mut out: Vec<Liked> = sums
        .into_iter()
        .map(|(key, s)| Liked { key, name: s.name, weight: s.plays + 0.35 * s.owned.sqrt() + 1.2 * s.loved.sqrt() - 0.5 * s.skips })
        .filter(|l| l.weight > 0.0)
        .collect();
    out.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| a.key.cmp(&b.key)));
    let most = out.first().map_or(1.0, |l| l.weight);
    for l in &mut out {
        // Flattened, so one obsession does not drown out everything else.
        l.weight = (l.weight / most).sqrt();
    }
    out
}

pub struct Vote {
    pub artist: Artist,
    pub score: f64,
    /// Liked artists that point here, strongest first.
    pub by: Vec<String>,
}

/// Fan archives, leak dumps and the like carry a liked artist's name in their own.
fn impostor(key: &str, liked: &[Liked]) -> bool {
    liked.iter().any(|l| l.key.len() >= 4 && key != l.key && (key.starts_with(&l.key) || key.ends_with(&l.key)))
}

/// Artists that liked artists lead to. Being near several counts for much more
/// than being near one.
pub fn votes(liked: &[Liked], known: &HashMap<String, Known>) -> Vec<Vote> {
    let already: HashSet<&str> = liked.iter().map(|l| l.key.as_str()).collect();
    let mut all: HashMap<String, (Artist, Vec<(f64, String)>)> = HashMap::new();
    for l in liked {
        let Some(k) = known.get(&l.key) else { continue };
        for (rank, a) in k.related.iter().enumerate() {
            let key = squash(&a.name);
            if already.contains(key.as_str()) || impostor(&key, liked) {
                continue;
            }
            all.entry(key).or_insert_with(|| (a.clone(), vec![])).1.push((l.weight / (1.0 + 0.1 * rank as f64), l.name.clone()));
        }
    }
    let mut out: Vec<Vote> = all
        .into_values()
        .map(|(artist, mut from)| {
            from.sort_by(|a, b| b.0.total_cmp(&a.0));
            let sum: f64 = from.iter().map(|f| f.0).sum();
            Vote { artist, score: sum * (1.0 + 0.4 * (from.len() - 1) as f64), by: from.into_iter().map(|f| f.1).collect() }
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.artist.name.cmp(&b.artist.name)));
    out
}

pub fn because(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => format!("Because you play {a}"),
        [a, b, ..] => format!("Because you play {a} and {b}"),
    }
}

/// A steady "random" number from 0 to 1.
pub fn chance(what: &str, salt: u64) -> f64 {
    let mut h = fnv(what.as_bytes()) ^ salt.wrapping_mul(0x9e3779b97f4a7c15);
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d049bb133111eb);
    ((h ^ (h >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}

/// Versions that make poor recommendations even when the song is good.
fn odd_version(title: &str) -> bool {
    let t = format!(" {} ", fold(title));
    [" live ", " remix ", " instrumental ", " slowed ", " sped up ", " acapella ", " commentary ", " interlude ", " skit ", " demo "]
        .iter()
        .any(|w| t.contains(w))
        || is_junk(title)
}

/// Every song worth suggesting, best first. `skip` rules out what is owned,
/// heard or disliked; `salt` varies the mix from week to week.
pub fn candidates(
    liked: &[Liked],
    votes: &[Vote],
    known: &HashMap<String, Known>,
    skip: impl Fn(&Song) -> bool,
    salt: u64,
) -> Vec<Pick> {
    let mut all: HashMap<String, Pick> = HashMap::new();
    let mine: HashMap<&str, &Liked> = liked.iter().map(|l| (l.key.as_str(), l)).collect();
    let mut add = |song: &Song, score: f64, why: &dyn Fn() -> String| {
        let by = squash(lead(&song.artist));
        if odd_version(&song.title) || song.secs < 60 || song.secs > 900 || impostor(&by, liked) || skip(song) {
            return;
        }
        // However it was found, a song by a liked artist is more of the same.
        let known = mine.get(by.as_str());
        let why = || known.map_or_else(why, |l| format!("More from {}", l.name));
        let familiar = known.is_some();
        match all.get_mut(&song.key) {
            // Turning up in several places is a good sign.
            Some(p) => p.score = p.score.max(score) + 0.25 * p.score.min(score),
            None => {
                all.insert(song.key.clone(), Pick { song: song.clone(), why: why(), score, familiar });
            }
        }
    };
    let best = votes.first().map_or(1.0, |v| v.score);
    let rated: HashMap<String, &Vote> = votes.iter().map(|v| (squash(&v.artist.name), v)).collect();
    for v in votes {
        let Some(k) = known.get(&squash(&v.artist.name)) else { continue };
        for (n, s) in k.top.iter().take(12).enumerate() {
            add(s, v.score / best / (1.0 + 0.06 * n as f64), &|| because(&v.by));
        }
    }
    for l in liked {
        let Some(k) = known.get(&l.key) else { continue };
        for (n, s) in k.top.iter().enumerate() {
            add(s, 0.75 * l.weight / (1.0 + 0.04 * n as f64), &String::new);
        }
        for s in &k.radio {
            let by = squash(lead(&s.artist));
            if let Some(m) = mine.get(by.as_str()) {
                add(s, 0.75 * m.weight, &String::new);
            } else {
                let near = rated.get(&by).map_or(0.0, |v| v.score / best);
                add(s, 0.45 * l.weight + 0.4 * near, &|| because(std::slice::from_ref(&l.name)));
            }
        }
    }
    let mut out: Vec<Pick> = all.into_values().collect();
    for p in &mut out {
        p.score *= 0.8 + 0.4 * chance(&p.song.key, salt);
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.song.key.cmp(&b.song.key)));
    out
}

/// Put together a list that is good as a whole: no artist too often, mostly new
/// names with some familiar ones, and a few outsiders to keep it from closing in.
pub fn choose(all: &[Pick], n: usize, per_artist: usize, salt: u64) -> Vec<Pick> {
    let mut taken: Vec<Pick> = vec![];
    let mut count: HashMap<String, usize> = HashMap::new();
    let mut take = |p: &Pick, taken: &mut Vec<Pick>, familiar_limit: usize| {
        let artist = squash(lead(&p.song.artist));
        let c = count.entry(artist).or_default();
        let familiar = taken.iter().filter(|t| t.familiar).count();
        if *c >= per_artist || taken.iter().any(|t| t.song.key == p.song.key) || (p.familiar && familiar >= familiar_limit) {
            return false;
        }
        *c += 1;
        taken.push(p.clone());
        true
    };
    let outsiders = n / 8;
    for p in all {
        if taken.len() + outsiders >= n {
            break;
        }
        take(p, &mut taken, n.div_ceil(3));
    }
    // Outsiders: anything from the lower half, picked by chance.
    let mut rest: Vec<&Pick> = all.iter().skip(all.len() / 2).filter(|p| !p.familiar).collect();
    rest.sort_by(|a, b| chance(&a.song.key, salt ^ 7).total_cmp(&chance(&b.song.key, salt ^ 7)));
    for p in rest.into_iter().chain(all) {
        if taken.len() >= n {
            break;
        }
        take(p, &mut taken, n);
    }
    // Spread artists out, keeping roughly the order.
    let mut out: Vec<Pick> = vec![];
    while !taken.is_empty() {
        let recent: Vec<String> = out.iter().rev().take(2).map(|p| squash(lead(&p.song.artist))).collect();
        let i = taken.iter().position(|p| !recent.contains(&squash(lead(&p.song.artist)))).unwrap_or(0);
        out.push(taken.remove(i));
    }
    out
}

/// How closely two artists are related, 0 to 1.
pub fn near(a: &str, b: &str, known: &HashMap<String, Known>) -> f64 {
    let (a, b) = (squash(lead(a)), squash(lead(b)));
    if a == b {
        return 0.7;
    }
    let one_way = |x: &str, y: &str| {
        let rank = known.get(x)?.related.iter().position(|r| squash(&r.name) == y)?;
        Some(1.0 / (1.0 + 0.05 * rank as f64))
    };
    let direct = one_way(&a, &b).into_iter().chain(one_way(&b, &a)).fold(0.0, f64::max);
    if direct > 0.0 {
        return direct;
    }
    // Neighbours in common still say something.
    let shared = |k: &Known| k.related.iter().map(|r| squash(&r.name)).collect::<HashSet<_>>();
    match (known.get(&a), known.get(&b)) {
        (Some(x), Some(y)) => (shared(x).intersection(&shared(y)).count() as f64 / 10.0).min(0.6),
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn artist(name: &str) -> Artist {
        Artist { id: fnv(name.as_bytes()), name: name.into(), art: String::new() }
    }
    fn song(title: &str, by: &str) -> Song {
        Song { key: crate::catalog::key(title, by), title: title.into(), artist: by.into(), secs: 180, ..Default::default() }
    }
    fn ev(artist: &str, plays: u32, days: u64) -> Evidence<'_> {
        Evidence { artist, plays, last: NOW - days * DAY, loved: false, owned: true }
    }
    fn world() -> HashMap<String, Known> {
        let mut w = HashMap::new();
        for (name, near) in [("Jane", ["Kmoe", "Both", "Hellp"]), ("Hollis", ["Nate", "Both", "Bladee"])] {
            let known = Known {
                artist: artist(name),
                related: near.map(artist).to_vec(),
                top: (0..8).map(|i| song(&format!("{name} hit {i}"), name)).collect(),
                full: true,
                ..Default::default()
            };
            w.insert(squash(name), known);
            for n in near {
                let top = (0..8).map(|i| song(&format!("{n} song {i}"), n)).collect();
                w.insert(squash(n), Known { artist: artist(n), top, ..Default::default() });
            }
        }
        w
    }

    #[test]
    fn recent_plays_count_most_and_skips_count_against() {
        let l = liked([ev("Old Love", 20, 400), ev("Now", 12, 1), ev("Owned Only", 0, 0)].into_iter(), &[], NOW);
        assert_eq!(l.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["Now", "Old Love", "Owned Only"]);
        assert_eq!(l[0].weight, 1.0);
        let skips: Vec<Listen> =
            (0..9).map(|i| Listen { at: NOW - i, id: "x".into(), artist: "Now".into(), part: 0.05, skipped: true }).collect();
        let l = liked([ev("Old Love", 20, 400), ev("Now", 12, 1)].into_iter(), &skips, NOW);
        assert_eq!(l[0].name, "Old Love");
        assert_eq!(lead("Jane Remover, Danny Brown"), "Jane Remover");
    }

    #[test]
    fn an_artist_near_two_favourites_beats_the_nearest_to_one() {
        let l = liked([ev("Jane", 5, 1), ev("Hollis", 5, 1)].into_iter(), &[], NOW);
        let v = votes(&l, &world());
        assert_eq!((v[0].artist.name.as_str(), v[0].by.len()), ("Both", 2));
        assert_eq!(because(&v[0].by), "Because you play Hollis and Jane");
    }

    #[test]
    fn mixes_are_varied_and_leave_out_the_unwanted() {
        let l = liked([ev("Jane", 5, 1), ev("Hollis", 5, 1)].into_iter(), &[], NOW);
        let w = world();
        let v = votes(&l, &w);
        let c = candidates(&l, &v, &w, |s| s.artist == "Bladee" || s.title == "Both song 0", 1);
        assert!(c.iter().all(|p| p.song.artist != "Bladee" && p.song.title != "Both song 0"));
        let mix = choose(&c, 14, 3, 1);
        assert_eq!(mix.len(), 14);
        for a in ["Jane", "Hollis", "Both", "Nate"] {
            assert!(mix.iter().filter(|p| p.song.artist == a).count() <= 3, "{a}");
        }
        assert!(mix.iter().filter(|p| p.familiar).count() <= 5);
        assert!(mix.windows(2).all(|w| w[0].song.artist != w[1].song.artist));
        let titles = |salt| choose(&candidates(&l, &v, &w, |_| false, salt), 8, 2, salt).iter().map(|p| p.song.title.clone()).collect::<Vec<_>>();
        assert_eq!(titles(1), titles(1));
        assert_ne!(titles(1), titles(2));
    }

    #[test]
    fn odd_versions_are_not_suggested() {
        assert!(odd_version("Magnolia (Live)") && odd_version("Magnolia - Slowed") && !odd_version("Alive"));
    }

    #[test]
    fn fan_accounts_and_hidden_favourites_are_recognised() {
        let l = liked([ev("Jane", 5, 1), ev("Hollis", 5, 1)].into_iter(), &[], NOW);
        let mut w = world();
        w.get_mut("jane").unwrap().related.insert(0, artist("Hollis Archive"));
        w.get_mut("both").unwrap().top.push(song("a duet", "Hollis & Both"));
        w.get_mut("jane").unwrap().radio.push(song("a leak", "Hollis Archive"));
        let v = votes(&l, &w);
        assert!(v.iter().all(|v| v.artist.name != "Hollis Archive"));
        let c = candidates(&l, &v, &w, |_| false, 1);
        assert!(c.iter().all(|p| p.song.title != "a leak"));
        let duet = c.iter().find(|p| p.song.title == "a duet").unwrap();
        assert!(duet.familiar && duet.why == "More from Hollis");
    }

    #[test]
    fn closeness() {
        let w = world();
        assert!(near("Jane", "Kmoe", &w) > near("Jane", "Hollis", &w));
        assert!(near("Jane", "Hollis", &w) > 0.0);
        assert_eq!(near("Jane", "Nobody", &w), 0.0);
    }
}
