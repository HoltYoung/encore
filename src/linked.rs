//! Linked Apple Music and Spotify accounts: their songs and playlists are read
//! through the service's own web player, which also plays what isn't here as a file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::browser::{self, Browser, LATE, Page};
use crate::catalog;
use crate::library::{Track, album_id};
use crate::matching::{plain_title, squash};
use crate::taste::lead;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    Apple,
    Spotify,
}
use Service::*;

impl Service {
    fn id(self) -> &'static str {
        if self == Apple { "apple" } else { "spotify" }
    }
    pub fn name(self) -> &'static str {
        if self == Apple { "Apple Music" } else { "Spotify" }
    }
    fn home(self) -> &'static str {
        if self == Apple { "https://music.apple.com/us/new" } else { "https://open.spotify.com/" }
    }
    fn sign_in(self) -> &'static str {
        match self {
            Apple => "https://music.apple.com/us/new",
            Spotify => "https://accounts.spotify.com/login?continue=https%3A%2F%2Fopen.spotify.com%2F",
        }
    }
    /// Only ever looks at the player's own page, never at the sign-in form.
    fn signed_in(self) -> &'static str {
        match self {
            Apple => "return location.host === 'music.apple.com' && !!window.MusicKit?.getInstance?.()?.isAuthorized",
            Spotify => "return location.host === 'open.spotify.com' && !!document.querySelector('[data-testid=user-widget-link]')",
        }
    }
    /// Bring up the sign-in form, where the page does not open on it.
    fn show_form(self) -> &'static str {
        match self {
            Apple => "const b = window.MusicKit?.getInstance?.() && document.querySelector('[data-testid=sign-in-button]'); b?.click(); return !!b",
            // Spotify opens on its form, and comes back signed in.
            Spotify => "return false",
        }
    }
    fn script(self) -> String {
        let own = if self == Apple { include_str!("pages/apple.js") } else { include_str!("pages/spotify.js") };
        format!("{}\n{own}", include_str!("pages/common.js"))
    }
}

