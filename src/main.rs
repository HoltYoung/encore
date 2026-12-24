mod browser;
mod catalog;
mod decode;
mod dj;
mod import;
mod library;
mod linked;
mod matching;
mod mpris;
mod player;
mod queue;
mod resample;
mod soulseek;
mod sound;
mod store;
mod taste;
mod web;
mod words;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, http};

use dj::{Discover, Dj, Msg, Wish};
use library::{Library, Track};
use linked::{Linked, Service};
use player::{Cmd, Event, Player, Plays, Snapshot};
use soulseek::{Ask, Found, Job, Link, News, Soulseek};

type Tracks = Arc<RwLock<HashMap<String, Track>>>;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Config {
    folder: Option<PathBuf>,
}

impl Mine {
    /// For the DJ: these are never cleaned up, and move to the library.
    fn news(&self) -> Msg {
        Msg::Mine { loved: self.favorites.clone(), listed: self.playlists.iter().flat_map(|p| p.tracks.clone()).collect() }
    }
}

/// Favourites and playlists. The interface edits these and hands them back whole.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Mine {
    favorites: Vec<String>,
    playlists: Vec<Playlist>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Playlist {
    id: String,
    name: String,
    tracks: Vec<String>,
    /// Songs of an import that were added already, so removing one sticks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    placed: Vec<String>,
}

struct App {
    tracks: Tracks,
    player: Player,
    mine: Mutex<Mine>,
    mine_file: PathBuf,
    folder: PathBuf,
    soulseek: Soulseek,
    online: Arc<Mutex<Online>>,
    dj: Dj,
    discover: Arc<Mutex<Discover>>,
    imports: Arc<Mutex<Vec<dj::Import>>>,
    words: PathBuf,
    linked: Linked,
}

/// Latest news from Soulseek, for when the interface (re)loads.
#[derive(Clone, Default, Serialize)]
struct Online {
    link: Option<Link>,
    jobs: Vec<Job>,
    found: Found,
}

#[derive(Serialize)]
struct Shelf {
    tracks: Vec<Track>,
    folder: PathBuf,
}

#[tauri::command]
fn library(app: State<App>) -> Shelf {
    Shelf { tracks: app.tracks.read().unwrap().values().cloned().collect(), folder: app.folder.clone() }
}

#[tauri::command]
fn player(app: State<App>, cmd: Cmd) {
    app.player.send(cmd);
}

#[tauri::command]
fn snapshot(app: State<App>) -> Snapshot {
    app.player.snapshot()
}

#[tauri::command]
fn plays(app: State<App>) -> HashMap<String, Plays> {
    app.player.plays()
}

#[tauri::command]
fn mine(app: State<App>) -> Mine {
    app.mine.lock().unwrap().clone()
}

#[tauri::command]
fn save_mine(app: State<App>, mine: Mine) {
    let mut held = app.mine.lock().unwrap();
    store::save(&app.mine_file, &mine);
    app.dj.send(mine.news());
    *held = mine;
}

#[tauri::command(async)]
fn lyrics(app: State<App>, id: String) -> Option<String> {
    let path = app.tracks.read().unwrap().get(&id)?.path.clone();
    library::lyrics(&path)
}

/// Lyrics from the internet, for a song without its own.
#[tauri::command(async)]
fn find_lyrics(app: State<App>, id: String) -> Option<String> {
    let track = app.tracks.read().unwrap().get(&id)?.clone();
    words::find(&track, &app.words)
}

#[tauri::command(async)]
fn import_link(link: String) -> Result<import::List, String> {
    import::link(&link)
}

#[tauri::command(async)]
fn import_text(name: String, text: String) -> Result<Vec<import::List>, String> {
    import::text(&name, &text)
}

#[tauri::command]
fn imports(app: State<App>) -> Vec<dj::Import> {
    app.imports.lock().unwrap().clone()
}

/// Linked Apple Music and Spotify accounts, with their playlists.
#[tauri::command]
fn accounts(app: State<App>) -> Vec<linked::View> {
    app.linked.view()
}

