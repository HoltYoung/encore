mod catalog;
mod decode;
mod library;
mod matching;
mod mpris;
mod player;
mod queue;
mod resample;
mod soulseek;
mod store;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, http};

use library::{Library, Track};
use player::{Cmd, Event, Player, Plays, Snapshot};
use soulseek::{Ask, Found, Job, Link, News, Soulseek};

type Tracks = Arc<RwLock<HashMap<String, Track>>>;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Config {
    folder: Option<PathBuf>,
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
}

struct App {
    tracks: Tracks,
    player: Player,
    mine: Mutex<Mine>,
    mine_file: PathBuf,
    folder: PathBuf,
    soulseek: Soulseek,
    online: Arc<Mutex<Online>>,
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
    *held = mine;
}

#[tauri::command(async)]
fn lyrics(app: State<App>, id: String) -> Option<String> {
    let path = app.tracks.read().unwrap().get(&id)?.path.clone();
    library::lyrics(&path)
}

/// Show the song in the file manager, or the whole folder if there is no song.
#[tauri::command(async)]
fn reveal(app: State<App>, id: Option<String>) -> Result<(), String> {
    let (method, path) = match id {
        Some(id) => ("ShowItems", app.tracks.read().unwrap().get(&id).ok_or("unknown song")?.path.clone()),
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

    let lib = Library::new(folder.clone(), &cache);
    let art = lib.art_dir.clone();
    let art_served = art.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| focus(app)))
        .register_uri_scheme_protocol("art", move |_, req| serve_art(&art_served, req.uri()))
        .invoke_handler(tauri::generate_handler![
            library, player, snapshot, plays, mine, save_mine, lyrics, reveal, catalog, catalog_album, soulseek, online, track_at
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let tracks: Tracks = Default::default();
            let paths: player::Paths = Default::default();
            let refresh = {
                let (tracks, paths) = (tracks.clone(), paths.clone());
                move |found: Vec<Track>| {
                    *paths.write().unwrap() =
                        found.iter().map(|t| (t.id.clone(), (t.path.clone(), t.duration))).collect();
                    *tracks.write().unwrap() = found.into_iter().map(|t| (t.id.clone(), t)).collect();
                }
            };
            refresh(lib.scan());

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
                        art: (!t.art.is_empty()).then(|| art.join(format!("{}-l.jpg", t.art))),
                    })
                },
            );
            let ui = handle.clone();
            let player = Player::start(paths, data.join("session.json"), move |event| {
                let _ = match &event {
                    Event::Changed(s) => ui.emit("player", s),
                    Event::Seeked(p) | Event::Tick(p) => ui.emit("position", p),
                    Event::Problem(text) => ui.emit("problem", text),
                };
                let _ = keys.send(mpris::Update::Player(event));
            });
            player.send(Cmd::LibraryChanged);
            let online = Arc::new(Mutex::new(Online::default()));
            let (ui, latest) = (handle.clone(), online.clone());
            let soulseek = Soulseek::start(&home, move |news| {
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
            app.manage(App {
                tracks,
                player: player.clone(),
                mine: Mutex::new(store::load(&mine_file)),
                mine_file,
                folder,
                soulseek,
                online,
            });

            let lib = Arc::new(lib);
            let scanner = lib.clone();
            lib.watch(move || {
                refresh(scanner.scan());
                player.send(Cmd::LibraryChanged);
                let _ = handle.emit("library", ());
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Encore could not start")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                app.state::<App>().player.quit();
            }
        });
}
