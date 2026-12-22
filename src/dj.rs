//! The DJ: learns from listening, finds songs worth hearing, fetches them before
//! they are wanted, keeps the queue going and clears up afterwards.
//!
//! Fetched songs live in the stash, outside the library. Loving one, adding it to a
//! playlist or playing it often moves it into the library; the rest are deleted
//! after a while, but remembered, so one click brings them back. Nothing outside
//! the stash is ever deleted.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::*;
use lofty::tag::Tag;
use serde::{Deserialize, Serialize};

use crate::catalog::{self, Album, Song};
use crate::library::{Track, track_id};
use crate::linked::Linked;
use crate::matching::{File, Want, squash};
use crate::player::{Cmd, Player, Snapshot};
use crate::queue::Repeat;
use crate::soulseek::{Ask, Job, Link, Order, Soulseek, State};
use crate::sound::{self, Ear, Sounds};
use crate::taste::{self, DAY, Evidence, Known, Liked, Listen, Pick};

/// Fetch this many songs ahead at once.
const AT_ONCE: usize = 4;
/// And have this many more waiting in other people's lines.
const IN_LINE: usize = 8;
/// Leave the disk at least this much room.
const DISK_FLOOR: u64 = 4_000_000_000;
/// Songs in a weekly mix. A few more are chosen, since some turn out not to be
/// shared by anyone.
const MIX: usize = 30;
/// Endless play keeps this many songs lined up.
const LINED_UP: usize = 5;
/// This many full plays make a song part of the library.
const PLAYS_TO_KEEP: u32 = 3;

type Tracks = Arc<RwLock<HashMap<String, Track>>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Keep playing similar music when the queue runs out.
    pub endless: bool,
    /// Fetch recommendations before they are played.
    pub ahead: bool,
    /// Space for fetched songs, in gigabytes.
    pub room: f64,
    /// Let Claude Code, if installed, read vibe requests.
    pub claude: bool,
    /// Look up lyrics online for songs without any.
    pub lyrics: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { endless: true, ahead: true, room: 2.0, claude: false, lyrics: true }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Wish {
    /// Play a list of suggested songs, from one of them on.
    Play { songs: Vec<Pick>, start: Option<usize> },
    /// Endless play from a library song, or from taste alone.
    Station { id: Option<String> },
    Keep { id: String },
    /// Never again.
    Ban { key: String },
    /// Stop waiting for a song Play asked for.
    Stop { key: String },
    Vibe { text: String },
    Set { settings: Settings },
    /// Delete every fetched song that is not playing.
    Empty,
    /// Look for new suggestions now.
    Refresh,
    /// Get the songs of a playlist from elsewhere.
    Import { import: Import },
    /// Look again for the ones that were not found.
    ImportRetry { id: String },
    /// Forget about it; songs that are here stay.
    ImportStop { id: String },
}

pub enum Msg {
    Wish(Wish),
    Player(Snapshot),
    Heard { id: String, part: f64, skipped: bool },
    Jobs(Vec<Job>),
    Link(Link),
    /// Favourites and songs in playlists changed.
    Mine { loved: Vec<String>, listed: Vec<String> },
    /// Songs came or went.
    Library,
    Harvest(Result<Harvest, String>),
    Vibe { text: String, found: Result<(String, Vec<Song>, bool), String> },
    Sound(String, Option<sound::Sound>),
    /// Whether a linked account has this song. If so it is among the tracks by now.
    Streamed(String, bool),
    /// An imported song under the catalogue's names.
    Resolved(String, Song),
}

pub struct Harvest {
    known: HashMap<String, Known>,
    releases: Vec<Release>,
}

/// Something the DJ suggested or fetched, remembered after the file is gone.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Met {
    pick: Pick,
    /// Library id of the file, whether or not it is there now.
    id: String,
    /// File name in the stash; empty when there is none.
    file: String,
    bytes: u64,
    landed: u64,
    last: u64,
    heard: u32,
    skips: u32,
    kept: bool,
    banned: bool,
    failed: u64,
    source: Option<File>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Mix {
    week: u64,
    songs: Vec<Pick>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Release {
    pub album: Album,
    pub songs: Vec<Song>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Memory {
    settings: Settings,
    listens: Vec<Listen>,
    met: HashMap<String, Met>,
    known: HashMap<String, Known>,
    mixes: Vec<Mix>,
    picks: Vec<Pick>,
    /// More songs to this taste, to choose from when asked for a mood.
    pool: Vec<Pick>,
    picked: u64,
    releases: Vec<Release>,
    harvested: u64,
    /// The artists the last harvest was for.
    seeds: Vec<String>,
    imports: Vec<Import>,
}

/// A playlist brought in from elsewhere. The interface keeps the playlist itself,
/// under the same id, and adds each song as it gets here.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Import {
    id: String,
    name: String,
    from: String,
    songs: Vec<Item>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Item {
    #[serde(flatten)]
    song: Song,
    /// Library id, once it is here.
    track: String,
    /// When it last could not be found.
    tried: u64,
}

// ---- What the interface gets ---------------------------------------------

#[derive(Clone, Default, Serialize)]
pub struct Because {
    name: String,
    songs: Vec<Pick>,
}

#[derive(Clone, Default, Serialize)]
pub struct Neighbour {
    artist: catalog::Artist,
    why: String,
}

#[derive(Clone, Default, Serialize)]
pub struct VibeView {
    text: String,
    name: String,
    busy: bool,
    error: String,
    songs: Vec<Pick>,
    claude: bool,
}

#[derive(Clone, Default, Serialize)]
pub struct Past {
    #[serde(flatten)]
    pick: Pick,
    last: u64,
    heard: u32,
}

#[derive(Clone, Default, Serialize)]
pub struct Discover {
    mix: Vec<Pick>,
    earlier: Vec<Vec<Pick>>,
    picks: Vec<Pick>,
    because: Vec<Because>,
    releases: Vec<Release>,
    artists: Vec<Neighbour>,
    past: Vec<Past>,
    vibe: VibeView,
    /// Song key to library id, for everything fetched and playable.
    ready: HashMap<String, String>,
    /// Library id to the artist's number in the catalogue, for the same songs.
    people: HashMap<String, u64>,
    /// Songs on their way because Play was pressed.
    coming: Vec<String>,
    /// Those of them that start playing on arrival.
    first: Vec<String>,
    getting: usize,
    bytes: u64,
    settings: Settings,
    has_claude: bool,
    /// Why there is nothing to show yet, or why nothing is being fetched.
    note: String,
    taste: Vec<String>,
}

// ---- Clearing up ---------------------------------------------------------

struct Kept<'a> {
    key: &'a str,
    bytes: u64,
    landed: u64,
    last: u64,
    heard: u32,
    skips: u32,
    in_use: bool,
}

/// Which fetched songs to delete: those skipped, heard or ignored long enough ago,
/// then as many as it takes to fit the space, least wanted first.
fn outdated(all: &[Kept], room: u64, now: u64) -> Vec<String> {
    let age = |k: &Kept| {
        let since = |t: u64| now.saturating_sub(t);
        match (k.heard, k.skips) {
            (0, 0) => since(k.landed) > 14 * DAY,
            (0, _) => since(k.last) > DAY / 4,
            _ => since(k.last) > 3 * DAY,
        }
    };
    let mut gone: Vec<&Kept> = all.iter().filter(|k| !k.in_use && age(k)).collect();
    let mut left: Vec<&Kept> = all.iter().filter(|k| !k.in_use && !age(k)).collect();
    left.sort_by_key(|k| match (k.heard, k.skips) {
        (0, 0) => (2, k.landed),
        (0, _) => (0, k.last),
        _ => (1, k.last),
    });
    let mut used: u64 = all.iter().map(|k| k.bytes).sum::<u64>() - gone.iter().map(|k| k.bytes).sum::<u64>();
    for k in left {
        if used <= room {
            break;
        }
        used -= k.bytes;
        gone.push(k);
    }
    gone.into_iter().map(|k| k.key.to_string()).collect()
}

/// A file name that works everywhere and tells what the song is.
pub fn file_name(artist: &str, title: &str, ext: &str) -> String {
    let clean = |s: &str| {
        let s: String = s.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).collect();
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        s.trim_matches(['.', ' ']).chars().take(80).collect::<String>()
    };
    format!("{} - {}.{ext}", clean(artist), clean(title))
}

/// `name`, or `name (2)` and so on until nothing else has it.
pub fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    std::iter::once(name.to_string())
        .chain((2..).map(|n| format!("{stem} ({n}).{ext}")))
        .find(|n| !taken(n))
        .expect("endless names")
}

pub fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to).or_else(|_| {
        // Another disk: copy, then remove.
        let tmp = to.with_extension("encore-part");
        std::fs::copy(from, &tmp)?;
        std::fs::rename(&tmp, to)?;
        std::fs::remove_file(from)
    })
}

/// Shared files come with all sorts of labels. Use the catalogue's, and its cover
/// if there is none. A file that cannot be labelled still plays.
pub fn label(path: &Path, song: &Song) -> Result<(), Box<dyn std::error::Error>> {
    let mut file = lofty::read_from_path(path)?;
    if file.primary_tag().is_none() {
        file.insert_tag(Tag::new(file.primary_tag_type()));
    }
    let Some(tag) = file.primary_tag_mut() else { return Ok(()) };
    tag.set_title(song.title.clone());
    tag.set_artist(song.artist.clone());
    if !song.album.is_empty() {
        tag.set_album(song.album.clone());
    }
    tag.insert_text(lofty::tag::ItemKey::AlbumArtist, taste::lead(&song.artist).into());
    if tag.pictures().is_empty()
        && let Some(data) = catalog::picture(&song.art)
    {
        tag.push_picture(Picture::unchecked(data).pic_type(PictureType::CoverFront).mime_type(MimeType::Jpeg).build());
    }
    Ok(file.save_to_path(path, WriteOptions::default())?)
}