#[tauri::command]
fn account(app: State<App>, service: Service, act: String) {
    match act.as_str() {
        "link" => app.linked.link(service),
        "unlink" => app.linked.unlink(service),
        _ => app.linked.sync(service),
    }
}

/// A linked song looks wanted.
#[tauri::command]
fn warm(app: State<App>, id: String) {
    app.linked.warm(&id);
}

/// The id to play a song by from a linked account, if one has it.
#[tauri::command(async)]
fn stream(app: State<App>, song: catalog::Song) -> Option<String> {
    app.linked.can_stream().then(|| app.linked.find(&song)).flatten()
}

/// Show the song in the file manager, or the whole folder if there is no song.
#[tauri::command(async)]
fn reveal(app: State<App>, id: Option<String>) -> Result<(), String> {
    let (method, path) = match id {
        Some(id) => ("ShowItems", app.tracks.read().unwrap().get(&id).filter(|t| t.from.is_empty()).ok_or("That song streams from your account, so there is no file")?.path.clone()),
        None => ("ShowFolders", app.folder.clone()),
    };
    let uri = tauri::Url::from_file_path(&path).map_err(|_| "bad path")?;
    // Single quotes would end the argument's string literal.
    let list = format!("['{}']", uri.as_str().replace('\'', "%27"));
    std::process::Command::new("gdbus")
        .args(["call", "--session", "--dest", "org.freedesktop.FileManager1"])
        .args(["--object-path", "/org/freedesktop/FileManager1"])
        .args(["--method", &format!("org.freedesktop.FileManager1.{method}"), &list, ""])
        .output()
        .map_err(|e| e.to_string())
        .and_then(|o| if o.status.success() { Ok(()) } else { Err("the file manager did not answer".into()) })
}

#[tauri::command(async)]
fn catalog(q: String) -> Result<catalog::Found, String> {
    catalog::search(&q)
}

#[tauri::command(async)]
fn catalog_album(album: catalog::Album) -> Result<Vec<catalog::Song>, String> {
    catalog::album(&album)
}

#[tauri::command(async)]
fn catalog_artist(id: Option<u64>, name: Option<String>) -> Result<catalog::Profile, String> {
    let artist = match (id, name) {
        (Some(id), _) => catalog::artist_by_id(id)?,
        (None, name) => catalog::artist(&name.unwrap_or_default())?.ok_or("Not in the catalogue")?,
    };
    let id = artist.id;
    Ok(catalog::Profile {
        top: catalog::top(id)?,
        albums: catalog::releases(&artist).unwrap_or_default(),
        related: catalog::related(id).unwrap_or_default(),
        artist,
    })
}

#[tauri::command]
fn dj(app: State<App>, wish: Wish) {
    app.dj.send(Msg::Wish(wish));
}

#[tauri::command]
fn discover(app: State<App>) -> Discover {
    app.discover.lock().unwrap().clone()
}

#[tauri::command]
fn soulseek(app: State<App>, ask: Ask) {
    app.soulseek.ask(ask);
}

#[tauri::command]
fn online(app: State<App>) -> Online {
    app.online.lock().unwrap().clone()
}

/// The library id a finished download has or will get.
#[tauri::command]
fn track_at(app: State<App>, file: PathBuf) -> String {
    library::track_id(&app.folder, &file)
}

