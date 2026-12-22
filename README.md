<div align="center">
  <img src="icons/icon.svg" width="128" alt="Encore logo: a letter e that is also a replay loop around a play button">
  <h1>Encore</h1>
  <p>A music player in the style of Apple Music that can also find and download songs,<br>
  through <a href="https://nicotine-plus.org">Nicotine+</a> and the Soulseek network. For Linux.</p>
</div>

![Album library with the player bar at the bottom](docs/albums.webp)

- **Search once.** Type any song, typos included. Encore shows what you own first, then real
  songs and albums, each listed once.
- **Get it with one click.** Encore looks at every copy people are sharing, skips remixes,
  slowed versions and fakes, and takes the best one that can arrive soon. If someone refuses
  or stalls, it moves on to the next person. Double-click to play as soon as it lands.
- **Whole albums**, from one person's folder where possible.
- **Shared-file search** for leaks and rarities: thousands of files folded into one line per song.
- **Twelve themes**, under Theme in the sidebar.

## Screenshots

| Search | Album downloads |
|---|---|
| ![Search results showing songs and albums](docs/search.webp) | ![Downloads page with progress for each song](docs/downloads.webp) |

![Home page](docs/home.webp)

**Themes**

![Six of the twelve themes: Ocean, Paper, Neon, Rosé, Forest and Midnight](docs/themes.webp)

## Requirements

Linux, with Nicotine+ installed (Flatpak or regular package) and signed in once. Encore adds a small
plugin to Nicotine+ and uses its existing login. If Nicotine+ is closed, Encore opens it
in the background when needed. If it was already open the first time, quit it once with Ctrl+Q.

Windows and macOS are not supported yet.

Song names, artwork and lengths come from Deezer's public catalogue, which receives the words you search for.
Only download and share what you have the right to.

## Using it

- **Build**: `cargo build --release`, then `./install.sh target/release/encore`. On Fedora this needs
  `rust cargo gcc cmake webkit2gtk4.1-devel alsa-lib-devel dbus-devel openssl-devel`.
  `./build-on-rig.sh` does the same on another computer over SSH, in a throwaway container.
- **Another folder**: `encore /path/to/music`, or `{"folder": "/path"}` in `~/.config/encore/config.json`.
- **Your data**: playlists and favourites in `~/.local/share/encore/mine.json`; the queue and play counts in `session.json` beside it. `~/.cache/encore` can be deleted at any time.
- **Music files are only ever read**, never changed.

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
`nicotine-plugin/` is the part that lives inside Nicotine+.

Tests: `cargo test`. Set `ENCORE_TEST_LIBRARY=/path/to/music` to also compare every
song in that folder with ffmpeg's decoding.
