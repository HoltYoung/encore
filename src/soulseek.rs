//! Finds and downloads songs through Nicotine+. One thread owns everything: it
//! talks to our Nicotine+ plugin, collects what people share, picks the best
//! copy, and moves on to another person when a download stalls or is refused.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::matching::{File, Group, Want, fold, group, score, squash, plain_title, without_guests};

use crate::{dj, web};

const APP: &str = "org.nicotine_plus.Nicotine";
const PLUGIN: &str = "encore_bridge";
/// Nicotine+'s command line: a Python script, in or out of its sandbox.
const RUNNING: &str = r"^[^ ]*python[0-9.]*( -[^ ]+)* [^ ]*/nicotine( |$)";

/// Soulseek bans accounts that search too fast; stay well inside its limit.
const SEARCHES: usize = 28;
const SEARCH_WINDOW: Duration = Duration::from_secs(220);
/// Give up on someone who neither sends nor refuses.
const STALL: Duration = Duration::from_secs(25);
/// Fetching ahead gives up on a song after this long in someone's line.
const PATIENCE: Duration = Duration::from_secs(300);
/// Fetching ahead leaves this many searches free for the listener.
const RESERVED: usize = 12;
/// The plugin version this build needs.
const PLUGIN_VERSION: u64 = 2;
const MAX_FILES: usize = 6000;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Order {
    /// The interface's name for this song, to show progress in the right place.
    pub key: String,
    #[serde(flatten)]
    pub want: Want,
    pub art: String,
    /// Fetched ahead of time: waits behind anything the listener asked for.
    pub quiet: bool,
    /// Goes to the stash instead of the library.
    pub stash: bool,
    /// Where it came from last time, tried first.
    pub source: Option<File>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Ask {
    /// Get songs known from the catalogue. Several at once are one album.
    Get { songs: Vec<Order> },
    /// Search everything people share, for what no catalogue lists.
    Dig { text: String },
    /// Get a line from the results of `Dig`.
    GetFound { key: String },
    Cancel { job: u64 },
    Retry { job: u64 },
    ClearDone,
    /// Quit a Nicotine+ that runs without our plugin; it opens again with it.
    Restart,
    /// Open Nicotine+ again after it was closed.
    Open,
}

enum Msg {
    Ask(Ask),
    Up(UnixStream),
    Line(Value),
    Down,
    Web { job: u64, news: Web },
}

/// How looking beyond Soulseek goes.
enum Web {
    Step(web::Step),
    Done(PathBuf),
    Nowhere,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Searching,
    Waiting,
    Downloading,
    Done,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub id: u64,
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art: String,
    pub state: State,
    pub note: String,
    pub done: u64,
    pub size: u64,
    pub speed: u64,
    pub label: String,
    /// The finished file.
    pub file: Option<PathBuf>,
    pub quiet: bool,
    pub stash: bool,
    /// Asked for from the search page too while on its way to the stash.
    pub keep: bool,
    /// Being looked for or fetched beyond Soulseek.
    pub web: bool,
    /// It was looked for there already, or is about to be.
    #[serde(skip)]
    web_asked: bool,
    #[serde(skip)]
    stop: Option<Arc<AtomicBool>>,
    /// The copy being fetched.
    #[serde(skip)]
    pub current: Option<File>,
    #[serde(skip)]
    since: Instant,
    #[serde(skip)]
    want: Want,
    /// Songs ordered together, so an album comes from one folder if possible.
    #[serde(skip)]
    batch: u64,
    #[serde(skip)]
    pools: Vec<u64>,
    #[serde(skip)]
    tries: VecDeque<String>,
    #[serde(skip)]
    copies: VecDeque<File>,
    #[serde(skip)]
    tried: HashSet<(String, String)>,
    #[serde(skip)]
    moved: Instant,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Found {
    pub text: String,
    pub busy: bool,
    pub files: usize,
    pub people: usize,
    pub groups: Vec<Group>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Link {
    /// Not needed yet.
    Idle,
    Starting,
    /// Nicotine+ is open but was started before our plugin was added.
    Restart,
    /// It was closed after Encore opened it, so Encore leaves it at that.
    Closed,
    /// Connected, but Nicotine+ is not signed in.
    Offline,
    Online,
    Missing,
}

pub enum News {
    Jobs(Vec<Job>),
    Found(Found),
    Link(Link),
}

#[derive(Default)]
struct Pool {
    text: String,
    sent: Option<Instant>,
    files: Vec<File>,
}

#[derive(Clone)]
pub struct Soulseek(Sender<Msg>);

impl Soulseek {
    pub fn start(home: &Path, tell: impl Fn(News) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let nicotine = Nicotine::new(home);
        let (socket, lines) = (nicotine.data.join("encore.sock"), tx.clone());
        std::thread::spawn(move || connect(&socket, &lines));
        let web = web::tool(home).map(|t| (t, downloads(home), tx.clone()));
        std::thread::Builder::new()
            .name("soulseek".into())
            .spawn(move || {
                let mut desk = Desk::new(nicotine, Box::new(tell));
                desk.web = web;
                desk.run(rx)
            })
            .expect("soulseek thread");
        Self(tx)
    }

    pub fn ask(&self, ask: Ask) {
        let _ = self.0.send(Msg::Ask(ask));
    }
}

/// Keep a connection to the plugin whenever Nicotine+ is running.
fn connect(socket: &Path, tx: &Sender<Msg>) {
    loop {
        if let Ok(stream) = UnixStream::connect(socket)
            && let Ok(writer) = stream.try_clone()
        {
            let _ = writer.set_write_timeout(Some(Duration::from_secs(2)));
            if tx.send(Msg::Up(writer)).is_err() {
                return;
            }
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str(&line)
                    && tx.send(Msg::Line(v)).is_err()
                {
                    return;
                }
            }
            if tx.send(Msg::Down).is_err() {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
}

struct Desk {
    nicotine: Nicotine,
    tell: Box<dyn Fn(News) + Send>,
    out: Option<UnixStream>,
    online: bool,
    link: Link,
    launched: Option<Instant>,
    checked: Option<Instant>,
    pools: HashMap<u64, Pool>,
    next: u64,
    /// Searches still to send, and when recent ones went out.
    line: VecDeque<u64>,
    sent: VecDeque<Instant>,
    jobs: Vec<Job>,
    dig: Option<u64>,
    groups: Vec<Group>,
    dig_dirty: bool,
    jobs_dirty: bool,
    /// The running Nicotine+ still has an older plugin loaded.
    outdated: bool,
    /// Nicotine+ was already opened once just to fetch ahead. If it was closed
    /// since, that was on purpose.
    opened_quietly: bool,
    /// Encore asked it to quit and has yet to open it again.
    reopen: Option<Instant>,
    /// The tool for looking beyond Soulseek, the library, and where to report.
    web: Option<(PathBuf, PathBuf, Sender<Msg>)>,
}

impl Desk {
    fn new(nicotine: Nicotine, tell: Box<dyn Fn(News) + Send>) -> Self {
        Self {
            nicotine,
            tell,
            out: None,
            online: false,
            link: Link::Idle,
            launched: None,
            checked: None,
            pools: HashMap::new(),
            next: 0,
            line: VecDeque::new(),
            sent: VecDeque::new(),
            jobs: vec![],
            dig: None,
            groups: vec![],
            dig_dirty: false,
            jobs_dirty: false,
            outdated: false,
            opened_quietly: false,
            reopen: None,
            web: None,
        }
    }

    fn run(&mut self, rx: Receiver<Msg>) {
        let mut ticked = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if ticked.elapsed() >= Duration::from_millis(400) {
                ticked = Instant::now();
                self.tick(ticked);
            }
        }
    }

    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn say(&mut self, v: Value) {
        let sent = self.out.as_mut().is_some_and(|o| writeln!(o, "{v}").is_ok());
        if !sent {
            self.out = None;
        }
    }

    // ---- What comes in ----

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Up(stream) => {
                self.out = Some(stream);
                (self.launched, self.reopen) = (None, None);
            }
            Msg::Down => {
                self.out = None;
                self.online = false;
                self.outdated = false;
                self.sent.clear();
                // Nicotine+ keeps its own download list, so ask again once it is back.
                for p in self.pools.values_mut() {
                    p.sent = None;
                }
            }
            Msg::Line(v) => self.heard(&v),
            Msg::Ask(ask) => self.asked(ask),
            Msg::Web { job, news } => self.web_news(job, news),
        }
    }

    // ---- Beyond Soulseek ----

    /// Line a song up to be looked for elsewhere, once.
    fn ask_web(&mut self, i: usize) -> bool {
        if self.web.is_none() || self.jobs[i].web_asked {
            return false;
        }
        self.drop_current(i);
        let j = &mut self.jobs[i];
        (j.web, j.web_asked, j.state) = (true, true, State::Searching);
        (j.note, j.label) = ("Looking on YouTube and SoundCloud".into(), String::new());
        (j.done, j.size, j.speed) = (0, 0, 0);
        self.jobs_dirty = true;
        true
    }

    /// Start the next one: songs asked for first, the rest one at a time.
    fn run_web(&mut self) {
        let Some((tool, library, tx)) = self.web.clone() else { return };
        let busy = self.jobs.iter().filter(|j| j.stop.is_some()).count();
        let next = |quiet: bool| self.jobs.iter().position(|j| j.web && j.stop.is_none() && j.quiet == quiet);
        let i = match (next(false), next(true)) {
            (Some(i), _) if busy < 3 => i,
            (None, Some(i)) if busy == 0 => i,
            _ => return,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let j = &mut self.jobs[i];
        j.stop = Some(stop.clone());
        let (id, want, art, stash) = (j.id, j.want.clone(), j.art.clone(), j.stash);
        let stem = self.nicotine.incoming().join(format!("web-{id}"));
        std::thread::spawn(move || {
            let tell = |news| drop(tx.send(Msg::Web { job: id, news }));
            let file = web::fetch(&tool, &want, &stem, &stop, |s| tell(Web::Step(s)));
            // Songs for the stash are named and labelled by the DJ.
            let file = if stash { file } else { file.and_then(|f| shelve(&f, &want, &art, &library)) };
            match file {
                Some(f) if !stop.load(Relaxed) => tell(Web::Done(f)),
                _ => {
                    web::sweep(&stem);
                    tell(Web::Nowhere);
                }
            }
        });
    }

    fn web_news(&mut self, id: u64, news: Web) {
        let Some(i) = self.jobs.iter().position(|j| j.id == id && j.web) else { return };
        let j = &mut self.jobs[i];
        self.jobs_dirty = true;
        match news {
            Web::Step(web::Step::Found(site)) => (j.label, j.note) = (site.clone(), format!("Found on {site}")),
            Web::Step(web::Step::Progress { done, size, speed }) => {
                (j.state, j.note) = (State::Downloading, String::new());
                (j.done, j.size, j.speed) = (done, size, speed);
            }
            Web::Done(file) => {
                (j.state, j.note, j.speed, j.done) = (State::Done, String::new(), 0, j.size);
                (j.file, j.web, j.stop) = (Some(file), false, None);
            }
            Web::Nowhere => {
                (j.state, j.note, j.label) = (State::Searching, String::new(), String::new());
                (j.done, j.size, j.speed, j.web, j.stop) = (0, 0, 0, false, None);
                // Back to the looser searches there was no time for before.
                match j.tries.pop_front() {
                    Some(text) => {
                        let pool = self.search(text);
                        self.jobs[i].pools = vec![pool];
                    }
                    None => self.fail(i, "Not on Soulseek, YouTube or SoundCloud right now"),
                }
            }
        }
    }

    fn asked(&mut self, ask: Ask) {
        match ask {
            Ask::Get { songs } => {
                let batch = self.id();
                // One search for the album usually finds every song on it.
                let shared = (songs.len() > 1)
                    .then(|| songs.first())
                    .flatten()
                    .map(|s| format!("{} {}", s.want.artist, without_guests(&s.want.album)))
                    .map(|text| self.search(text));
                for order in songs {
                    let active = |j: &&mut Job| j.key == order.key && !matches!(j.state, State::Failed | State::Done);
                    if let Some(j) = self.jobs.iter_mut().find(active) {
                        j.quiet &= order.quiet;
                        j.keep |= j.stash && !order.stash;
                        continue;
                    }
                    self.jobs.retain(|j| j.key != order.key);
                    let mut job = self.job(order.key, order.want, order.art, batch);
                    (job.quiet, job.stash) = (order.quiet, order.stash);
                    job.tries = queries(&job.want);
                    job.pools = shared.into_iter().collect();
                    if let Some(file) = order.source {
                        // Known from last time, so no need to search first.
                        job.copies.push_back(file);
                        self.jobs.push(job);
                        self.next_copy(self.jobs.len() - 1);
                        continue;
                    }
                    if shared.is_none() && let Some(text) = job.tries.pop_front() {
                        job.pools.push(self.search(text));
                    }
                    self.jobs.push(job);
                }
                self.jobs_dirty = true;
            }
            Ask::Dig { text } => {
                if let Some(old) = self.dig.take() {
                    self.forget(old);
                }
                self.groups.clear();
                self.dig = Some(self.search(text));
                self.dig_dirty = true;
            }
            Ask::GetFound { key } => {
                let Some(g) = self.groups.iter().find(|g| g.key == key).cloned() else { return };
                let id = format!("found:{key}");
                if self.jobs.iter().any(|j| j.key == id && !matches!(j.state, State::Failed | State::Done)) {
                    return;
                }
                self.jobs.retain(|j| j.key != id);
                let want = Want { title: g.title, artist: g.artist, album: String::new(), secs: g.secs };
                let batch = self.id();
                let mut job = self.job(id, want, String::new(), batch);
                job.copies = g.files.into();
                self.jobs.push(job);
                let last = self.jobs.len() - 1;
                self.next_copy(last);
            }
            Ask::Cancel { job } => {
                if let Some(i) = self.jobs.iter().position(|j| j.id == job) {
                    self.drop_current(i);
                    self.jobs.remove(i);
                    self.jobs_dirty = true;
                }
            }
            Ask::Retry { job } => {
                if let Some(i) = self.jobs.iter().position(|j| j.id == job && j.state == State::Failed) {
                    let old = self.jobs.remove(i);
                    let batch = self.id();
                    let mut job = self.job(old.key, old.want, old.art, batch);
                    job.stash = old.stash;
                    job.tries = queries(&job.want);
                    if let Some(text) = job.tries.pop_front() {
                        job.pools.push(self.search(text));
                    }
                    self.jobs.push(job);
                    self.jobs_dirty = true;
                }
            }
            Ask::Open => (self.reopen, self.launched) = (Some(Instant::now()), None),
            Ask::Restart => {
                if self.link == Link::Restart {
                    (self.reopen, self.launched) = (Some(Instant::now()), None);
                    if let Err(e) = self.nicotine.quit() {
                        eprintln!("Nicotine+: {e}");
                    }
                }
            }
            Ask::ClearDone => {
                self.jobs.retain(|j| j.quiet || !matches!(j.state, State::Done | State::Failed));
                self.jobs_dirty = true;
            }
        }
    }

    fn job(&mut self, key: String, want: Want, art: String, batch: u64) -> Job {
        Job {
            id: self.id(),
            key,
            title: want.title.clone(),
            artist: want.artist.clone(),
            album: want.album.clone(),
            art,
            state: State::Searching,
            note: String::new(),
            done: 0,
            size: 0,
            speed: 0,
            label: String::new(),
            file: None,
            quiet: false,
            stash: false,
            keep: false,
            web: false,
            web_asked: false,
            stop: None,
            since: Instant::now(),
            want,
            batch,
            pools: vec![],
            tries: VecDeque::new(),
            copies: VecDeque::new(),
            current: None,
            tried: HashSet::new(),
            moved: Instant::now(),
        }
    }

    fn search(&mut self, text: String) -> u64 {
        // The same words again: reuse what is already coming in.
        if let Some((id, _)) = self.pools.iter().find(|(_, p)| fold(&p.text) == fold(&text)) {
            return *id;
        }
        let id = self.id();
        self.pools.insert(id, Pool { text, ..Default::default() });
        self.line.push_back(id);
        id
    }

    fn forget(&mut self, id: u64) {
        if self.dig == Some(id) || self.jobs.iter().any(|j| j.state == State::Searching && j.pools.contains(&id)) {
            return;
        }
        if self.pools.remove(&id).is_some() {
            self.line.retain(|l| *l != id);
            self.say(json!({ "op": "forget", "id": id }));
        }
    }

    fn heard(&mut self, v: &Value) {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        match v["ev"].as_str().unwrap_or_default() {
            "status" => {
                self.online = v["online"].as_bool().unwrap_or(false);
                self.outdated = v["version"].as_u64().unwrap_or(1) < PLUGIN_VERSION;
                if self.outdated && let Err(e) = self.nicotine.install_plugin() {
                    eprintln!("Nicotine+ plugin: {e}");
                }
            }
            "files" => {
                let id = v["id"].as_u64().unwrap_or(0);
                let Some(pool) = self.pools.get_mut(&id) else { return };
                let number = |v: &Value| v.as_u64().map(|n| n.min(u32::MAX as u64) as u32);
                for f in v["files"].as_array().into_iter().flatten() {
                    if pool.files.len() >= MAX_FILES {
                        break;
                    }
                    let file = File {
                        user: text("user"),
                        path: f[0].as_str().unwrap_or_default().into(),
                        size: f[1].as_u64().unwrap_or(0),
                        kbps: number(&f[2]["0"]),
                        secs: number(&f[2]["1"]),
                        hz: number(&f[2]["4"]),
                        bits: number(&f[2]["5"]),
                        free: v["free"].as_bool().unwrap_or(false),
                        speed: v["speed"].as_u64().unwrap_or(0),
                        queue: number(&v["queue"]).unwrap_or(0),
                        attrs: f[2].clone(),
                    };
                    if file.size > 10_000 && !file.path.is_empty() {
                        pool.files.push(file);
                    }
                }
                self.dig_dirty |= self.dig == Some(id);
            }
            "transfer" => {
                let Some(i) = self.job_for(&text("user"), &text("path")) else { return };
                let status = text("status");
                let j = &mut self.jobs[i];
                let done = v["done"].as_u64().unwrap_or(0);
                if done > j.done {
                    j.moved = Instant::now();
                }
                j.done = done;
                j.size = v["size"].as_u64().unwrap_or(0);
                j.speed = v["speed"].as_u64().unwrap_or(0);
                match status.as_str() {
                    "Transferring" => (j.state, j.note) = (State::Downloading, String::new()),
                    "Queued" | "Getting status" => {
                        j.state = State::Waiting;
                        j.note = match v["queue"].as_u64().unwrap_or(0) {
                            0 => String::new(),
                            n => format!("Number {n} in line"),
                        };
                    }
                    // "finished" follows, with the file's real name.
                    "Finished" => {}
                    // Anything else is some form of no. Try someone else.
                    _ => self.next_copy(i),
                }
                self.jobs_dirty = true;
            }
            "finished" => {
                let Some(i) = self.job_for(&text("user"), &text("path")) else { return };
                let j = &mut self.jobs[i];
                (j.state, j.note, j.done, j.speed) = (State::Done, String::new(), j.size, 0);
                j.file = Some(text("file").into());
                j.copies.clear();
                self.jobs_dirty = true;
            }
            _ => {}
        }
    }

    fn job_for(&self, user: &str, path: &str) -> Option<usize> {
        self.jobs.iter().position(|j| {
            matches!(j.state, State::Waiting | State::Downloading)
                && j.current.as_ref().is_some_and(|c| c.user == user && c.path == path)
        })
    }

    // ---- What happens over time ----

    fn tick(&mut self, now: Instant) {
        self.keep_link(now);
        // Without Nicotine+ there is still the rest of the internet.
        if matches!(self.link, Link::Missing | Link::Restart | Link::Offline) {
            for i in 0..self.jobs.len() {
                let j = &self.jobs[i];
                if !j.quiet && !j.web && j.state == State::Searching && now.saturating_duration_since(j.since) > Duration::from_secs(3) {
                    self.ask_web(i);
                }
            }
        }
        self.run_web();
        if self.out.is_some() && self.online && !self.outdated {
            self.send_searches(now);
            for i in 0..self.jobs.len() {
                self.advance(i, now);
            }
        }
        // Searches nobody needs any more.
        let stale: Vec<u64> = self.pools.keys().copied().collect();
        for id in stale {
            self.forget(id);
        }
        self.publish(now);
    }

    fn working(&self) -> bool {
        // One that Encore closed is opened again even if nothing needs it.
        self.reopen.is_some() || self.jobs.iter().any(|j| !matches!(j.state, State::Done | State::Failed)) || self.digging(Instant::now())
    }

    fn digging(&self, now: Instant) -> bool {
        let pool = self.dig.and_then(|d| self.pools.get(&d));
        pool.is_some_and(|p| p.sent.is_none_or(|s| now - s < Duration::from_secs(14)))
    }

    fn keep_link(&mut self, now: Instant) {
        self.reopen.take_if(|t| now.saturating_duration_since(*t) > Duration::from_secs(40));
        // Fetching ahead may open Nicotine+ once, but not keep reopening it.
        let asked = self.digging(now) || self.jobs.iter().any(|j| !j.quiet && !matches!(j.state, State::Done | State::Failed));
        let may_open = asked || self.reopen.is_some() || !self.opened_quietly || self.link == Link::Restart;
        let link = match (&self.out, self.online) {
            (Some(_), _) if self.outdated => Link::Restart,
            (Some(_), true) => Link::Online,
            (Some(_), false) => Link::Offline,
            _ if !self.working() => Link::Idle,
            _ if !may_open => Link::Closed,
            _ if self.launched.is_some_and(|l| now - l < Duration::from_secs(30)) => Link::Starting,
            // Look often after asking it to quit, before anything else opens it again.
            _ if self.checked.is_some_and(|c| now - c < Duration::from_millis(if self.reopen.is_some() { 400 } else { 2000 })) => self.link,
            _ => {
                self.checked = Some(now);
                self.opened_quietly = true;
                self.nicotine.bring_up().inspect(|l| {
                    if *l == Link::Starting {
                        self.launched = Some(now);
                    }
                }).unwrap_or_else(|e| {
                    eprintln!("Nicotine+: {e}");
                    Link::Missing
                })
            }
        };
        if link != self.link {
            self.link = link;
            (self.tell)(News::Link(link));
        }
    }

    fn send_searches(&mut self, now: Instant) {
        while self.sent.front().is_some_and(|t| now - *t > SEARCH_WINDOW) {
            self.sent.pop_front();
        }
        // After a reconnect, searches still in use go out again.
        for (id, p) in &self.pools {
            if p.sent.is_none() && !self.line.contains(id) {
                self.line.push_back(*id);
            }
        }
        if self.sent.len() >= SEARCHES || self.sent.back().is_some_and(|t| now - *t < Duration::from_millis(700)) {
            return;
        }
        // What the listener is looking at comes before album leftovers.
        // Fetching ahead comes last, slowly, and never uses up the allowance.
        let asked = |id: &u64| self.jobs.iter().any(|j| !j.quiet && j.pools.contains(id));
        let spare = self.sent.len() + RESERVED < SEARCHES
            && self.sent.back().is_none_or(|t| now - *t > Duration::from_secs(5));
        let next = (self.line.iter().position(|l| Some(*l) == self.dig))
            .or_else(|| self.line.iter().position(asked))
            .or((spare && !self.line.is_empty()).then_some(0));
        if let Some(id) = next.and_then(|i| self.line.remove(i))
            && let Some(p) = self.pools.get_mut(&id)
        {
            p.sent = Some(now);
            let text = p.text.clone();
            self.sent.push_back(now);
            self.say(json!({ "op": "search", "id": id, "text": text }));
        }
    }

    fn advance(&mut self, i: usize, now: Instant) {
        let j = &self.jobs[i];
        if j.web {
            return;
        }
        if j.quiet && j.state == State::Waiting && now - j.since > PATIENCE {
            self.drop_current(i);
            return self.fail(i, "Everyone who has it is busy");
        }
        match self.jobs[i].state {
            State::Searching => self.choose(i, now),
            State::Waiting | State::Downloading if now - self.jobs[i].moved > STALL => {
                if self.jobs[i].copies.is_empty() {
                    // Nobody better to ask, so stay in line.
                    self.jobs[i].moved = now;
                } else {
                    self.drop_current(i);
                    self.next_copy(i);
                }
            }
            _ => {}
        }
    }

    /// Look at what has come in for a song and decide whether to start.
    fn choose(&mut self, i: usize, now: Instant) {
        let job = &self.jobs[i];
        let mut pools: Vec<u64> = job.pools.clone();
        // Results already on screen count too.
        pools.extend(self.dig.filter(|d| !job.pools.contains(d)));
        let mut copies: Vec<(f64, File)> = pools
            .iter()
            .filter_map(|p| self.pools.get(p))
            .flat_map(|p| &p.files)
            .filter(|f| !job.tried.contains(&(f.user.clone(), f.path.clone())))
            .filter_map(|f| score(&job.want, f).map(|s| (s, f.clone())))
            .collect();
        let homes = self.album_homes(job.batch);
        for (s, f) in &mut copies {
            *s += homes.get(&(f.user.as_str(), f.folder())).copied().unwrap_or(0.0);
            // Songs nobody asked for yet should not be enormous.
            if job.stash && f.size > 60_000_000 {
                *s -= 20.0;
            }
        }
        copies.sort_by(|a, b| b.0.total_cmp(&a.0));

        // Time since the last search for it went out; still in line counts as zero.
        let waited = job
            .pools
            .iter()
            .map(|p| self.pools.get(p).and_then(|p| p.sent).map_or(Duration::ZERO, |s| now - s))
            .min()
            .unwrap_or(Duration::MAX);
        let good = copies.first().is_some_and(|(s, f)| *s >= 75.0 && f.free);
        let secs = waited.as_secs_f32();
        if (good && secs > 3.5) || (!copies.is_empty() && secs > 8.0) {
            // One try per person; ten people is plenty.
            let mut people = HashSet::new();
            copies.retain(|(_, f)| people.insert(f.user.clone()));
            self.jobs[i].copies = copies.into_iter().take(10).map(|(_, f)| f).collect();
            self.next_copy(i);
        } else if secs > 9.0 {
            // Someone is waiting for this one, and looser searches seldom help.
            if !self.jobs[i].quiet && self.ask_web(i) {
                return;
            }
            match self.jobs[i].tries.pop_front() {
                Some(text) => {
                    let id = self.search(text);
                    if !self.jobs[i].pools.contains(&id) {
                        self.jobs[i].pools.push(id);
                    }
                }
                None if secs > 13.0 => self.fail(i, "Nobody online is sharing this right now"),
                None => {}
            }
        }
    }

    /// How much of an album each shared folder holds, as a bonus for its files.
    fn album_homes(&self, batch: u64) -> HashMap<(&str, &str), f64> {
        let songs: Vec<&Job> = self.jobs.iter().filter(|j| j.batch == batch).collect();
        let mut homes: HashMap<(&str, &str), HashSet<u64>> = HashMap::new();
        if songs.len() < 2 {
            return HashMap::new();
        }
        if let Some(pool) = songs[0].pools.first().and_then(|p| self.pools.get(p)) {
            for f in &pool.files {
                for j in &songs {
                    if score(&j.want, f).is_some() {
                        homes.entry((&f.user, f.folder())).or_default().insert(j.id);
                    }
                }
            }
        }
        homes.into_iter().map(|(k, held)| (k, held.len() as f64 / songs.len() as f64 * 30.0)).collect()
    }

    fn drop_current(&mut self, i: usize) {
        if let Some(stop) = self.jobs[i].stop.take() {
            stop.store(true, Relaxed);
        }
        if let Some(c) = self.jobs[i].current.take()
            && self.jobs[i].state != State::Done
        {
            self.say(json!({ "op": "cancel", "user": c.user, "path": c.path }));
        }
    }

    fn next_copy(&mut self, i: usize) {
        self.drop_current(i);
        self.jobs_dirty = true;
        let Some(f) = self.jobs[i].copies.pop_front() else {
            let j = &mut self.jobs[i];
            if j.tries.is_empty() {
                self.fail(i, "Everyone who had it turned us down");
            } else {
                j.state = State::Searching;
            }
            return;
        };
        let j = &mut self.jobs[i];
        j.tried.insert((f.user.clone(), f.path.clone()));
        (j.state, j.note, j.label) = (State::Waiting, String::new(), f.label());
        (j.done, j.size, j.speed, j.moved) = (0, f.size, 0, Instant::now());
        j.current = Some(f.clone());
        let mut order = json!({ "op": "download", "user": f.user, "path": f.path, "size": f.size, "attrs": f.attrs });
        if j.stash {
            order["folder"] = json!(self.nicotine.incoming());
            order["quiet"] = json!(true);
        }
        self.say(order);
    }

    fn fail(&mut self, i: usize, why: &str) {
        if self.ask_web(i) {
            return;
        }
        let j = &mut self.jobs[i];
        (j.state, j.note) = (State::Failed, why.into());
        self.jobs_dirty = true;
    }

    fn publish(&mut self, now: Instant) {
        if std::mem::take(&mut self.jobs_dirty) {
            (self.tell)(News::Jobs(self.jobs.clone()));
        }
        let busy = self.digging(now);
        if self.dig_dirty
            && let Some(pool) = self.dig.and_then(|d| self.pools.get(&d))
        {
            self.groups = group(&pool.text, &pool.files);
            (self.tell)(News::Found(Found {
                text: pool.text.clone(),
                busy,
                files: pool.files.len(),
                people: pool.files.iter().map(|f| &f.user).collect::<HashSet<_>>().len(),
                groups: self.groups.clone(),
            }));
            // One more once the search winds down, to clear the busy sign.
            self.dig_dirty = false;
        }
        if let Some(sent) = self.dig.and_then(|d| self.pools.get(&d)).and_then(|p| p.sent) {
            let age = now - sent;
            self.dig_dirty |= age > Duration::from_secs(14) && age < Duration::from_millis(14_900);
        }
    }
}

/// Ways to ask for a song, most exact first. Every word sent has to appear in a
/// file's path, so each try drops something that might not.
fn queries(want: &Want) -> VecDeque<String> {
    let title = plain_title(&want.title);
    let artist = &want.artist;
    // "Song (Deluxe Mix) - Remastered" is often just "Song".
    let short = title.split(['(', '[']).next().unwrap_or(&title).split(" - ").next().unwrap_or(&title).trim();
    let lead = artist.split([',', '&']).next().unwrap_or(artist).trim();
    let mut out: VecDeque<String> = VecDeque::new();
    for q in [format!("{artist} {title}"), format!("{lead} {short}"), format!("{lead} {}", want.album), title.clone()] {
        // Soulseek drops the sign from "$now" and knows it as "now", while others write "snow".
        let as_filed = q.contains('$').then(|| fold(&q.replace('$', " ")));
        for q in as_filed.into_iter().chain([fold(&q)]) {
            // A lone short word would match half the network.
            if squash(&q).chars().count() >= 5 && !out.contains(&q) {
                out.push_back(q);
            }
        }
    }
    out
}

/// Label a song from the web and put it in the library.
fn shelve(file: &Path, want: &Want, art: &str, library: &Path) -> Option<PathBuf> {
    let song = crate::catalog::Song {
        title: want.title.clone(),
        artist: want.artist.clone(),
        album: want.album.clone(),
        art: art.into(),
        ..Default::default()
    };
    if let Err(e) = dj::label(file, &song) {
        eprintln!("labelling {}: {e}", file.display());
    }
    let name = dj::file_name(&want.artist, &want.title, &file.extension()?.to_string_lossy());
    let to = library.join(dj::free_name(&name, |n| library.join(n).exists()));
    dj::move_file(file, &to).inspect_err(|e| eprintln!("{}: {e}", to.display())).ok()?;
    Some(to)
}

// ---- Nicotine+ itself ----------------------------------------------------

struct Nicotine {
    data: PathBuf,
    config: PathBuf,
    flatpak: bool,
}

/// Where songs fetched ahead of time wait. Inside Nicotine+'s own folder, the
/// one place a sandboxed Nicotine+ is always allowed to write.
pub fn stash(home: &Path) -> PathBuf {
    Nicotine::new(home).data.join("encore-stash")
}

/// Where Nicotine+ puts finished downloads.
pub fn downloads(home: &Path) -> PathBuf {
    let nicotine = Nicotine::new(home);
    let config = std::fs::read_to_string(&nicotine.config).unwrap_or_default();
    let set = config.lines().find_map(|l| l.strip_prefix("downloaddir = ")).map(str::trim).filter(|d| !d.is_empty());
    let set = set.unwrap_or("${NICOTINE_DATA_HOME}/downloads");
    PathBuf::from(set.replace("${NICOTINE_DATA_HOME}", &nicotine.data.to_string_lossy()))
}

impl Nicotine {
    fn new(home: &Path) -> Self {
        let base = home.join(".var/app").join(APP);
        if base.exists() {
            return Self { data: base.join("data/nicotine"), config: base.join("config/nicotine/config"), flatpak: true };
        }
        // Installed as an ordinary package.
        let dir = |var: &str, usual: &str| std::env::var_os(var).map_or_else(|| home.join(usual), PathBuf::from).join("nicotine");
        Self { data: dir("XDG_DATA_HOME", ".local/share"), config: dir("XDG_CONFIG_HOME", ".config").join("config"), flatpak: false }
    }

    fn incoming(&self) -> PathBuf {
        self.data.join("encore-stash/incoming")
    }

    /// Make sure Nicotine+ runs with our plugin. Never touches a running one.
    fn bring_up(&self) -> Result<Link, String> {
        if !self.config.exists() {
            return Err("not set up on this computer".into());
        }
        self.install_plugin().map_err(|e| e.to_string())?;
        if self.running()? {
            return Ok(Link::Restart);
        }
        self.enable_plugin().map_err(|e| e.to_string())?;
        // Its own process group, so closing Encore leaves downloads running.
        let mut command = if self.flatpak {
            let mut c = Command::new("flatpak");
            c.args(["run", APP]);
            c
        } else {
            Command::new("nicotine")
        };
        command
            .arg("--hidden")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map(|mut c| {
                std::thread::spawn(move || c.wait());
                Link::Starting
            })
            .map_err(|e| e.to_string())
    }

    fn running(&self) -> Result<bool, String> {
        if !self.flatpak {
            // Nicotine+ is a Python script, so look at whole command lines.
            let out = Command::new("pgrep").args(["-f", "(^|/)nicotine( |$)"]).output().map_err(|e| e.to_string())?;
            return Ok(out.status.success());
        }
        let out = Command::new("flatpak").args(["ps", "--columns=application"]).output().map_err(|e| e.to_string())?;
        Ok(String::from_utf8_lossy(&out.stdout).lines().any(|l| l.trim() == APP))
    }

    /// Ask it to quit the way its own Quit does, saving its settings and transfers.
    fn quit(&self) -> std::io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let me = std::fs::metadata("/proc/self")?.uid().to_string();
        Command::new("pkill").args(["-TERM", "-U", &me, "-f", RUNNING]).status().map(drop)
    }

    fn install_plugin(&self) -> std::io::Result<()> {
        let dir = self.data.join("plugins").join(PLUGIN);
        std::fs::create_dir_all(&dir)?;
        for (name, text) in [
            ("PLUGININFO", include_str!("../nicotine-plugin/PLUGININFO")),
            ("__init__.py", include_str!("../nicotine-plugin/__init__.py")),
        ] {
            let file = dir.join(name);
            if std::fs::read_to_string(&file).is_ok_and(|t| t == text) {
                continue;
            }
            std::fs::write(file, text)?;
        }
        Ok(())
    }

    /// Only while Nicotine+ is closed: it rewrites its settings when it quits.
    fn enable_plugin(&self) -> std::io::Result<()> {
        let old = std::fs::read_to_string(&self.config)?;
        let Some(new) = with_plugin(&old) else { return Ok(()) };
        // The file holds the Soulseek password: copies keep its permissions.
        std::fs::copy(&self.config, self.config.with_file_name("config.before-encore"))?;
        let tmp = self.config.with_file_name("config.encore-tmp");
        std::fs::copy(&self.config, &tmp)?;
        std::fs::write(&tmp, new)?;
        std::fs::rename(tmp, &self.config)
    }
}

/// Nicotine+'s settings with our plugin switched on; `None` if nothing to change.
fn with_plugin(config: &str) -> Option<String> {
    let mut section = "";
    let mut changed = false;
    let lines: Vec<String> = config
        .lines()
        .map(|line| {
            if line.starts_with('[') {
                section = line.trim();
            }
            let list = line.strip_prefix("enabled = [").and_then(|r| r.trim_end().strip_suffix(']'));
            match list {
                Some(list) if section == "[plugins]" && !list.contains(PLUGIN) => {
                    changed = true;
                    let comma = if list.trim().is_empty() { "" } else { ", " };
                    format!("enabled = [{list}{comma}'{PLUGIN}']")
                }
                _ => line.to_string(),
            }
        })
        .collect();
    changed.then(|| lines.join("\n") + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn plugin_is_switched_on_once() {
        let c = "[server]\nenabled = ['x']\n\n[plugins]\nenable = True\nenabled = ['core_commands']\n";
        let new = with_plugin(c).unwrap();
        assert_eq!(new, "[server]\nenabled = ['x']\n\n[plugins]\nenable = True\nenabled = ['core_commands', 'encore_bridge']\n");
        assert_eq!(with_plugin(&new), None);
        assert!(with_plugin("[plugins]\nenabled = []\n").unwrap().contains("['encore_bridge']"));
    }

    #[test]
    fn asks_in_several_ways() {
        let w = Want { title: "Psychoboost (feat. Danny Brown)".into(), artist: "Jane Remover".into(), album: "Revengeseekerz".into(), secs: 244 };
        assert_eq!(queries(&w), ["jane remover psychoboost", "jane remover revengeseekerz", "psychoboost"]);
        let w = Want { title: "Florida".into(), artist: "$now Candido".into(), album: "Florida".into(), secs: 208 };
        assert_eq!(queries(&w), ["now candido florida", "snow candido florida", "florida"]);
    }

    #[test]
    fn looks_elsewhere_once_then_carries_on() {
        let mut b = Bench::new();
        let (tx, rx) = channel();
        // A tool that is not there finds nothing.
        b.desk.web = Some(("/nonexistent/yt-dlp".into(), "/nonexistent".into(), tx));
        let want = Want { title: "Florida".into(), artist: "$now Candido".into(), album: String::new(), secs: 208 };
        b.desk.asked(Ask::Get { songs: vec![Order { key: "f".into(), want, ..Default::default() }] });
        assert_eq!(b.at(0.0)[0]["text"], "now candido florida");
        b.at(10.0);
        assert!(b.jobs.lock().unwrap()[0].web);
        b.at(10.4);
        b.desk.handle(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        // Not there either, so the other spelling gets its turn.
        assert_eq!(b.at(11.0)[0]["text"], "snow candido florida");
        assert!(!b.jobs.lock().unwrap()[0].web);
    }

    /// A desk wired to a pretend plugin, with time under our control.
    struct Bench {
        desk: Desk,
        plugin: BufReader<UnixStream>,
        jobs: Arc<Mutex<Vec<Job>>>,
        start: Instant,
    }
    impl Bench {
        fn new() -> Self {
            let (ours, theirs) = UnixStream::pair().unwrap();
            theirs.set_nonblocking(true).unwrap();
            let jobs = Arc::new(Mutex::new(vec![]));
            let seen = jobs.clone();
            let nicotine = Nicotine::new(Path::new("/nonexistent"));
            let tell = move |n| if let News::Jobs(j) = n { *seen.lock().unwrap() = j };
            let mut desk = Desk::new(nicotine, Box::new(tell));
            desk.handle(Msg::Up(ours));
            desk.heard(&json!({"ev": "status", "online": true, "version": PLUGIN_VERSION}));
            Self { desk, plugin: BufReader::new(theirs), jobs, start: Instant::now() }
        }
        /// Run to `secs` and return what the plugin was told.
        fn at(&mut self, secs: f64) -> Vec<Value> {
            self.desk.tick(self.start + Duration::from_secs_f64(secs));
            let mut out = vec![];
            let mut line = String::new();
            while self.plugin.read_line(&mut line).is_ok_and(|n| n > 0) {
                out.push(serde_json::from_str(&line).unwrap());
                line.clear();
            }
            out.retain(|v: &Value| v["op"] != "forget");
            out
        }
        fn share(&mut self, id: &Value, user: &str, path: &str, secs: u32, free: bool) {
            self.desk.heard(&json!({"ev": "files", "id": id, "user": user, "free": free, "speed": 2_000_000, "queue": 0,
                "files": [[path, secs as u64 * 900 * 125, {"1": secs, "4": 44100, "5": 16}]]}));
        }
        fn state(&self) -> State {
            self.jobs.lock().unwrap()[0].state
        }
    }
    fn order(title: &str, secs: u32) -> Order {
        Order { key: title.into(), want: Want { title: title.into(), artist: "2hollis".into(), album: "star".into(), secs }, ..Default::default() }
    }

    #[test]
    fn fetching_ahead_gives_way() {
        let mut b = Bench::new();
        for i in 0..40 {
            b.desk.asked(Ask::Get { songs: vec![Order { quiet: true, stash: true, ..order(&format!("later number {i}"), 100) }] });
        }
        let mut sent = 0;
        for t in 0..400 {
            sent += b.at(t as f64 / 2.0).iter().filter(|v| v["op"] == "search").count();
        }
        assert!(sent <= SEARCHES - RESERVED, "{sent}");
        // The listener's own song goes out at once, past all of those.
        b.desk.asked(Ask::Get { songs: vec![order("flash", 163)] });
        assert_eq!(b.at(200.5)[0]["text"], "2hollis flash");
    }

    #[test]
    fn a_known_source_needs_no_search() {
        let mut b = Bench::new();
        let file = File { user: "ann".into(), path: "a\\flash.mp3".into(), size: 5_000_000, ..Default::default() };
        b.desk.asked(Ask::Get { songs: vec![Order { stash: true, source: Some(file), ..order("flash", 163) }] });
        let d = b.at(0.0);
        assert_eq!((d.len(), d[0]["op"].as_str(), d[0]["user"].as_str()), (1, Some("download"), Some("ann")));
        assert!(d[0]["folder"].as_str().unwrap().ends_with("encore-stash/incoming"));
        // Gone? Then search as usual.
        b.desk.heard(&json!({"ev": "transfer", "user": "ann", "path": "a\\flash.mp3", "status": "User logged off", "done": 0, "size": 1}));
        b.at(0.5);
        let s: Vec<_> = (1..4).flat_map(|t| b.at(t as f64)).filter(|v| v["op"] == "search").collect();
        assert_eq!(s[0]["text"], "2hollis flash");
    }

    #[test]
    fn gets_a_song_and_moves_on_when_refused() {
        let mut b = Bench::new();
        b.desk.asked(Ask::Get { songs: vec![order("flash", 163)] });
        let s = b.at(0.0);
        assert_eq!(s[0]["text"], "2hollis flash");
        b.share(&s[0]["id"], "ann", "2hollis\\star\\02 flash.flac", 163, true);
        b.share(&s[0]["id"], "bob", "2hollis - flash.flac", 163, true);
        b.share(&s[0]["id"], "eve", "2hollis - flash (slowed).flac", 163, true);
        assert!(b.at(1.0).is_empty(), "waits a moment for better copies");
        let d = b.at(4.0);
        assert_eq!((d[0]["op"].as_str(), d[0]["user"].as_str()), (Some("download"), Some("ann")));
        b.desk.heard(&json!({"ev": "transfer", "user": "ann", "path": d[0]["path"], "status": "Banned", "done": 0, "size": 1}));
        let d = b.at(4.5);
        assert_eq!((d[0]["op"].as_str(), d[1]["user"].as_str()), (Some("cancel"), Some("bob")));
        b.desk.heard(&json!({"ev": "transfer", "user": "bob", "path": d[1]["path"], "status": "Transferring", "done": 5, "size": 10, "speed": 5}));
        b.at(5.0);
        assert_eq!(b.state(), State::Downloading);
        b.desk.heard(&json!({"ev": "finished", "user": "bob", "path": d[1]["path"], "file": "/m/flash.flac"}));
        b.at(5.5);
        assert_eq!(b.state(), State::Done);
    }

    #[test]
    fn leaves_a_stalled_person_but_keeps_the_last_place_in_line() {
        let mut b = Bench::new();
        b.desk.asked(Ask::Get { songs: vec![order("flash", 163)] });
        let s = b.at(0.0);
        b.share(&s[0]["id"], "ann", "2hollis\\star\\02 flash.flac", 163, true);
        b.share(&s[0]["id"], "bob", "2hollis - flash.flac", 163, true);
        b.at(4.0);
        let d = b.at(40.0);
        assert_eq!(d.iter().filter(|v| v["op"] == "download").count(), 1);
        assert_eq!(d.last().unwrap()["user"], "bob");
        assert!(b.at(80.0).is_empty() && b.at(120.0).is_empty());
        assert_eq!(b.state(), State::Waiting);
    }

    #[test]
    fn rephrases_and_then_admits_defeat() {
        let mut b = Bench::new();
        b.desk.asked(Ask::Get { songs: vec![order("flash", 163)] });
        let mut asked = vec![];
        for t in 0..80 {
            asked.extend(b.at(t as f64).into_iter().map(|v| v["text"].as_str().unwrap().to_string()));
        }
        assert_eq!(asked, ["2hollis flash", "2hollis star", "flash"]);
        assert_eq!(b.state(), State::Failed);
    }

    #[test]
    fn takes_an_album_from_one_folder_with_one_search() {
        let mut b = Bench::new();
        let songs = [("flash", 163), ("cope", 163), ("burn", 217)];
        b.desk.asked(Ask::Get { songs: songs.iter().map(|(t, s)| order(t, *s)).collect() });
        let s = b.at(0.0);
        assert_eq!((s.len(), s[0]["text"].as_str()), (1, Some("2hollis star")));
        b.share(&s[0]["id"], "zed", "2hollis\\star\\flash.flac", 163, true);
        for (t, secs) in songs {
            b.share(&s[0]["id"], "whole", &format!("2hollis\\star\\{t}.flac"), secs, true);
        }
        let d = b.at(4.0);
        assert!(d.len() == 3 && d.iter().all(|v| v["user"] == "whole"), "{d:?}");
    }

    #[test]
    fn never_searches_too_fast() {
        let mut b = Bench::new();
        for i in 0..60 {
            b.desk.asked(Ask::Get { songs: vec![order(&format!("song number {i}"), 100)] });
        }
        let mut sent = 0;
        for t in 0..400 {
            sent += b.at(t as f64 / 2.0).iter().filter(|v| v["op"] == "search").count();
        }
        assert_eq!(sent, SEARCHES);
    }
}