fn focus(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn serve_art(dir: &std::path::Path, uri: &http::Uri) -> http::Response<Vec<u8>> {
    let name = uri.path().trim_start_matches('/');
    let safe = name.ends_with(".jpg") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    let body = if safe { std::fs::read(dir.join(name)).ok() } else { None };
    let r = http::Response::builder().header("Access-Control-Allow-Origin", "*");
    match body {
        Some(b) => r
            .header("Content-Type", "image/jpeg")
            .header("Cache-Control", "max-age=31536000, immutable")
            .body(b),
        None => r.status(404).body(vec![]),
    }
    .expect("static response")
}

fn main() {
    // Covers and songs are unpacked in big pieces on many threads, and glibc would
    // keep that memory for each of them. This way every big piece goes straight back.
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
    }
    let home = PathBuf::from(std::env::var_os("HOME").expect("HOME is set"));
    let xdg = |var: &str, fallback: &str| {
        let base = std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from);
        let dir = base.unwrap_or_else(|| home.join(fallback)).join("encore");
        let _ = std::fs::create_dir_all(&dir);
        dir
    };
    let data = xdg("XDG_DATA_HOME", ".local/share");
    let cache = xdg("XDG_CACHE_HOME", ".cache");
    let config: Config = store::load(&xdg("XDG_CONFIG_HOME", ".config").join("config.json"));
    let folder = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .or(config.folder)
        .unwrap_or_else(|| soulseek::downloads(&home));

    let stash = soulseek::stash(&home);
    let lib = Library::new(folder.clone(), stash.clone(), &cache);
    let art = lib.art_dir.clone();
    let art_served = art.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| focus(app)))
        .register_uri_scheme_protocol("art", move |_, req| serve_art(&art_served, req.uri()))
        .invoke_handler(tauri::generate_handler![
            library, player, snapshot, plays, mine, save_mine, lyrics, reveal, catalog, catalog_album, soulseek, online, track_at,
            catalog_artist, dj, discover, find_lyrics, import_link, import_text, imports, accounts, account, stream, warm
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let tracks: Tracks = Default::default();
            let paths: player::Paths = Default::default();
            let refresh = {
                let (tracks, paths) = (tracks.clone(), paths.clone());
                move |found: Vec<Track>, far: Vec<Track>| {
                    let found: Vec<Track> = found.into_iter().chain(far).collect();
                    *paths.write().unwrap() =
                        found.iter().map(|t| (t.id.clone(), (t.path.clone(), t.duration))).collect();
                    *tracks.write().unwrap() = found.into_iter().map(|t| (t.id.clone(), t)).collect();
                }
            };
            // Files and streams change separately; each keeps its latest list.
            let files = Arc::new(Mutex::new(lib.scan()));
            let (to_app, held, merge) = (handle.clone(), files.clone(), refresh.clone());
            let linked = Linked::start(data.join("linked.json"), data.join("linked"), move |songs| {
                // Not up yet: the lists are read below once it is.
                let Some(app) = to_app.try_state::<App>() else { return };
                if songs {
                    let files = held.lock().unwrap();
                    merge(files.clone(), app.linked.tracks());
                    drop(files);
                    app.player.send(Cmd::LibraryChanged);
                    app.dj.send(Msg::Library);
                    let _ = to_app.emit("library", ());
                }
                let _ = to_app.emit("accounts", ());
            });
            refresh(files.lock().unwrap().clone(), linked.tracks());

            let cards = tracks.clone();
            let (to_player, raiser) = (handle.clone(), handle.clone());
            let keys = mpris::start(
                move |cmd| to_player.state::<App>().player.send(cmd),
                move || focus(&raiser),
                move |id| {
                    let tracks = cards.read().unwrap();
                    let t = tracks.get(id)?;
                    Some(mpris::Card {
                        title: t.title.clone(),
                        artist: t.artist.clone(),
                        album: t.album.clone(),
                        art: match (t.art.is_empty(), t.art_url.is_empty()) {
                            (false, _) => Some(format!("file://{}", art.join(format!("{}-l.jpg", t.art)).display())),
                            (_, false) => Some(t.art_url.clone()),
                            _ => None,
                        },
                    })
                },
            );
            let ui = handle.clone();
            // Listening reports from before the DJ is up wait in this channel.
            let (to_dj, for_dj) = std::sync::mpsc::channel::<Msg>();
            let ears = to_dj.clone();
            let player = Player::start(paths, Box::new(linked.clone()), data.join("session.json"), move |event| {
                match &event {
                    Event::Changed(s) => drop(ears.send(Msg::Player(s.clone()))),
                    Event::Heard { id, part, skipped } => {
                        let _ = ears.send(Msg::Heard { id: id.clone(), part: *part, skipped: *skipped });
                    }
                    _ => {}
                }
                let _ = match &event {
                    Event::Changed(s) => ui.emit("player", s),
                    Event::Seeked(p) | Event::Tick(p) => ui.emit("position", p),
                    Event::Problem(text) => ui.emit("problem", text),
                    Event::Heard { .. } => Ok(()),
                };
                let _ = keys.send(mpris::Update::Player(event));
            });
            player.send(Cmd::LibraryChanged);
            let online = Arc::new(Mutex::new(Online::default()));
            let (ui, latest) = (handle.clone(), online.clone());
            let soulseek = Soulseek::start(&home, move |news| {
                match &news {
                    News::Link(l) => drop(to_dj.send(Msg::Link(*l))),
                    News::Jobs(j) => drop(to_dj.send(Msg::Jobs(j.clone()))),
                    News::Found(_) => {}
                }
                let mut latest = latest.lock().unwrap();
                let _ = match news {
                    News::Link(l) => {
                        latest.link = Some(l);
                        ui.emit("link", l)
                    }
                    News::Jobs(j) => {
                        latest.jobs = j;
                        ui.emit("jobs", &latest.jobs)
                    }
                    News::Found(f) => {
                        latest.found = f;
                        ui.emit("found", &latest.found)
                    }
                };
            });
            let mine_file = data.join("mine.json");
            let mine: Mine = store::load(&mine_file);
            let lib = Arc::new(lib);
            // Both the folder watcher and the DJ ask for this, one at a time.
            let rescan = {
                let (scanner, player, handle) = (lib.clone(), player.clone(), handle.clone());
                let (turn, files, linked) = (Arc::new(Mutex::new(())), files.clone(), linked.clone());
                move || {
                    let _turn = turn.lock().unwrap();
                    let found = scanner.scan();
                    let mut files = files.lock().unwrap();
                    *files = found;
                    refresh(files.clone(), linked.tracks());
                    drop(files);
                    player.send(Cmd::LibraryChanged);
                    let _ = handle.emit("library", ());
                }
            };
            let discover = Arc::new(Mutex::new(Discover::default()));
            let imports = Arc::new(Mutex::new(vec![]));
            let (ui_imports, shown_imports) = (handle.clone(), imports.clone());
            let (ui, shown, toaster) = (handle.clone(), discover.clone(), handle.clone());
            let Msg::Mine { loved, listed } = mine.news() else { unreachable!("news() says Mine") };
            let dj = dj::start(dj::Setup {
                tracks: tracks.clone(),
                player: player.clone(),
                soulseek: soulseek.clone(),
                root: folder.clone(),
                stash,
                file: data.join("dj.json"),
                sound_file: cache.join("sound.json"),
                linked: linked.clone(),
                loved,
                listed,
                rescan: Box::new(rescan.clone()),
                tell: Box::new(move |view| {
                    let _ = ui.emit("discover", &view);
                    *shown.lock().unwrap() = view;
                }),
                tell_imports: Box::new(move |all| {
                    let _ = ui_imports.emit("imports", &all);
                    *shown_imports.lock().unwrap() = all;
                }),
                toast: Box::new(move |text| drop(toaster.emit("problem", text))),
            });
            let relay = dj.clone();
            std::thread::spawn(move || for_dj.into_iter().for_each(|m| relay.send(m)));
            app.manage(App {
                tracks,
                player: player.clone(),
                mine: Mutex::new(mine),
                mine_file,
                folder,
                soulseek,
                online,
                dj: dj.clone(),
                discover,
                imports,
                words: cache.join("lyrics"),
                linked,
            });

            lib.watch(move || {
                rescan();
                dj.send(Msg::Library);
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Encore could not start")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                app.state::<App>().player.quit();
                app.state::<App>().linked.quit();
            }
        });
}