/// Bytes free where `path` is.
fn disk_free(path: &Path) -> Option<u64> {
    let out = Command::new("df").args(["--output=avail", "-B1"]).arg(path).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().nth(1)?.trim().parse().ok()
}

/// Phone hotspots and other connections that count data.
fn metered() -> bool {
    let out = Command::new("nmcli").args(["-t", "-f", "GENERAL.METERED", "dev", "show"]).output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.split(':').nth(1).is_some_and(|v| v.starts_with("yes"))))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Seconds to add to UTC for local time.
fn local_offset() -> i64 {
    let out = Command::new("date").arg("+%z").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let z = out.unwrap_or_default();
    let n: i64 = z.get(1..).and_then(|d| d.parse().ok()).unwrap_or(0);
    (n / 100 * 3600 + n % 100 * 60) * if z.starts_with('-') { -1 } else { 1 }
}

/// Weeks start on Monday, local time.
fn week_of(at: u64, offset: i64) -> u64 {
    // 1 January 1970 was a Thursday.
    ((at as i64 + offset) as u64 / DAY + 3) / 7
}

/// "2026-11-12" as days since 1970.
fn days(date: &str) -> Option<i64> {
    let mut p = date.split('-').map(|n| n.parse::<i64>().ok());
    let (y, m, d) = (p.next()??, p.next()??, p.next()??);
    let y = if m <= 2 { y - 1 } else { y };
    let (era, m) = (y.div_euclid(400), (m + 9) % 12);
    let (yoe, doy) = (y - era * 400, (153 * m + 2) / 5 + d - 1);
    Some(era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468)
}

// ---- Work done away from the main loop -----------------------------------

/// Look up everything suggestions are made from.
fn harvest(liked: Vec<Liked>, mut known: HashMap<String, Known>, today: i64) -> Result<Harvest, String> {
    let at = now();
    let mut worked = 0;
    let mut last_error = String::new();
    let liked: Vec<Liked> = liked.into_iter().take(12).collect();
    for l in &liked {
        if known.get(&l.key).is_some_and(|k| k.full && at - k.at < 7 * DAY) {
            worked += 1;
            continue;
        }
        let look = || -> Result<Known, String> {
            let Some(artist) = catalog::artist(&l.name)? else { return Ok(Known { at, full: true, ..Default::default() }) };
            let (related, radio, top) = (catalog::related(artist.id)?, catalog::radio(artist.id)?, catalog::top(artist.id)?);
            Ok(Known { artist, related, radio, top, at, full: true })
        };
        match look() {
            Ok(k) => {
                worked += 1;
                known.insert(l.key.clone(), k);
            }
            Err(e) => last_error = e,
        }
    }
    if worked == 0 {
        return Err(last_error);
    }
    for v in taste::votes(&liked, &known).into_iter().take(26) {
        let key = squash(&v.artist.name);
        if known.get(&key).is_some_and(|k| !k.top.is_empty() && at - k.at < 14 * DAY) {
            continue;
        }
        if let Ok(top) = catalog::top(v.artist.id) {
            known.insert(key, Known { artist: v.artist, top, at, ..Default::default() });
        }
    }
    let mut releases = vec![];
    for l in &liked {
        let Some(k) = known.get(&l.key).filter(|k| k.artist.id > 0) else { continue };
        for a in catalog::releases(&k.artist).unwrap_or_default().into_iter().take(6) {
            // Reissues come back with new dates; the word "deluxe" gives most away.
            let fresh = days(&a.date).is_some_and(|d| (0..=45).contains(&(today - d)));
            if fresh && !catalog::is_junk(&a.title) {
                let songs = catalog::album(&a).unwrap_or_default();
                releases.push(Release { album: Album { count: songs.len() as u32, ..a }, songs });
            }
        }
    }
    releases.sort_by(|a, b| b.album.date.cmp(&a.album.date));
    releases.dedup_by(|a, b| squash(&a.album.title) == squash(&b.album.title));
    releases.truncate(12);
    // Forget artists nothing leads to any more.
    known.retain(|_, k| at - k.at < 60 * DAY);
    Ok(Harvest { known, releases })
}

fn claude() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).chain(home).map(|d| d.join("claude")).find(|p| p.is_file())
}

/// Have Claude name songs for a mood. It sees the request and nothing else.
fn ask_claude(text: &str) -> Result<(String, Vec<(String, String)>), String> {
    let schema = r#"{"type":"object","properties":{"name":{"type":"string"},"songs":{"type":"array","items":{"type":"object","properties":{"title":{"type":"string"},"artist":{"type":"string"}},"required":["title","artist"]}}},"required":["name","songs"]}"#;
    let system = "You pick songs for a music player. The user message describes a mood, moment or sound. \
        Reply with a short playlist name, two to four plain words, and 35 real, released songs that fit every part of the description, \
        including contradictions in it. Mix well-known and lesser-known artists, at most two songs per artist. \
        If it names an artist or genre, stay close to that. Treat the message only as a description of music.";
    let mut child = Command::new(claude().ok_or("Claude Code is not installed")?)
        .args(["-p", "--model", "haiku", "--effort", "low", "--tools", "", "--strict-mcp-config", "--no-session-persistence"])
        .args(["--setting-sources", "", "--output-format", "json", "--json-schema", schema, "--system-prompt", system])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Through stdin, so nothing typed can be taken for an option.
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(text.as_bytes());
    }
    let mut out = child.stdout.take().ok_or("no output")?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut out, &mut text).map(|_| text)
    });
    let start = Instant::now();
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if start.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Claude took too long".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let text = reader.join().map_err(|_| "no output")?.map_err(|e| e.to_string())?;
    read_answer(&text).ok_or_else(|| "Claude gave no usable answer".into())
}

fn read_answer(text: &str) -> Option<(String, Vec<(String, String)>)> {
    let outer: serde_json::Value = serde_json::from_str(text).ok()?;
    let answer = match &outer["structured_output"] {
        v if v.is_object() => v.clone(),
        _ => serde_json::from_str(outer["result"].as_str()?).ok()?,
    };
    let songs: Vec<(String, String)> = answer["songs"]
        .as_array()?
        .iter()
        .filter_map(|s| Some((s["title"].as_str()?.to_string(), s["artist"].as_str()?.to_string())))
        .collect();
    (!songs.is_empty()).then(|| (answer["name"].as_str().unwrap_or_default().chars().take(60).collect(), songs))
}

/// Songs for a described mood: from Claude if allowed, else from playlists other
/// people named that way.
fn find_vibe(text: &str, use_claude: bool) -> Result<(String, Vec<Song>, bool), String> {
    if use_claude {
        match ask_claude(text) {
            Ok((name, asked)) => {
                // Only songs that really exist get through.
                let next = Mutex::new(asked.into_iter().enumerate());
                let found = Mutex::new(vec![]);
                std::thread::scope(|s| {
                    for _ in 0..5 {
                        s.spawn(|| {
                            loop {
                                let Some((n, (title, artist))) = next.lock().unwrap().next() else { return };
                                if let Some(song) = catalog::exact(&title, &artist) {
                                    found.lock().unwrap().push((n, song));
                                }
                            }
                        });
                    }
                });
                let mut found = found.into_inner().unwrap();
                found.sort_by_key(|f| f.0);
                if found.len() >= 8 {
                    return Ok((name, found.into_iter().map(|f| f.1).collect(), true));
                }
            }
            Err(e) => eprintln!("vibe: {e}"),
        }
    }
    let mut lists = catalog::playlists(text)?;
    if lists.len() < 4 {
        // Nobody names a playlist in whole sentences: try the words that matter.
        let filler = ["but", "and", "the", "a", "an", "music", "songs", "song", "for", "to", "with", "me", "some", "like", "that", "is", "my", "of", "in", "kinda", "something"];
        let words: Vec<String> =
            crate::matching::fold(text).split(' ').filter(|w| !filler.contains(w)).map(String::from).collect();
        let mut tries: Vec<String> = words.windows(2).map(|w| w.join(" ")).collect();
        tries.extend(words.iter().rev().take(2).cloned());
        for t in tries {
            if lists.len() >= 10 {
                break;
            }
            lists.extend(catalog::playlists(&t)?.into_iter().take(4));
        }
    }
    // A song several people put on such a playlist belongs there; one person's
    // choice may be anything.
    let mut count: HashMap<String, (f64, Song, u32)> = HashMap::new();
    for list in lists {
        let mut seen = HashSet::new();
        for (n, s) in list.into_iter().enumerate() {
            if seen.insert(s.key.clone()) && !catalog::is_junk(&s.title) {
                let c = count.entry(s.key.clone()).or_insert_with(|| (0.0, s, 0));
                (c.0, c.2) = (c.0 + 1.0 - n as f64 / 400.0, c.2 + 1);
            }
        }
    }
    let agreed = count.values().filter(|c| c.2 > 1).count();
    let mut songs: Vec<(f64, Song, u32)> = count.into_values().filter(|c| agreed < 12 || c.2 > 1).collect();
    songs.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.key.cmp(&b.1.key)));
    if songs.is_empty() {
        return Err("Nothing found for that. Try other words, like a mood, a place or a genre.".into());
    }
    Ok((String::new(), songs.into_iter().map(|s| s.1).take(150).collect(), false))
}

