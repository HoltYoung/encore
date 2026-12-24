<div align="center">
  <img src="icons/icon.svg" width="128" alt="Encore logo: a letter e that is also a replay loop around a play button">
  <h1>Encore</h1>
  <p>A music player in the style of Apple Music. It plays your files and your Apple Music or Spotify library,<br>
  and finds and downloads anything else through <a href="https://nicotine-plus.org">Nicotine+</a> and the Soulseek network. For Linux.</p>
</div>

![A linked Apple Music playlist, with playlists from Apple Music and Spotify in the sidebar](docs/linked.webp)

- **Your Apple Music and Spotify in one place.** Sign in once. Your playlists and saved songs show up beside your files,
  stay up to date and feed the recommendations. [More below](#link-apple-music-or-spotify).
- **Search once.** Type any song, typos included. Encore shows what you own first, then real
  songs and albums, each listed once, usually with originals above remixes and covers.
- **Get it with one click.** Encore looks at every copy people are sharing, skips remixes,
  slowed versions and fakes, and takes the best one that can arrive soon. If someone refuses
  or stalls, it moves on to the next person. Double-click to play as soon as it lands.
- **YouTube and SoundCloud as a backup.** Nobody on Soulseek has it? Encore looks for the artist's own upload there, checks
  artist, title and length, and labels it properly. Needs [yt-dlp](https://github.com/yt-dlp/yt-dlp) (`sudo dnf install yt-dlp`); uses no account.
- **Playlists without an account.** Paste a public link or pick an exported file (CSV, Music library XML, Spotify's
  account data). Songs you have are added at once, the rest arrive in the background, in the right order.
- **Whole albums**, from one person's folder where possible.
- **Shared-file search** for leaks and rarities: thousands of files folded into one line per song.
- **Twelve themes**, under Settings.

![An imported playlist filling up, with synced lyrics](docs/import.webp)

**Synced lyrics** come from the file, or from [lrclib.net](https://lrclib.net) if it has none.

## Link Apple Music or Spotify

Open **Settings**, click **Link** and sign in on the service's own page. Leave that window open; it closes by itself when you're in.

- **Full songs** play inside Encore with Apple Music or Spotify Premium. On a free plan your playlists still show up,
  and Encore gets the songs from Soulseek, YouTube or SoundCloud.
- **Your own files come first**, and songs the service doesn't have are found elsewhere. Any linked playlist can be downloaded.
- **Suggestions learn from it**: the artists you save and play there count from day one.
- **Another computer** can take over the sign-in: close Encore on the new one and run `./copy-link.py HOST` there, where `HOST` is
  the one you are signed in on, reached with ssh. Tried with Apple Music only.
- **Signed out by the service?** Playback stops, your queue stays, and Settings shows **Sign In**.
- **Unlink** signs Encore out and takes the playlists away. Files you downloaded stay.

You need Google Chrome, Brave, Edge or Vivaldi. Encore runs a separate, hidden one that holds the sign-in and plays the services'
own web players; your password never reaches Encore. It opens when you're about to play a linked song and closes after five idle
minutes, so the first linked song after a break can take a few seconds to start. This is unofficial, may be against their terms, and can stop working when they
change something. Apple Music has been used with a real account; Spotify has not been tried signed in yet, so expect rough edges there.

## Discover

![Discover page with a weekly mix and picked songs](docs/discover.webp)

- **Picks that fit you**, each with its reason. Encore looks at what you play, replay, favourite and skip,
  and at which artists several of your favourites have in common. A few long shots keep it interesting.
- **No waiting.** Suggested songs are fetched before you press play, slowly and behind your own downloads.
  Covers and lists show which are ready and how far along the rest are; Downloads shows every one of them.
- **It cleans up after itself.** Fetched songs live in a temporary space (2 GB unless you change it). Skipped ones
  go after a few hours, played ones after three days, unplayed ones after two weeks. Favourite a song,
  add it to a playlist or play it three times and it moves to your library for good.
- **Played Before** remembers every suggested song you heard. One click gets a deleted one back,
  from the same person if they are online.
- **Endless Play** carries on when your queue runs out, matching artists and sound. Skip something and it changes course.
- **Your Weekly Mix**: 30 new songs every Monday. **New Releases** from artists you play.
- **Describe a mood**, like "late night drive but aggressive". Encore combines songs people put on playlists by that
  name with songs from your taste that *sound* right: it measures tempo, energy and brightness itself. If you have
  [Claude Code](https://claude.com/claude-code), you can let Claude read your description instead (off by default; only the words you type are sent).

![A mix made from the words "Late night drive", with Endless Play in the queue](docs/mood.webp)

Encore keeps your listening history on your computer. Songs streamed from a linked account count there as usual.

## Screenshots

![Album library, mixing files and linked songs](docs/albums.webp)

| Search | Downloads |
|---|---|
| ![Search results showing songs and albums](docs/search.webp) | ![Downloads page with progress for each song](docs/downloads.webp) |

![Home page](docs/home.webp)

**Themes**

![Six of the twelve themes: Ocean, Paper, Neon, Rosé, Forest and Midnight](docs/themes.webp)

## Install

```sh
git clone https://github.com/HoltYoung/encore && cd encore
curl -LO https://github.com/HoltYoung/encore/releases/latest/download/encore-linux-x86_64
./install.sh encore-linux-x86_64
```

For 64-bit Intel and AMD computers with glibc 2.39 or newer (Fedora 40, Ubuntu 24.04 and later) and WebKitGTK 4.1
(`webkit2gtk4.1` on Fedora, `libwebkit2gtk-4.1-0` on Ubuntu). Only tried on Fedora 45 so far.

### ARM computers, such as Apple Silicon Macs running Linux

Supported; tried on a MacBook Air M2 with Fedora Asahi Remix 45. There is no ready-made download yet, so build it on the computer itself:

```sh
sudo dnf install rust cargo gcc cmake webkit2gtk4.1-devel alsa-lib-devel dbus-devel openssl-devel
git clone https://github.com/HoltYoung/encore && cd encore
cargo build --release
./install.sh target/release/encore
```

With 8 GB of memory, `cargo build --release -j 4` leaves room for other apps. The library, playback, the interface and a linked
Apple Music account have been tried there. Downloading through Nicotine+ uses the same code as on Intel but has not been tried on ARM yet.

## Move your library to another computer

Close Encore on the new computer, set up Nicotine+ there, and copy these from the old one. It works between Intel and ARM.

- Your songs: the `downloads` and `encore-stash` folders in Nicotine+'s data folder
  (`~/.var/app/org.nicotine_plus.Nicotine/data/nicotine` for the Flatpak, `~/.local/share/nicotine` otherwise).
- Playlists, history and play counts: the `.json` files in `~/.local/share/encore`.

Leave out `linked/`: that sign-in only opens on the computer it was made on. Link the account again under Settings, or take the
sign-in over with [`copy-link.py`](#link-apple-music-or-spotify).
Soulseek allows one connection per account, so give each computer its own Soulseek name if both will be open at once.

## Requirements

Linux, with Nicotine+ installed (Flatpak or regular package) and signed in once. Encore adds a small
plugin to Nicotine+ and uses its existing login. If Nicotine+ is closed, Encore opens it
in the background when needed. If it was already open the first time, press **Restart Nicotine+** in Encore once.

Encore itself settles at about 80 MB of memory. While linked songs play, the hidden browser takes about 700 MB more.

Windows and macOS are not supported yet.

Song names, artwork, previews and lengths come from Deezer's public catalogue, which receives the words you search for
and the names of artists and songs Encore looks up for suggestions.
Lyrics are looked up on lrclib.net while
you have them open, by song and artist name; Settings turns that off. Songs Soulseek doesn't have are looked up on YouTube and SoundCloud;
mind their terms and your local law. Fetching ahead pauses on metered connections and when the disk is nearly full.
Only download and share what you have the right to.

## Using it

- **Build**: `cargo build --release`, then `./install.sh target/release/encore`. On Fedora this needs
  `rust cargo gcc cmake webkit2gtk4.1-devel alsa-lib-devel dbus-devel openssl-devel`.
  `./build-on-rig.sh` does the same on another computer over SSH, in a throwaway container. Both need the same kind of processor.
- **Another folder**: `encore /path/to/music`, or `{"folder": "/path"}` in `~/.config/encore/config.json`.
- **Your data**: playlists and favourites in `~/.local/share/encore/mine.json`; the queue and play counts in `session.json`, suggestions and listening history in `dj.json`, and linked accounts in `linked.json` and `linked/` (this holds your sign-in, so don't share it) beside it. `~/.cache/encore` can be deleted at any time.
- **Your music files are only ever read**, never changed or deleted. Only songs Encore fetched by itself get their labels tidied and are cleaned up; they wait in `encore-stash` in Nicotine+'s data folder.

| Keys | |
|---|---|
| Space | Play / pause |
| ← → | Back / forward 10 seconds |
| Ctrl+← → | Previous / next song |
| Ctrl+↑ ↓ | Volume |
| Ctrl+F | Search |
| Esc | Close Now Playing, search or menu |

`src/player.rs` is the playback engine, `decode.rs` reads audio files (Symphonia, with
ffmpeg for formats it lacks), `library.rs` scans and watches the folder, `mpris.rs`
handles media keys, and `ui/` is the interface. `catalog.rs` looks songs up, `matching.rs` decides which shared
file is the right song and the best copy, `soulseek.rs` runs searches and downloads, and
`nicotine-plugin/` is the part that lives inside Nicotine+. `taste.rs` decides what you might like, `sound.rs` measures how
songs sound, `web.rs` looks beyond Soulseek, `import.rs` reads playlists, `words.rs` finds lyrics, `linked.rs` and `browser.rs` handle linked accounts through the scripts in `pages/`, and `dj.rs` fetches ahead, keeps the queue going and cleans up.

Tests: `cargo test`. Set `ENCORE_TEST_LIBRARY=/path/to/music` to also compare every
song in that folder with ffmpeg's decoding.
