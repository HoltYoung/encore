// Runs inside the hidden browser, before the service's own page. Sign-in details
// stay in here: Encore only ever gets songs, names and the playing position.
(() => {
  if (window.top !== window || window.encore || !["music.apple.com", "open.spotify.com"].includes(location.host)) return;
  const heard = new Set(), start = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function () { heard.add(this); if (e.level != null) this.volume = e.level; return start.apply(this, arguments); };
  const e = window.encore = {
    level: null, heard,
    sound() { return [...heard].find(m => !m.paused && m.duration > 0) ?? [...heard].reverse().find(m => m.duration > 0); },
    volume(v) { e.level = v; for (const m of heard) m.volume = v; },
    wait: ms => new Promise(r => setTimeout(r, ms)),
    async until(f, ms = 10000) { const end = Date.now() + ms; for (;;) { const v = await f(); if (v) return v; if (Date.now() > end) return null; await e.wait(80); } },
    /// Run `f` over a list, a few at a time.
    async each(all, f, most = 3) { const out = []; let n = 0; await Promise.all(Array.from({ length: most }, async () => { while (n < all.length) { const i = n++; out[i] = await f(all[i]); } })); return out; },
  };
})();