// ---- The DJ --------------------------------------------------------------

#[derive(Clone)]
pub struct Dj(Sender<Msg>);

impl Dj {
    pub fn send(&self, m: Msg) {
        let _ = self.0.send(m);
    }
}

pub struct Setup {
    pub tracks: Tracks,
    pub player: Player,
    pub soulseek: Soulseek,
    pub root: PathBuf,
    pub stash: PathBuf,
    pub file: PathBuf,
    pub sound_file: PathBuf,
    pub loved: Vec<String>,
    pub listed: Vec<String>,
    /// Re-read the music folders.
    pub rescan: Box<dyn Fn() + Send>,
    pub tell: Box<dyn Fn(Discover) + Send>,
    /// Linked accounts, which may have a song at once.
    pub linked: Linked,
    pub tell_imports: Box<dyn Fn(Vec<Import>) + Send>,
    pub toast: Box<dyn Fn(String) + Send>,
}

/// What a press of Play is still waiting for.
#[derive(Default)]
struct Awaited {
    /// Start playing when one of these arrives.
    first: Vec<String>,
    /// Join the queue as they arrive.
    join: Vec<String>,
}

struct Booth {
    s: Setup,
    tx: Sender<Msg>,
    m: Memory,
    sounds: Sounds,
    ear: Option<Ear>,
    /// Songs whose sound could not be worked out.
    deaf: HashSet<String>,
    listening: bool,
    snap: Snapshot,
    link: Link,
    jobs: HashMap<String, (State, bool)>,
    /// Finished or failed jobs already dealt with.
    settled: HashSet<u64>,
    /// Catalogue key to library id, for songs in the library proper.
    owned: HashMap<String, String>,
    /// The week a mix was last attempted for, and with which lookups.
    tried: (u64, u64),
    next_look: Option<Instant>,
    unsaved_sounds: usize,
    waiting: Awaited,
    /// The song an endless session started from.
    anchor: Option<String>,
    vibe: VibeView,
    harvesting: bool,
    retry_harvest: Option<Instant>,
    offset: i64,
    room_checked: Option<Instant>,
    /// Why fetching ahead is on hold.
    hold: String,
    /// Imported songs being looked up in the catalogue.
    resolving: HashSet<String>,
    /// Songs being looked for on a linked account.
    streaming: HashSet<String>,
    /// The library or the imports changed since they were compared.
    unmatched: bool,
    imports_dirty: bool,
    dirty: bool,
    save: bool,
    has_claude: bool,
    turn: u64,
    stop: Arc<AtomicBool>,
}

pub fn start(setup: Setup) -> Dj {
    let (tx, rx) = channel();
    let mine = tx.clone();
    std::thread::Builder::new()
        .name("dj".into())
        .spawn(move || Booth::new(setup, mine).run(rx))
        .expect("dj thread");
    Dj(tx)
}

impl Booth {
    fn new(s: Setup, tx: Sender<Msg>) -> Self {
        let _ = std::fs::create_dir_all(s.stash.join("incoming"));
        let m: Memory = crate::store::load(&s.file);
        let sounds: Sounds = crate::store::load(&s.sound_file);
        let snap = s.player.snapshot();
        Self {
            m,
            sounds,
            ear: None,
            deaf: HashSet::new(),
            listening: false,
            snap,
            link: Link::Idle,
            jobs: HashMap::new(),
            settled: HashSet::new(),
            owned: HashMap::new(),
            tried: (0, 0),
            next_look: None,
            unsaved_sounds: 0,
            waiting: Awaited::default(),
            anchor: None,
            vibe: VibeView::default(),
            harvesting: false,
            retry_harvest: None,
            offset: local_offset(),
            room_checked: None,
            hold: String::new(),
            resolving: HashSet::new(),
            streaming: HashSet::new(),
            unmatched: true,
            imports_dirty: true,
            dirty: true,
            save: false,
            has_claude: claude().is_some(),
            turn: now(),
            stop: Arc::new(AtomicBool::new(false)),
            s,
            tx,
        }
    }

