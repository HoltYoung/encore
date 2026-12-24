(() => {
  if (window.top !== window || !window.encore || encore.state) return;
  const e = window.encore, asked = new Map(), real = window.fetch;
  // The page's own questions, to ask again for the rest of a list.
  window.fetch = function (to, how) {
    try { const url = String(to?.url ?? to); if (url.includes("/pathfinder/") && typeof how?.body === "string") { const b = JSON.parse(how.body); if (b.operationName) asked.set(b.operationName, { url, how, body: b }); } } catch { /* not one of those */ }
    return real.apply(this, arguments);
  };
  /// The newest sign-in header with an older question's body.
  async function ask(name, vars) {
    const q = asked.get(name); if (!q) throw new Error(`Spotify’s page did not ask for ${name}`);
    const fresh = [...asked.values()].at(-1).how.headers;
    const r = await real(q.url, { ...q.how, signal: undefined, headers: fresh, body: JSON.stringify({ ...q.body, variables: { ...q.body.variables, ...vars } }) });
    if (!r.ok) throw new Error(`Spotify answered ${r.status}`);
    return (await r.json()).data;
  }
  const visit = path => { if (location.pathname !== path) { history.pushState({}, "", path); dispatchEvent(new PopStateEvent("popstate", { state: {} })); } };
  const see = async (name, path) => { if (!asked.has(name)) { visit(path); if (!await e.until(() => asked.has(name), 9000)) throw new Error(`no ${name}`); } };
  const id = uri => String(uri ?? "").split(":").pop(), big = s => [...s ?? []].sort((a, b) => (b.width ?? 0) - (a.width ?? 0))[0]?.url ?? "";
  const names = a => (a?.items ?? []).map(x => x.profile?.name).filter(Boolean).join(", ");
  const song = t => {
    if (!t?.name || !String(t.uri).startsWith("spotify:track:")) return null;
    const al = t.albumOfTrack ?? {};
    return { id: id(t.uri), title: t.name, artist: names(t.artists) || names(t.firstArtist), album: al.name ?? "", secs: (t.trackDuration ?? t.duration)?.totalMilliseconds / 1000 || 0, explicit: t.contentRating?.label === "EXPLICIT", art: big(al.coverArt?.sources), track: t.trackNumber ?? 0, disc: t.discNumber ?? 0, year: String(al.date?.year ?? ""), genre: "" };
  };
  async function rest(first, get, size) {
    const out = [...first.items]; const more = []; for (let o = out.length; o < Math.min(first.totalCount ?? 0, 10000) && out.length; o += size) more.push(o);
    for (const p of await e.each(more, get)) out.push(...p.items); return out;
  }
  async function list(uri) {
    await see("fetchPlaylist", `/playlist/${id(uri)}`);
    const get = async o => (await ask("fetchPlaylist", { uri, offset: o, limit: 100 })).playlistV2, p = await get(0);
    return { id: id(uri), name: p.name, songs: (await rest(p.content, async o => (await get(o)).content, 100)).map(i => song(i.itemV2?.data)).filter(Boolean) };
  }
  let ended = false, wrong = "", turn = 0, playing = "", length = 0, last = 0, begun = false;
  const secs = t => (t ?? "").replace("-", "").split(":").reduce((s, x) => s * 60 + +x, 0);
  const text = n => document.querySelector(`[data-testid=${n}]`)?.textContent, button = () => document.querySelector("[data-testid=control-button-playpause]");
  const going = () => !!e.sound() && !e.sound().paused, press = on => { if (going() !== on) button()?.click(); };
  const current = () => id(decodeURIComponent(document.querySelector("[data-testid=now-playing-widget] a[href*='spotify%3Atrack%3A'], [data-testid=now-playing-widget] a[href*='uri=spotify:track:']")?.href ?? "").split("track:").pop().split("&")[0]);
  Object.assign(e, {
    list, asked: () => [...asked.keys()],
    state: () => ({ ready: !!button(), signed: !!document.querySelector("[data-testid=user-widget-link]") }),
    async account() {
      await e.until(() => asked.has("accountAttributes") || asked.has("profileAttributes"), 5000);
      let name = "", premium = null;
      try { name = (await ask("profileAttributes", {})).me?.profile?.name ?? ""; } catch { /* only a name */ }
      try { const a = (await ask("accountAttributes", {})).me?.account; premium = /premium/i.test(a?.product ?? ""); } catch { /* look at the page instead */ }
      return { name, stream: premium ?? !document.querySelector("[data-testid=upgrade-button]") };
    },
    async library() {
      if (!await e.until(() => asked.has("libraryV3"), 12000)) throw new Error("no libraryV3");
      const get = async o => (await ask("libraryV3", { filters: [], order: null, textFilter: "", flatten: true, expandedFolders: [], offset: o, limit: 50 })).me.libraryV3;
      const mine = (await rest(await get(0), get, 50)).map(i => i.item?.data).filter(Boolean);
      const lists = mine.filter(d => d.__typename === "Playlist"), often = mine.filter(d => d.__typename === "Artist").map(d => d.profile?.name).filter(Boolean);
      let songs = [], missed = 0;
      try {
        await see("fetchLibraryTracks", "/collection/tracks");
        const some = async o => (await ask("fetchLibraryTracks", { offset: o, limit: 50 })).me.library.tracks;
        songs = (await rest(await some(0), some, 50)).map(i => song({ uri: i.track?._uri, ...i.track?.data })).filter(Boolean);
      } catch { missed++; }
      const full = await e.each(lists, async p => { try { return await list(p.uri); } catch { missed++; return null; } });
      return { songs, lists: full.filter(Boolean), often, missed };
    },
    async search(q) {
      if (!asked.has("searchTracks")) { visit(`/search/${encodeURIComponent(q)}/tracks`); await e.until(() => asked.has("searchTracks"), 9000); }
      const r = await ask("searchTracks", { searchTerm: q, offset: 0, limit: 20 });
      return (r.searchV2?.tracksV2?.items ?? []).map(i => song(i.item?.data)).filter(Boolean);
    },
    async play(track, at) {
      const me = ++turn; ended = false; wrong = ""; playing = track; length = 0; last = 0; begun = false;
      visit(`/track/${track}`);
      const go = await e.until(() => location.pathname === `/track/${track}` && document.querySelector("[data-testid=track-page] [data-testid=play-button], [data-testid=action-bar-row] [data-testid=play-button]"), 9000);
      if (me !== turn) return;
      if (!go) { wrong = "no play button"; return; }
      go.click();
      if (!await e.until(() => current() === track && going() || me !== turn && playing !== track, 9000)) { if (me === turn) wrong = "did not start"; return; }
      if (me === turn) { begun = true; if (at > 1) e.seek(at); }
      else if (playing === track) press(false);      // paused while it was starting
    },
    /// The page may be a new one that has not heard of the song.
    resume: (track, at) => begun && playing === track ? press(true) : void e.play(track, at),
    pause: () => { if (!begun) turn++; press(false); },
    seek(at) {
      const s = document.querySelector("[data-testid=playback-progressbar] input[type=range]"); if (!s) return;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(s, String(Math.round(at * 1000 / (+s.step || 1)) * (+s.step || 1)));
      for (const n of ["input", "change"]) s.dispatchEvent(new Event(n, { bubbles: true })); last = at;
    },
    now() {
      const on = current(), at = secs(text("playback-position"));
      if (on === playing) { length = secs(text("playback-duration")) || length; if (length && last > length - 4 && at < 2 || length && at >= length) ended = true; last = at; }
      // Left alone, Spotify carries on with something of its own.
      else if (last > 0 && playing) { ended = true; press(false); }
      return { at, length, playing: on === playing && going(), ended, wrong, preview: false };
    },
  });
})();
