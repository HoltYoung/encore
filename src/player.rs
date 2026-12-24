//! The playback engine. One thread owns the queue, decodes ahead into a ring
//! buffer and keeps track of what the listener is actually hearing; the audio
//! callback only empties that buffer. The next song is decoded straight after
//! the current one, so albums play without gaps.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use serde::{Deserialize, Serialize};

use crate::decode::Source;
use crate::linked::{Streams, streamed};
use crate::queue::{Item, Queue, Repeat};
use crate::resample::Resampler;

const RATE: u32 = 48_000;
/// How far ahead of the listener we decode.
const AHEAD_FRAMES: usize = RATE as usize * 3 / 2;
/// Let the sound card sleep after being paused this long.
const IDLE: Duration = Duration::from_secs(4);
/// Stop after this many streamed songs in a row would not play.
const STUMBLES: u32 = 3;
/// Have the player for streamed songs ready this many seconds before it is needed.
const WARM_UP: f64 = 20.0;

/// Track id to (file, length in seconds). Shared with the library.
pub type Paths = Arc<RwLock<HashMap<String, (PathBuf, f64)>>>;

#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Cmd {
    Play { ids: Vec<String>, start: Option<usize>, shuffle: Option<bool> },
    Toggle,
    Resume,
    Pause,
    Next,
    Prev,
    Seek { to: f64 },
    SeekBy { by: f64 },
    Volume { to: f32 },
    Shuffle { on: bool },
    Repeat { mode: Repeat },
    QueueNext { ids: Vec<String> },
    QueueLast { ids: Vec<String> },
    Remove { uid: u64 },
    Reorder { uid: u64, before: Option<u64> },
    Jump { uid: u64 },
    ClearUpcoming,
    /// Endless play: add songs behind everything else.
    QueueAuto { ids: Vec<String> },
    ClearAuto,
    /// Files came or went.
    LibraryChanged,
    #[serde(skip)]
    Quit(Sender<()>),
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Snapshot {
    pub playing: bool,
    pub id: Option<String>,
    pub uid: Option<u64>,
    pub position: f64,
    pub duration: f64,
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub queue: Vec<Item>,
    pub index: usize,
}