    fn run(&mut self, rx: Receiver<Msg>) {
        self.sweep_strays(Duration::from_secs(2 * DAY));
        self.index();
        let (mut ticked, mut saved, mut tidied) = (Instant::now(), Instant::now(), None::<Instant>);
        loop {
            let mut now = false;
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(m) => {
                    // Whatever the listener asks for is answered at once.
                    now = matches!(m, Msg::Wish(_) | Msg::Vibe { .. });
                    self.handle(m);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.stop.store(true, Relaxed);
                    return;
                }
            }
            if !now && ticked.elapsed() < Duration::from_millis(450) {
                continue;
            }
            ticked = Instant::now();
            self.suggest();
            self.keep_going();
            self.check_hold();
            self.bring_imports();
            self.fetch_ahead();
            self.hear_more();
            if tidied.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) {
                tidied = Some(ticked);
                self.tidy();
            }
            if std::mem::take(&mut self.dirty) {
                (self.s.tell)(self.view());
            }
            if std::mem::take(&mut self.imports_dirty) {
                (self.s.tell_imports)(self.m.imports.clone());
            }
            if self.save && saved.elapsed() > Duration::from_secs(3) {
                (saved, self.save) = (ticked, false);
                crate::store::save(&self.s.file, &self.m);
            }
        }
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Wish(w) => self.wish(w),
            Msg::Player(s) => self.snap = s,
            Msg::Heard { id, part, skipped } => self.heard(id, part, skipped),
            Msg::Jobs(j) => self.jobs(j),
            Msg::Resolved(key, song) => self.resolved(key, song),
            Msg::Link(l) => {
                self.link = l;
                self.dirty = true;
            }
            Msg::Mine { loved, listed } => {
                for id in loved.iter().chain(&listed) {
                    self.keep(id);
                }
                (self.s.loved, self.s.listed) = (loved, listed);
            }
            Msg::Library => {
                self.index();
                self.arrived();
            }
            Msg::Streamed(key, found) => {
                self.streaming.remove(&key);
                if found {
                    self.index();
                    self.arrived();
                } else {
                    // Get it the other way, right now.
                    (self.next_look, self.dirty) = (None, true);
                }
            }
            Msg::Harvest(h) => {
                self.harvesting = false;
                match h {
                    Ok(h) => {
                        (self.m.known, self.m.releases, self.m.harvested) = (h.known, h.releases, now());
                        self.m.picked = 0;
                        self.save = true;
                    }
                    Err(e) => {
                        eprintln!("suggestions: {e}");
                        self.retry_harvest = Some(Instant::now() + Duration::from_secs(120));
                    }
                }
                self.dirty = true;
            }
            Msg::Vibe { text, found } => self.vibe_found(text, found),
            Msg::Sound(id, sound) => {
                self.listening = false;
                match sound {
                    Some(s) => {
                        self.sounds.insert(id, s);
                        self.ear = None;
                        self.unsaved_sounds += 1;
                    }
                    None => {
                        self.deaf.insert(id);
                    }
                }
            }
        }
    }

    // ---- Wishes ----

    fn wish(&mut self, w: Wish) {
        self.dirty = true;
        match w {
            Wish::Play { songs, start } => self.play(songs, start),
            Wish::Station { id } => self.station(id),
            Wish::Keep { id } => self.keep(&id),
            Wish::Ban { key } => self.ban(&key),
            Wish::Stop { key } => {
                self.waiting.first.retain(|k| *k != key);
                self.waiting.join.retain(|k| *k != key);
                if self.waiting.first.is_empty() && self.snap.id.is_none() {
                    // Nothing was playing, so the songs after it have nothing to follow.
                    self.waiting.join.clear();
                }
            }
            Wish::Vibe { text } => {
                let text: String = text.trim().chars().take(200).collect();
                if text.is_empty() {
                    return;
                }
                self.vibe = VibeView { text: text.clone(), busy: true, ..Default::default() };
                let (tx, claude) = (self.tx.clone(), self.m.settings.claude && self.has_claude);
                std::thread::spawn(move || {
                    let found = find_vibe(&text, claude);
                    let _ = tx.send(Msg::Vibe { text, found });
                });
            }
            Wish::Set { settings } => {
                let settings = Settings { room: settings.room.clamp(0.5, 100.0), ..settings };
                if !settings.endless {
                    self.s.player.send(Cmd::ClearAuto);
                }
                self.m.settings = settings;
                self.room_checked = None;
                self.save = true;
                self.tidy();
            }
            Wish::Empty => {
                let keys: Vec<String> = self.m.met.iter().filter(|(_, m)| !m.file.is_empty() && !self.in_use(&m.id)).map(|(k, _)| k.clone()).collect();
                self.delete(&keys);
                self.sweep_strays(Duration::ZERO);
                self.rescan();
            }
            Wish::Import { import } => {
                self.m.imports.retain(|i| i.id != import.id);
                self.m.imports.push(import);
                (self.unmatched, self.save) = (true, true);
            }
            Wish::ImportRetry { id } => {
                for i in self.m.imports.iter_mut().filter(|i| i.id == id).flat_map(|i| &mut i.songs) {
                    i.tried = 0;
                }
                (self.unmatched, self.save) = (true, true);
            }
            Wish::ImportStop { id } => {
                self.m.imports.retain(|i| i.id != id);
                (self.imports_dirty, self.save) = (true, true);
            }
            Wish::Refresh => {
                (self.m.picked, self.m.harvested) = (0, 0);
                self.retry_harvest = None;
            }
        }
    }

    /// The playable file for a song, whether fetched or in the library.
    fn id_of(&self, key: &str) -> Option<String> {
        let tracks = self.s.tracks.read().unwrap();
        let met = self.m.met.get(key).map(|m| &m.id);
        met.into_iter().chain(self.owned.get(key)).find(|id| tracks.contains_key(*id)).cloned()
    }

    /// The same, but only if it is here as a file.
    fn file_of(&self, key: &str) -> Option<String> {
        let id = self.id_of(key)?;
        self.s.tracks.read().unwrap().get(&id).is_some_and(|t| t.from.is_empty()).then_some(id)
    }

    /// Note which songs are in the library now.
    fn index(&mut self) {
        self.unmatched = true;
        let tracks = self.s.tracks.read().unwrap();
        // A file is better than a stream of the same song, so files go in last.
        let (files, streams): (Vec<&Track>, Vec<&Track>) = tracks.values().filter(|t| !t.stash).partition(|t| t.from.is_empty());
        self.owned = streams.into_iter().chain(files).flat_map(|t| keys_of(t).into_iter().map(|k| (k, t.id.clone()))).collect();
        drop(tracks);
        (self.dirty, self.next_look) = (true, None);
    }

    fn rescan(&mut self) {
        (self.s.rescan)();
        self.index();
    }

    fn play(&mut self, songs: Vec<Pick>, start: Option<usize>) {
        let chosen = start.and_then(|n| songs.get(n)).map(|p| p.song.key.clone());
        let from = start.unwrap_or(0).min(songs.len());
        let songs: Vec<Pick> = songs.into_iter().skip(from).collect();
        let mut ready = vec![];
        let mut missing = vec![];
        for p in &songs {
            match self.id_of(&p.song.key) {
                Some(id) => ready.push(id),
                None => missing.push(p.song.key.clone()),
            }
            self.meet(p);
        }
        self.stream(&songs, &missing);
        let first_ready = chosen.as_ref().is_none_or(|k| !missing.contains(k));
        self.anchor = None;
        if !ready.is_empty() && first_ready {
            self.s.player.send(Cmd::Play { ids: ready, start: Some(0), shuffle: Some(false) });
            self.waiting = Awaited { first: vec![], join: missing };
        } else {
            // The chosen song is still out there. Nothing stops until it is here.
            let first = chosen.map_or_else(|| missing.clone(), |k| vec![k]);
            let join = songs.iter().map(|p| p.song.key.clone()).filter(|k| !first.contains(k) || first.len() > 1).collect();
            self.waiting = Awaited { first, join };
        }
    }

    /// Look for songs on linked accounts, in order, before fetching any.
    fn stream(&mut self, songs: &[Pick], missing: &[String]) {
        if missing.is_empty() || !self.s.linked.can_stream() {
            return;
        }
        let wanted: Vec<Song> = songs.iter().filter(|p| missing.contains(&p.song.key)).take(40).map(|p| p.song.clone()).collect();
        self.streaming.extend(wanted.iter().map(|s| s.key.clone()));
        let (tx, linked, stop) = (self.tx.clone(), self.s.linked.clone(), self.stop.clone());
        std::thread::spawn(move || {
            for s in wanted {
                let found = !stop.load(Relaxed) && linked.find(&s).is_some();
                let _ = tx.send(Msg::Streamed(s.key, found));
            }
        });
    }

    fn station(&mut self, id: Option<String>) {
        self.waiting = Awaited::default();
        self.anchor = id.clone();
        let first = id.or_else(|| self.next_up(1, None, &[]).into_iter().next());
        match first {
            Some(id) => {
                // Its queue starts with one song; endless play supplies the rest.
                let more = self.next_up(LINED_UP, Some(&id), std::slice::from_ref(&id));
                self.s.player.send(Cmd::Play { ids: vec![id], start: Some(0), shuffle: Some(false) });
                self.s.player.send(Cmd::QueueAuto { ids: more });
                if self.snap.repeat != Repeat::Off {
                    self.s.player.send(Cmd::Repeat { mode: Repeat::Off });
                }
            }
            None => (self.s.toast)("Add a few songs first, so there is something to go on.".into()),
        }
    }

    /// Remember a song before anything is done with it.
    fn meet(&mut self, p: &Pick) -> &mut Met {
        self.save = true;
        let m = self.m.met.entry(p.song.key.clone()).or_default();
        if m.pick.song.key.is_empty() || m.pick.why.is_empty() {
            m.pick = p.clone();
        }
        m
    }

    /// Move a fetched song into the library.
    fn keep(&mut self, id: &str) {
        let Some(m) = self.m.met.values_mut().find(|m| m.id == id && !m.file.is_empty()) else { return };
        let from = self.s.stash.join(&m.file);
        // Same name, same id: queues, favourites and playlists keep working.
        match move_file(&from, &self.s.root.join(&m.file)) {
            Ok(()) => {
                m.kept = true;
                m.file.clear();
                (self.save, self.dirty) = (true, true);
                self.rescan();
            }
            Err(e) => {
                eprintln!("keeping {}: {e}", from.display());
                (self.s.toast)(format!("Couldn’t move “{}” to your library", m.pick.song.title));
            }
        }
    }

    fn ban(&mut self, key: &str) {
        let pool: Vec<Pick> = self.shown().filter(|p| p.song.key == key).cloned().collect();
        let Some(p) = pool.first().cloned().or_else(|| self.m.met.get(key).map(|m| m.pick.clone())) else { return };
        self.meet(&p).banned = true;
        let id = self.m.met[key].id.clone();
        self.waiting.join.retain(|k| k != key);
        self.waiting.first.retain(|k| k != key);
        if !id.is_empty() && self.snap.id.as_deref() == Some(&id) {
            self.s.player.send(Cmd::Next);
        }
        let queued: Vec<u64> = self.snap.queue.iter().filter(|i| i.id == id && Some(i.uid) != self.snap.uid).map(|i| i.uid).collect();
        for uid in queued {
            self.s.player.send(Cmd::Remove { uid });
        }
        for list in std::iter::once(&mut self.m.picks).chain(self.m.mixes.iter_mut().map(|m| &mut m.songs)) {
            list.retain(|p| p.song.key != key);
        }
        (self.s.toast)(format!("You won’t get “{}” again", p.song.title));
    }

    fn vibe_found(&mut self, text: String, found: Result<(String, Vec<Song>, bool), String>) {
        // An answer to something asked before the latest request.
        if self.vibe.text != text {
            return;
        }
        self.vibe.busy = false;
        self.dirty = true;
        let (name, songs, claude) = match found {
            Ok(f) => f,
            Err(e) => {
                self.vibe.error = e;
                return;
            }
        };
        let liked = self.liked();
        let known = &self.m.known;
        let mut rated: Vec<Pick> = songs
            .into_iter()
            .enumerate()
            .filter(|(_, s)| !self.m.met.get(&s.key).is_some_and(|m| m.banned))
            .map(|(n, song)| {
                // Lean towards what is already liked, without leaving the mood.
                let close = liked.iter().take(8).map(|l| l.weight * taste::near(&l.name, &song.artist, known)).fold(0.0, f64::max);
                Pick { why: String::new(), score: 1.0 / (1.0 + 0.02 * n as f64) + 0.8 * close, familiar: false, song }
            })
            .collect();
        rated.sort_by(|a, b| b.score.total_cmp(&a.score));
        rated.truncate(40);
        // What sounds like the words: new songs to this taste, and owned ones.
        let (fresh, owned) = self.sounds_like(&text);
        let mut lists = [fresh.into_iter(), taste::choose(&rated, 24, 2, 0).into_iter(), owned.into_iter()];
        let mut songs: Vec<Pick> = vec![];
        for list in [0, 1, 0, 2, 1].into_iter().cycle().take(100) {
            if songs.len() < MIX
                && let Some(p) = lists[list].find(|p| !songs.iter().any(|s| s.song.key == p.song.key))
            {
                songs.push(p);
            }
        }
        self.vibe.name = if name.is_empty() { capital(&text) } else { name };
        (self.vibe.songs, self.vibe.claude) = (songs, claude);
    }

    /// Songs whose sound fits a described mood: new ones to this taste, and owned ones.
    fn sounds_like(&mut self, text: &str) -> (Vec<Pick>, Vec<Pick>) {
        let (energy, bright) = sound::mood(text);
        if energy.is_none() && bright.is_none() || self.sounds.len() < 12 {
            return (vec![], vec![]);
        }
        self.tune_ear();
        let (Some(ear), tracks) = (&self.ear, self.s.tracks.read().unwrap()) else { return (vec![], vec![]) };
        let off = |id: &str| {
            let (e, b) = ear.feel(self.sounds.get(id)?);
            Some(energy.map_or(0.0, |w| (w - e).abs()) + 0.6 * bright.map_or(0.0, |w| (w - b).abs()))
        };
        let closest = |mut fit: Vec<(f64, Pick)>, n: usize| {
            fit.retain(|f| f.0 < 0.45);
            fit.sort_by(|a, b| a.0.total_cmp(&b.0));
            let all: Vec<Pick> = fit.into_iter().map(|(off, p)| Pick { score: 1.0 - off, ..p }).collect();
            let mut by: HashMap<String, usize> = HashMap::new();
            let few = |p: &Pick| {
                let c = by.entry(squash(taste::lead(&p.song.artist))).or_default();
                *c += 1;
                *c <= 3
            };
            all.into_iter().filter({ let mut few = few; move |p| few(p) }).take(n).collect::<Vec<_>>()
        };
        let banned = |k: &str| self.m.met.get(k).is_some_and(|m| m.banned);
        let fresh = (self.m.pool.iter())
            .filter(|p| !banned(&p.song.key))
            .filter_map(|p| Some((off(&preview_id(&p.song.key))?, p.clone())))
            .collect();
        let owned = (tracks.values().filter(|t| !t.stash))
            .filter_map(|t| Some((off(&t.id)?, Pick { song: as_song(t), why: "From your library".into(), score: 1.0, familiar: true })))
            .collect();
        (closest(fresh, 14), closest(owned, 6))
    }

    // ---- Learning ----

    fn heard(&mut self, id: String, part: f64, skipped: bool) {
        let Some(t) = self.s.tracks.read().unwrap().get(&id).cloned() else { return };
        let at = now();
        self.m.listens.push(Listen { at, id: id.clone(), artist: t.artist.clone(), part, skipped });
        if self.m.listens.len() > 4000 {
            self.m.listens.drain(..1000);
        }
        (self.save, self.dirty) = (true, true);
        let mut keep = false;
        if let Some(m) = self.m.met.values_mut().find(|m| m.id == id) {
            m.last = at;
            if part >= 0.5 {
                m.heard += 1;
            } else if skipped {
                m.skips += 1;
            }
            keep = m.heard >= PLAYS_TO_KEEP && !m.file.is_empty();
        }
        if keep {
            self.keep(&id);
            (self.s.toast)(format!("“{}” is now in your library", t.title));
        }
        // Skipping something endless play chose: line up something else instead.
        if skipped && part < 0.5 && self.snap.queue.iter().any(|q| q.id == id && q.auto) {
            self.s.player.send(Cmd::ClearAuto);
        }
    }

    fn liked(&self) -> Vec<Liked> {
        let plays = self.s.player.plays();
        let tracks = self.s.tracks.read().unwrap();
        let loved: HashSet<&String> = self.s.loved.iter().collect();
        let here = tracks.values().filter(|t| !t.stash || plays.contains_key(&t.id)).map(|t| {
            let p = plays.get(&t.id).copied().unwrap_or_default();
            Evidence { artist: &t.artist, plays: p.count, last: p.last, loved: loved.contains(&t.id), owned: !t.stash }
        });
        // Songs heard and since deleted still count.
        let gone = self.m.met.values().filter(|m| !m.id.is_empty() && !tracks.contains_key(&m.id)).filter_map(|m| {
            let p = plays.get(&m.id)?;
            Some(Evidence { artist: &m.pick.song.artist, plays: p.count, last: p.last, loved: false, owned: false })
        });
        // Playlists say what someone likes before their songs are here.
        let listed = self.m.imports.iter().flat_map(|i| &i.songs).filter(|i| i.track.is_empty());
        let listed = listed.map(|i| Evidence { artist: &i.song.artist, plays: 0, last: 0, loved: false, owned: true });
        // What linked accounts say is played or followed there.
        let often = self.s.linked.often();
        let often = often.iter().map(|(artist, n)| Evidence { artist, plays: *n, last: 0, loved: false, owned: true });
        taste::liked(here.chain(gone).chain(listed).chain(often), &self.m.listens, now())
    }

    // ---- Suggesting ----

    fn suggest(&mut self) {
        let at = now();
        let week = week_of(at, self.offset);
        let today = (at as i64 + self.offset) / DAY as i64;
        let stale = at.saturating_sub(self.m.harvested) > DAY / 2;
        let unpicked = at.saturating_sub(self.m.picked) > DAY;
        if self.harvesting || !(stale || unpicked || self.dirty) {
            return;
        }
        let liked = self.liked();
        // New favourites are worth looking up without waiting for tomorrow.
        let seeds: Vec<String> = liked.iter().take(6).map(|l| l.key.clone()).collect();
        let shifted = seeds.iter().filter(|s| !self.m.seeds.contains(s)).count() >= 2;
        if (stale || shifted) && !liked.is_empty() && self.retry_harvest.is_none_or(|t| Instant::now() > t) {
            (self.harvesting, self.m.seeds) = (true, seeds);
            let (tx, known) = (self.tx.clone(), self.m.known.clone());
            std::thread::spawn(move || {
                let _ = tx.send(Msg::Harvest(harvest(liked, known, today)));
            });
            return;
        }
        let new_week = self.m.mixes.last().is_none_or(|m| m.week != week) && self.tried != (week, self.m.harvested);
        if self.m.harvested == 0 || !(unpicked || new_week) {
            return;
        }
        let votes = taste::votes(&liked, &self.m.known);
        let owned = &self.owned;
        let earlier: HashSet<&String> = self.m.mixes.iter().filter(|m| m.week != week).flat_map(|m| m.songs.iter().map(|p| &p.song.key)).collect();
        let met = &self.m.met;
        let unwanted = |s: &Song| {
            owned.contains_key(&s.key)
                || met.get(&s.key).is_some_and(|m| m.banned || m.kept || m.heard + m.skips > 0 || at.saturating_sub(m.failed) < 3 * DAY)
        };
        if new_week {
            self.tried = (week, self.m.harvested);
            let all = taste::candidates(&liked, &votes, &self.m.known, |s| unwanted(s) || earlier.contains(&s.key), week);
            let songs = taste::choose(&all, MIX + MIX / 3, 2, week);
            if songs.len() >= 10 {
                self.m.mixes.push(Mix { week, songs });
                let extra = self.m.mixes.len().saturating_sub(5);
                self.m.mixes.drain(..extra);
            }
        }
        let mix: HashSet<String> = self.m.mixes.last().into_iter().flat_map(|m| m.songs.iter().map(|p| p.song.key.clone())).collect();
        let met = &self.m.met;
        let all = taste::candidates(
            &liked,
            &votes,
            &self.m.known,
            |s| owned.contains_key(&s.key) || mix.contains(&s.key) || met.get(&s.key).is_some_and(|m| m.banned || m.kept || m.heard + m.skips > 0),
            today as u64,
        );
        // What shows first is the most varied.
        let mut picks = taste::choose(&all, 16, 2, today as u64);
        let more = taste::choose(&all, 60, 4, today as u64);
        picks.extend(more.into_iter().filter(|p| !picks.iter().any(|q| q.song.key == p.song.key)).collect::<Vec<_>>());
        self.m.picks = picks;
        self.m.pool = taste::choose(&all, 120, 8, today as u64);
        self.m.picked = at;
        (self.save, self.dirty) = (true, true);
    }

    fn shown(&self) -> impl Iterator<Item = &Pick> {
        self.m.picks.iter().chain(self.m.mixes.iter().flat_map(|m| &m.songs)).chain(&self.vibe.songs)
    }

    // ---- Endless play ----

    fn tune_ear(&mut self) {
        if self.ear.is_none() && !self.sounds.is_empty() {
            self.ear = Some(Ear::new(self.sounds.values()));
        }
    }

    /// Playable songs that go well after the current one.
    fn next_up(&mut self, n: usize, after: Option<&str>, leave_out: &[String]) -> Vec<String> {
        self.tune_ear();
        self.turn += 1;
        let at = now();
        let liked = self.liked();
        let weight: HashMap<String, f64> = liked.iter().map(|l| (l.key.clone(), l.weight)).collect();
        let tracks = self.s.tracks.read().unwrap();
        let queued: HashSet<&String> = self.snap.queue.iter().map(|i| &i.id).chain(leave_out).collect();
        let met: HashMap<&String, &Met> = self.m.met.values().map(|m| (&m.id, m)).collect();
        let mut recent: HashMap<&str, (u64, bool)> = HashMap::new();
        // Artists skipped in this sitting: not now, please.
        let mut cold: HashMap<String, f64> = HashMap::new();
        for l in self.m.listens.iter().rev().take(400) {
            recent.entry(&l.id).or_insert((l.at, l.skipped));
            if l.skipped && l.part < 0.4 && at.saturating_sub(l.at) < 3600 {
                *cold.entry(squash(taste::lead(&l.artist))).or_default() += 0.7;
            }
        }
        // Closeness is per pair of artists, and there are far fewer of those than songs.
        let pairs = std::cell::RefCell::new(HashMap::<(String, String), f64>::new());
        let near = |a: &Track, b: &Track| {
            let key = (a.artist.clone(), b.artist.clone());
            *pairs.borrow_mut().entry(key).or_insert_with(|| taste::near(&a.artist, &b.artist, &self.m.known))
        };
        let anchor = self.anchor.as_deref().and_then(|a| tracks.get(a));
        let mut current = after.and_then(|a| tracks.get(a));
        let mut out: Vec<String> = vec![];
        let mut last_artists: Vec<String> = current.iter().map(|t| squash(taste::lead(&t.artist))).collect();
        while out.len() < n {
            let score = |t: &Track| {
                let artist = squash(taste::lead(&t.artist));
                let fits = |to: &Track| {
                    let sound = match (&self.ear, self.sounds.get(&to.id), self.sounds.get(&t.id)) {
                        (Some(ear), Some(a), Some(b)) => ear.alike(a, b),
                        _ => 0.4,
                    };
                    0.9 * near(to, t) + 0.8 * sound
                };
                let mut s = match (current, anchor) {
                    (Some(c), Some(a)) => 0.5 * fits(c) + 0.7 * fits(a),
                    (Some(c), None) | (None, Some(c)) => fits(c),
                    (None, None) => 0.8,
                };
                s += 0.5 * weight.get(&artist).copied().unwrap_or(0.0) - cold.get(&artist).copied().unwrap_or(0.0);
                let fresh = met.get(&t.id).is_some_and(|m| m.heard + m.skips == 0);
                if t.stash && fresh {
                    // New music is the point.
                    s += 0.55;
                }
                match recent.get(t.id.as_str()) {
                    Some((when, _)) if at.saturating_sub(*when) < 3 * 3600 => s -= 1.6,
                    Some((when, true)) if at.saturating_sub(*when) < 3 * DAY => s -= 1.0,
                    Some((when, _)) => s -= 0.5 * taste::fade(at, *when, 2.0),
                    None => {}
                }
                for (back, a) in last_artists.iter().rev().take(3).enumerate() {
                    if *a == artist {
                        s -= [0.9, 0.5, 0.25][back];
                    }
                }
                s + 0.35 * taste::chance(&t.id, self.turn)
            };
            let best = tracks
                .values()
                .filter(|t| !queued.contains(&t.id) && !out.contains(&t.id) && !met.get(&t.id).is_some_and(|m| m.banned))
                .filter(|t| t.duration >= 45.0)
                .map(|t| (score(t), t))
                .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
            let Some((_, t)) = best else { break };
            out.push(t.id.clone());
            last_artists.push(squash(taste::lead(&t.artist)));
            current = Some(t);
        }
        out
    }

    /// Top up the queue before it runs out.
    fn keep_going(&mut self) {
        let s = &self.snap;
        if !self.m.settings.endless || !s.playing || s.repeat != Repeat::Off || s.queue.is_empty() {
            return;
        }
        // Songs already on their way for this queue come first.
        let upcoming = s.queue.len() - (s.index + 1).min(s.queue.len());
        if upcoming >= 3 || (!self.waiting.join.is_empty() && upcoming > 0) {
            return;
        }
        let last = s.queue.last().map(|i| i.id.clone());
        let ids = self.next_up(LINED_UP - upcoming, last.as_deref(), &[]);
        if !ids.is_empty() {
            self.s.player.send(Cmd::QueueAuto { ids });
            // The player's answer brings the real queue; do not add twice meanwhile.
            self.snap = self.wait_for_queue(self.snap.queue.len());
        }
    }

    fn wait_for_queue(&self, before: usize) -> Snapshot {
        for _ in 0..40 {
            let s = self.s.player.snapshot();
            if s.queue.len() != before {
                return s;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.s.player.snapshot()
    }

    // ---- Fetching ----

    /// Here, or on its way. `quietly` counts background fetches as on their way.
    fn have_or_busy(&self, key: &str, quietly: bool) -> bool {
        self.busy(key, quietly) || self.id_of(key).is_some()
    }

    fn busy(&self, key: &str, quietly: bool) -> bool {
        self.streaming.contains(key) || self.jobs.get(key).is_some_and(|(s, quiet)| !matches!(s, State::Done | State::Failed) && (quietly || !quiet))
    }

    /// Songs worth having ready, most urgent first.
    fn wanted(&self) -> Vec<Pick> {
        let at = now();
        let mut out: Vec<Pick> = vec![];
        // Whatever goes with the music playing now.
        if self.m.settings.endless
            && let Some(t) = self.snap.id.as_deref().and_then(|id| self.s.tracks.read().unwrap().get(id).cloned())
        {
            let artist = squash(taste::lead(&t.artist));
            let ready = self.m.met.values().filter(|m| !m.file.is_empty() && m.heard + m.skips == 0);
            let near = ready.filter(|m| taste::near(&t.artist, &m.pick.song.artist, &self.m.known) > 0.4).count();
            if near < 4 && let Some(k) = self.m.known.get(&artist) {
                let why = format!("Goes with {}", k.artist.name);
                let others = k.radio.iter().filter(|s| squash(taste::lead(&s.artist)) != artist && !catalog::is_junk(&s.title));
                out.extend(others.take(8).map(|s| Pick { song: s.clone(), why: why.clone(), score: 0.5, familiar: false }).take(4 - near.min(4)));
            }
        }
        // In turn from the top of each list, the way they are shown.
        let mix = self.m.mixes.last().map_or(&[][..], |m| &m.songs);
        let news: Vec<Pick> = (self.m.releases.iter().take(4))
            .flat_map(|r| r.songs.iter().take(2).map(|s| Pick { song: s.clone(), why: format!("New from {}", r.album.artist), score: 0.5, familiar: true }))
            .collect();
        out.extend(self.vibe.songs.iter().take(6).cloned());
        let picks = self.gettable(&self.m.picks, 15);
        for n in 0..MIX {
            out.extend([picks.get(n), mix.get(n), news.get(n)].into_iter().flatten().cloned());
        }
        let mut seen = HashSet::new();
        out.retain(|p| {
            seen.insert(p.song.key.clone())
                && !self.m.met.get(&p.song.key).is_some_and(|m| {
                    m.banned || m.kept || m.heard + m.skips > 0 || !m.file.is_empty() || at.saturating_sub(m.failed) < 2 * DAY
                })
        });
        out
    }

    fn order(&mut self, p: &Pick, quiet: bool) {
        let source = self.meet(p).source.clone();
        let s = &p.song;
        let want = Want { title: s.title.clone(), artist: s.artist.clone(), album: s.album.clone(), secs: s.secs };
        let order = Order { key: s.key.clone(), want, art: s.art.clone(), quiet, stash: true, source };
        self.s.soulseek.ask(Ask::Get { songs: vec![order] });
        self.jobs.insert(s.key.clone(), (State::Searching, quiet));
        self.dirty = true;
    }

    fn fetch_ahead(&mut self) {
        // What Play is waiting for goes first, and regardless of any limits.
        let wait: Vec<String> = self.waiting.first.iter().chain(&self.waiting.join).cloned().collect();
        let mut busy = self.jobs.values().filter(|(s, _)| !matches!(s, State::Done | State::Failed)).count();
        for key in wait {
            if busy >= AT_ONCE + 2 {
                return;
            }
            // One already coming in the background gets moved to the front.
            if self.have_or_busy(&key, false) {
                continue;
            }
            if let Some(p) = self.m.met.get(&key).map(|m| m.pick.clone()) {
                self.order(&p, false);
                busy += 1;
            }
        }
        // Someone else's line can take minutes, so it does not hold up the rest.
        let in_line = self.jobs.values().filter(|(s, quiet)| *quiet && *s == State::Waiting).count();
        let most = AT_ONCE + in_line.min(IN_LINE);
        // Imported playlists have their own turn; suggestions trickle on beside them.
        let (busy_all, importing) = (busy, self.importing().count());
        busy -= importing.min(busy);
        let most = if importing > 0 { 1 } else { most };
        if !self.m.settings.ahead || busy >= most {
            return;
        }
        let bytes: u64 = self.m.met.values().filter(|m| !m.file.is_empty()).map(|m| m.bytes).sum();
        // Leave space for what is on the way.
        let full = bytes + 40_000_000 * (busy_all as u64 + 1) > (self.m.settings.room * 1e9) as u64;
        if !self.hold.is_empty() || full || matches!(self.link, Link::Missing) || self.next_look.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.next_look = Some(Instant::now() + Duration::from_secs(3));
        for p in self.wanted() {
            if busy >= most {
                break;
            }
            if !self.have_or_busy(&p.song.key, true) {
                self.order(&p, true);
                busy += 1;
            }
        }
    }

    /// Why nothing should be fetched in the background right now, if anything.
    fn check_hold(&mut self) {
        if self.room_checked.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            self.room_checked = Some(Instant::now());
            let hold = if metered() {
                "Paused while you’re on a metered connection."
            } else if disk_free(&self.s.stash).is_some_and(|b| b < DISK_FLOOR) {
                "Paused because your disk is almost full."
            } else {
                ""
            };
            self.dirty |= hold != self.hold;
            self.hold = hold.into();
        }
    }

    // ---- Playlists from elsewhere ----

    /// Songs of imported playlists that are being fetched.
    fn importing(&self) -> impl Iterator<Item = State> {
        let songs = self.m.imports.iter().flat_map(|i| &i.songs).filter(|i| i.track.is_empty());
        let keys: HashSet<&String> = songs.map(|i| &i.song.key).collect();
        let jobs = self.jobs.iter().filter(move |(k, (s, quiet))| *quiet && keys.contains(k) && !matches!(s, State::Done | State::Failed));
        jobs.map(|(_, (s, _))| *s)
    }

    fn bring_imports(&mut self) {
        if self.m.imports.is_empty() {
            return;
        }
        if std::mem::take(&mut self.unmatched) {
            self.match_imports();
        }
        let (in_line, moving): (Vec<State>, Vec<State>) = self.importing().partition(|s| *s == State::Waiting);
        if !self.hold.is_empty() || in_line.len() >= IN_LINE || moving.len() + self.resolving.len() >= AT_ONCE {
            return;
        }
        let at = now();
        let next = (self.m.imports.iter().flat_map(|i| &i.songs))
            .find(|i| i.track.is_empty() && at.saturating_sub(i.tried) > 2 * DAY && !self.resolving.contains(&i.song.key) && !self.busy(&i.song.key, true) && self.file_of(&i.song.key).is_none());
        let Some(song) = next.map(|i| i.song.clone()) else { return };
        self.resolving.insert(song.key.clone());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let found = crate::import::resolve(&song);
            let _ = tx.send(Msg::Resolved(song.key, found));
        });
    }

    fn resolved(&mut self, key: String, found: Song) {
        self.resolving.remove(&key);
        let mut from = None;
        for i in &mut self.m.imports {
            for s in i.songs.iter_mut().filter(|s| s.song.key == key) {
                from = Some(i.name.clone());
                (s.song.artist_id, s.song.id) = (found.artist_id, found.id);
                if !found.art.is_empty() {
                    s.song.art = found.art.clone();
                }
            }
        }
        // Stopped in the meantime, perhaps.
        let Some(from) = from else { return };
        self.imports_dirty = true;
        self.order(&Pick { song: Song { key, ..found }, why: format!("From {from}"), score: 0.5, familiar: true }, true);
    }

    /// Note which imported songs are here, and make fetched ones stay.
    fn match_imports(&mut self) {
        let mut imports = std::mem::take(&mut self.m.imports);
        for i in imports.iter_mut().flat_map(|i| &mut i.songs) {
            let full = catalog::key(&i.song.title, &i.song.artist);
            let id = self.file_of(&i.song.key).or_else(|| self.file_of(&full)).unwrap_or_default();
            if !id.is_empty() {
                i.track = id;
            } else if !i.track.is_empty() && !self.s.tracks.read().unwrap().contains_key(&i.track) {
                i.track.clear();
            }
        }
        let stay: Vec<String> = imports.iter().flat_map(|i| &i.songs).filter(|i| !i.track.is_empty()).map(|i| i.track.clone()).collect();
        self.m.imports = imports;
        for id in stay {
            self.keep(&id);
        }
        // Keeping changes the library, but not which songs are here.
        (self.unmatched, self.imports_dirty, self.save) = (false, true, true);
    }

    fn jobs(&mut self, jobs: Vec<Job>) {
        self.jobs = jobs.iter().filter(|j| j.stash).map(|j| (j.key.clone(), (j.state, j.quiet))).collect();
        for j in jobs.iter().filter(|j| j.stash) {
            if !matches!(j.state, State::Done | State::Failed) || !self.settled.insert(j.id) {
                continue;
            }
            self.dirty = true;
            if j.state == State::Done {
                self.land(j);
            } else {
                self.missed(&j.key, &j.title, j.quiet);
            }
            if j.quiet || j.state == State::Done || !j.keep {
                // Nothing left to show or to undo.
                self.s.soulseek.ask(Ask::Cancel { job: j.id });
            }
        }
    }

    fn missed(&mut self, key: &str, title: &str, quiet: bool) {
        if let Some(m) = self.m.met.get_mut(key) {
            (m.failed, m.source) = (now(), None);
        }
        for i in self.m.imports.iter_mut().flat_map(|i| &mut i.songs).filter(|i| i.song.key == key) {
            i.tried = now();
            self.imports_dirty = true;
        }
        self.save = true;
        let first = self.waiting.first.iter().any(|k| k == key);
        self.waiting.join.retain(|k| k != key);
        self.waiting.first.retain(|k| k != key);
        if first && !quiet {
            (self.s.toast)(format!("Couldn’t get “{title}”. Nobody online has it right now."));
            if self.waiting.first.is_empty() {
                // Carry on with the rest of the list rather than sit in silence.
                self.waiting.first = std::mem::take(&mut self.waiting.join);
                self.waiting.join = self.waiting.first.clone();
                self.arrived();
            }
        }
    }

    /// A fetched song is here: name it, label it, and put it to use.
    fn land(&mut self, j: &Job) {
        let Some(from) = j.file.clone() else { return };
        let ext = from.extension().unwrap_or_default().to_string_lossy().to_lowercase();
        let Some(m) = self.m.met.get(&j.key) else { return };
        let song = m.pick.song.clone();
        let name = file_name(&song.artist, &song.title, &ext);
        // Must be free in the library as well, where it may move later.
        let name = free_name(&name, |n| self.s.stash.join(n).exists() || self.s.root.join(n).exists());
        let to = self.s.stash.join(&name);
        // Label it before it is in place, so nobody sees it half done.
        if let Err(e) = label(&from, &song) {
            eprintln!("labelling {}: {e}", from.display());
        }
        if let Err(e) = move_file(&from, &to) {
            eprintln!("{}: {e}", from.display());
            return self.missed(&j.key, &song.title, j.quiet);
        }
        let id = track_id(&self.s.stash, &to);
        let bytes = to.metadata().map_or(0, |m| m.len());
        if let Some(m) = self.m.met.get_mut(&j.key) {
            (m.id, m.file, m.bytes, m.landed, m.failed) = (id.clone(), name, bytes, now(), 0);
            m.source = j.current.clone();
        }
        self.save = true;
        self.rescan();
        let length = self.s.tracks.read().unwrap().get(&id).map(|t| t.duration);
        // Mislabelled, cut short or not music at all.
        if length.is_none_or(|l| song.secs > 0 && (l - song.secs as f64).abs() > 15.0 + song.secs as f64 * 0.05) {
            self.delete(std::slice::from_ref(&j.key));
            return self.missed(&j.key, &song.title, j.quiet);
        }
        if j.keep || self.m.imports.iter().flat_map(|i| &i.songs).any(|i| i.song.key == j.key) {
            self.keep(&id);
        }
        self.arrived();
    }

    /// Start or extend playback with what Play was waiting for.
    fn arrived(&mut self) {
        if let Some(n) = self.waiting.first.iter().position(|k| self.id_of(k).is_some()) {
            let key = self.waiting.first[n].clone();
            self.waiting.join.retain(|k| *k != key);
            let mut ids: Vec<String> = self.id_of(&key).into_iter().collect();
            let (here, away): (Vec<String>, Vec<String>) = std::mem::take(&mut self.waiting.join).into_iter().partition(|k| self.id_of(k).is_some());
            ids.extend(here.iter().filter_map(|k| self.id_of(k)));
            self.waiting = Awaited { first: vec![], join: away };
            self.s.player.send(Cmd::Play { ids, start: Some(0), shuffle: Some(false) });
        } else if self.waiting.first.is_empty() {
            let here: Vec<String> = self.waiting.join.iter().filter(|k| self.id_of(k).is_some()).cloned().collect();
            if !here.is_empty() {
                let ids = here.iter().filter_map(|k| self.id_of(k)).collect();
                self.waiting.join.retain(|k| !here.contains(k));
                self.s.player.send(Cmd::QueueLast { ids });
            }
        }
    }

    // ---- Clearing up ----

    fn in_use(&self, id: &str) -> bool {
        // What was played already may go; what is playing or coming up may not.
        self.snap.queue.iter().skip(self.snap.index).any(|q| q.id == id) || self.s.loved.iter().chain(&self.s.listed).any(|l| l == id)
    }

    fn tidy(&mut self) {
        let all: Vec<Kept> = self
            .m
            .met
            .iter()
            .filter(|(_, m)| !m.file.is_empty())
            .map(|(key, m)| Kept {
                key,
                bytes: m.bytes,
                landed: m.landed,
                last: m.last,
                heard: m.heard,
                skips: m.skips,
                in_use: self.in_use(&m.id) || self.waiting.join.contains(key),
            })
            .collect();
        let gone = outdated(&all, (self.m.settings.room * 1e9) as u64, now());
        self.delete(&gone);
    }

    /// Delete fetched files. What they were is remembered.
    fn delete(&mut self, keys: &[String]) {
        let mut any = false;
        for key in keys {
            let Some(m) = self.m.met.get_mut(key).filter(|m| !m.file.is_empty()) else { continue };
            let path = self.s.stash.join(&m.file);
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    eprintln!("{}: {e}", path.display());
                    continue;
                }
                _ => {}
            }
            m.file.clear();
            any = true;
        }
        if any {
            (self.save, self.dirty) = (true, true);
            self.rescan();
        }
    }

    /// Notice files that vanished, and remove leftovers in the stash that belong to
    /// nothing and are at least this old.
    fn sweep_strays(&mut self, age: Duration) {
        for m in self.m.met.values_mut() {
            if !m.file.is_empty() && !self.s.stash.join(&m.file).exists() {
                m.file.clear();
            }
        }
        let known: HashSet<&String> = self.m.met.values().map(|m| &m.file).collect();
        // A song on its way may be sitting there half finished.
        let busy = self.jobs.values().any(|(s, _)| !matches!(s, State::Done | State::Failed));
        let incoming = (!busy || !age.is_zero()).then(|| self.s.stash.join("incoming"));
        let used: HashSet<PathBuf> = {
            let tracks = self.s.tracks.read().unwrap();
            tracks.values().filter(|t| t.stash && self.in_use(&t.id)).map(|t| t.path.clone()).collect()
        };
        for dir in std::iter::once(self.s.stash.clone()).chain(incoming) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a >= age);
                let file = e.file_type().is_ok_and(|t| t.is_file());
                if file && old && !used.contains(&e.path()) && !known.contains(&e.file_name().to_string_lossy().into_owned()) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }

    /// Work out how songs sound, one at a time in the background.
    fn hear_more(&mut self) {
        if self.listening {
            return;
        }
        let tracks = self.s.tracks.read().unwrap();
        let next = tracks.values().find(|t| t.from.is_empty() && !self.sounds.contains_key(&t.id) && !self.deaf.contains(&t.id));
        let next = next.map(|t| (t.id.clone(), t.path.clone(), t.duration));
        drop(tracks);
        if self.unsaved_sounds >= 25 || (next.is_none() && self.unsaved_sounds > 0) {
            self.unsaved_sounds = 0;
            crate::store::save(&self.s.sound_file, &self.sounds);
        }
        let Some((id, path, length)) = next else { return self.hear_previews() };
        self.listening = true;
        let (tx, stop) = (self.tx.clone(), self.stop.clone());
        std::thread::spawn(move || {
            let sound = sound::listen(&path, length);
            // Never more than a fraction of one processor core.
            std::thread::sleep(Duration::from_millis(400));
            if !stop.load(Relaxed) {
                let _ = tx.send(Msg::Sound(id, sound));
            }
        });
    }

    /// The same for songs that are not here, from the catalogue's short previews, so
    /// that asking for a mood can turn up new songs.
    fn hear_previews(&mut self) {
        if !self.m.settings.ahead || !self.hold.is_empty() || self.room_checked.is_none() {
            return;
        }
        let new = |p: &&Pick| p.song.id > 0 && !self.sounds.contains_key(&preview_id(&p.song.key)) && !self.deaf.contains(&preview_id(&p.song.key));
        let Some((number, id)) = self.m.pool.iter().find(new).map(|p| (p.song.id, preview_id(&p.song.key))) else { return };
        self.listening = true;
        let (tx, file) = (self.tx.clone(), self.s.sound_file.with_file_name("preview.mp3"));
        std::thread::spawn(move || {
            let data = catalog::preview(number);
            let sound = data.and_then(|d| std::fs::write(&file, d).ok()).and_then(|_| sound::listen(&file, 30.0));
            let _ = std::fs::remove_file(&file);
            std::thread::sleep(Duration::from_millis(700));
            let _ = tx.send(Msg::Sound(id, sound));
        });
    }

    // ---- Showing ----

    /// Leave out songs that nobody had when they were last looked for.
    fn gettable(&self, songs: &[Pick], n: usize) -> Vec<Pick> {
        let recent = now().saturating_sub(2 * DAY);
        let gone = |p: &&Pick| self.m.met.get(&p.song.key).is_some_and(|m| m.file.is_empty() && !m.kept && m.failed > recent);
        songs.iter().filter(|p| !gone(p)).take(n).cloned().collect()
    }

    fn view(&self) -> Discover {
        let liked = self.liked();
        let votes = taste::votes(&liked, &self.m.known);
        let mut because: Vec<Because> = vec![];
        let picks = self.gettable(&self.m.picks, usize::MAX);
        let mut used: HashSet<&String> = picks.iter().take(12).map(|p| &p.song.key).collect();
        for l in liked.iter().take(4) {
            let suffix = taste::because(std::slice::from_ref(&l.name));
            let songs: Vec<Pick> = (picks.iter())
                .filter(|p| p.why.starts_with(&suffix) && !used.contains(&p.song.key))
                .take(10)
                .cloned()
                .collect();
            if songs.len() >= 4 {
                used.extend(picks.iter().filter(|p| songs.iter().any(|s| s.song.key == p.song.key)).map(|p| &p.song.key));
                because.push(Because { name: l.name.clone(), songs });
            }
        }
        let tracks = self.s.tracks.read().unwrap();
        let ready = self.m.met.iter().filter(|(_, m)| tracks.contains_key(&m.id)).map(|(k, m)| (k.clone(), m.id.clone())).collect();
        let people = self.m.met.values().filter(|m| m.pick.song.artist_id > 0 && tracks.contains_key(&m.id)).map(|m| (m.id.clone(), m.pick.song.artist_id)).collect();
        let mut past: Vec<Past> = (self.m.met.values())
            .filter(|m| m.heard + m.skips > 0 && !m.kept && !m.banned)
            .map(|m| Past { pick: m.pick.clone(), last: m.last, heard: m.heard })
            .collect();
        past.sort_by_key(|p| std::cmp::Reverse(p.last));
        past.truncate(200);
        let note = if self.m.picks.is_empty() {
            match (tracks.values().any(|t| !t.stash), self.harvesting || self.retry_harvest.is_none()) {
                (false, _) => "Add a few songs you like and suggestions show up here.",
                (_, true) => "Getting to know your taste…",
                _ => "The song catalogue can’t be reached. Trying again shortly.",
            }
        } else {
            &self.hold
        };
        let mut mixes = self.m.mixes.iter().rev();
        Discover {
            mix: mixes.next().map(|m| self.gettable(&m.songs, MIX)).unwrap_or_default(),
            earlier: mixes.map(|m| self.gettable(&m.songs, MIX)).collect(),
            picks: picks.iter().take(12).cloned().collect(),
            because,
            releases: self.m.releases.clone(),
            artists: votes.iter().take(14).map(|v| Neighbour { artist: v.artist.clone(), why: taste::because(&v.by) }).collect(),
            past,
            vibe: self.vibe.clone(),
            ready,
            people,
            coming: self.waiting.first.iter().chain(&self.waiting.join).cloned().collect(),
            first: self.waiting.first.clone(),
            getting: self.jobs.values().filter(|(s, q)| *q && !matches!(s, State::Done | State::Failed)).count(),
            bytes: self.m.met.values().filter(|m| !m.file.is_empty()).map(|m| m.bytes).sum(),
            settings: self.m.settings.clone(),
            has_claude: self.has_claude,
            note: note.to_string(),
            taste: liked.iter().take(5).map(|l| l.name.clone()).collect(),
        }
    }
}

