(() => {
  if (window.top !== window || !window.encore || encore.state) return;
  const e = window.encore, kit = () => window.MusicKit?.getInstance?.();
  const call = async (path, q = {}) => (await kit().api.music(path, q)).data;
  const song = d => {
    const a = d.attributes ?? {}, id = a.playParams?.catalogId ?? (a.playParams ? d.id : "");
    if (!id || !a.name) return null;
    return { id, title: a.name, artist: a.artistName ?? "", album: a.albumName ?? "", secs: (a.durationInMillis ?? 0) / 1000, explicit: a.contentRating === "explicit",
      art: (a.artwork?.url ?? "").replace("{w}x{h}", "600x600").replace("{w}", 600).replace("{h}", 600).replace("{f}", "jpg").replace("{c}", ""),
      track: a.trackNumber ?? 0, disc: a.discNumber ?? 0, year: (a.releaseDate ?? "").slice(0, 4), genre: (a.genreNames ?? []).find(g => g !== "Music") ?? "" };
  };
  /// Every page of a list. An empty playlist answers 404.
  async function all(path, q = {}, most = 20000) {
    let first; try { first = await call(path, { limit: 100, ...q }); } catch (x) { if (/404|not.?found/i.test(String(x?.message ?? x) + x?.status)) return []; throw x; }
    const out = first.data ?? [], total = Math.min(first.meta?.total ?? 0, most);
    if (total > out.length && out.length) {
      const step = out.length, more = []; for (let o = step; o < total; o += step) more.push(o);
      for (const p of await e.each(more, o => call(path, { limit: 100, ...q, offset: o }))) out.push(...p.data ?? []);
    } else { let next = first.next; while (next && out.length < most) { const p = await call(next, { limit: 100, ...q }); out.push(...p.data ?? []); next = p.next; } }
    return out;
  }
  let ended = false, wrong = "", turn = 0, on = "", line = Promise.resolve();
  Object.assign(e, {
    state: () => ({ ready: !!kit(), signed: !!kit()?.isAuthorized }),
    account: async () => ({ name: "", stream: !!(await call("/v1/me/account", { meta: "subscription" }))?.meta?.subscription?.active }),
    async library() {
      const songs = (await all("/v1/me/library/songs", { sort: "-dateAdded" })).map(song).filter(Boolean);
      const lists = (await all("/v1/me/library/playlists")).filter(p => p.attributes?.name);
      const full = await e.each(lists, async p => { try { return { id: p.id, name: p.attributes.name, songs: (await all(`/v1/me/library/playlists/${p.id}/tracks`)).map(song).filter(Boolean) }; } catch { return null; } });
      const extra = async path => { try { return await all(path, { limit: 10 }, 50); } catch { return []; } };
      const often = (await extra("/v1/me/history/heavy-rotation")).map(d => d.attributes?.artistName).filter(Boolean);
      const recent = (await extra("/v1/me/recent/played/tracks")).map(d => d.attributes?.artistName).filter(Boolean);
      return { songs, lists: full.filter(Boolean), often: [...often, ...recent], missed: full.filter(x => !x).length };
    },
    search: async text => ((await call(`/v1/catalog/${kit().storefrontId}/search`, { term: text, types: "songs", limit: 15 })).results?.songs?.data ?? []).map(song).filter(Boolean),
    play(id, at) {
      const k = kit(), me = ++turn; ended = false; wrong = ""; on = "";
      if (!e.wired) { e.wired = true; k.autoplayEnabled = false; k.addEventListener("playbackStateDidChange", x => { if (on && [5, 10].includes(x.state)) ended = true; }); k.addEventListener("mediaPlaybackError", x => { wrong = String(x?.errorCode ?? x?.name ?? "error"); }); }
      // One at a time: MusicKit gives up on both if a second song is asked for too soon.
      return line = line.then(async () => {
        if (me !== turn) return;
        try {
          if (k.isPlaying) await k.pause();
          await k.setQueue({ song: id, startPlaying: false }); if (me !== turn) return;
          // Right after another song, play() can say yes and do nothing.
          for (let n = 0; n < 5; n++) { await k.play(); if (me !== turn || await e.until(() => me !== turn || k.isPlaying && k.nowPlayingItem, 600)) break; }
          if (me !== turn) return void await k.pause();
          ended = false; on = id;
          if (at > 1) await k.seekToTime(at);
          if (e.level != null) k.volume = e.level;
        } catch (x) { if (me === turn) wrong = String(x?.errorCode ?? x?.name ?? x); }
      });
    },
    /// The page may be a new one that has not heard of the song.
    resume: (id, at) => on === id ? kit().play() : void e.play(id, at),
    pause: () => { if (!on) turn++; return kit().pause(); }, seek: at => kit().seekToTime(at),
    now: () => { const k = kit(), m = e.sound(); return { at: m ? m.currentTime : k.currentPlaybackTime, length: k.currentPlaybackDuration, playing: !!on && !!k.isPlaying && !!m && !m.paused, ended, wrong, preview: !!k.previewOnly || k.nowPlayingItem?.playbackType === 1 }; },
  });
  const louder = e.volume; e.volume = v => { louder(v); if (kit()) kit().volume = v; };
})();