/// The service and song a track's path stands for, if it is not a file.
pub fn streamed(path: &Path) -> Option<(Service, &str)> {
    let (service, id) = path.to_str()?.split_once(':')?;
    [Apple, Spotify].into_iter().find(|s| s.id() == service).map(|s| (s, id))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Far {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub secs: f64,
    pub art: String,
    pub explicit: bool,
    pub track: u32,
    pub disc: u32,
    pub year: String,
    pub genre: String,
    added: u64,
}

impl Far {
    fn key(&self) -> String {
        catalog::key(&tidy(&self.title), lead(&self.artist))
    }

    #[allow(clippy::field_reassign_with_default)] // two of its fields are the library's own
    fn as_track(&self, s: Service, loose: bool) -> Track {
        let album = self.album.trim_end_matches(" - Single").trim_end_matches(" - EP").to_string();
        let (id, by) = (format!("{}-{}", s.id(), self.id), lead(&self.artist).to_string());
        let mut t = Track::default();
        t.path = format!("{}:{}", s.id(), self.id).into();
        t.title = self.title.clone();
        t.artist = self.artist.clone();
        t.album_id = if album.is_empty() { id.clone() } else { album_id(&by, &album) };
        t.album_artist = by;
        t.album = album;
        t.track = self.track;
        t.disc = self.disc;
        t.year = self.year.clone();
        t.genre = self.genre.clone();
        t.duration = self.secs;
        t.format = s.name().into();
        t.explicit = self.explicit;
        t.added = self.added;
        t.from = s.id().into();
        t.art_url = self.art.clone();
        t.loose = loose;
        t.id = id;
        t
    }
}

/// Spotify writes "Song - 2011 Remaster" and "Song - feat. X".
fn tidy(title: &str) -> String {
    match title.split_once(" - ") {
        Some((t, rest)) if ["remaster", "feat", "from ", "single version", "album version"].iter().any(|w| rest.to_lowercase().contains(w)) => t.into(),
        _ => title.into(),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct List {
    id: String,
    name: String,
    songs: Vec<Far>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Account {
    linked: bool,
    /// Linked, but the service asks for a new sign-in. Only that changes it back.
    signed_out: bool,
    name: String,
    /// The plan plays whole songs without adverts.
    stream: bool,
    synced: u64,
    songs: Vec<Far>,
    lists: Vec<List>,
    /// Artists the service says are played or followed.
    often: Vec<String>,
    /// Songs outside the library that were looked up to be played.
    found: Vec<Far>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    apple: Account,
    spotify: Account,
}

impl Saved {
    fn of(&mut self, s: Service) -> &mut Account {
        if s == Apple { &mut self.apple } else { &mut self.spotify }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ListView {
    id: String,
    name: String,
    songs: Vec<SongView>,
}

#[derive(Clone, Debug, Serialize)]
struct SongView {
    #[serde(flatten)]
    song: catalog::Song,
    /// Its id among the tracks, when it can be streamed.
    track: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct View {
    service: Service,
    linked: bool,
    signed_out: bool,
    name: String,
    stream: bool,
    synced: u64,
    songs: usize,
    lists: Vec<ListView>,
    /// "signing in" or "reading", while either is going on.
    busy: &'static str,
    error: String,
    possible: bool,
}

/// What the hidden player is doing, for the engine.
#[derive(Clone, Debug, Default)]
pub struct Now {
    pub turn: u64,
    pub at: f64,
    pub playing: bool,
    pub started: bool,
    pub ended: bool,
    pub failed: Option<String>,
    /// It failed for a reason that stops every song, and `failed` says it to the listener.
    pub stuck: bool,
    pub seen: Option<Instant>,
}

impl Now {
    pub fn position(&self) -> f64 {
        self.at + self.seen.filter(|_| self.playing).map_or(0.0, |s| s.elapsed().as_secs_f64().min(2.0))
    }
}

/// How the engine plays songs that are not files.
pub trait Streams: Send {
    fn play(&self, turn: u64, path: &Path, at: f64, volume: f32);
    /// This is about to be asked for.
    fn ready(&self, path: &Path);
    fn pause(&self);
    fn resume(&self);
    fn seek(&self, at: f64);
    fn volume(&self, to: f32);
    fn now(&self) -> Now;
}

enum Deck {
    Play { turn: u64, service: Service, id: String, at: f64 },
    Ready(Service),
    Pause,
    Resume,
    Seek(f64),
    Volume(f32),
}

struct Inner {
    file: PathBuf,
    profile: PathBuf,
    saved: Mutex<Saved>,
    state: Mutex<HashMap<Service, (&'static str, String)>>,
    browser: Mutex<Option<Arc<Browser>>>,
    /// One page plays; another reads lists and searches, so neither disturbs the other.
    open: Mutex<HashMap<(Service, bool), Page>>,
    opening: Mutex<()>,
    used: Mutex<Instant>,
    signing: Mutex<()>,
    missed: Mutex<HashSet<String>>,
    now: Mutex<Now>,
    tell: Box<dyn Fn(bool) + Send + Sync>,
}

#[derive(Clone)]
pub struct Linked {
    i: Arc<Inner>,
    deck: Sender<Deck>,
}

fn signed_out(s: Service) -> String {
    format!("{} signed you out. Sign in again in Settings.", s.name())
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Linked {
    /// `tell(songs)` is called when something changed; `songs` if the tracks did.
    pub fn start(file: PathBuf, profile: PathBuf, tell: impl Fn(bool) + Send + Sync + 'static) -> Self {
        let i = Arc::new(Inner {
            saved: Mutex::new(crate::store::load(&file)),
            file,
            profile,
            state: Default::default(),
            browser: Default::default(),
            open: Default::default(),
            opening: Default::default(),
            used: Mutex::new(Instant::now()),
            signing: Default::default(),
            missed: Default::default(),
            now: Default::default(),
            tell: Box::new(tell),
        });
        let (deck, rx) = channel();
        let player = i.clone();
        std::thread::Builder::new().name("streams".into()).spawn(move || player.play_on(rx)).expect("streams thread");
        let me = Self { i, deck };
        let keeper = me.clone();
        std::thread::spawn(move || keeper.keep_up());
        me
    }

    /// Read linked accounts again now and then, and let an idle browser go.
    fn keep_up(&self) {
        let mut tried: HashMap<Service, Instant> = HashMap::new();
        std::thread::sleep(secs(2));
        loop {
            for s in [Apple, Spotify] {
                let (linked, synced) = self.i.with(s, |a| (a.linked && !a.signed_out, a.synced));
                if linked && tried.get(&s).is_none_or(|t| t.elapsed() > secs(1800)) {
                    tried.insert(s, Instant::now());
                    if unix().saturating_sub(synced) > 3600 {
                        self.i.sync(s);
                    }
                }
            }
            std::thread::sleep(secs(20));
            let idle = !self.i.now.lock().unwrap().playing && self.i.used.lock().unwrap().elapsed() > secs(300);
            if idle && self.i.signing.try_lock().is_ok() {
                self.i.shut();
            }
        }
    }

    pub fn view(&self) -> Vec<View> {
        let state = self.i.state.lock().unwrap();
        let mut saved = self.i.saved.lock().unwrap();
        let possible = browser::installed().is_some();
        [Apple, Spotify]
            .map(|s| {
                let (busy, error) = state.get(&s).cloned().unwrap_or_default();
                let a = saved.of(s);
                let song = |f: &Far| SongView {
                    song: catalog::Song {
                        key: f.key(),
                        title: f.title.clone(),
                        artist: lead(&f.artist).into(),
                        album: f.album.clone(),
                        secs: f.secs.round() as u32,
                        explicit: f.explicit,
                        art: f.art.clone(),
                        ..Default::default()
                    },
                    track: if a.stream { format!("{}-{}", s.id(), f.id) } else { String::new() },
                };
                let liked = (s == Spotify && !a.songs.is_empty()).then(|| ListView { id: "liked".into(), name: "Liked Songs".into(), songs: a.songs.iter().map(song).collect() });
                let lists = liked.into_iter().chain(a.lists.iter().map(|l| ListView { id: l.id.clone(), name: l.name.clone(), songs: l.songs.iter().map(song).collect() }));
                View { service: s, linked: a.linked, signed_out: a.signed_out, name: a.name.clone(), stream: a.stream, synced: a.synced, songs: a.songs.len(), lists: lists.collect(), busy, error, possible }
            })
            .into()
    }

    /// Everything that can be streamed, as tracks.
    pub fn tracks(&self) -> Vec<Track> {
        let mut saved = self.i.saved.lock().unwrap();
        let mut out: Vec<Track> = vec![];
        for s in [Apple, Spotify] {
            let a = saved.of(s);
            if !a.linked || !a.stream {
                continue;
            }
            let mut seen = HashSet::new();
            let all = a.songs.iter().map(|f| (f, false)).chain(a.lists.iter().flat_map(|l| &l.songs).chain(&a.found).map(|f| (f, true)));
            out.extend(all.filter(|(f, _)| seen.insert(f.id.clone())).map(|(f, loose)| f.as_track(s, loose)));
        }
        out
    }

    /// Artists linked accounts say are liked, with how strongly each was named.
    pub fn often(&self) -> Vec<(String, u32)> {
        let mut saved = self.i.saved.lock().unwrap();
        let mut count: HashMap<String, u32> = HashMap::new();
        for s in [Apple, Spotify] {
            let a = saved.of(s);
            // Songs that cannot be streamed are not among the tracks, but still say something.
            let quiet = a.songs.iter().chain(a.lists.iter().flat_map(|l| &l.songs)).filter(|_| !a.stream).map(|f| &f.artist);
            for name in a.often.iter().chain(quiet) {
                *count.entry(lead(name).to_string()).or_default() += 1;
            }
        }
        count.into_iter().collect()
    }

    pub fn can_stream(&self) -> bool {
        [Apple, Spotify].iter().any(|s| self.i.can_stream(*s))
    }

    /// A song with this id may be wanted soon, so have its player open.
    pub fn warm(&self, id: &str) {
        let Some(s) = [Apple, Spotify].into_iter().find(|s| id.starts_with(&format!("{}-", s.id()))) else { return };
        let i = self.i.clone();
        // Someone else opening a page right now is most likely opening this one.
        if i.can_stream(s) && i.opening.try_lock().is_ok() {
            std::thread::spawn(move || i.page(s, true));
        }
    }

    /// Find a song on a linked service. Returns its track id; it is among the tracks by then.
    pub fn find(&self, song: &catalog::Song) -> Option<String> {
        if self.i.missed.lock().unwrap().contains(&song.key) {
            return None;
        }
        let mut answered = true;
        for s in [Apple, Spotify] {
            if !self.i.can_stream(s) {
                continue;
            }
            let text = json!(format!("{} {}", plain_title(&song.title), lead(&song.artist))).to_string();
            let found = self.i.ask(s, false, &format!("return encore.search({text})"), secs(12));
            let Ok(all) = found.and_then(|v| serde_json::from_value::<Vec<Far>>(v).map_err(|e| e.to_string())) else {
                answered = false;
                continue;
            };
            if let Some(f) = best(&all, song) {
                self.i.with(s, |a| {
                    a.found.retain(|x| x.id != f.id);
                    a.found.push(f.clone());
                    let extra = a.found.len().saturating_sub(3000);
                    a.found.drain(..extra);
                });
                self.i.save();
                (self.i.tell)(true);
                return Some(format!("{}-{}", s.id(), f.id));
            }
        }
        if answered {
            self.i.missed.lock().unwrap().insert(song.key.clone());
        }
        None
    }

    /// Show the service's sign-in window, then read the account.
    pub fn link(&self, s: Service) {
        let i = self.i.clone();
        std::thread::spawn(move || {
            let Ok(_one) = i.signing.try_lock() else { return };
            i.mark(s, "signing in", "");
            let done = i.sign_in(s);
            drop(_one);
            match done {
                Ok(()) => {
                    i.with(s, |a| (a.linked, a.signed_out) = (true, false));
                    i.sync(s);
                }
                Err(e) => i.mark(s, "", &e),
            }
        });
    }

    pub fn sync(&self, s: Service) {
        let i = self.i.clone();
        std::thread::spawn(move || i.sync(s));
    }

    /// Forget the account, and sign its page out.
    pub fn unlink(&self, s: Service) {
        self.i.with(s, |a| *a = Account::default());
        self.i.save();
        self.i.mark(s, "", "");
        (self.i.tell)(true);
        let i = self.i.clone();
        std::thread::spawn(move || {
            for player in [true, false] {
                i.drop_page(s, player);
            }
            if let Err(e) = i.forget(s) {
                eprintln!("signing out of {}: {e}", s.name());
            }
        });
    }

    pub fn quit(&self) {
        self.i.shut();
    }
}

/// The song meant, if it is among what a service found.
fn best(all: &[Far], want: &catalog::Song) -> Option<Far> {
    let (title, by) = (squash(&plain_title(&want.title)), squash(lead(&want.artist)));
    let fits = |f: &&Far| {
        squash(&plain_title(&tidy(&f.title))) == title
            && squash(&f.artist).contains(&by)
            && (want.secs == 0 || f.secs == 0.0 || (f.secs - want.secs as f64).abs() <= 5.0)
    };
    // The service's own order breaks ties; a censored copy only if there is no other.
    all.iter().filter(fits).min_by_key(|f| (want.explicit && !f.explicit, squash(&f.album) != squash(&want.album))).cloned()
}

impl Inner {
    fn with<T>(&self, s: Service, f: impl FnOnce(&mut Account) -> T) -> T {
        f(self.saved.lock().unwrap().of(s))
    }

    fn can_stream(&self, s: Service) -> bool {
        self.with(s, |a| a.linked && a.stream && !a.signed_out)
    }

    /// Whether the service still knows the listener.
    fn signed(&self, s: Service, player: bool) -> Result<bool, String> {
        let signed = self.ask(s, player, "return encore.state()", secs(5))?["signed"] == true;
        if self.with(s, |a| std::mem::replace(&mut a.signed_out, a.linked && !signed) == signed) {
            self.save();
            let busy = self.state.lock().unwrap().get(&s).map_or("", |x| x.0);
            self.mark(s, busy, "");
        }
        Ok(signed)
    }

    fn save(&self) {
        crate::store::save(&self.file, &*self.saved.lock().unwrap());
    }

    fn mark(&self, s: Service, busy: &'static str, error: &str) {
        self.state.lock().unwrap().insert(s, (busy, error.into()));
        (self.tell)(false);
    }

    fn browser(&self) -> Result<Arc<Browser>, String> {
        *self.used.lock().unwrap() = Instant::now();
        let mut held = self.browser.lock().unwrap();
        if let Some(b) = held.as_ref().filter(|b| b.alive()) {
            return Ok(b.clone());
        }
        self.open.lock().unwrap().clear();
        let b = Arc::new(Browser::start(&self.profile, None)?);
        *held = Some(b.clone());
        Ok(b)
    }

    fn shut(&self) {
        let b = self.browser.lock().unwrap().take();
        self.open.lock().unwrap().clear();
        if let Some(b) = b {
            b.close();
        }
    }

    fn drop_page(&self, s: Service, player: bool) {
        let page = self.open.lock().unwrap().remove(&(s, player));
        let b = self.browser.lock().unwrap().clone();
        if let (Some(p), Some(b)) = (page, b) {
            let _ = b.call(None, "Target.closeTarget", json!({ "targetId": p.target }), secs(5));
        }
    }

    /// The service's page, if it is there and the browser is still running.
    fn opened(&self, s: Service, player: bool) -> Option<Page> {
        self.browser.lock().unwrap().as_ref().filter(|b| b.alive())?;
        self.open.lock().unwrap().get(&(s, player)).cloned()
    }

    /// The service's page, opened and ready.
    fn page(&self, s: Service, player: bool) -> Result<Page, String> {
        if self.signing.try_lock().is_err() {
            return Err("Finish signing in first.".into());
        }
        *self.used.lock().unwrap() = Instant::now();
        // One that is open must not wait for another that is still opening.
        if let Some(p) = self.opened(s, player) {
            return Ok(p);
        }
        let _turn = self.opening.lock().unwrap();
        let b = self.browser()?;
        if let Some(p) = self.opened(s, player) {
            return Ok(p);
        }
        let page = b.open(s.home(), &s.script())?;
        let end = Instant::now() + secs(35);
        loop {
            // Signing in shows a moment after the page itself is up.
            let state = b.run(&page.session, "return window.encore?.state?.()", secs(5)).unwrap_or_default();
            if state["ready"] == true && (state["signed"] == true || Instant::now() + secs(25) > end) {
                break;
            }
            if Instant::now() > end || !b.alive() {
                let _ = b.call(None, "Target.closeTarget", json!({ "targetId": page.target }), secs(5));
                return Err(format!("{} can’t be reached right now.", s.name()));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        self.open.lock().unwrap().insert((s, player), page.clone());
        Ok(page)
    }

    fn ask(&self, s: Service, player: bool, code: &str, wait: Duration) -> Result<Value, String> {
        let clear = |e: String| if e == LATE { format!("{} isn’t answering right now.", s.name()) } else { e };
        let page = self.page(s, player).map_err(clear)?;
        self.browser()?.run(&page.session, code, wait).map_err(clear)
    }

    /// Delete the service's cookies, which are what keeps it signed in.
    fn forget(&self, s: Service) -> Result<(), String> {
        let _turn = self.opening.lock().unwrap();
        let b = self.browser()?;
        let site = if s == Apple { "apple.com" } else { "spotify.com" };
        let t = b.call(None, "Target.createTarget", json!({ "url": "about:blank" }), secs(20))?;
        let target = t["targetId"].as_str().unwrap_or_default().to_string();
        let session = b.attach(&target)?;
        let all = b.call(None, "Storage.getCookies", json!({}), secs(10))?;
        for c in all["cookies"].as_array().into_iter().flatten() {
            let domain = c["domain"].as_str().unwrap_or_default().trim_start_matches('.');
            if domain == site || domain.ends_with(&format!(".{site}")) {
                b.call(Some(&session), "Network.deleteCookies", json!({ "name": c["name"], "domain": c["domain"], "path": c["path"] }), secs(5))?;
            }
        }
        for home in ["https://music.apple.com", "https://open.spotify.com"].iter().filter(|h| h.ends_with(site)) {
            b.call(Some(&session), "Storage.clearDataForOrigin", json!({ "origin": home, "storageTypes": "all" }), secs(10))?;
        }
        b.call(None, "Target.closeTarget", json!({ "targetId": target }), secs(5))?;
        Ok(())
    }

    fn sign_in(&self, s: Service) -> Result<(), String> {
        // One browser at a time can hold the sign-ins.
        self.shut();
        let _still = self.opening.lock().unwrap();
        let b = Browser::start(&self.profile, Some(s.sign_in()))?;
        let mut sessions: HashMap<String, String> = HashMap::new();
        let mut shown = false;
        let end = Instant::now() + secs(900);
        let done = loop {
            std::thread::sleep(Duration::from_millis(1200));
            let Ok(pages) = b.pages() else { break false };
            if pages.is_empty() || Instant::now() > end {
                break false;
            }
            let site = if s == Apple { "https://music.apple.com/" } else { "https://open.spotify.com/" };
            let signed = pages.iter().filter(|(_, url)| url.starts_with(site)).any(|(t, _)| {
                if !sessions.contains_key(t)
                    && let Ok(id) = b.attach(t)
                {
                    sessions.insert(t.clone(), id);
                }
                let Some(id) = sessions.get(t) else { return false };
                let signed = b.run(id, s.signed_in(), secs(4)).is_ok_and(|v| v == true);
                if !signed && !shown {
                    shown = b.run(id, s.show_form(), secs(4)).is_ok_and(|v| v == true);
                }
                signed
            });
            if signed {
                // Let it finish storing the sign-in.
                std::thread::sleep(secs(2));
                break true;
            }
        };
        b.close();
        if done { Ok(()) } else { Err(format!("The {} window closed before you were signed in. Try Link again.", s.name())) }
    }

    fn sync(&self, s: Service) {
        if self.state.lock().unwrap().get(&s).is_some_and(|x| x.0 == "reading") {
            return;
        }
        self.mark(s, "reading", "");
        let read = || -> Result<(Value, Value), String> {
            if !self.signed(s, false)? {
                return Err(signed_out(s));
            }
            let account = self.ask(s, false, "return encore.account()", secs(25))?;
            Ok((account, self.ask(s, false, "return encore.library()", secs(600))?))
        };
        let result = read().and_then(|(account, lib)| {
            #[derive(Deserialize)]
            struct Read {
                songs: Vec<Far>,
                lists: Vec<List>,
                often: Vec<String>,
                missed: usize,
            }
            let lib: Read = serde_json::from_value(lib).map_err(|e| format!("{} changed something: {e}", s.name()))?;
            Ok((account, lib))
        });
        // Reading is over; playing keeps its own page.
        self.drop_page(s, false);
        {
            // Nothing else is using the browser, so it need not wait to be idle.
            let _turn = self.opening.lock().unwrap();
            if self.open.lock().unwrap().is_empty() {
                self.shut();
            }
        }
        let changed = match result {
            Ok((account, mut lib)) => {
                let gone = self.with(s, |a| {
                    if !a.linked {
                        return true;
                    }
                    let known: HashMap<String, u64> = a.songs.iter().map(|f| (f.id.clone(), f.added)).collect();
                    let (first, at, n) = (a.synced == 0, unix(), lib.songs.len() as u64);
                    for (i, f) in lib.songs.iter_mut().enumerate() {
                        // What was there before linking is not news.
                        f.added = known.get(&f.id).copied().unwrap_or(if first { n - i as u64 } else { at });
                    }
                    if lib.missed > 0 {
                        // Keep a list that could not be read this time.
                        let old = a.lists.iter().filter(|l| !lib.lists.iter().any(|x| x.id == l.id)).cloned().collect::<Vec<_>>();
                        lib.lists.extend(old);
                        if lib.songs.is_empty() {
                            lib.songs = std::mem::take(&mut a.songs);
                        }
                    }
                    (a.songs, a.lists, a.often, a.synced) = (lib.songs, lib.lists, lib.often, at);
                    (a.name, a.stream) = (account["name"].as_str().unwrap_or_default().into(), account["stream"] == true);
                    false
                });
                if !gone {
                    self.missed.lock().unwrap().clear();
                    self.save();
                }
                self.mark(s, "", "");
                !gone
            }
            Err(e) => {
                eprintln!("{}: {e}", s.name());
                self.save();
                self.mark(s, "", &e);
                false
            }
        };
        if changed {
            (self.tell)(true);
        }
    }

    // ---- Playing ----

    /// Show in Settings that a new sign-in is needed.
    fn sign_out(&self, s: Service) -> String {
        let why = signed_out(s);
        self.mark(s, "", &why);
        why
    }

    /// Tell the engine, unless it has moved on to another song.
    fn fail(&self, turn: u64, why: String, stuck: bool) {
        let mut now = self.now.lock().unwrap();
        if now.turn == turn {
            (now.failed, now.stuck, now.playing) = (Some(why), stuck, false);
        }
    }

    fn play_on(&self, rx: Receiver<Deck>) {
        // What is on: the service, the song, when it was asked for.
        let mut on: Option<(Service, String, Instant, u64)> = None;
        let mut volume = 1.0f32;
        let mut want = false;
        let mut kept: Option<Deck> = None;
        loop {
            let next = match kept.take() {
                Some(d) => Ok(d),
                None => rx.recv_timeout(Duration::from_millis(if want { 250 } else { 3000 })),
            };
            match next {
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Deck::Play { turn, service, id, at }) => {
                    // Pressing Next five times should only load the fifth song.
                    let mut last = (turn, service, id, at);
                    while let Ok(d) = rx.try_recv() {
                        match d {
                            Deck::Play { turn, service, id, at } => last = (turn, service, id, at),
                            Deck::Volume(v) => volume = v,
                            other => {
                                kept = Some(other);
                                break;
                            }
                        }
                    }
                    let (turn, service, id, at) = last;
                    if let Some((old, ..)) = on.take().filter(|o| o.0 != service) {
                        let _ = self.ask(old, true, "encore.pause()", secs(3));
                    }
                    *self.now.lock().unwrap() = Now { turn, at, ..Default::default() };
                    want = true;
                    // Started, not awaited: the page reports how it goes.
                    let code = format!("encore.volume({volume}); encore.play({}, {at})", json!(id));
                    let begun = match self.signed(service, true) {
                        Ok(true) => self.ask(service, true, &code, secs(8)).map(drop),
                        Ok(false) => Err(self.sign_out(service)),
                        Err(e) => Err(e),
                    };
                    if let Err(e) = begun {
                        eprintln!("{}: {e}", service.name());
                        self.fail(turn, e, true);
                        want = false;
                    } else {
                        on = Some((service, id, Instant::now(), turn));
                    }
                }
                Ok(Deck::Ready(s)) => drop(self.page(s, true)),
                Ok(Deck::Volume(v)) => {
                    volume = v;
                    if let Some((s, ..)) = &on {
                        let _ = self.ask(*s, true, &format!("encore.volume({v})"), secs(3));
                    }
                }
                Ok(d) => {
                    if let Some((s, id, asked, _)) = &mut on {
                        let code = match d {
                            Deck::Pause => {
                                want = false;
                                "encore.pause()".to_string()
                            }
                            Deck::Seek(at) => {
                                let mut now = self.now.lock().unwrap();
                                (now.at, now.seen) = (at, Some(Instant::now()));
                                format!("encore.seek({at})")
                            }
                            _ => {
                                (want, *asked) = (true, Instant::now());
                                let at = self.now.lock().unwrap().at;
                                // The browser may have been let go during a long pause, so say what to play.
                                format!("encore.volume({volume}); encore.resume({}, {at})", json!(id))
                            }
                        };
                        let _ = self.ask(*s, true, &code, secs(8));
                        if !want {
                            let mut now = self.now.lock().unwrap();
                            (now.at, now.playing) = (now.position(), false);
                        }
                    }
                    if want {
                        // Give a jump a moment before believing the page's clock again.
                        std::thread::sleep(Duration::from_millis(150));
                    }
                }
            }
            if !want {
                continue;
            }
            let Some((s, _, asked, turn)) = &on else { continue };
            let seen = self.ask(*s, true, "return encore.now()", secs(4)).unwrap_or_default();
            let mut now = self.now.lock().unwrap();
            if now.turn != *turn {
                // The next song was asked for meanwhile; this is about the one before.
                continue;
            }
            let playing = seen["playing"] == true;
            if playing || now.started {
                now.at = seen["at"].as_f64().unwrap_or(now.at);
            }
            (now.playing, now.seen) = (playing, Some(Instant::now()));
            now.started |= playing;
            let wrong = seen["wrong"].as_str().filter(|w| !w.is_empty()).map(str::to_string);
            let wrong = wrong.or((seen["preview"] == true && playing).then(|| "only a preview came".into()));
            let failed = wrong.or((!playing && !now.started && asked.elapsed() > secs(25)).then(|| "it did not start".into()));
            now.ended = now.started && seen["ended"] == true;
            if now.ended || failed.is_some() {
                want = false;
                now.playing = false;
                drop(now);
                if let Some(f) = failed {
                    eprintln!("{}: {f}", s.name());
                    let _ = self.ask(*s, true, "encore.pause()", secs(3));
                    match self.signed(*s, true) {
                        Ok(true) => self.fail(*turn, f, false),
                        Ok(false) => self.fail(*turn, self.sign_out(*s), true),
                        Err(e) => self.fail(*turn, e, true),
                    }
                }
            }
        }
    }
}

impl Streams for Linked {
    fn play(&self, turn: u64, path: &Path, at: f64, volume: f32) {
        *self.i.now.lock().unwrap() = Now { turn, at, ..Default::default() };
        if let Some((service, id)) = streamed(path) {
            let _ = self.deck.send(Deck::Volume(volume));
            let _ = self.deck.send(Deck::Play { turn, service, id: id.into(), at });
        }
    }
    fn ready(&self, path: &Path) {
        if let Some((service, _)) = streamed(path).filter(|(s, _)| self.i.can_stream(*s)) {
            let _ = self.deck.send(Deck::Ready(service));
        }
    }
    fn pause(&self) {
        let _ = self.deck.send(Deck::Pause);
    }
    fn resume(&self) {
        let _ = self.deck.send(Deck::Resume);
    }
    fn seek(&self, at: f64) {
        let _ = self.deck.send(Deck::Seek(at));
    }
    fn volume(&self, to: f32) {
        let _ = self.deck.send(Deck::Volume(to));
    }
    fn now(&self) -> Now {
        self.i.now.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn far(id: &str, title: &str, artist: &str, secs: f64) -> Far {
        Far { id: id.into(), title: title.into(), artist: artist.into(), secs, ..Default::default() }
    }

    #[test]
    fn finds_the_song_meant() {
        let all = [
            far("1", "Poster Boy (Slowed + Reverb)", "aurelia", 158.0),
            far("2", "poster boy", "2hollis", 160.0),
            far("3", "poster boy", "2hollis, Someone", 121.0),
        ];
        let want = |secs| catalog::Song { title: "Poster Boy".into(), artist: "2hollis".into(), secs, ..Default::default() };
        assert_eq!(best(&all, &want(121)).unwrap().id, "3");
        assert_eq!(best(&all, &want(0)).unwrap().id, "2");
        assert!(best(&all, &want(300)).is_none());
    }

    #[test]
    fn streams_are_not_files() {
        assert_eq!(streamed(Path::new("apple:123")), Some((Apple, "123")));
        assert_eq!(streamed(Path::new("/music/apple: a song.mp3")), None);
        let t = far("9", "Let It Be - Remastered 2009", "The Beatles", 243.0);
        assert_eq!(t.key(), catalog::key("Let It Be", "The Beatles"));
        assert_eq!(t.as_track(Spotify, true).id, "spotify-9");
    }
}