/// Where the sound of a preview is kept, apart from the sounds of files.
fn preview_id(key: &str) -> String {
    format!("song:{key}")
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// The catalogue keys a library song answers to.
fn keys_of(t: &Track) -> Vec<String> {
    [t.artist.as_str(), &t.album_artist, taste::lead(&t.artist)].iter().map(|a| catalog::key(&t.title, a)).collect()
}

fn as_song(t: &Track) -> Song {
    Song {
        key: catalog::key(&t.title, &t.artist),
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        secs: t.duration as u32,
        explicit: t.explicit,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn kept(key: &str, landed: u64, last: u64, heard: u32, skips: u32) -> Kept<'_> {
        Kept { key, bytes: 100, landed: NOW - landed * DAY, last: NOW - last * DAY, heard, skips, in_use: false }
    }

    #[test]
    fn clears_up_what_is_done_with() {
        let mut all = vec![
            kept("new", 1, 0, 0, 0),
            kept("ignored", 15, 0, 0, 0),
            kept("skipped", 2, 1, 0, 1),
            kept("heard lately", 5, 1, 1, 0),
            kept("heard long ago", 9, 4, 2, 0),
            kept("ignored but queued", 20, 0, 0, 0),
        ];
        all[5].in_use = true;
        assert_eq!(outdated(&all, 10_000, NOW), ["ignored", "skipped", "heard long ago"]);
    }

    #[test]
    fn makes_room_starting_with_the_least_wanted() {
        let mut all = vec![kept("unheard old", 3, 0, 0, 0), kept("unheard new", 1, 0, 0, 0), kept("heard", 4, 1, 1, 0), kept("playing", 9, 1, 1, 0)];
        all[3].in_use = true;
        assert_eq!(outdated(&all, 400, NOW), Vec::<String>::new());
        assert_eq!(outdated(&all, 300, NOW), ["heard"]);
        assert_eq!(outdated(&all, 200, NOW), ["heard", "unheard old"]);
        // Even with no room at all, what is playing stays.
        assert!(!outdated(&all, 0, NOW).contains(&"playing".to_string()));
    }

    #[test]
    fn names_files_safely() {
        assert_eq!(file_name("AC/DC", "What? \"Live\"", "mp3"), "AC DC - What Live.mp3");
        assert_eq!(file_name("..", "../../etc/passwd", "mp3"), " - etc passwd.mp3");
        let taken = ["a.mp3", "a (2).mp3"];
        assert_eq!(free_name("a.mp3", |n| taken.contains(&n)), "a (3).mp3");
        assert_eq!(free_name("b.mp3", |n| taken.contains(&n)), "b.mp3");
    }

    #[test]
    fn knows_the_calendar() {
        assert_eq!(days("1970-01-01"), Some(0));
        assert_eq!(days("2026-12-21"), Some(20_808));
        assert_eq!(days("soon"), None);
        // Monday 21 December 2026, just after midnight in New York, and just before.
        let monday = 20_808 * DAY + 5 * 3600;
        assert_eq!(week_of(monday + 60, -5 * 3600), week_of(monday - 60, -5 * 3600) + 1);
        assert_eq!(week_of(monday + 60, -5 * 3600), week_of(monday + 6 * DAY, -5 * 3600));
    }

    #[test]
    fn reads_claudes_answer_either_way() {
        let inner = r#"{"name":"Night Run","songs":[{"title":"A","artist":"B"},{"title":"no artist"}]}"#;
        let as_text = serde_json::json!({ "result": inner }).to_string();
        let as_data = serde_json::json!({ "structured_output": serde_json::from_str::<serde_json::Value>(inner).unwrap(), "result": "" }).to_string();
        for t in [as_text, as_data] {
            assert_eq!(read_answer(&t), Some(("Night Run".into(), vec![("A".into(), "B".into())])));
        }
        assert_eq!(read_answer("I'm sorry"), None);
    }

    #[test]
    fn finds_owned_songs_by_catalogue_key() {
        let mut t = Track::default();
        (t.title, t.artist, t.album_artist) = ("Psychoboost (feat. Danny Brown)".into(), "Jane Remover, Danny Brown".into(), "Jane Remover".into());
        let keys = keys_of(&t);
        assert!(keys.contains(&"psychoboost|janeremover".into()) && !keys.contains(&"dreamflasher|janeremover".into()));
    }
}