#[derive(Clone, Debug)]
pub enum Event {
    Changed(Snapshot),
    /// The position jumped for a reason other than time passing.
    Seeked(f64),
    Tick(f64),
    Problem(String),
    /// The listener is done with a song: how much of it they had, 0 to 1, and
    /// whether they pressed Next to get away from it.
    Heard { id: String, part: f64, skipped: bool },
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Plays {
    pub count: u32,
    pub last: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Session {
    queue: Queue,
    position: f64,
    volume: Option<f32>,
    plays: HashMap<String, Plays>,
}

#[derive(Clone)]
pub struct Player {
    tx: Sender<Cmd>,
    snapshot: Arc<Mutex<Snapshot>>,
    plays: Arc<Mutex<HashMap<String, Plays>>>,
}

impl Player {
    pub fn start(paths: Paths, streams: Box<dyn Streams>, session_file: PathBuf, on_event: impl Fn(Event) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let session: Session = crate::store::load(&session_file);
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let plays = Arc::new(Mutex::new(session.plays));
        let mut engine = Engine {
            queue: session.queue,
            volume: session.volume.unwrap_or(0.8).clamp(0.0, 1.0),
            playing: false,
            resume_at: session.position,
            out: None,
            feed: None,
            streams,
            far: None,
            turn: 0,
            stumbles: 0,
            paths,
            session_file,
            snapshot: snapshot.clone(),
            plays: plays.clone(),
            on_event: Box::new(on_event),
            idle_since: Instant::now(),
            dirty: false,
        };
        std::thread::Builder::new()
            .name("player".into())
            .spawn(move || {
                engine.changed();
                engine.run(rx)
            })
            .expect("player thread");
        Self { tx, snapshot, plays }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().unwrap().clone()
    }

    pub fn plays(&self) -> HashMap<String, Plays> {
        self.plays.lock().unwrap().clone()
    }

    /// Stop the sound and write the session to disk.
    pub fn quit(&self) {
        let (tx, rx) = channel();
        self.send(Cmd::Quit(tx));
        let _ = rx.recv_timeout(Duration::from_secs(2));
    }
}

// ---- Audio callback side -------------------------------------------------

/// A run of audio handed to the callback, with its own clock. A seek or skip
/// hands over a new one, so old and new positions can never be confused.
struct Reel {
    samples: rtrb::Consumer<f32>,
    heard: Arc<AtomicU64>,
}

struct Shared {
    playing: AtomicBool,
    gain: AtomicU32,
    failed: AtomicBool,
}

struct Output {
    _stream: cpal::Stream,
    shared: Arc<Shared>,
    reels: Sender<Reel>,
}

impl Output {
    fn open() -> Result<Self, String> {
        let device = cpal::default_host().default_output_device().ok_or("no audio output found")?;
        let config = cpal::StreamConfig {
            channels: 2,
            sample_rate: RATE,
            buffer_size: cpal::BufferSize::Fixed(1024),
        };
        let shared = Arc::new(Shared {
            playing: AtomicBool::new(false),
            gain: AtomicU32::new(0),
            failed: AtomicBool::new(false),
        });
        let (reels, incoming) = channel();
        let build = |config| {
            let failed = shared.clone();
            device.build_output_stream(
                config,
                callback(shared.clone(), incoming),
                move |e: cpal::Error| match e.kind() {
                    cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied | cpal::ErrorKind::DeviceChanged => {}
                    _ => {
                        eprintln!("audio output: {e}");
                        failed.failed.store(true, Release)
                    }
                },
                None,
            )
        };
        let stream = build(config).map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self { _stream: stream, shared, reels })
    }
}

fn callback(shared: Arc<Shared>, incoming: Receiver<Reel>) -> impl FnMut(&mut [f32], &cpal::OutputCallbackInfo) {
    let mut reel: Option<Reel> = None;
    let mut waiting: Option<Reel> = None;
    // Short ramps instead of hard cuts, so pausing and seeking never click.
    let (mut fade, mut gain) = (0f32, None::<f32>);
    let step = 1.0 / (RATE as f32 * 0.012);
    move |data, _| {
        while let Ok(r) = incoming.try_recv() {
            waiting = Some(r);
        }
        let playing = shared.playing.load(Acquire);
        let target_gain = f32::from_bits(shared.gain.load(Relaxed));
        let mut g = gain.unwrap_or(target_gain);
        let mut heard = 0;
        for frame in data.chunks_exact_mut(2) {
            if waiting.is_some() && (fade <= 0.0 || reel.is_none()) {
                if let Some(r) = &reel {
                    r.heard.fetch_add(heard, Release);
                }
                heard = 0;
                fade = 0.0;
                reel = waiting.take();
            }
            let up = playing && waiting.is_none();
            fade = if up { (fade + step).min(1.0) } else { (fade - step).max(0.0) };
            g += (target_gain - g) * 0.002;
            let mut out = [0.0; 2];
            if fade > 0.0 {
                match reel.as_mut().map(|r| (r.samples.pop(), r.samples.pop())) {
                    Some((Ok(l), Ok(r))) => {
                        out = [l * fade * g, r * fade * g];
                        heard += 1;
                    }
                    // Ran dry: nothing audible left to fade.
                    _ => fade = 0.0,
                }
            }
            frame.copy_from_slice(&out);
        }
        gain = Some(g);
        if let Some(r) = &reel {
            r.heard.fetch_add(heard, Release);
        }
    }
}

// ---- Engine side ---------------------------------------------------------

/// Where one song starts within a reel.
struct Segment {
    start: u64,
    item: Item,
    /// Seconds into the song at `start`.
    offset: f64,
    counted: bool,
    /// A streamed song comes next, and its player was told.
    warned: bool,
}

struct Feed {
    samples: rtrb::Producer<f32>,
    heard: Arc<AtomicU64>,
    pushed: u64,
    segments: VecDeque<Segment>,
    source: Option<Source>,
    resampler: Option<Resampler>,
    /// Converted audio that did not fit in the ring yet.
    spill: Vec<f32>,
    spilled: usize,
    /// Everything there is to play has been decoded.
    done: bool,
}

struct Engine {
    queue: Queue,
    volume: f32,
    playing: bool,
    /// Position to use when no feed exists (startup, idle).
    resume_at: f64,
    out: Option<Output>,
    feed: Option<Feed>,
    /// Plays songs from linked accounts, one at a time and apart from the feed.
    streams: Box<dyn Streams>,
    far: Option<Far>,
    turn: u64,
    /// Streamed songs in a row that would not play.
    stumbles: u32,
    paths: Paths,
    session_file: PathBuf,
    snapshot: Arc<Mutex<Snapshot>>,
    plays: Arc<Mutex<HashMap<String, Plays>>>,
    on_event: Box<dyn Fn(Event) + Send>,
    idle_since: Instant,
    dirty: bool,
}

/// A streamed song that is playing or paused.
struct Far {
    item: Item,
    counted: bool,
    /// The sound has started, as last told to the listener.
    going: bool,
}

impl Engine {
    fn run(&mut self, rx: Receiver<Cmd>) {
        let mut last_tick = Instant::now();
        let mut last_save = Instant::now();
        loop {
            let wait = match (self.playing, self.out.is_some()) {
                (true, _) if self.far.is_some() => 60,
                (true, _) => 15,
                (false, true) => 200,
                (false, false) => 2000,
            };
            match rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(Cmd::Quit(done)) => {
                    self.set_playing(false);
                    self.save();
                    std::thread::sleep(Duration::from_millis(40));
                    let _ = done.send(());
                    return;
                }
                Ok(cmd) => {
                    self.handle(cmd);
                    self.changed();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.check_output();
            self.fill();
            self.follow();
            self.follow_far();
            if self.playing && last_tick.elapsed() > Duration::from_millis(500) {
                last_tick = Instant::now();
                let p = self.position();
                self.snapshot.lock().unwrap().position = p;
                (self.on_event)(Event::Tick(p));
                self.dirty = true;
            }
            if self.dirty && last_save.elapsed() > Duration::from_secs(5) {
                last_save = Instant::now();
                self.save();
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        // The listener asked for something, so it is worth trying again.
        if matches!(cmd, Cmd::Play { .. } | Cmd::Toggle | Cmd::Resume | Cmd::Next | Cmd::Prev | Cmd::Jump { .. }) {
            self.stumbles = 0;
        }
        match &cmd {
            Cmd::Next => self.leave(true),
            Cmd::Prev if self.position() <= 3.0 => self.leave(false),
            Cmd::Play { ids, .. } if !ids.is_empty() => self.leave(false),
            Cmd::Jump { .. } => self.leave(false),
            _ => {}
        }
        match cmd {
            Cmd::Play { ids, start, shuffle } => {
                if ids.is_empty() {
                    return;
                }
                self.queue.play(ids, start, shuffle);
                self.cue(0.0);
                self.set_playing(true);
            }
            Cmd::Toggle => {
                let on = !self.playing;
                self.set_playing(on)
            }
            Cmd::Resume => self.set_playing(true),
            Cmd::Pause => self.set_playing(false),
            Cmd::Next => match self.queue.step(true) {
                Some(i) => self.go(i),
                None => self.finish(),
            },
            Cmd::Prev => {
                if self.position() > 3.0 {
                    self.cue(0.0)
                } else if let Some(i) = self.queue.step(false) {
                    self.go(i)
                }
            }
            Cmd::Seek { to } => self.seek(to),
            Cmd::SeekBy { by } => self.seek(self.position() + by),
            Cmd::Volume { to } => {
                self.volume = to.clamp(0.0, 1.0);
                self.apply_gain();
            }
            Cmd::Shuffle { on } => {
                self.queue.set_shuffle(on);
                self.recheck_next();
            }
            Cmd::Repeat { mode } => {
                self.queue.repeat = mode;
                self.recheck_next();
            }
            Cmd::QueueNext { ids } => {
                self.queue.insert_next(ids);
                self.recheck_next();
            }
            Cmd::QueueLast { ids } => {
                self.queue.append(ids);
                self.recheck_next();
            }
            Cmd::Remove { uid } => {
                self.queue.remove(uid);
                self.recheck_next();
            }
            Cmd::Reorder { uid, before } => {
                self.queue.reorder(uid, before);
                self.recheck_next();
            }
            Cmd::Jump { uid } => {
                if let Some(i) = self.queue.index_of(uid) {
                    self.go(i);
                    self.set_playing(true);
                }
            }
            Cmd::ClearUpcoming => {
                self.queue.clear_upcoming();
                self.recheck_next();
            }
            Cmd::QueueAuto { ids } => {
                self.queue.append_auto(ids);
                self.recheck_next();
            }
            Cmd::ClearAuto => {
                self.queue.clear_auto();
                self.recheck_next();
            }
            Cmd::LibraryChanged => {
                let before = self.queue.current().map(|i| i.uid);
                let paths = self.paths.clone();
                let paths = paths.read().unwrap();
                self.queue.retain(|id| paths.contains_key(id));
                drop(paths);
                if self.queue.current().map(|i| i.uid) != before {
                    self.cue(0.0);
                    if self.queue.items.is_empty() {
                        self.set_playing(false);
                    }
                } else {
                    self.recheck_next();
                }
            }
            Cmd::Quit(_) => unreachable!("handled in run"),
        }
    }

    /// Report how much of the current song was heard before moving off it.
    fn leave(&self, skipped: bool) {
        let (at, length) = (self.position(), self.duration());
        if let Some(item) = self.queue.current()
            && at > 1.0
            && length > 0.0
        {
            let part = (at / length).clamp(0.0, 1.0);
            (self.on_event)(Event::Heard { id: item.id.clone(), part, skipped: skipped && part < 0.8 });
        }
    }

    fn duration(&self) -> f64 {
        let paths = self.paths.read().unwrap();
        self.queue.current().and_then(|i| paths.get(&i.id)).map_or(0.0, |p| p.1)
    }

    fn position(&self) -> f64 {
        if self.far.is_some() {
            let now = self.streams.now();
            return if now.turn == self.turn { now.position() } else { self.resume_at };
        }
        match &self.feed {
            Some(f) => f.segments.front().map_or(0.0, |s| {
                s.offset + f.heard.load(Acquire).saturating_sub(s.start) as f64 / RATE as f64
            }),
            None => self.resume_at,
        }
    }

    fn seek(&mut self, to: f64) {
        let end = self.duration();
        let to = if end > 0.0 { to.clamp(0.0, (end - 0.25).max(0.0)) } else { to.max(0.0) };
        if self.far.is_some() && self.streams.now().started {
            self.streams.seek(to);
            return (self.on_event)(Event::Seeked(to));
        }
        self.cue(to);
        (self.on_event)(Event::Seeked(to));
    }

    fn go(&mut self, index: usize) {
        self.queue.pos = index;
        self.cue(0.0);
    }

    /// Point playback at `at` seconds into the current queue entry.
    fn cue(&mut self, at: f64) {
        self.feed = None;
        if self.far.take().is_some() {
            self.streams.pause();
        }
        self.resume_at = at;
        if self.playing {
            self.load();
        }
    }

    /// Start decoding the current entry and hand the callback its new reel.
    fn load(&mut self) {
        let Some(item) = self.queue.current().cloned() else { return };
        if let Some(path) = self.path(&item).filter(|p| streamed(p).is_some()) {
            // Encore's own output has nothing to say meanwhile.
            self.out = None;
            self.turn += 1;
            self.streams.play(self.turn, &path, self.resume_at, self.volume * self.volume);
            self.far = Some(Far { item, counted: false, going: false });
            return;
        }
        if self.out.is_none() {
            match Output::open() {
                Ok(o) => self.out = Some(o),
                Err(e) => {
                    self.playing = false;
                    (self.on_event)(Event::Problem(format!("No sound: {e}")));
                    return;
                }
            }
            self.apply_gain();
        }
        let (samples, consumer) = rtrb::RingBuffer::new(AHEAD_FRAMES * 2);
        let heard = Arc::new(AtomicU64::new(0));
        let mut feed = Feed {
            samples,
            heard: heard.clone(),
            pushed: 0,
            segments: VecDeque::new(),
            source: None,
            resampler: None,
            spill: vec![],
            spilled: 0,
            done: false,
        };
        let at = self.resume_at;
        feed.source = self.open(&item, at);
        let failed = feed.source.is_none();
        feed.segments.push_back(Segment { start: 0, item, offset: at, counted: false, warned: false });
        self.feed = Some(feed);
        if failed {
            self.skip_broken();
            return;
        }
        // Have audio ready before the callback asks for it.
        self.fill();
        if let Some(o) = &self.out {
            let _ = o.reels.send(Reel { samples: consumer, heard });
            // After a streamed song this output is a new one, and starts out paused.
            o.shared.playing.store(self.playing, Release);
        }
    }

    fn path(&self, item: &Item) -> Option<PathBuf> {
        self.paths.read().unwrap().get(&item.id).map(|p| p.0.clone())
    }

    fn open(&self, item: &Item, at: f64) -> Option<Source> {
        let path = self.path(item)?;
        match Source::open(&path, at, RATE) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("{}: {e}", path.display());
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                (self.on_event)(Event::Problem(format!("Can’t play “{name}”")));
                None
            }
        }
    }

    /// The current file will not open: drop it from the queue and move on.
    fn skip_broken(&mut self) {
        self.feed = None;
        self.resume_at = 0.0;
        let Some(uid) = self.queue.current().map(|i| i.uid) else { return };
        if self.queue.pos + 1 < self.queue.items.len() {
            self.queue.pos += 1;
            self.queue.remove(uid);
            self.load();
        } else {
            self.set_playing(false);
        }
    }

    /// A streamed song would not play. That can pass, so it stays in the queue. When
    /// the service itself is the problem, the songs after it would only fail as well.
    fn stumble(&mut self, stuck: bool) {
        (self.feed, self.far) = (None, None);
        self.resume_at = 0.0;
        self.stumbles += 1;
        let next = self.queue.current().and_then(|i| self.queue.after(i.uid)).and_then(|n| self.queue.index_of(n.uid));
        match next {
            Some(i) if !stuck && self.stumbles < STUMBLES => self.go(i),
            _ => self.set_playing(false),
        }
    }

    fn set_playing(&mut self, on: bool) {
        let on = on && self.queue.current().is_some();
        let was = self.playing;
        if on && self.feed.is_none() && self.far.is_none() {
            self.playing = true;
            self.load();
        } else if self.far.is_some() && on != was {
            if on { self.streams.resume() } else { self.streams.pause() }
        }
        // load() may have given up.
        self.playing = on && (self.feed.is_some() || self.far.is_some());
        self.idle_since = Instant::now();
        if let Some(o) = &self.out {
            o.shared.playing.store(self.playing, Release);
        }
    }

    fn apply_gain(&self) {
        if self.far.is_some() {
            self.streams.volume(self.volume * self.volume);
        }
        if let Some(o) = &self.out {
            // Squared, so the slider feels even to the ear.
            o.shared.gain.store((self.volume * self.volume).to_bits(), Relaxed);
        }
    }

    /// Close the output when idle, and recover if the device went away.
    fn check_output(&mut self) {
        if self.far.is_some() {
            self.out = None;
        }
        let Some(o) = &self.out else { return };
        let failed = o.shared.failed.load(Acquire);
        if failed || (!self.playing && self.idle_since.elapsed() > IDLE) {
            self.resume_at = self.position();
            self.feed = None;
            self.out = None;
            if self.playing {
                self.load();
                let on = self.playing;
                self.set_playing(on);
                self.changed();
            }
        }
    }

    /// The queue changed. If we already decoded into a song that is no longer
    /// next, throw that part away.
    fn recheck_next(&mut self) {
        let position = self.position();
        let Some(f) = &mut self.feed else { return };
        f.done = false;
        if f.segments.len() > 1 {
            let next = self.queue.after(f.segments[0].item.uid).map(|i| i.uid);
            if next != Some(f.segments[1].item.uid) {
                self.cue(position);
            }
        }
    }

    /// Decode until the ring is full.
    fn fill(&mut self) {
        let mut buf = vec![];
        let mut broken = 0;
        loop {
            let Some(f) = &mut self.feed else { return };
            // First, whatever did not fit last time.
            let rest = f.spill.len() - f.spilled;
            let n = rest.min(f.samples.slots()) & !1;
            if n > 0 {
                if let Ok(chunk) = f.samples.write_chunk_uninit(n) {
                    chunk.fill_from_iter(f.spill[f.spilled..f.spilled + n].iter().copied());
                }
                f.spilled += n;
                f.pushed += n as u64 / 2;
            }
            if n < rest || f.done {
                return;
            }
            f.spill.clear();
            f.spilled = 0;

            if let Some(source) = &mut f.source {
                if source.read(&mut buf) {
                    let rate = source.rate();
                    if f.resampler.as_ref().is_none_or(|r| r.in_rate != rate) {
                        if let Some(mut old) = f.resampler.take() {
                            old.finish(&mut f.spill);
                        }
                        f.resampler = Some(Resampler::new(rate, RATE));
                    }
                    f.resampler.as_mut().unwrap().process(&buf, &mut f.spill);
                } else {
                    f.source = None;
                }
                continue;
            }

            // That song is fully decoded; line up the next one.
            let last = f.segments.back().map(|s| s.item.uid);
            let next = last.and_then(|u| self.queue.after(u)).cloned();
            // A streamed song starts once this one has been heard out.
            let next = next.filter(|n| self.path(n).is_none_or(|p| streamed(&p).is_none()));
            let opened = match &next {
                Some(item) if broken < 50 => self.open(item, 0.0).map(|s| (s, item.clone())),
                _ => None,
            };
            let f = self.feed.as_mut().unwrap();
            match (opened, next) {
                (Some((source, item)), _) => {
                    f.source = Some(source);
                    f.segments.push_back(Segment { start: f.pushed, item, offset: 0.0, counted: false, warned: false });
                }
                (None, Some(item)) if broken < 50 && Some(item.uid) != last => {
                    broken += 1;
                    self.queue.remove(item.uid);
                }
                _ => {
                    if let Some(mut r) = f.resampler.take() {
                        r.finish(&mut f.spill);
                    }
                    f.done = true;
                    // Loop once more to push the tail; `done` then stops us.
                    f.spilled = 0;
                    let n = f.spill.len().min(f.samples.slots()) & !1;
                    if let Ok(chunk) = f.samples.write_chunk_uninit(n) {
                        chunk.fill_from_iter(f.spill[..n].iter().copied());
                    }
                    f.spilled = n;
                    f.pushed += n as u64 / 2;
                    return;
                }
            }
        }
    }

    /// Catch up with what the listener hears: song changes, play counts, the end.
    fn follow(&mut self) {
        let Some(f) = &mut self.feed else { return };
        let heard = f.heard.load(Acquire);
        let mut moved = false;
        while f.segments.len() > 1 && heard >= f.segments[1].start {
            if let Some(s) = f.segments.pop_front() {
                (self.on_event)(Event::Heard { id: s.item.id, part: 1.0, skipped: false });
            }
            moved = true;
        }
        let ended = f.done && heard >= f.pushed && f.spilled == f.spill.len();
        let Some(s) = f.segments.front_mut() else { return };
        let uid = s.item.uid;
        let secs = heard.saturating_sub(s.start) as f64 / RATE as f64;
        let length = self.paths.read().unwrap().get(&s.item.id).map_or(0.0, |p| p.1);
        let warn = !s.warned && length > 0.0 && s.offset + secs > length - WARM_UP;
        s.warned |= warn;
        if !s.counted && (secs > 30.0 || (length > 0.0 && secs > length / 2.0)) {
            s.counted = true;
            let id = s.item.id.clone();
            self.count(&id);
        }
        if warn {
            let next = self.queue.after(uid).and_then(|n| self.path(n));
            if let Some(p) = next.filter(|p| streamed(p).is_some()) {
                self.streams.ready(&p);
            }
        }
        if moved {
            if let Some(i) = self.queue.index_of(uid) {
                self.queue.pos = i;
            }
            self.changed();
        }
        if ended && self.playing {
            self.heard_out(uid);
        }
    }

    /// The current song played to its end, and nothing was lined up behind it.
    fn heard_out(&mut self, uid: u64) {
        if let Some(i) = self.queue.current() {
            (self.on_event)(Event::Heard { id: i.id.clone(), part: 1.0, skipped: false });
        }
        match self.queue.after(uid).and_then(|n| self.queue.index_of(n.uid)) {
            Some(i) => self.go(i),
            None => self.finish(),
        }
        self.changed();
    }

    fn count(&mut self, id: &str) {
        self.stumbles = 0;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let mut plays = self.plays.lock().unwrap();
        let p = plays.entry(id.into()).or_default();
        p.count += 1;
        p.last = now.map_or(0, |d| d.as_secs());
        self.dirty = true;
    }

    /// The same for a streamed song.
    fn follow_far(&mut self) {
        let length = self.duration();
        let Some(f) = self.far.as_mut().filter(|_| self.playing) else { return };
        let now = self.streams.now();
        if now.turn != self.turn {
            return;
        }
        let (uid, id) = (f.item.uid, f.item.id.clone());
        let (began, at) = (now.started && !f.going, now.position());
        f.going |= now.started;
        let count = !f.counted && (at > 30.0 || (length > 0.0 && at > length / 2.0));
        f.counted |= count;
        if count {
            self.count(&id);
        }
        if let Some(why) = now.failed {
            eprintln!("{id}: {why}");
            let from = self.path(&Item { id, uid, auto: false }).and_then(|p| streamed(&p).map(|s| s.0.name())).unwrap_or_default();
            (self.on_event)(Event::Problem(if now.stuck { why } else { format!("{from} couldn’t play that song") }));
            self.stumble(now.stuck);
            self.changed();
        } else if now.ended {
            self.heard_out(uid);
        } else if began {
            self.changed();
        }
    }

    /// Out of songs: stop, ready to start the queue over.
    fn finish(&mut self) {
        self.set_playing(false);
        self.queue.pos = 0;
        self.cue(0.0);
    }

    fn changed(&mut self) {
        let current = self.queue.current();
        let snap = Snapshot {
            playing: self.playing,
            id: current.map(|i| i.id.clone()),
            uid: current.map(|i| i.uid),
            position: self.position(),
            duration: self.duration(),
            volume: self.volume,
            shuffle: self.queue.shuffle,
            repeat: self.queue.repeat,
            queue: self.queue.items.clone(),
            index: self.queue.pos,
        };
        *self.snapshot.lock().unwrap() = snap.clone();
        (self.on_event)(Event::Changed(snap));
        self.dirty = true;
    }

    fn save(&mut self) {
        self.dirty = false;
        let session = Session {
            queue: self.queue.clone(),
            position: self.position(),
            volume: Some(self.volume),
            plays: self.plays.lock().unwrap().clone(),
        };
        crate::store::save(&self.session_file, &session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linked::Now;
    use std::path::Path;

    /// A service whose songs all fail.
    struct Broken {
        now: Arc<Mutex<Now>>,
        asked: Arc<AtomicU32>,
        stuck: bool,
    }

    impl Streams for Broken {
        fn play(&self, turn: u64, _: &Path, _: f64, _: f32) {
            self.asked.fetch_add(1, Relaxed);
            *self.now.lock().unwrap() = Now { turn, failed: Some("no".into()), stuck: self.stuck, ..Default::default() };
        }
        fn ready(&self, _: &Path) {}
        fn pause(&self) {}
        fn resume(&self) {}
        fn seek(&self, _: f64) {}
        fn volume(&self, _: f32) {}
        fn now(&self) -> Now {
            self.now.lock().unwrap().clone()
        }
    }

    fn play_broken(stuck: bool, repeat: Repeat) -> (u32, Snapshot) {
        let ids: Vec<String> = (0..20).map(|n| format!("apple-{n}")).collect();
        let paths: Paths = Arc::new(RwLock::new(ids.iter().map(|i| (i.clone(), (i.replace('-', ":").into(), 200.0))).collect()));
        let asked = Arc::new(AtomicU32::new(0));
        let streams = Broken { now: Default::default(), asked: asked.clone(), stuck };
        let file = std::env::temp_dir().join(format!("encore-test-{}-{stuck}-{repeat:?}.json", std::process::id()));
        let player = Player::start(paths, Box::new(streams), file.clone(), |_| {});
        player.send(Cmd::Repeat { mode: repeat });
        player.send(Cmd::Play { ids, start: Some(0), shuffle: Some(false) });
        // Long enough for all twenty, were they tried.
        std::thread::sleep(Duration::from_millis(1800));
        let end = player.snapshot();
        player.quit();
        let _ = std::fs::remove_file(file);
        (asked.load(Relaxed), end)
    }

    #[test]
    fn a_service_that_fails_does_not_run_through_the_queue() {
        std::thread::scope(|s| {
            for repeat in [Repeat::Off, Repeat::All, Repeat::One] {
                s.spawn(move || {
                    let (asked, end) = play_broken(false, repeat);
                    assert_eq!((asked, end.playing, end.queue.len()), (STUMBLES, false, 20), "{repeat:?}");
                });
            }
            s.spawn(|| {
                let (asked, end) = play_broken(true, Repeat::All);
                assert_eq!((asked, end.playing, end.queue.len(), end.index), (1, false, 20, 0));
            });
        });
    }
}
