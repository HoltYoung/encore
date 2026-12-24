const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const win = window.__TAURI__.window.getCurrentWindow();

// ---- Small tools ---------------------------------------------------------

const $ = (s, el = document) => el.querySelector(s);
const $$ = (s, el = document) => [...el.querySelectorAll(s)];

// Tags come from downloaded files, so everything put into a page is escaped
// unless it was itself built by html``.
class Html { constructor(s) { this.s = s; } toString() { return this.s; } }
const ESC = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const put = v => v instanceof Html ? v.s : Array.isArray(v) ? v.map(put).join("")
  : v === false || v == null ? "" : String(v).replace(/[&<>"']/g, c => ESC[c]);
const html = (parts, ...vals) => new Html(parts.reduce((out, p, i) => out + put(vals[i - 1]) + p));
const show = (el, h) => { el.innerHTML = put(h); };
const icon = n => html`<svg><use href="#i-${n}"/></svg>`;
const setIcon = (el, n) => $("use", el).setAttribute("href", `#i-${n}`);

const clock = s => { s = Math.max(0, Math.floor(s || 0)); const h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60, x = String(s % 60).padStart(2, "0"); return h ? `${h}:${String(m).padStart(2, "0")}:${x}` : `${m}:${x}`; };
const plural = (n, w) => `${n.toLocaleString()} ${w}${n === 1 ? "" : "s"}`;
const total = ts => { const m = Math.round(ts.reduce((s, t) => s + t.duration, 0) / 60); return m < 60 ? plural(m, "minute") : `${plural(Math.floor(m / 60), "hour")}${m % 60 ? " " + plural(m % 60, "minute") : ""}`; };
const plain = s => s.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();
const order = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" }).compare;
const byName = f => (a, b) => order(f(a).replace(/^the /i, ""), f(b).replace(/^the /i, ""));
// Streamed songs have their artwork on the web, in whatever size is asked for.
const FAR_ART = { s: ["300x300", "ab67616d00001e02"], l: ["1000x1000", "ab67616d0000b273"], b: ["40x40", "ab67616d00004851"] };
const artUrl = (t, size = "s") => t?.art ? `background-image:url(art://localhost/${t.art}-${size}.jpg)` : t?.art_url ? webArt(t.art_url.replace(/600x600/, FAR_ART[size][0]).replace("ab67616d0000b273", FAR_ART[size][1])) : "";
const pictured = t => t.art || t.art_url;
const tint = t => t?.tint ? `--tint:${t.tint}` : "";

// ---- Themes --------------------------------------------------------------

const THEMES = [["auto", "Match System"], ["light", "Light"], ["dark", "Dark"], ["midnight", "Midnight"], ["ocean", "Ocean"], ["forest", "Forest"], ["grape", "Grape"], ["ember", "Ember"], ["neon", "Neon"], ["paper", "Paper"], ["rose", "Rosé"], ["mint", "Mint"]];
const night = matchMedia("(prefers-color-scheme: dark)");
let theme = localStorage.theme ?? "auto";
function applyTheme() {
  if (!THEMES.some(([id]) => id === theme)) theme = "auto";
  document.documentElement.dataset.theme = theme === "auto" ? (night.matches ? "dark" : "light") : theme;
}
applyTheme();
night.addEventListener("change", applyTheme);

// ---- Data ----------------------------------------------------------------

let tracks = new Map(), albums = new Map(), artists = new Map(), folder = "";
let shelf = [];          // songs in the library; tracks also has the ones Encore fetched ahead
let mine = { favorites: [], playlists: [] }, plays = {};
let snap = { playing: false, queue: [], index: 0, position: 0, duration: 0, volume: .8, repeat: "off" };
let route = { view: "home" }, trail = [];
let list = [];           // songs on the page, in order: what a double-click plays through
let picked = new Set();  // selected rows
let anchor = 0;
let query = "";

const T = id => tracks.get(id);
const loved = id => mine.favorites.includes(id);
const alive = ids => ids.map(T).filter(Boolean);
const playlist = id => mine.playlists.find(p => p.id === id);

const lead = by => by.split(/,|&| feat\.? | ft\.? /i)[0].trim();
async function loadLibrary() {
  const all = await invoke("library");
  folder = all.folder;
  tracks = new Map(all.tracks.map(t => [t.id, t]));
  // A song that is here as a file does not need its streamed twin on show.
  const files = new Set(all.tracks.filter(t => !t.stash && !t.from).map(t => songKey(t.title, lead(t.artist))));
  shelf = all.tracks.filter(t => !t.stash && !t.loose && !(t.from && files.has(songKey(t.title, lead(t.artist)))));
  albums = new Map(); artists = new Map();
  for (const t of shelf) {
    let a = albums.get(t.album_id);
    if (!a) albums.set(t.album_id, a = { id: t.album_id, name: t.album || t.title, single: !t.album, artist: t.album_artist, tracks: [], added: 0 });
    a.tracks.push(t);
    a.added = Math.max(a.added, t.added);
  }
  for (const a of albums.values()) {
    a.tracks.sort((x, y) => x.disc - y.disc || x.track - y.track || order(x.title, y.title));
    const pick = k => a.tracks.find(t => t[k])?.[k] ?? "";
    Object.assign(a, { art: pick("art"), art_url: pick("art_url"), tint: pick("tint"), year: pick("year"), genre: pick("genre") });
    const key = plain(a.artist);
    if (!artists.has(key)) artists.set(key, { id: key, name: a.artist, albums: [] });
    artists.get(key).albums.push(a);
  }
  for (const x of artists.values()) {
    x.albums.sort((a, b) => b.year.localeCompare(a.year) || order(a.name, b.name));
    x.tracks = x.albums.flatMap(a => a.tracks);
    const shown = x.albums.find(pictured); x.art = shown?.art ?? ""; x.art_url = shown?.art_url ?? "";
  }
  owned = new Map();
  for (const t of [...all.tracks].sort((a, b) => !!b.from - !!a.from || b.stash - a.stash)) for (const by of [t.artist, t.album_artist, lead(t.artist)]) owned.set(songKey(t.title, by), t.id);
}

// ---- Online --------------------------------------------------------------
// The catalogue knows what songs exist; Soulseek, through Nicotine+, has the files.

let owned = new Map();                    // song key -> library id
let discover = { mix: [], earlier: [], picks: [], because: [], releases: [], artists: [], past: [], vibe: { songs: [] }, ready: {}, people: {}, coming: [], first: [], settings: {}, taste: [], note: "", bytes: 0, getting: 0 };
let vibeText = "";
let person = { id: null, data: null, error: "" };  // the online artist page
const webAlbums = new Map();
let web = { q: "", songs: [], albums: [], busy: false, error: "" };
let webAlbum = { id: null, album: null, songs: null, error: "" };
let found = { text: "", busy: false, files: 0, people: 0, groups: [] };
let accounts = [];                        // linked Apple Music and Spotify accounts
let jobs = [], link = "idle", dug = "", showAll = false;
const offers = new Map();                 // everything on offer, by key
const landed = new Map();                 // job key -> library id of the finished file
const playSoon = new Set();               // keys to play the moment they arrive

// These two must agree with fold() and without_guests() in matching.rs.
const squash = s => s.normalize("NFKD").toLowerCase().replace(/\$/g, "s").replace(/&/g, "and").replace(/[^\p{L}\p{N}]/gu, "");
const songKey = (title, by) => `${squash(title.replace(/[([](feat|ft|with )[^)\]]*[)\]]/gi, " ").replace(/ (feat|ft)\.? .*$/i, ""))}|${squash(by)}`;
// Songs on their way only to be played are not something to list as a download.
const asked = () => jobs.filter(j => !j.quiet && (!j.stash || j.keep));
const busyJob = j => !!j && !["done", "failed"].includes(j.state);
const behind = () => jobs.filter(j => j.stash && !j.keep && busyJob(j));   // suggestions being fetched
const held = j => stuck() && !j?.web;      // beyond Soulseek, nothing depends on Nicotine+
const stuck = () => ["restart", "restarting", "starting", "offline", "missing", "closed"].includes(link);
const jobFor = key => jobs.find(j => j.key === key);
const have = key => [landed.get(key), owned.get(key), discover.ready[key]].find(id => id && tracks.has(id));
const webArt = url => /^https:\/\/(cdn-images\.dzcdn\.net|[\w-]+\.mzstatic\.com|[\w-]+\.scdn\.co|[\w-]+\.spotifycdn\.com)\/[\w\/.-]+$/.test(url ?? "") ? `background-image:url(${url})` : "";
const onDisk = key => { const t = T(have(key)); return !!t && !t.from; };
const dj = wish => invoke("dj", { wish });
const soulseek = ask => invoke("soulseek", { ask });

let looking = 0;
function lookUp() {
  clearTimeout(looking);
  const q = query;
  if (q.length < 2) { web = { q, songs: [], albums: [], busy: false, error: "" }; return; }
  if (q === web.q && !web.error) return;
  web.busy = true;
  looking = setTimeout(async () => {
    let next;
    try { next = { ...await invoke("catalog", { q }), error: "" }; }
    catch (e) { console.warn("catalogue:", e); next = { songs: [], albums: [], error: "The song catalogue can’t be reached. You can still search what people are sharing." }; }
    if (q !== query) return;
    web = { q, busy: false, ...next };
    for (const s of web.songs) offers.set(s.key, s);
    for (const a of web.albums) webAlbums.set(a.id, a);
    if (route.view === "search") render(true);
  }, 260);
}
async function openWebAlbum(id) {
  const album = webAlbums.get(id);
  if (!album || webAlbum.id === id && !webAlbum.error) return;
  webAlbum = { id, album, songs: null, error: "" };
  try { const songs = await invoke("catalog_album", { album }); if (webAlbum.id !== id) return; webAlbum.songs = songs; for (const s of songs) offers.set(s.key, s); }
  catch (e) { console.warn("catalogue:", e); if (webAlbum.id === id) webAlbum.error = "The song list can’t be reached right now."; }
  if (route.view === "webalbum" && +route.arg === id) render(true);
}
function dig() { if (query.length < 2) return; dug = query; found = { text: query, busy: true, files: 0, people: 0, groups: [] }; soulseek({ do: "dig", text: query }); render(true); }

/// Download songs by key. `then` plays the first one as soon as it is here.
async function get(keys, then = false) {
  const mine = keys.find(have);
  if (then && mine && keys.length === 1) return play([have(mine)], 0);
  if (then && keys.length === 1 && streams() && offers.has(keys[0]) && !keys[0].startsWith("found:")) {
    // A linked account usually has it, and can start at once.
    const key = keys[0], { why, score, familiar, extra, ...song } = offers.get(key);
    playSoon.add(key); paintGetting();
    let id = null;
    try { id = await invoke("stream", { song }); } catch (e) { console.warn("stream:", e); }
    if (!playSoon.has(key)) return;      // stopped, or something else came first
    if (id) { playSoon.delete(key); paintGetting(); return play([id], 0); }
  }
  for (const k of keys) { const t = T(have(k)); if (t?.stash) { dj({ do: "keep", id: t.id }); if (keys.length === 1) return toast(`“${t.title}” is now in your library`); } }
  const active = k => busyJob(jobFor(k)) && !jobFor(k).quiet && (!jobFor(k).stash || jobFor(k).keep);
  if (then) playSoon.add(keys[0]);
  const fresh = keys.filter(k => !onDisk(k) && !active(k) && offers.has(k));
  if (!fresh.length) return;
  for (const k of fresh.filter(k => k.startsWith("found:"))) soulseek({ do: "get_found", key: k.slice(6) });
  const songs = fresh.filter(k => !k.startsWith("found:")).map(k => { const { title, artist, album, secs, art } = offers.get(k); return { key: k, title, artist, album, secs, art }; });
  if (songs.length) soulseek({ do: "get", songs });
  if (then) paintGetting();
  else toast(fresh.length > 1 ? `Getting ${plural(fresh.length, "song")}` : `Getting “${offers.get(fresh[0]).title}”`);
}

async function onJobs(next) {
  jobs = next;
  for (const j of jobs) if (j.file && !j.quiet && !landed.has(j.key)) landed.set(j.key, await invoke("track_at", { file: j.file }));
  for (const j of jobs) if (j.state === "failed" && !j.quiet && playSoon.delete(j.key)) toast(`Couldn’t get “${j.title}”`);
  playArrivals(); paintJobs();
}
function playArrivals() {
  for (const key of playSoon) { const id = have(key); if (id) { playSoon.delete(key); play([id], 0); } }
}
/// Everything the DJ suggests, by list, so playing one song carries on with the rest.
const groups = {
  mix: () => discover.mix, picks: () => discover.picks, vibe: () => discover.vibe.songs, past: () => discover.past, far: () => (farList(route.arg)[1]?.songs ?? []).map(({ track, ...s }) => s), top: () => person.data?.top ?? [],
  album: () => (webAlbum.songs ?? []).map(s => ({ ...s, album: webAlbum.album.title, art: webAlbum.album.art })),
};
const group = name => { const [kind, n] = name.split(":"); return kind === "because" ? discover.because[n]?.songs ?? [] : kind === "earlier" ? discover.earlier[n] ?? [] : groups[kind](); };
const suggest = (name, start) => { const songs = group(name).map(({ last, heard, extra, ...p }) => ({ why: "", ...p })); if (songs.length) dj({ do: "play", songs, start }); };
const DJ_VIEWS = ["home", "discover", "mix", "past", "settings"];
const looks = d => JSON.stringify([d.mix, d.picks, d.because, d.releases, d.artists, d.past, d.vibe, d.note, d.settings, route.view === "settings" && [d.bytes, d.getting]]);
function onDiscover(next) {
  const same = looks(next) === looks(discover);
  discover = next;
  for (const p of [next.mix, next.picks, next.past, next.vibe.songs, ...next.earlier, ...next.because.map(b => b.songs), ...next.releases.map(r => r.songs)].flat()) if (!offers.has(p.key)) offers.set(p.key, p);
  for (const r of next.releases) webAlbums.set(r.album.id, r.album);
  if (!same && DJ_VIEWS.includes(route.view)) render(true);
  paintJobs();
}
/// Progress changes several times a second, so only the parts showing it are redrawn.
function paintJobs() {
  const paint = (el, h) => { h = put(h); if (el.drawn !== h) { el.drawn = h; el.innerHTML = h; } };
  for (const el of $$("[data-slot]")) paint(el, slot(el.dataset.slot));
  for (const el of $$("[data-mark]", page)) paint(el, mark(el.dataset.mark));
  for (const el of $$("[data-fetching]", page)) paint(el, fetching());
  for (const el of $$("[data-import]", page)) { const i = imports.find(i => i.id === el.dataset.import); if (i) paint(el, importBar(i)); }
  paintBadge(); paintGetting();
  if (route.view === "downloads") {
    if ($("[data-ids]", page)?.dataset.ids !== jobIds()) return render(true);
    for (const j of [...asked(), ...behind()]) { const el = $(`[data-job="${j.id}"]`, page), h = put(jobBody(j)); if (el && el.drawn !== h) { el.drawn = h; el.innerHTML = h; } }
  }
}

const jobIds = () => [...asked(), ...behind()].map(j => `${j.id}${j.quiet ? "q" : ""}`).join();
const percent = j => j.size ? Math.min(99, Math.floor(j.done / j.size * 100)) : 0;
const step = j => held(j) ? "Waiting for Nicotine+" : !j || j.state === "searching" ? j?.note || "Finding the best copy" : j.state === "waiting" ? j.note || "Asking for it" : j.state === "done" ? "Finishing" : `${percent(j)}%`;
/// How far fetching ahead has come, in a line.
function fetching() {
  if (stuck() || !discover.settings.ahead) return "";
  const all = new Set([...discover.picks, ...discover.mix].map(p => p.key)), ready = [...all].filter(have).length;
  const now = behind().filter(j => j.state !== "waiting").sort((a, b) => percent(b) - percent(a)), one = now[0];
  if (!all.size || (!one && !ready)) return "";
  return html`<button data-go="downloads" title="Show in Downloads"><i><u style="width:${ready / all.size * 100}%"></u></i><span>${ready} of ${all.size} ready to play${one && html`<span class="sub"> · Getting “${one.title}”${one.state === "downloading" ? ` ${percent(one)}%` : ""}${now.length > 1 && ` and ${now.length - 1} more`}</span>`}</span></button>`;
}
/// On a cover: ready, or how much of it is here.
function mark(key) {
  const j = jobFor(key);
  if (have(key)) return html`<span class="mark" title="Ready to play">${icon("check")}</span>`;
  if (!busyJob(j) || held(j)) return "";
  return html`<span class="mark on">${j.state === "downloading" ? html`<i class="ring" style="--part:${percent(j)}%"></i>${percent(j)}%` : html`<i class="ring wait"></i>${j.state === "waiting" ? "In line" : "Finding"}`}</span>`;
}
/// The song Play is waiting for, above the player.
function paintGetting() {
  const el = $("#getting"), keys = [...discover.first, ...playSoon].filter(k => !have(k));
  const key = keys.sort((a, b) => percent(jobFor(b) ?? {}) - percent(jobFor(a) ?? {}))[0], s = offers.get(key), j = jobFor(key);
  el.hidden = !s; $("#window").classList.toggle("getting", !!s);
  if (!s) { el.drawn = ""; return; }
  const moving = !held(j) && j?.state === "downloading";
  const says = { restart: "Nicotine+ has to restart first", restarting: "Restarting Nicotine+…", starting: "Opening Nicotine+…", offline: "Nicotine+ isn’t signed in", missing: "Nicotine+ isn’t set up", closed: "Nicotine+ is closed" }[held(j) ? link : ""]
    ?? (moving ? `${percent(j)}% of ${megabytes(j.size)}${j.speed ? `, ${megabytes(j.speed)}/s` : ""}` : step(j));
  const h = put(html`<div class="thumb" style="${thumb(s)}">${!thumb(s) && icon("song")}</div><div class="text"><b class="cut">${s.title}</b><span class="sub cut">${says}</span><i class="${moving ? "" : "wait"}"><u style="width:${moving ? percent(j) : 0}%"></u></i></div>
    ${link === "restart" && held(j) && html`<button class="pill" data-act="restart">Restart</button>`}<button class="stop" data-act="web-stop" title="Stop">${icon("x")}</button>`);
  el.dataset.key = key;
  if (el.drawn !== h) { el.drawn = h; el.innerHTML = h; }
}

// ---- Data ------
const player = (name, args = {}) => invoke("player", { cmd: { do: name, ...args } });
const play = (ids, start = null, shuffle = null) => ids.length && player("play", { ids, start, shuffle });
const saveMine = () => invoke("save_mine", { mine });

// ---- Pieces --------------------------------------------------------------

const explicit = t => t.explicit && html`<i class="e" title="Explicit">E</i>`;
const cover = (x, name = "song") => x?.art || x?.art_url ? "" : icon(name);
const bars = html`<span class="eq"><i><u></u><u></u><u></u></i></span>`;

const albumCard = a => html`<div class="card" data-go="album" data-arg="${a.id}" data-menu="album">
  <div class="art" style="${artUrl(a)}">${cover(a, "album")}
    <button class="play" data-act="play-album" data-id="${a.id}" aria-label="Play ${a.name}">${icon("play")}</button>
    <button class="play more" data-act="menu" aria-label="More">${icon("more")}</button></div>
  <b class="cut">${a.name}</b><span class="cut">${a.artist}</span></div>`;

const artistCard = x => html`<div class="card artist" data-go="artist" data-arg="${x.id}"><div class="art round" style="${artUrl(x)}">${cover(x, "artist")}</div><b class="cut">${x.name}</b></div>`;

function row(t, i, full) {
  const on = snap.id === t.id;
  const button = html`<button data-act="play-row" aria-label="Play ${t.title}">${icon("play")}${on && icon("pause")}</button>`;
  return html`<div class="row ${on ? "on" : ""} ${i % 2 ? "" : "odd"}" data-i="${i}" data-id="${t.id}" data-menu="song" draggable="true">
    ${full ? html`<div class="thumb" style="${artUrl(t)}">${cover(t)}${on && bars}${button}</div>`
      : html`<div class="num">${on ? html`<span>${bars}</span>` : html`<span>${t.track || i + 1}</span>`}${button}</div>`}
    <div class="name"><div><b class="cut">${t.title}</b>${explicit(t)}</div>${t.artist !== t.album_artist && html`<span class="sub cut">${t.artist}</span>`}</div>
    ${full && html`<a class="sub cut" data-go="artist" data-arg="${plain(t.album_artist)}">${t.album_artist}</a><a class="sub cut" data-go="album" data-arg="${t.album_id}">${t.album || "Single"}</a>`}
    <button class="star ${loved(t.id) ? "on" : ""}" data-act="love" data-id="${t.id}" aria-label="Favourite">${icon("star")}</button>
    <span class="time">${clock(t.duration)}</span>
    <button class="more" data-act="menu" aria-label="More">${icon("more")}</button></div>`;
}
const rows = (ts, full) => {
  list = ts.map(t => t.id);
  if (ts.length <= 200) return html`<div class="rows ${full ? "full" : ""}">${ts.map((t, i) => row(t, i, full))}</div>`;
  return html`<div class="rows full long" style="height:${ts.length * ROW}px"></div>`;
};
// Long lists only draw the rows in view, so a huge library stays quick.
const ROW = 52;
let drawn = "";
function drawLong(fresh) {
  const box = $(".long", page);
  if (!box) return;
  const top = page.scrollTop - box.offsetTop, first = Math.max(0, Math.floor(top / ROW / 10) * 10 - 10);
  const last = Math.min(list.length, first + Math.ceil(page.clientHeight / ROW) + 30);
  if (!fresh && drawn === `${first}-${last}`) return;
  drawn = `${first}-${last}`;
  show(box, html`<div style="height:${first * ROW}px"></div>${list.slice(first, last).map((id, n) => row(T(id), first + n, true))}`);
  markPicked();
}
/// The button at the end of an online song: get it, watch it arrive, play it.
function slot(key) {
  const j = jobFor(key), mineNow = T(have(key));
  if (mineNow?.stash) return html`<span class="here">${icon("check")}Ready</span><button class="get" data-act="web-get" title="Add to Library">${icon("plus")}</button>`;
  if (mineNow && !mineNow.from) return html`<button class="get ready" data-act="web-play" title="In your library. Play">${icon("play")}</button>`;
  if (j?.quiet && (held(j) || !busyJob(j))) return html`<button class="get" data-act="web-get" title="Add to Library">${icon("get")}</button>`;
  if (j && busyJob(j) && held(j)) return html`<span>Waiting</span><button class="ring wait" data-act="web-stop" title="Stop">${icon("x")}</button>`;
  if (!j && discover.coming.includes(key)) return html`<span>Up next</span><button class="ring wait" title="On its way">${icon("get")}</button>`;
  if (!j) return html`<button class="get" data-act="web-get" title="Add to Library">${icon("get")}</button>`;
  if (j.state === "failed") return html`<span title="${j.note}">Not found</span><button class="get" data-act="web-get" title="${j.note}. Try again">${icon("again")}</button>`;
  if (j.state === "done") return html`<span>Finishing</span>`;
  return html`<span title="${j.note}">${j.state === "searching" ? j.web ? "Trying YouTube" : "Finding" : j.state === "waiting" ? j.note || "Asking" : `${percent(j)}%`}</span><button class="ring ${j.state === "downloading" ? "" : "wait"}" style="--part:${percent(j)}%" ${j.quiet ? html`data-act="web-get" title="Being fetched ahead. Add to Library"` : html`data-act="web-stop" title="Stop"`}>${icon(j.quiet ? "get" : "x")}</button>`;
}
/// `from` and `i` say which suggested list the song is in, if any.
const webRow = (s, n, from, i) => html`<div class="web ${snap.id && have(s.key) === snap.id ? "on" : ""}" data-key="${s.key}" data-menu="web" ${from ? html`data-from="${from}" data-i="${i}"` : ""}>
  ${n ? html`<div class="num sub"><span>${n}</span><button data-act="web-play" aria-label="Play ${s.title}">${icon("play")}</button></div>` : html`<div class="thumb" style="${thumb(s)}">${!thumb(s) && icon("song")}<button data-act="web-play" aria-label="Play ${s.title}">${icon("play")}</button></div>`}
  <div class="name"><div><b class="cut">${s.title}</b>${explicit(s)}</div>${s.artist_id ? html`<a class="sub cut" data-go="webartist" data-arg="${s.artist_id}">${s.artist}</a>` : html`<span class="sub cut">${s.artist || "Unknown artist"}</span>`}</div>
  <span class="sub cut">${s.extra ?? s.album}</span><div class="slot sub" data-slot="${s.key}">${slot(s.key)}</div><span class="time sub">${s.secs ? clock(s.secs) : ""}</span></div>`;
const thumb = s => webArt(s.art) || artUrl(T(have(s.key)));
const pickRows = (from, songs = group(from), numbered) => html`<div class="webs ${numbered ? "numbered" : ""}">${songs.map((p, i) => webRow({ ...p, extra: numbered ? "" : p.why }, numbered && i + 1, from, i))}</div>`;
const songCard = (p, i, from) => html`<div class="card" data-key="${p.key}" data-menu="web" data-from="${from}" data-i="${i}"><div class="art" data-act="web-play" style="${thumb(p)}">${!thumb(p) && icon("song")}
  <button class="play" aria-label="Play ${p.title}">${icon("play")}</button><div data-mark="${p.key}">${mark(p.key)}</div></div><b class="cut">${p.title}</b>${p.artist_id ? html`<a class="cut" data-go="webartist" data-arg="${p.artist_id}">${p.artist}</a>` : html`<span class="cut">${p.artist}</span>`}</div>`;
const personCard = (a, why) => html`<div class="card artist" data-go="webartist" data-arg="${a.id}"><div class="art round" style="${webArt(a.art)}">${!webArt(a.art) && icon("artist")}</div><b class="cut">${a.name}</b>${why && html`<span class="cut" title="${why}">${why.replace("Because you play ", "Near ")}</span>`}</div>`;
const mosaic = songs => { const arts = [...new Set(songs.map(s => webArt(s.art)).filter(Boolean))].slice(0, 4); return html`<div class="mosaic ${arts.length < 4 ? "one" : ""}">${arts.length ? (arts.length < 4 ? arts.slice(0, 1) : arts).map(a => html`<i style="${a}"></i>`) : icon("spark")}</div>`; };
const webCard = a => html`<div class="card" data-go="webalbum" data-arg="${a.id}"><div class="art" style="${webArt(a.art)}">${!webArt(a.art) && icon("album")}</div><b class="cut">${a.title}</b><span class="cut">${a.artist}</span></div>`;

const LINK_NEWS = {
  starting: "Opening Nicotine+ in the background…",
  restart: "Nothing can download yet: Nicotine+ was open before Encore was added to it, and has to restart once. It comes back in the background and carries on with its own downloads.",
  restarting: "Restarting Nicotine+…",
  closed: "Nicotine+ was closed, so nothing downloads in the background. What’s already here still plays.",
  offline: "Nicotine+ is open but not connected. Open its window and check that you’re signed in.",
  missing: "Encore gets songs through Nicotine+, which isn’t set up on this computer. Install it from nicotine-plus.org, open it once to choose a username, then try again.",
};
const linkNews = () => LINK_NEWS[link] && html`<div class="notice" role="status"><span>${LINK_NEWS[link]}</span>${link === "restart" && html`<button class="pill" data-act="restart">Restart Nicotine+</button>`}${link === "closed" && html`<button class="pill" data-act="open-nicotine">Open Nicotine+</button>`}</div>`;
const fetchLine = () => html`<div class="fetching" data-fetching>${fetching()}</div>`;

const megabytes = n => `${(n / 1e6).toFixed(1)} MB`;
function jobBody(j) {
  const busy = !["done", "failed"].includes(j.state), ready = have(j.key);
  const says = { searching: j.note || "Finding the best copy", waiting: j.note || "Asking for it", downloading: `${megabytes(j.done)} of ${megabytes(j.size)}${j.speed ? `, ${megabytes(j.speed)}/s` : ""}`, done: "Ready to play", failed: j.note }[busy && held(j) ? "" : j.state] ?? "Waiting for Nicotine+";
  return html`<div class="thumb" style="${webArt(j.art)}">${!webArt(j.art) && icon("song")}</div>
    <div class="name"><b class="cut">${j.title}</b><span class="sub cut">${j.artist}</span></div>
    <div class="says sub"><span class="cut">${says}</span>${busy && html`<i class="${j.state === "downloading" ? "" : "wait"}"><u style="width:${j.size ? j.done / j.size * 100 : 0}%"></u></i>`}</div>
    <span class="sub">${j.label}</span>
    <div class="slot">${j.quiet && busy && html`<button class="get" data-act="web-get" title="Add to Library">${icon("plus")}</button>`}${ready && html`<button class="get ready" data-act="web-play" title="Play">${icon("play")}</button>`}${j.state === "failed" && html`<button class="get" data-act="job-retry" title="Try again">${icon("again")}</button>`}${busy && !j.quiet && html`<button class="get" data-act="web-stop" title="Stop">${icon("x")}</button>`}</div>`;
}

const playButtons = html`<button class="pill" data-act="play-all">${icon("play")}Play</button><button class="pill soft" data-act="shuffle-all">${icon("shuffle")}Shuffle</button>`;
const empty = (i, title, text) => html`<div class="empty">${icon(i)}<b>${title}</b><span>${text}</span></div>`;
const back = html`<button class="back" data-act="back">${icon("back")}Back</button>`;

// ---- Pages ---------------------------------------------------------------

let sort = { by: "title", down: false };
const SORTS = { title: t => t.title, artist: t => t.album_artist, album: t => t.album || t.title, duration: t => t.duration };

const pages = {
  home() {
    if (!shelf.length) return empty("song", "No music yet", `Songs you download to ${folder} show up here on their own.`);
    const recent = Object.entries(plays).filter(([id]) => T(id)).sort((a, b) => b[1].last - a[1].last);
    const seen = new Set(), heard = [];
    for (const [id] of recent) { const a = T(id).album_id; if (!seen.has(a) && albums.has(a)) { seen.add(a); heard.push(albums.get(a)); } }
    const top = [...recent].sort((a, b) => b[1].count - a[1].count).slice(0, 10).map(([id]) => T(id));
    const added = [...albums.values()].sort((a, b) => b.added - a.added).slice(0, 20);
    return html`<h1>Home</h1>${["restart", "restarting", "closed"].includes(link) && linkNews()}
      ${heard.length > 0 && html`<h2>Recently Played</h2><div class="shelf">${heard.slice(0, 20).map(albumCard)}</div>`}
      ${discover.picks.length > 0 && html`<h2><button data-go="discover">Picked for You${icon("go")}</button></h2>${fetchLine()}<div class="shelf">${discover.picks.map((p, i) => songCard(p, i, "picks"))}</div>`}
      <h2>Recently Added</h2><div class="shelf">${added.map(albumCard)}</div>
      ${artists.size > 1 && html`<h2>Artists</h2><div class="shelf">${[...artists.values()].sort((a, b) => b.tracks.length - a.tracks.length).slice(0, 20).map(artistCard)}</div>`}
      ${top.length > 3 && html`<h2>Most Played</h2>${rows(top, true)}`}`;
  },
  discover() {
    const d = discover, v = d.vibe;
    const next = d.picks.length > 0;
    return html`<h1>Discover</h1>${linkNews()}
      <form class="ask-vibe" data-form="vibe"><svg><use href="#i-spark"/></svg><input id="vibe" value="${vibeText}" placeholder="Describe what you want to hear" maxlength="200" spellcheck="false" autocomplete="off"><button class="pill">Make a Mix</button></form>
      <div class="chips">${VIBES.map(t => html`<button data-act="vibe" data-text="${t}">${t}</button>`)}</div>
      ${v.busy ? html`<p class="sub">Putting together “${v.text}”…</p>` : v.error ? html`<p class="sub">${v.error}</p>` : v.songs.length > 0 && html`
        <div class="top"><h2>${v.name}</h2><div class="actions"><button class="pill soft" data-act="play-group" data-from="vibe">${icon("play")}Play</button><button class="all" data-act="vibe-close">Close</button></div></div>${pickRows("vibe")}`}
      <div class="tiles">
        <button class="tile" data-act="station">${mosaic(d.picks)}<span><b>Play Something</b><span class="sub">${d.taste.length > 1 ? `Endless music starting from ${d.taste.slice(0, 3).join(", ").replace(/, ([^,]*)$/, " and $1")}` : "Endless music from what you like"}</span></span></button>
        ${d.mix.length > 0 && html`<button class="tile" data-go="mix">${mosaic(d.mix)}<span><b>Your Weekly Mix</b><span class="sub">${plural(d.mix.length, "song")} you haven’t heard. A new one every Monday.</span></span></button>`}
      </div>
      ${d.note && html`<p class="sub">${d.note}</p>`}
      ${next && html`<div class="top"><h2>Picked for You</h2><button class="all" data-act="play-group" data-from="picks">Play all</button></div>${fetchLine()}${pickRows("picks")}`}
      ${d.releases.length > 0 && html`<h2>New Releases</h2><div class="shelf">${d.releases.map(r => webCard(r.album))}</div>`}
      ${d.because.map((b, n) => html`<h2>Because You Play ${b.name}</h2><div class="shelf">${b.songs.map((p, i) => songCard(p, i, `because:${n}`))}</div>`)}
      ${d.artists.length > 0 && html`<h2>Artists to Explore</h2><div class="shelf">${d.artists.map(a => personCard(a.artist, a.why))}</div>`}`;
  },
  mix() {
    const d = discover;
    if (!d.mix.length) return html`${back}${empty("spark", "No mix yet", d.note)}`;
    return html`${back}<div class="hero">${mosaic(d.mix)}<div class="info"><h1>Your Weekly Mix</h1><div class="meta">${plural(d.mix.length, "song")} · New every Monday</div>
      <div class="actions"><button class="pill" data-act="play-group" data-from="mix">${icon("play")}Play</button></div></div></div>
      ${pickRows("mix")}
      ${d.earlier.map((songs, n) => html`<h2>${n ? `${n + 1} Mixes Ago` : "The Mix Before"}</h2>${pickRows(`earlier:${n}`, songs)}`)}`;
  },
  past() {
    const songs = discover.past;
    if (!songs.length) return html`<h1>Played Before</h1>${empty("again", "Nothing here yet", "Suggested songs you’ve heard are listed here, so you can always play them again.")}`;
    return html`<h1>Played Before</h1><p class="sub lead">Suggested songs you’ve heard. Encore deletes their files after a few days and gets them again when you press play. Add the ones you love to your library to keep them.</p>
      <div class="webs">${songs.map((p, i) => webRow({ ...p, extra: ago(p.last) }, 0, "past", i))}</div>`;
  },
  webartist(id) {
    openPerson(id);
    if (person.error) return html`${back}${empty("artist", "Can’t show this artist", person.error)}`;
    const x = person.data;
    if (!x) return html`${back}<p class="sub">Loading…</p>`;
    const here = artists.get(plain(x.artist.name)), full = x.albums.filter(a => a.kind !== "single"), singles = x.albums.filter(a => a.kind === "single");
    return html`${back}${linkNews()}<div class="hero"><div class="art round" style="${webArt(x.artist.art)}">${!webArt(x.artist.art) && icon("artist")}</div><div class="info"><h1>${x.artist.name}</h1>
      <div class="actions">${x.top.length > 0 && html`<button class="pill" data-act="play-group" data-from="top">${icon("play")}Play</button>`}${here && html`<button class="pill soft" data-go="artist" data-arg="${here.id}">In Your Library</button>`}</div></div></div>
      ${x.top.length > 0 && html`<h2>Top Songs</h2>${pickRows("top", x.top.slice(0, person.all ? 25 : 8).map(s => ({ ...s, why: s.album })))}${!person.all && x.top.length > 8 && html`<button class="all" data-act="person-all">Show more</button>`}`}
      ${full.length > 0 && html`<h2>Albums</h2><div class="shelf">${full.map(webCard)}</div>`}
      ${singles.length > 0 && html`<h2>Singles</h2><div class="shelf">${singles.slice(0, 40).map(webCard)}</div>`}
      ${x.related.length > 0 && html`<h2>Similar Artists</h2><div class="shelf">${x.related.map(a => personCard(a))}</div>`}`;
  },
  recent: () => html`<h1>Recently Added</h1><div class="grid">${[...albums.values()].sort((a, b) => b.added - a.added).map(albumCard)}</div>`,
  albums: () => html`<h1>Albums</h1><div class="grid">${[...albums.values()].sort(byName(a => a.name)).map(albumCard)}</div>`,
  artists: () => html`<h1>Artists</h1><div class="grid">${[...artists.values()].sort(byName(a => a.name)).map(artistCard)}</div>`,
  songs() {
    const key = SORTS[sort.by];
    const ts = [...shelf].sort((a, b) => (typeof key(a) === "number" ? key(a) - key(b) : byName(key)(a, b)) * (sort.down ? -1 : 1) || a.disc - b.disc || a.track - b.track);
    const col = (by, label) => html`<button data-act="sort" data-by="${by}" class="${sort.by === by ? "on" : ""}">${label}${sort.by === by && (sort.down ? " ↓" : " ↑")}</button>`;
    return html`<h1>Songs</h1><div class="actions" style="margin:0 0 20px">${playButtons}</div>
      <div class="head"><span></span>${col("title", "Title")}${col("artist", "Artist")}${col("album", "Album")}<span></span>${col("duration", "Time")}</div>${rows(ts, true)}
      <p class="foot">${plural(ts.length, "song")}, ${total(ts)}</p>`;
  },
  favorites() {
    const ts = alive(mine.favorites);
    return html`<h1>Favourites</h1>${ts.length ? html`<div class="actions" style="margin:0 0 20px">${playButtons}</div>${rows(ts, true)}` : empty("star", "No favourites yet", "Click the star next to a song to keep it here.")}`;
  },
  album(id) {
    const a = albums.get(id);
    if (!a) return empty("album", "Album not found", "Its files may have been moved.");
    const discs = new Set(a.tracks.map(t => t.disc)).size > 1;
    let disc = null;
    const body = rows(a.tracks);
    const out = discs ? html`<div class="rows">${a.tracks.map((t, i) => [t.disc !== disc && html`<div class="disc">Disc ${disc = t.disc}</div>`, row(t, i)])}</div>` : body;
    const quality = a.tracks.every(t => t.lossless) && "Lossless";
    return html`${back}<div class="hero" style="${tint(a)}"><div class="art" style="${artUrl(a, "l")}">${cover(a, "album")}</div>
      <div class="info"><h1>${a.name}</h1><button class="by" data-go="artist" data-arg="${plain(a.artist)}">${a.artist}</button>
      <div class="meta">${[a.single ? "Single" : a.genre, a.year, quality].filter(Boolean).join(" · ")}</div>
      <div class="actions">${playButtons}<button class="dot" data-act="menu" data-menu="album" data-arg="${a.id}" aria-label="More">${icon("more")}</button></div></div></div>
      ${out}<p class="foot">${plural(a.tracks.length, "song")}, ${total(a.tracks)}</p>`;
  },
  artist(id) {
    const x = artists.get(id);
    if (!x) return empty("artist", "Artist not found", "Their files may have been moved.");
    const top = x.tracks.filter(t => plays[t.id]).sort((a, b) => plays[b.id].count - plays[a.id].count).slice(0, 5);
    const songs = top.length ? rows(top, true) : null;
    list = x.tracks.map(t => t.id);
    const guests = [...albums.values()].filter(a => plain(a.artist) !== id && a.tracks.some(t => plain(t.artist).includes(id)));
    return html`${back}<div class="hero"><div class="art round" style="${artUrl(x, "l")}">${cover(x, "artist")}</div><div class="info"><h1>${x.name}</h1><div class="meta">${plural(x.albums.length, "album")} · ${plural(x.tracks.length, "song")}</div><div class="actions">${playButtons}<button class="pill soft" data-go="webartist" data-arg="name:${x.name}">Find More</button></div></div></div>
      ${songs && html`<h2>Top Songs</h2><div data-list="${JSON.stringify(top.map(t => t.id))}">${songs}</div>`}
      <h2>Albums</h2><div class="grid">${x.albums.map(albumCard)}</div>
      ${guests.length > 0 && html`<h2>Appears On</h2><div class="grid">${guests.map(albumCard)}</div>`}`;
  },
  playlist(id) {
    const p = playlist(id);
    if (!p) return empty("list", "Playlist not found", "");
    const ts = alive(p.tracks), imp = imports.find(i => i.id === id), away = imp ? imp.songs.filter(s => !T(s.track)) : [];
    return html`<div class="hero"><div class="art" style="${artUrl(ts.find(pictured), "l")}">${cover(ts.find(pictured), "list")}</div><div class="info"><h1>${p.name}</h1><div class="meta">${ts.length ? `${plural(ts.length, "song")}, ${total(ts)}` : "Empty"}</div>
      <div class="actions">${ts.length > 0 && playButtons}<button class="dot" data-act="menu" data-menu="playlist" data-arg="${p.id}" aria-label="More">${icon("more")}</button></div></div></div>
      ${imp && html`${linkNews()}<div data-import="${imp.id}">${importBar(imp)}</div>`}
      ${ts.length ? rows(ts, true) : away.length ? "" : html`<p class="sub">Drag songs onto the playlist in the sidebar, or right-click a song and choose it there.</p>`}
      ${away.length > 0 && html`<h2>Still to Come</h2><div class="webs">${away.slice(0, 300).map(s => webRow(s))}</div>${away.length > 300 && html`<p class="sub">and ${away.length - 300} more</p>`}`}`;
  },
  far(at) {
    const [a, l] = farList(at);
    if (!l) return empty("list", "Playlist not found", "It may have been deleted, or the account was unlinked.");
    const ids = l.songs.map(farId), ts = ids.map(T).filter(Boolean), all = ts.length === l.songs.length;
    return html`<div class="hero">${mosaic(l.songs)}<div class="info"><h1>${l.name}</h1><div class="meta">${plural(l.songs.length, "song")} · ${SERVICE[a.service]}</div>
      <div class="actions">${l.songs.length > 0 && (all ? playButtons : html`<button class="pill" data-act="play-group" data-from="far">${icon("play")}Play</button>`)}${l.songs.some(s => !onDisk(s.key)) && html`<button class="pill soft" data-act="far-keep" title="Copy this playlist to Encore, with files that play without the internet">${icon("get")}Download</button>`}</div></div></div>
      ${all ? rows(ts, true) : pickRows("far", l.songs.slice(0, 500).map(s => ({ ...s, why: s.album })))}`;
  },
  import() {
    const { busy, error, lists } = incoming;
    return html`<h1>Bring Your Music</h1><p class="sub lead">Link an account and everything in it shows up here: playlists, saved songs, and what you like.</p>
      <div class="settings">${accountRows()}</div>
      <h2>Just One Playlist</h2><p class="sub lead">Paste a link, no account needed. Songs you have are added at once and the rest are downloaded in the background.</p>
      <form class="ask-vibe" data-form="import"><svg><use href="#i-list"/></svg><input id="import-link" value="${incoming.link}" placeholder="Paste a playlist link" maxlength="400" spellcheck="false" autocomplete="off"><button class="pill">Find</button></form>
      <div class="chips"><button data-act="import-file">Choose an exported file instead</button><input type="file" id="import-pick" accept=".csv,.tsv,.txt,.xml,.json" hidden></div>
      ${busy && html`<p class="sub">Reading the playlist…</p>`}${error && html`<p class="sub">${error}</p>`}
      ${lists.map((l, n) => { const mine = l.songs.filter(s => have(s.key)).length; return html`<div class="found-list"><div class="top"><div><h2>${l.name}</h2><p class="sub">${plural(l.songs.length, "song")} from ${l.from}${mine > 0 && `, ${mine === l.songs.length ? "all" : mine} already here`}${l.total !== l.songs.length && html`. ${l.total ? `The page only shows ${l.songs.length} of ${l.total}` : "Spotify only shows the first 100"}. For the rest, use an exported file.`}</p></div><button class="pill" data-act="import-start" data-n="${n}">Import</button></div>
        ${lists.length === 1 && html`<div class="webs">${l.songs.slice(0, 8).map(s => html`<div class="web"><div class="thumb" style="${thumb(s)}">${!thumb(s) && icon("song")}</div><div class="name"><div><b class="cut">${s.title}</b>${explicit(s)}</div><span class="sub cut">${s.artist}</span></div><span class="sub cut">${s.album}</span><span></span><span class="time sub">${s.secs ? clock(s.secs) : ""}</span></div>`)}</div>${l.songs.length > 8 && html`<p class="sub">and ${l.songs.length - 8} more</p>`}`}</div>`; })}
      ${imports.length > 0 && html`<h2>Coming In</h2>${imports.map(i => html`<div class="coming-in"><button class="cut" data-go="playlist" data-arg="${i.id}"><b>${i.name}</b></button><div data-import="${i.id}">${importBar(i)}</div></div>`)}`}
      ${!lists.length && !busy && html`<div class="how"><div><h2>Apple Music</h2><p class="sub">Open the playlist in the app or at music.apple.com, choose <b>Share</b>, then <b>Copy Link</b>. If it says the playlist is private, turn on “Show on My Profile and in Search” first. On a Mac or PC, the Music app can also export your whole library as an XML file.</p></div>
        <div><h2>Spotify</h2><p class="sub">Open the playlist, choose <b>Share</b>, then <b>Copy link to playlist</b>. It has to be public. For more than 100 songs, or your Liked Songs, export a CSV file at exportify.net and choose it here.</p></div></div>`}`;
  },
  search() {
    const words = plain(query).split(/\s+/).filter(Boolean);
    const has = s => { s = plain(s); return words.every(w => s.includes(w)); };
    const as = [...artists.values()].filter(x => has(x.name));
    const al = [...albums.values()].filter(a => has(`${a.name} ${a.artist}`));
    // Title matches first, then songs found through their artist or album.
    let ts = shelf.filter(t => has(`${t.title} ${t.artist} ${t.album}`)).sort((a, b) => has(b.title) - has(a.title) || order(a.title, b.title)).slice(0, 200);
    const hits = ts.length, any = hits + al.length + as.length > 0;
    if (!showAll) ts = ts.slice(0, 5);
    const others = dug === query && found.text === query;
    for (const g of found.groups) offers.set(`found:${g.key}`, g);
    return html`${linkNews()}
      ${any && html`<h1>In Your Library</h1>
        ${ts.length > 0 && rows(ts, true)}${hits > ts.length && html`<button class="all" data-act="show-all">Show all ${hits}</button>`}
        ${(al.length > 0 || as.length > 0) && html`<h2>Albums and Artists</h2><div class="shelf">${as.slice(0, 6).map(artistCard)}${al.slice(0, 20).map(albumCard)}</div>`}`}
      ${query.length > 1 && html`<h1 class="${any ? "next" : ""}">Get New Music</h1>
        ${web.error && html`<p class="sub">${web.error}</p>`}
        ${web.songs.length > 0 && html`<div class="webs ${web.busy ? "old" : ""}">${web.songs.map(s => webRow(s))}</div>`}
        ${web.busy && !web.songs.length && html`<p class="sub">Searching…</p>`}
        ${!web.busy && !web.error && !web.songs.length && html`<p class="sub">No released song matches “${query}”. It may still be out there: search what people are sharing.</p>`}
        ${web.albums.length > 0 && html`<h2>Albums</h2><div class="shelf ${web.busy ? "old" : ""}">${web.albums.map(webCard)}</div>`}
        ${others ? html`<h2>Shared by People</h2><p class="sub tally">${found.groups.length ? `${plural(found.groups.length, "song")} sorted out of ${plural(found.files, "file")} from ${plural(found.people, "person").replace("persons", "people")}` : found.busy ? "Listening for answers…" : "Nobody online is sharing anything by that name."}${found.busy && found.groups.length > 0 && ", still looking"}</p>
          <div class="webs">${found.groups.map(g => webRow({ ...g, key: `found:${g.key}`, extra: `${g.label}, ${g.copies === 1 ? "1 copy" : `${g.copies.toLocaleString()} copies`}` }))}</div>`
        : html`<div class="more-out-there"><div><b>Looking for a leak, remix or something rare?</b><span class="sub">Search everything people are sharing on Soulseek.</span></div><button class="pill soft" data-act="dig">${icon("search")}Search Shared Files</button></div>`}`}`;
  },
  webalbum(id) {
    openWebAlbum(+id);
    const { album: a, songs, error } = webAlbum;
    if (!a || a.id !== +id) return html`${back}${empty("album", "Album not found", "")}`;
    const missing = (songs ?? []).filter(s => !T(have(s.key)) || T(have(s.key)).stash);
    const year = a.date?.slice(0, 4);
    return html`${back}${linkNews()}<div class="hero"><div class="art" style="${webArt(a.art)}"></div><div class="info"><h1>${a.title}</h1><button class="by" data-go="webartist" data-arg="${songs?.[0]?.artist_id && squash(songs[0].artist) === squash(a.artist) ? songs[0].artist_id : `name:${a.artist}`}">${a.artist}</button><div class="meta">${[plural(songs?.length || a.count, "song"), year].filter(Boolean).join(" · ")}</div>
      <div class="actions">${songs && html`<button class="pill" data-act="play-group" data-from="album">${icon("play")}Play</button>`}${songs && (missing.length ? html`<button class="pill soft" data-act="get-album">${icon("get")}${missing.length < songs.length ? `Add ${missing.length} Missing` : "Add to Library"}</button>` : html`<span class="sub">You have every song.</span>`)}</div></div></div>
      ${error ? html`<p class="sub">${error}</p>` : songs ? pickRows("album", songs, true) : html`<p class="sub">Loading songs…</p>`}`;
  },
  downloads() {
    const wanted = new Set(imports.flatMap(i => i.songs.map(s => s.key)));
    const mine = asked(), ahead = behind(), coming = ahead.filter(j => wanted.has(j.key)), ready = ahead.filter(j => !wanted.has(j.key)), over = mine.some(j => !busyJob(j));
    if (!mine.length && !ahead.length) return html`${linkNews()}<div data-ids="">${empty("get", "No downloads yet", "Search for any song and press the arrow beside it.")}</div>`;
    const jobList = all => html`<div class="jobs">${all.map(j => html`<div class="job" data-key="${j.key}" data-job="${j.id}">${jobBody(j)}</div>`)}</div>`;
    return html`<div class="top"><h1>Downloads</h1>${over && html`<button class="all" data-act="jobs-clear">Clear finished</button>`}</div>${linkNews()}
      <div data-ids="${jobIds()}">${mine.length > 0 && jobList(mine)}
      ${coming.length > 0 && html`<h2>For Your Playlists</h2>${jobList(coming)}`}
      ${ready.length > 0 && html`<h2>Getting Ready</h2><p class="sub lead">Suggested songs, fetched in the background so they start right away. They only join your library if you add them.</p>${jobList(ready)}`}</div>`;
  },
  settings() {
    const d = discover, s = d.settings;
    const toggle = (name, title, text, off) => html`<label class="setting ${off ? "off" : ""}"><span><b>${title}</b><span class="sub">${text}</span></span><input type="checkbox" class="switch" data-setting="${name}" ${s[name] ? "checked" : ""} ${off ? "disabled" : ""}></label>`;
    return html`<h1>Settings</h1><div class="settings">
      ${accountRows()}
      ${toggle("endless", "Endless Play", "When your queue runs out, keep going with songs that fit.")}
      ${toggle("ahead", "Fetch Music Ahead", "Get suggested songs in the background, so they start right away. Songs you don’t keep are deleted after a few days.")}
      ${toggle("lyrics", "Look Up Lyrics", "Find lyrics on lrclib.net for songs without their own. Asks only while you have lyrics open, and sends just the song’s name and artist.")}
      <div class="setting"><span><b>Space for Fetched Songs</b><span class="sub">${d.bytes ? `${(d.bytes / 1e9).toFixed(2)} GB used.` : "Nothing stored."} ${d.getting ? `Getting ${d.getting} now.` : ""} ${d.note}</span></span><span class="choices">${[1, 2, 5, 10].map(n => html`<button data-act="room" data-n="${n}" aria-pressed="${s.room === n ? "true" : "false"}">${n} GB</button>`)}<button data-act="stash-clear" ${d.bytes ? "" : "disabled"}>Delete All</button></span></div>
      ${toggle("claude", "Understand Moods with Claude", d.has_claude ? "Uses Claude Code on this computer for better mixes on Discover. Only the words you type are sent, never what you listen to. Counts toward your Claude usage." : "Needs Claude Code installed on this computer.", !d.has_claude)}
      </div><p class="sub lead">Your listening history stays on this computer, except that songs streamed from a linked account count there as usual. To find suggestions, Encore looks up artist names in Deezer’s public catalogue and listens to its short previews.</p>
      <h2>Theme</h2><div class="themes" role="radiogroup" aria-label="Theme">${THEMES.map(([id, name]) => html`<button class="theme" role="radio" aria-checked="${theme === id ? "true" : "false"}" data-act="theme" data-id="${id}">
      <span class="mini" data-theme="${id === "auto" ? (night.matches ? "dark" : "light") : id}"><i></i><span><b></b><u></u><u></u><em></em></span></span>${name}</button>`)}</div>`;
  },
};

// ---- Linked accounts -----------------------------------------------------

const SERVICE = { apple: "Apple Music", spotify: "Spotify" };
const streams = () => accounts.some(a => a.linked && a.stream && !a.signed_out);
const farList = at => { const [s, id] = (at ?? "").split(/\/(.*)/s), a = accounts.find(a => a.service === s); return [a, a?.lists.find(l => l.id === id)]; };
/// A file if there is one, else the stream.
const farId = s => onDisk(s.key) ? have(s.key) : s.track && T(s.track) ? s.track : have(s.key);
function accountRows() {
  return accounts.map(a => {
    const says = a.busy === "signing in" ? "Sign in in the window that opened, and leave it open. It closes by itself once you’re in." : a.busy ? "Reading your songs and playlists…"
      : a.signed_out && !/closed before/.test(a.error) ? `You’re signed out on this computer. Sign in to play your songs and keep your playlists up to date.`
      : a.error || (!a.possible ? "Needs Google Chrome on this computer, which plays the songs out of sight." : !a.linked ? (a.service === "apple" ? "See your library and playlists, and play them in full with your subscription." : "See your Liked Songs and playlists. Premium plays them directly; on a free plan Encore gets the songs elsewhere, without adverts.")
      : `${a.name ? `${a.name}. ` : ""}${plural(a.songs, "saved song")}, ${plural(a.lists.length, "playlist")}. ${a.stream ? "Plays in full." : "This plan doesn’t play directly, so Encore gets songs elsewhere."}`);
    return html`<div class="setting"><span><b>${SERVICE[a.service]}</b><span class="sub">${says}</span></span><span class="choices">${a.linked ? html`<button data-act="account" data-do="${a.signed_out ? "link" : "sync"}" data-id="${a.service}" ${a.busy ? "disabled" : ""}>${a.signed_out ? "Sign In" : "Refresh"}</button><button data-act="unlink" data-id="${a.service}">Unlink</button>` : html`<button data-act="account" data-do="link" data-id="${a.service}" ${a.busy || !a.possible ? "disabled" : ""}>Link</button>`}</span></div>`;
  });
}
/// Linked songs play in a hidden browser that takes a while to open, so that starts at the first sign one is wanted.
let warmed = 0;
function warm(id) {
  if (!/^(apple|spotify)-/.test(id ?? "") || Date.now() - warmed < 3000) return;
  warmed = Date.now();
  invoke("warm", { id });
}
async function loadAccounts() {
  accounts = await invoke("accounts");
  for (const s of accounts.flatMap(a => a.lists.flatMap(l => l.songs))) if (!offers.has(s.key)) offers.set(s.key, s);
  renderLinks();
  if (["far", "settings"].includes(route.view)) render(true); else if (route.view === "import") keepTyping();
}
/// Files for songs that stream so far.
function download(ids) {
  for (const id of ids) { const t = T(id); if (t?.from) { const key = songKey(t.title, lead(t.artist)); offers.set(key, { key, title: t.title, artist: lead(t.artist), album: t.album, secs: Math.round(t.duration), art: t.art_url }); } }
  get(ids.map(T).filter(t => t?.from).map(t => songKey(t.title, lead(t.artist))));
}

// ---- Playlists from elsewhere ----

let imports = [], incoming = { link: "", busy: false, error: "", lists: [] };
const importBar = imp => {
  const n = imp.songs.length, here = imp.songs.filter(s => T(s.track)).length, lost = imp.songs.filter(s => !T(s.track) && s.tried).length;
  const now = imp.songs.map(s => jobFor(s.key)).filter(busyJob).sort((a, b) => percent(b) - percent(a)), one = now[0], over = here + lost >= n;
  return html`<div class="bring"><i><u style="width:${here / n * 100}%"></u></i><span>${here} of ${n} here${one && !held(one) && html`<span class="sub"> · Getting “${one.title}”${one.state === "downloading" ? ` ${percent(one)}%` : ""}</span>`}${lost > 0 && html`<span class="sub"> · ${lost} not found</span>`}</span>
    ${lost > 0 && html`<button data-act="import-again" data-id="${imp.id}">Look Again</button>`}<button data-act="import-stop" data-id="${imp.id}">${over ? "Done" : "Stop"}</button></div>`;
};
async function findList(link) {
  if (!link.trim()) return;
  incoming = { link, busy: true, error: "", lists: [] }; render(true);
  try { incoming = { link, busy: false, error: "", lists: [await invoke("import_link", { link })] }; }
  catch (e) { incoming = { link, busy: false, error: String(e), lists: [] }; }
  if (route.view === "import") render(true);
}
async function readList(file) {
  incoming = { link: "", busy: true, error: "", lists: [] }; render(true);
  try {
    const raw = new Uint8Array(await file.arrayBuffer());
    // The Music app writes its text files as UTF-16.
    const kind = raw[0] === 255 && raw[1] === 254 ? "utf-16le" : raw[0] === 254 && raw[1] === 255 ? "utf-16be" : "utf-8";
    incoming = { link: "", busy: false, error: "", lists: await invoke("import_text", { name: file.name, text: new TextDecoder(kind).decode(raw) }) };
  } catch (e) { incoming = { link: "", busy: false, error: String(e), lists: [] }; }
  if (route.view === "import") render(true);
}
async function startImport(l) {
  const id = crypto.randomUUID();
  mine.playlists.push({ id, name: l.name, tracks: [], placed: [] });
  await saveMine();
  incoming.lists = incoming.lists.filter(x => x !== l); if (!incoming.lists.length) incoming.link = "";
  imports.push({ id, name: l.name, from: l.from, songs: l.songs.map(s => ({ ...s, track: "", tried: 0 })) });
  dj({ do: "import", import: { id, name: l.name, from: l.from, songs: l.songs } });
  if (link === "closed") acts["open-nicotine"]();
  if (incoming.lists.length) { render(true); renderLinks(); toast(`Importing “${l.name}”`); } else go("playlist", id);
}
/// Put songs that got here where they belong in their playlist. Once only, so a
/// song the listener takes out stays out.
function fillImports() {
  let changed = false;
  for (const imp of imports) {
    const p = playlist(imp.id);
    if (!p) { dj({ do: "import_stop", id: imp.id }); continue; }
    const placed = new Set(p.placed ?? []);
    let after = 0;
    for (const s of imp.songs) {
      if (s.track && T(s.track) && !placed.has(s.key)) {
        if (!p.tracks.includes(s.track)) p.tracks.splice(after, 0, s.track);
        placed.add(s.key); changed = true;
      }
      const at = s.track ? p.tracks.indexOf(s.track) : -1;
      if (at >= 0) after = at + 1;
    }
    p.placed = [...placed];
    if (imp.songs.every(s => placed.has(s.key))) { delete p.placed; dj({ do: "import_stop", id: imp.id }); toast(`“${p.name}” is all here`); changed = true; }
  }
  if (changed) { saveMine(); renderLinks(); }
  return changed;
}
function onImports(next) {
  imports = next;
  for (const s of imports.flatMap(i => i.songs)) offers.set(s.key, s);
  fillImports();
  if (route.view === "import" && !incoming.busy || route.view === "playlist" && imports.some(i => i.id === route.arg)) keepTyping(); else paintJobs();
}
/// Redraw without disturbing someone typing a link.
function keepTyping() { if (document.activeElement?.id === "import-link") paintJobs(); else render(true); }

const VIBES = ["Late night drive", "Gym hype", "Rainy day", "Cloud rap", "Focus", "House party", "Heartbreak", "Summer"];
const ago = at => { const d = Math.floor((Date.now() / 1000 - at) / 86400); return d < 1 ? "Today" : d < 2 ? "Yesterday" : d < 14 ? `${d} days ago` : `${Math.round(d / 7)} weeks ago`; };
async function openPerson(id) {
  if (person.id === id) return;
  person = { id, data: null, error: "" };
  let data = null, error = "";
  try { data = await invoke("catalog_artist", id.startsWith("name:") ? { name: id.slice(5) } : { id: +id }); }
  catch (e) { console.warn("catalogue:", e); error = "The song catalogue has nothing on them, or can’t be reached right now."; }
  if (person.id !== id) return;
  person = { id, data, error };
  for (const s of data?.top ?? []) if (!offers.has(s.key)) offers.set(s.key, s);
  for (const a of data?.albums ?? []) webAlbums.set(a.id, a);
  if (route.view === "webartist" && route.arg === id) render(true);
}
function makeVibe(text) { vibeText = text; if (!text.trim()) return; discover.vibe = { text, busy: true, songs: [] }; render(true); dj({ do: "vibe", text }); }

const page = $("#page");
function render(keep = false) {
  const top = keep ? page.scrollTop : 0;
  // Typing and sideways scrolling survive a redraw.
  const typing = keep && document.activeElement?.id === "vibe" ? [document.activeElement.selectionStart, document.activeElement.selectionEnd] : null;
  const slid = keep ? $$(".shelf", page).map(x => x.scrollLeft) : [];
  const chosen = keep ? new Set([...picked].map(i => list[i])) : new Set();
  list = [];
  show(page, pages[route.view](route.arg));
  picked = new Set(list.flatMap((id, i) => chosen.has(id) ? [i] : []));
  page.scrollTop = top;
  $$(".shelf", page).forEach((x, n) => { if (slid[n]) x.scrollLeft = slid[n]; });
  if (typing) { $("#vibe")?.focus(); $("#vibe")?.setSelectionRange(...typing); }
  drawLong(true);
  markPicked();
  renderLinks();
}
function go(view, arg, remember = true) {
  if (view === route.view && arg === route.arg) return render(true);
  if (person.error) person = { id: null, data: null, error: "" }; // try again on the next visit
  if (remember) { trail.push({ ...route, top: page.scrollTop, query }); if (trail.length > 60) trail.shift(); }
  route = { view, arg };
  if (view === "far") warm(arg.replace("/", "-"));
  if (view !== "search" && query) { query = ""; $("#search").value = ""; }
  render();
}
function goBack() {
  const to = trail.pop();
  if (!to) return route.view !== "home" && go("home", undefined, false);
  route = { view: to.view, arg: to.arg };
  query = $("#search").value = to.view === "search" ? to.query : "";
  render();
  page.scrollTop = to.top;
  drawLong();
}

page.addEventListener("scroll", () => drawLong(), { passive: true });
addEventListener("resize", () => drawLong());

const LINKS = [["home", "Home", "home"], ["recent", "Recently Added", "clock"], ["artists", "Artists", "artist"], ["albums", "Albums", "album"], ["songs", "Songs", "song"], ["favorites", "Favourites", "star"], ["past", "Played Before", "again"], ["downloads", "Downloads", "get"]];
function renderLinks() {
  const link = (view, arg, name, i) => html`<button class="link ${route.view === view && route.arg === arg ? "on" : ""}" data-go="${view}" ${arg ? html`data-arg="${arg}" ${view === "playlist" ? html`data-menu="playlist"` : ""}` : ""}>${icon(i)}<span class="cut">${name}</span>${view === "downloads" && html`<em class="badge"></em>`}</button>`;
  show($("#links"), html`${link("home", undefined, "Home", "home")}${link("discover", undefined, "Discover", "spark")}<h4>Library</h4>${LINKS.slice(1).map(([v, n, i]) => link(v, undefined, n, i))}
    <h4>Playlists<span><button data-act="import" title="Bring music from Apple Music or Spotify">${icon("get")}</button><button data-act="new-playlist" title="New playlist">${icon("plus")}</button></span></h4>${mine.playlists.map(p => link("playlist", p.id, p.name, "list"))}
    ${accounts.filter(a => a.lists.length).map(a => html`<h4>${SERVICE[a.service]}</h4>${a.lists.map(l => link("far", `${a.service}/${l.id}`, l.name, "list"))}`)}<h4></h4>${link("settings", undefined, "Settings", "gear")}`);
  paintBadge();
}

function paintBadge() {
  const n = asked().filter(j => !["done", "failed"].includes(j.state)).length, badge = $("#links .badge");
  if (badge) { badge.textContent = n || ""; badge.hidden = !n; }
}

// ---- Player --------------------------------------------------------------

let stamp = performance.now();
let seeking = false;
let words = { id: null, lines: null, synced: false, now: -1 };
let panel = "";

const position = () => Math.min(snap.position + (snap.playing ? (performance.now() - stamp) / 1000 : 0), snap.duration || 1e9);

function onPlayer(next) {
  const song = snap.id, uid = snap.uid;
  const queue = snap.queue.length !== next.queue.length || snap.index !== next.index || snap.queue.some((q, i) => q.uid !== next.queue[i].uid);
  snap = next; stamp = performance.now();
  $("#window").classList.toggle("playing", snap.playing);
  for (const b of ["#b-play", "#f-play"]) { setIcon($(b), snap.playing ? "pause" : "play"); $(b).title = snap.playing ? "Pause" : "Play"; }
  for (const b of ["#b-shuffle", "#f-shuffle"]) $(b).classList.toggle("on", snap.shuffle);
  for (const b of ["#b-repeat", "#f-repeat"]) { $(b).classList.toggle("on", snap.repeat !== "off"); setIcon($(b), snap.repeat === "one" ? "repeat1" : "repeat"); }
  if (document.activeElement !== $("#volume") || !$("#volume").matches(":active")) { $("#volume").value = snap.volume; fill($("#volume")); }
  setIcon($("#b-mute"), snap.volume > 0 ? "volume" : "mute");
  if (song !== snap.id || uid !== snap.uid) { renderNow(); markPlaying(); loadWords(); }
  if (queue && panel === "queue") renderPanel();
  tick();
}

const toArtist = t => t.stash || !artists.has(plain(t.album_artist)) ? html`data-go="webartist" data-arg="${discover.people[t.id] ?? `name:${t.album_artist || t.artist}`}"` : html`data-go="artist" data-arg="${plain(t.album_artist)}"`;
function renderNow() {
  const t = T(snap.id), el = $("#now");
  el.classList.toggle("none", !t);
  document.title = t ? `${t.title} — ${t.artist}` : "Encore";
  if (!t) { show(el, icon("song")); $("#full").hidden = true; return; }
  show(el, html`<button class="cover" data-act="full" style="${artUrl(t)}" title="Open Now Playing">${cover(t)}</button>
    <div class="text"><b class="cut">${t.title}</b><div class="sub cut"><a ${toArtist(t)}>${t.artist}</a>${t.stash || !albums.has(t.album_id) ? t.album && ` — ${t.album}` : t.album && html` — <a data-go="album" data-arg="${t.album_id}">${t.album}</a>`}</div>
    <div class="line"><span class="at"></span><input type="range" class="seek" min="0" max="1" step="any" aria-label="Position"><span class="left-over"></span></div></div>
    <div class="now-acts">${t.stash && html`<button data-act="keep" title="Add to Library">${icon("plus")}</button>`}<button data-act="love" class="${loved(t.id) ? "loved" : ""}" title="Favourite">${icon("star")}</button><button data-act="menu" data-menu="now" title="More">${icon("more")}</button></div>`);
  const full = $("#full");
  full.style.cssText = tint(t);
  $("#f-cover").style.cssText = artUrl(t, "l"); show($("#f-cover"), cover(t));
  $("#f-title").textContent = t.title; $("#f-artist").textContent = t.album ? `${t.artist} — ${t.album}` : t.artist;
  $("#f-format").textContent = t.format;
  $("#f-love").classList.toggle("loved", loved(t.id));
  for (const i of $$(".backdrop i")) i.style.cssText = artUrl(t, "b");
}

const fill = el => el.style.setProperty("--p", `${(el.value - el.min) / (el.max - el.min) * 100}%`);

function tick() {
  if (!snap.id) return;
  const at = position();
  if (!seeking) for (const s of $$(".seek")) { s.max = snap.duration || 1; s.value = at; fill(s); }
  const shown = seeking ? +seeking.value : at;
  for (const e of $$(".at")) e.textContent = clock(shown);
  for (const e of $$(".left-over")) e.textContent = "-" + clock(snap.duration - shown);
  followWords(at);
}
setInterval(() => snap.playing && !document.hidden && tick(), 200);

// Movement runs on this slow timer, not CSS animations: those redraw the window
// at full rate for as long as music plays, which cost several times the CPU.
let beat = 0;
const still = matchMedia("(prefers-reduced-motion: reduce)");
setInterval(() => {
  if (!snap.playing || document.hidden || still.matches) return;
  beat++;
  if (!$("#full").hidden) $$(".backdrop i").forEach((el, n) => { el.style.transform = `rotate(${beat * (n ? -.18 : .25)}deg)`; });
  else $$(".eq u", page).forEach((el, n) => { el.style.transform = `scaleY(${(.6 + .38 * Math.sin(beat * (.9 + n % 3 * .37) + n % 3 * 2)).toFixed(2)})`; });
}, 100);

const markPlaying = () => { if (list.length) render(true); else for (const el of $$(".web", page)) el.classList.toggle("on", !!snap.id && have(el.dataset.key) === snap.id); };

// ---- Lyrics and queue ----------------------------------------------------

function parseWords(text) {
  const shift = +(text.match(/^\[offset:\s*([+-]?\d+)\]/m)?.[1] ?? 0) / 1000;
  const timed = [];
  for (const raw of text.split(/\r?\n/)) {
    const stamps = [...raw.matchAll(/\[(\d+):(\d+(?:[.:]\d+)?)\]/g)];
    const line = raw.replace(/\[[^\]]*\]|<\d+:[\d.:]+>/g, "").trim();
    for (const [, m, s] of stamps) timed.push({ at: m * 60 + +s.replace(":", ".") - shift, line });
  }
  if (timed.length > 1) return { synced: true, lines: timed.sort((a, b) => a.at - b.at) };
  const lines = text.split(/\r?\n/).filter(l => !/^\[[a-z]+:.*\]$/i.test(l.trim())).map(l => ({ line: l.trim() }));
  while (lines.length && !lines[0].line) lines.shift();
  return { synced: false, lines };
}
async function loadWords() {
  const id = snap.id;
  if (words.id !== id) words = { id, lines: null, synced: false, now: -1 };
  if (id && T(id)?.has_lyrics && !words.lines) {
    const text = await invoke("lyrics", { id });
    if (snap.id !== id) return;
    if (text) Object.assign(words, parseWords(text));
  }
  // Only while someone is looking, and only if the file has no timed ones.
  const looking = panel === "lyrics" || !$("#full").hidden;
  if (id && looking && !words.synced && !words.looked && discover.settings.lyrics !== false) {
    words.looked = true; words.busy = !words.lines; drawWords();
    let text = null;
    try { text = await invoke("find_lyrics", { id }); } catch (e) { console.warn("lyrics:", e); }
    if (snap.id !== id) return;
    const found = text && parseWords(text);
    words.busy = false;
    if (found && (found.synced || !words.lines)) Object.assign(words, found, { online: true });
  }
  drawWords();
}
function drawWords() {
  $("#full").classList.toggle("wordless", !words.lines);
  $("#f-lyrics").className = `words ${words.synced ? "synced" : "plain"}`;
  show($("#f-lyrics"), wordLines()); $("#f-lyrics").scrollTop = 0;
  if (panel === "lyrics") renderPanel();
  followWords(position(), true);
}
const wordLines = () => words.lines?.map((l, i) => html`<p data-line="${i}">${l.line || (words.synced ? "♪" : "")}</p>`);
function followWords(at, jump) {
  if (!words.synced) return;
  let now = -1;
  while (now + 1 < words.lines.length && words.lines[now + 1].at <= at + .15) now++;
  if (now === words.now && !jump) return;
  words.now = now;
  for (const box of $$(".words.synced")) {
    $(".cur", box)?.classList.remove("cur");
    const p = box.children[now];
    if (!p) continue;
    p.classList.add("cur");
    const view = box.id === "f-lyrics" ? box : $("#panel-body");
    if (performance.now() - (view.touched ?? -1e9) < 3500) continue; // the reader is scrolling
    const top = p.getBoundingClientRect().top - view.getBoundingClientRect().top + view.scrollTop - view.clientHeight * .36;
    view.scrollTo({ top, behavior: jump ? "auto" : "smooth" });
  }
}
for (const v of [$("#f-lyrics"), $("#panel-body")]) v.addEventListener("wheel", () => { v.touched = performance.now(); }, { passive: true });

function renderPanel() {
  $("#panel").classList.toggle("open", !!panel);
  $("#b-lyrics").classList.toggle("on", panel === "lyrics"); $("#b-queue").classList.toggle("on", panel === "queue");
  const body = $("#panel-body");
  if (panel === "lyrics") {
    show(body, words.lines ? html`<div class="words ${words.synced ? "synced" : "plain"}">${wordLines()}</div>` : html`<div class="empty">${icon("lyrics")}<b>${words.busy ? "Looking for lyrics…" : "No lyrics"}</b><span>${words.busy ? "" : snap.id ? "Nobody has written them down yet." : "Play a song to see its lyrics."}</span></div>`);
    followWords(position(), true);
  } else if (panel === "queue") {
    const top = body.scrollTop;
    const next = snap.queue.slice(snap.index + 1), past = snap.queue.slice(0, snap.index);
    const item = q => { const t = T(q.id); return t && html`<div class="q" data-uid="${q.uid}" data-id="${q.id}" draggable="true"><div class="thumb" style="${artUrl(t)}">${cover(t)}</div><div><b class="cut">${t.title}</b><span class="sub cut" style="display:block">${t.artist}</span></div><button data-act="unqueue" aria-label="Remove">${icon("x")}</button></div>`; };
    const own = next.filter(q => !q.auto), auto = next.filter(q => q.auto), coming = discover.coming.filter(k => !have(k)).map(k => offers.get(k)).filter(Boolean);
    show(body, html`<h3>Playing Next${own.length > 0 && html`<button data-act="clear-queue">Clear</button>`}</h3>
      ${own.length ? own.slice(0, 300).map(item) : !coming.length && html`<p class="sub" style="padding:0 6px 6px">Nothing queued.</p>`}
      ${coming.length > 0 && html`<h3 style="margin-top:18px">On the Way</h3>${coming.slice(0, 8).map(s => html`<div class="soon" data-key="${s.key}"><div class="thumb" style="${thumb(s)}">${!thumb(s) && icon("song")}</div><div><b class="cut">${s.title}</b><span class="sub cut">${s.artist}</span></div><div class="slot sub" data-slot="${s.key}">${slot(s.key)}</div></div>`)}${coming.length > 8 && html`<p class="sub" style="padding:6px">and ${coming.length - 8} more</p>`}`}
      ${auto.length > 0 && html`<h3 style="margin-top:18px">Endless Play<button data-act="endless-off">Turn Off</button></h3>${auto.map(item)}`}
      ${past.length > 0 && html`<h3 style="margin-top:22px">Earlier</h3>${past.slice(-50).reverse().map(item)}`}`);
    body.scrollTop = top;
  }
}

// ---- Choosing, menus, messages ------------------------------------------

function markPicked() { for (const r of $$(".row", page)) r.classList.toggle("sel", picked.has(+r.dataset.i)); }
function rowList(el) { const own = el.closest("[data-list]"); return own ? JSON.parse(own.dataset.list) : list; }
const pickedIds = r => picked.has(+r.dataset.i) && !r.closest("[data-list]") ? [...picked].sort((a, b) => a - b).map(i => list[i]) : [r.dataset.id];

let toastTimer;
function toast(text) { const el = $("#toast"); el.textContent = text; el.classList.add("show"); clearTimeout(toastTimer); toastTimer = setTimeout(() => el.classList.remove("show"), 2600); }

function ask(title, value = "", ok = "OK", wantsText = true) {
  const d = $("#ask"), input = $("input", d);
  $("h3", d).textContent = title; $(".go", d).textContent = ok;
  input.hidden = !wantsText; input.value = value;
  d.returnValue = ""; d.showModal(); (wantsText ? input : $(".go", d)).focus(); input.select();
  return new Promise(done => d.addEventListener("close", () => done(d.returnValue !== "ok" ? null : wantsText ? input.value.trim() || null : true), { once: true }));
}
// Enter in the text field must confirm, not press the first button (Cancel).
$("#ask input").addEventListener("keydown", e => { if (e.key === "Enter") { e.preventDefault(); $("#ask").close("ok"); } });

function love(ids) {
  const add = ids.some(id => !loved(id));
  mine.favorites = add ? [...ids.filter(id => !loved(id)), ...mine.favorites] : mine.favorites.filter(id => !ids.includes(id));
  saveMine(); render(true);
  $("#now [data-act=love]")?.classList.toggle("loved", loved(snap.id)); $("#f-love").classList.toggle("loved", loved(snap.id));
}
function addTo(id, ids) {
  const p = playlist(id), fresh = ids.filter(x => !p.tracks.includes(x));
  p.tracks.push(...fresh); saveMine();
  toast(fresh.length ? `Added ${fresh.length === 1 ? `“${T(fresh[0]).title}”` : plural(fresh.length, "song")} to ${p.name}` : `Already in ${p.name}`);
  if (route.view === "playlist" && route.arg === id) render(true);
}
async function newPlaylist(ids = []) {
  const name = await ask("New Playlist", "", "Create");
  if (!name) return;
  const p = { id: crypto.randomUUID(), name, tracks: ids };
  mine.playlists.push(p); saveMine(); go("playlist", p.id);
}

function songMenu(ids, inPlaylist) {
  const one = ids.length === 1 && T(ids[0]);
  return [
    ["Play Next", () => { player("queue_next", { ids }); toast("Playing next"); }],
    ["Play Last", () => { player("queue_last", { ids }); toast("Added to the end of the queue"); }], null,
    [ids.every(loved) ? "Remove from Favourites" : "Add to Favourites", () => love(ids)],
    "Add to Playlist", ...mine.playlists.map(p => [p.name, () => addTo(p.id, ids)]), ["New Playlist…", () => newPlaylist(ids)], null,
    inPlaylist && [`Remove from ${inPlaylist.name}`, () => { inPlaylist.tracks = inPlaylist.tracks.filter(x => !ids.includes(x)); saveMine(); picked.clear(); render(true); }],
    one && ["More Like This", () => { dj({ do: "station", id: one.id }); toast(`Playing “${one.title}”, then more like it`); }],
    one?.stash && ["Add to Library", () => { dj({ do: "keep", id: one.id }); toast(`“${one.title}” is now in your library`); }],
    one?.stash && ["Not for Me", () => { const key = Object.keys(discover.ready).find(k => discover.ready[k] === one.id); if (key) dj({ do: "ban", key }); }], null,
    one && !one.stash && albums.has(one.album_id) && ["Go to Album", () => go("album", one.album_id)], one && ["Go to Artist", () => one.stash || !artists.has(plain(one.album_artist)) ? go("webartist", String(discover.people[one.id] ?? `name:${one.album_artist || one.artist}`)) : go("artist", plain(one.album_artist))],
    one && !one.from && ["Show in Files", () => invoke("reveal", { id: one.id }).catch(toast)],
    ids.some(id => T(id)?.from) && ["Download", () => download(ids)],
  ];
}
function openMenu(target, x, y) {
  const el = target.closest("[data-menu]");
  if (!el) return false;
  const kind = el.dataset.menu, arg = el.dataset.arg;
  let items = [];
  if (kind === "web") {
    const key = el.dataset.key, s = offers.get(key);
    const t = T(have(key)), dud = el.dataset.from && !/^(top|album)/.test(el.dataset.from) && !(t && !t.stash);
    items = [["Play", () => playWeb(el)], t && ["Play Next", () => { player("queue_next", { ids: [t.id] }); toast("Playing next"); }], t && ["More Like This", () => dj({ do: "station", id: t.id })], (!t || t.stash) && ["Add to Library", () => get([key])], t?.from && ["Download", () => get([key])],
      dud && ["Not for Me", () => dj({ do: "ban", key })], s.artist && null, s.artist_id && ["Go to Artist", () => go("webartist", String(s.artist_id))], s.artist && [`Search for ${s.artist}`, () => searchFor(s.artist)]];
  } else if (kind === "song") {
    if (!picked.has(+el.dataset.i) && !el.closest("[data-list]")) { picked = new Set([anchor = +el.dataset.i]); markPicked(); }
    items = songMenu(pickedIds(el), route.view === "playlist" && playlist(route.arg));
  } else if (kind === "now") {
    if (!snap.id) return true;
    items = songMenu([snap.id]).slice(3);
  } else if (kind === "album") {
    const ids = albums.get(arg).tracks.map(t => t.id);
    items = [["Play", () => play(ids, 0, false)], ["Shuffle", () => play(ids, null, true)], null, ...songMenu(ids)];
  } else if (kind === "playlist") {
    const p = playlist(arg), ids = alive(p.tracks).map(t => t.id);
    items = [ids.length > 0 && ["Play", () => play(ids, 0, false)], ids.length > 0 && ["Shuffle", () => play(ids, null, true)], ids.length > 0 && ["Play Next", () => player("queue_next", { ids })], ids.length > 0 && null,
      ["Rename…", async () => { const name = await ask("Rename Playlist", p.name, "Rename"); if (name) { p.name = name; saveMine(); render(true); } }],
      ["Delete Playlist", async () => { if (await ask(`Delete “${p.name}”? The songs stay in your library.`, "", "Delete", false)) { mine.playlists = mine.playlists.filter(q => q !== p); saveMine(); trail = trail.filter(r => r.arg !== p.id); if (route.arg === p.id) go("home", undefined, false); else renderLinks(); } }]];
  }
  items = items.filter(i => i !== false && i !== undefined);
  const menu = $("#menu");
  show(menu, items.map((i, n) => i === null ? html`<hr>` : typeof i === "string" ? html`<h5>${i}</h5>` : html`<button role="menuitem" data-n="${n}" class="cut">${i[0]}</button>`));
  menu.onclick = e => { const b = e.target.closest("button"); if (b) { closeMenu(); items[b.dataset.n][1](); } };
  menu.hidden = false;
  menu.style.left = `${Math.max(8, Math.min(x, innerWidth - menu.offsetWidth - 8))}px`;
  menu.style.top = `${Math.max(8, Math.min(y, innerHeight - menu.offsetHeight - 8))}px`;
  return true;
}
const closeMenu = () => { $("#menu").hidden = true; };

// ---- Input ---------------------------------------------------------------

let quiet = .5; // volume to return to after mute
const acts = {
  "web-get": b => get([b.closest("[data-key]").dataset.key]),
  "web-play": b => playWeb(b.closest("[data-key]")),
  "play-group": b => suggest(b.dataset.from, null),
  station: () => dj({ do: "station", id: null }),
  vibe: b => makeVibe(b.dataset.text),
  "vibe-close": () => { vibeText = ""; discover.vibe = { songs: [] }; render(true); },
  "person-all": () => { person.all = true; render(true); },
  keep: () => { const t = T(snap.id); dj({ do: "keep", id: t.id }); toast(`“${t.title}” is now in your library`); },
  "endless-off": () => { set({ endless: false }); toast("Endless Play is off. Turn it back on in Settings."); },
  room: b => set({ room: +b.dataset.n }),
  "stash-clear": () => dj({ do: "empty" }),
  "open-nicotine": () => { link = "starting"; soulseek({ do: "open" }); onLink(); },
  import: () => go("import"),
  account: b => { invoke("account", { service: b.dataset.id, act: b.dataset.do }); },
  unlink: async b => { const name = SERVICE[b.dataset.id]; if (await ask(`Unlink ${name}? Its playlists and songs leave Encore. Files you downloaded stay.`, "", "Unlink", false)) invoke("account", { service: b.dataset.id, act: "unlink" }); },
  "far-keep": () => { const [a, l] = farList(route.arg); startImport({ name: l.name, from: SERVICE[a.service], songs: l.songs.map(({ track, ...s }) => s) }); },
  "import-find": () => findList($("#import-link").value),
  "import-file": () => $("#import-pick").click(),
  "import-start": b => startImport(incoming.lists[+b.dataset.n]),
  "import-again": b => { dj({ do: "import_retry", id: b.dataset.id }); toast("Looking for them again"); },
  "import-stop": b => dj({ do: "import_stop", id: b.dataset.id }),
  restart: () => {
    link = "restarting"; soulseek({ do: "restart" }); onLink();
    setTimeout(() => { if (link === "restarting") { link = "restart"; onLink(); toast("Nicotine+ didn’t close. Quit it from its own window with Ctrl+Q."); } }, 15000);
  },
  "web-stop": b => { const key = b.closest("[data-key]").dataset.key, j = jobFor(key); playSoon.delete(key); if (discover.coming.includes(key)) dj({ do: "stop", key }); paintGetting(); if (j) soulseek({ do: "cancel", job: j.id }); },
  "job-retry": b => soulseek({ do: "retry", job: jobFor(b.closest("[data-key]").dataset.key).id }),
  "jobs-clear": () => soulseek({ do: "clear_done" }),
  "get-album": () => get(webAlbum.songs.map(s => s.key)),
  "show-all": () => { showAll = true; render(true); },
  dig,
  theme: b => { theme = localStorage.theme = b.dataset.id; applyTheme(); render(true); $(`.theme[data-id="${theme}"]`)?.focus(); },
  toggle: () => snap.id ? player("toggle") : play(shelf.map(t => t.id), null, true),
  next: () => player("next"), prev: () => player("prev"),
  shuffle: () => player("shuffle", { on: !snap.shuffle }),
  repeat: () => player("repeat", { mode: { off: "all", all: "one", one: "off" }[snap.repeat] }),
  mute: () => { if (snap.volume > 0) quiet = snap.volume; player("volume", { to: snap.volume > 0 ? 0 : quiet }); },
  back: goBack,
  full: () => { const f = $("#full"); f.hidden = !f.hidden || !snap.id; if (!f.hidden) { followWords(position(), true); loadWords(); } },
  love: b => love([b.closest("[data-id]")?.dataset.id ?? snap.id]),
  sort: b => { sort = { by: b.dataset.by, down: sort.by === b.dataset.by && !sort.down }; render(true); },
  menu: b => { const r = b.getBoundingClientRect(); openMenu(b, r.left, r.bottom + 4); },
  unqueue: b => player("remove", { uid: +b.closest(".q").dataset.uid }),
  "clear-queue": () => player("clear_upcoming"),
  "new-playlist": () => newPlaylist(),
  "play-album": b => play(albums.get(b.dataset.id).tracks.map(t => t.id), 0, false),
  "play-all": () => play(list, 0, false), "shuffle-all": () => play(list, null, true),
  "play-row": b => { const r = b.closest(".row"); r.dataset.id === snap.id ? player("toggle") : playRow(r); },
  "panel-lyrics": () => { panel = panel === "lyrics" ? "" : "lyrics"; renderPanel(); loadWords(); },
  "panel-queue": () => { panel = panel === "queue" ? "" : "queue"; renderPanel(); },
};
const set = change => dj({ do: "set", settings: { ...discover.settings, ...change } });
/// Suggested songs play with the rest of their list behind them; others alone.
const playWeb = el => el.dataset.from ? suggest(el.dataset.from, +el.dataset.i) : get([el.dataset.key], true);
document.addEventListener("submit", e => { const f = e.target.dataset.form; if (!f) return; e.preventDefault(); if (f === "vibe") makeVibe($("#vibe").value); else findList($("#import-link").value); });
document.addEventListener("change", e => { if (e.target.id === "import-pick" && e.target.files[0]) readList(e.target.files[0]); });
document.addEventListener("change", e => { const name = e.target.dataset.setting; if (name) set({ [name]: e.target.checked }); });
function searchFor(q) { $("#search").value = q; $("#search").dispatchEvent(new Event("input", { bubbles: true })); }
function playRow(r) { const ids = rowList(r); play(ids, ids.indexOf(r.dataset.id)); }

document.addEventListener("pointerover", e => { const r = e.target.closest(".row, #b-play"); if (r) warm(r.id ? snap.id : r.dataset.id); });
document.addEventListener("click", e => {
  const t = e.target;
  if (!t.closest("#menu")) { const open = !$("#menu").hidden; closeMenu(); if (open && t.closest("[data-act=menu]")) return; }
  const w = t.closest("[data-win]"); if (w) return win[w.dataset.win]();
  const act = t.closest("[data-act]"); if (act) return acts[act.dataset.act](act);
  const line = t.closest("[data-line]"); if (line && words.synced) return player("seek", { to: words.lines[line.dataset.line].at });
  const link = t.closest("[data-go]"); if (link) return go(link.dataset.go, link.dataset.arg);
  const r = t.closest(".row");
  if (r && !r.closest("[data-list]")) {
    const i = +r.dataset.i;
    if (e.shiftKey) { picked = new Set(); for (let n = Math.min(i, anchor); n <= Math.max(i, anchor); n++) picked.add(n); }
    else if (e.ctrlKey) { picked.has(i) ? picked.delete(i) : picked.add(i); anchor = i; }
    else { picked = new Set([i]); anchor = i; }
    markPicked();
  } else if (t.closest("#page") && picked.size) { picked.clear(); markPicked(); }
});
document.addEventListener("dblclick", e => {
  if (e.target.closest("button, a")) return;
  const r = e.target.closest(".row"); if (r) playRow(r);
  const w = e.target.closest(".web"); if (w) playWeb(w);
  const q = e.target.closest(".q"); if (q) player("jump", { uid: +q.dataset.uid });
});
document.addEventListener("contextmenu", e => { if (e.target.closest("input")) return; e.preventDefault(); closeMenu(); openMenu(e.target, e.clientX, e.clientY); });

document.addEventListener("input", e => {
  const el = e.target;
  if (el.type === "range") fill(el);
  if (el.classList.contains("seek")) { seeking = el; for (const a of $$(".at")) a.textContent = clock(el.value); }
  if (el.id === "vibe") vibeText = el.value;
  if (el.id === "volume") player("volume", { to: +el.value });
  if (el.id === "search") { query = el.value.trim(); showAll = false; lookUp(); if (!query) { if (route.view === "search") goBack(); } else if (route.view === "search") render(); else { const q = query; go("search"); query = q; } }
});
document.addEventListener("change", e => {
  if (!e.target.classList.contains("seek")) return;
  const to = +e.target.value; seeking = false;
  snap.position = to; stamp = performance.now(); e.target.blur();
  player("seek", { to });
});

document.addEventListener("keydown", e => {
  if ($("#ask").open) return;
  const typing = e.target.matches("input:not([type=range])"), k = e.key;
  const stop = f => { e.preventDefault(); f(); };
  if (k === "Escape") return stop(() => { if (!$("#menu").hidden) closeMenu(); else if (!$("#full").hidden) $("#full").hidden = true; else if (typing) { e.target.value = ""; e.target.dispatchEvent(new Event("input", { bubbles: true })); e.target.blur(); } else if (picked.size) { picked.clear(); markPicked(); } });
  if (e.ctrlKey && k === "f") return stop(() => { $("#full").hidden = true; $("#search").focus(); $("#search").select(); });
  if (typing) return k === "Enter" && route.view === "search" ? stop(() => { if (list.length) play(list, 0); else if (web.busy || web.q !== query) return; else if (web.songs.length) get([web.songs[0].key], true); else return dig(); e.target.blur(); }) : undefined;
  if (k === " ") return e.target.matches("button:focus-visible") ? undefined : stop(acts.toggle);
  if (e.ctrlKey && k === "ArrowRight") return stop(acts.next);
  if (e.ctrlKey && k === "ArrowLeft") return stop(acts.prev);
  if (e.ctrlKey && (k === "ArrowUp" || k === "ArrowDown")) return stop(() => player("volume", { to: Math.min(1, Math.max(0, snap.volume + (k === "ArrowUp" ? .06 : -.06))) }));
  if (k === "ArrowRight" || k === "ArrowLeft") return e.target.type === "range" ? undefined : stop(() => player("seek_by", { by: k === "ArrowRight" ? 10 : -10 }));
  if (e.altKey && k === "ArrowLeft") return stop(goBack);
  if (e.ctrlKey && k === "a" && $(".row", page)) return stop(() => { picked = new Set(list.keys()); markPicked(); });
  if ((k === "ArrowDown" || k === "ArrowUp") && $(".row", page)) return stop(() => {
    const i = Math.max(0, Math.min(list.length - 1, picked.size ? anchor + (k === "ArrowDown" ? 1 : -1) : 0));
    picked = new Set([anchor = i]); const box = $(".long", page);
    if (box) { const y = box.offsetTop + i * ROW; page.scrollTop = Math.min(y - 60, Math.max(page.scrollTop, y + ROW + 120 - page.clientHeight)); drawLong(); }
    markPicked(); $(`.row[data-i="${i}"]`, page)?.scrollIntoView({ block: "nearest" });
  });
  if (k === "Enter" && picked.size && !e.target.matches("button")) return stop(() => play(list, Math.min(...picked)));
  if (k === "Delete" && picked.size && route.view === "playlist") return stop(() => { const p = playlist(route.arg), out = [...picked].map(i => list[i]); p.tracks = p.tracks.filter(x => !out.includes(x)); saveMine(); picked.clear(); render(true); });
});
document.addEventListener("mouseup", e => { if (e.button === 3) goBack(); });

// Dragging: songs onto a playlist or the queue; reordering a playlist or the queue.
let drag = null;
const over = (el, cls) => { for (const x of $$(".over, .drop")) x.classList.remove("over", "drop"); el?.classList.add(cls); };
const orderable = r => route.view === "playlist" && r;
document.addEventListener("dragstart", e => {
  const r = e.target.closest?.(".row"), q = e.target.closest?.(".q");
  if (!r && !q) return;
  drag = r ? { ids: pickedIds(r) } : { uid: +q.dataset.uid, ids: [q.dataset.id] };
  e.dataTransfer.effectAllowed = "copyMove"; e.dataTransfer.setData("text/plain", drag.ids.map(id => T(id)?.title).join(", "));
});
document.addEventListener("dragover", e => {
  if (!drag) return;
  const link = e.target.closest(".link[data-arg]"), q = e.target.closest(".q"), r = orderable(e.target.closest("#page .row"));
  const inPanel = panel === "queue" && e.target.closest("#panel");
  if (link) over(link, "drop"); else if (q) over(q, "over"); else if (r && !drag.uid) over(r, "over"); else over();
  if (link || inPanel || r) e.preventDefault();
});
document.addEventListener("drop", e => {
  if (!drag) return;
  e.preventDefault();
  const link = e.target.closest(".link[data-arg]"), q = e.target.closest(".q"), r = orderable(e.target.closest("#page .row"));
  if (link) addTo(link.dataset.arg, drag.ids);
  else if (drag.uid && e.target.closest("#panel")) player("reorder", { uid: drag.uid, before: q ? +q.dataset.uid : null });
  else if (panel === "queue" && e.target.closest("#panel")) { player("queue_next", { ids: drag.ids }); }
  else if (r && !drag.uid && !drag.ids.includes(r.dataset.id)) {
    const p = playlist(route.arg), rest = p.tracks.filter(x => !drag.ids.includes(x));
    rest.splice(rest.indexOf(r.dataset.id), 0, ...drag.ids); p.tracks = rest; saveMine(); picked.clear(); render(true);
  }
});
document.addEventListener("dragend", () => { drag = null; over(); });

// The window has no system frame, so it needs its own edges for resizing.
for (const [dir, css, cur] of [["North", "top:0;left:12px;right:12px;height:4px", "ns"], ["South", "bottom:0;left:12px;right:12px;height:4px", "ns"], ["West", "left:0;top:12px;bottom:12px;width:4px", "ew"], ["East", "right:0;top:12px;bottom:12px;width:4px", "ew"],
  ["NorthWest", "top:0;left:0;width:12px;height:12px", "nwse"], ["SouthEast", "bottom:0;right:0;width:12px;height:12px", "nwse"], ["NorthEast", "top:0;right:0;width:12px;height:12px", "nesw"], ["SouthWest", "bottom:0;left:0;width:12px;height:12px", "nesw"]]) {
  const el = document.createElement("div");
  el.className = "edge"; el.style.cssText = `${css};cursor:${cur}-resize`;
  el.addEventListener("mousedown", e => { if (e.button === 0) win.startResizeDragging(dir); });
  $("#window").append(el);
}
const shape = async () => $("#window").classList.toggle("flat", await win.isMaximized() || await win.isFullscreen());
win.onResized(shape); shape();

// ---- Start ---------------------------------------------------------------

listen("player", e => onPlayer(e.payload));
listen("position", e => { snap.position = e.payload; stamp = performance.now(); });
listen("problem", e => toast(e.payload));
listen("discover", e => { const old = discover.coming.join(); onDiscover(e.payload); if (panel === "queue" && old !== discover.coming.join()) renderPanel(); });
listen("library", async () => { const had = shelf.length; await loadLibrary(); fillImports(); render(true); playArrivals(); renderNow(); tick(); if (panel) renderPanel(); if (shelf.length > had + 1 && had) toast(`${plural(shelf.length - had, "new song")} added`); });

listen("accounts", loadAccounts);
listen("imports", e => onImports(e.payload));
listen("jobs", e => onJobs(e.payload));
function onLink() { if (["home", "search", "webalbum", "webartist", "discover", "downloads", "mix", "past", "playlist"].includes(route.view)) render(true); paintJobs(); }
listen("link", e => { link = e.payload; onLink(); });
listen("found", e => { found = e.payload; if (route.view === "search") render(true); });

[mine] = await Promise.all([invoke("mine"), loadLibrary()]);
plays = await invoke("plays");
setInterval(async () => { plays = await invoke("plays"); }, 30000);
render();
onPlayer(await invoke("snapshot"));
renderNow(); loadWords();
try { await loadAccounts(); } catch (e) { console.warn("accounts:", e); }
try { onImports(await invoke("imports")); } catch (e) { console.warn("imports:", e); }
try { onDiscover(await invoke("discover")); } catch (e) { console.warn("discover:", e); }
// Downloads come last: whatever happens there, the player itself is up.
{ const now = await invoke("online"); link = now.link ?? "idle"; found = now.found; await onJobs(now.jobs); onLink(); }
