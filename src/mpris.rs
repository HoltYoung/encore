//! Media keys, the GNOME media widget and the lock screen, over MPRIS.

use std::path::PathBuf;

use mpris_server::{LoopStatus, Metadata, PlaybackStatus, Player as Mpris, Time, TrackId};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::player::{Cmd, Event, Snapshot};
use crate::queue::Repeat;

/// What the desktop shows about a song.
pub struct Card {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art: Option<PathBuf>,
}

pub enum Update {
    Player(Event),
}

fn time(secs: f64) -> Time {
    Time::from_micros((secs * 1e6) as i64)
}

pub fn start(
    send: impl Fn(Cmd) + Clone + 'static + Send,
    raise: impl Fn() + 'static + Send,
    card: impl Fn(&str) -> Option<Card> + 'static + Send,
) -> UnboundedSender<Update> {
    let (tx, rx) = unbounded_channel();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        let local = tokio::task::LocalSet::new();
        if let Err(e) = local.block_on(&rt, serve(rx, send, raise, card)) {
            eprintln!("media keys unavailable: {e}");
        }
    });
    tx
}

async fn serve(
    mut rx: UnboundedReceiver<Update>,
    send: impl Fn(Cmd) + Clone + 'static,
    raise: impl Fn() + 'static,
    card: impl Fn(&str) -> Option<Card>,
) -> mpris_server::zbus::Result<()> {
    let p = Mpris::builder("encore")
        .identity("Encore")
        .desktop_entry("encore")
        .can_raise(true)
        .can_play(true)
        .can_pause(true)
        .can_go_next(true)
        .can_go_previous(true)
        .can_seek(true)
        .build()
        .await?;
    p.connect_raise(move |_| raise());
    macro_rules! on {
        ($method:ident, |$($arg:ident),*| $cmd:expr) => {{
            let send = send.clone();
            p.$method(move |_ $(, $arg)*| send($cmd));
        }};
    }
    on!(connect_play_pause, | | Cmd::Toggle);
    on!(connect_play, | | Cmd::Resume);
    on!(connect_pause, | | Cmd::Pause);
    on!(connect_stop, | | Cmd::Pause);
    on!(connect_next, | | Cmd::Next);
    on!(connect_previous, | | Cmd::Prev);
    on!(connect_seek, |by| Cmd::SeekBy { by: by.as_micros() as f64 / 1e6 });
    on!(connect_set_position, |_id, to| Cmd::Seek { to: to.as_micros() as f64 / 1e6 });
    on!(connect_set_volume, |v| Cmd::Volume { to: v as f32 });
    on!(connect_set_shuffle, |on| Cmd::Shuffle { on });
    on!(connect_set_loop_status, |s| Cmd::Repeat {
        mode: match s {
            LoopStatus::None => Repeat::Off,
            LoopStatus::Track => Repeat::One,
            LoopStatus::Playlist => Repeat::All,
        }
    });
    tokio::task::spawn_local(p.run());

    let mut shown: Option<u64> = None;
    while let Some(Update::Player(event)) = rx.recv().await {
        match event {
            Event::Tick(at) => p.set_position(time(at)),
            Event::Seeked(at) => {
                p.set_position(time(at));
                p.seeked(time(at)).await?;
            }
            Event::Changed(s) => {
                show(&p, &s, &mut shown, &card).await?;
            }
            Event::Problem(_) | Event::Heard { .. } => {}
        }
    }
    Ok(())
}

async fn show(
    p: &Mpris,
    s: &Snapshot,
    shown: &mut Option<u64>,
    card: &impl Fn(&str) -> Option<Card>,
) -> mpris_server::zbus::Result<()> {
    p.set_position(time(s.position));
    if s.uid != *shown {
        *shown = s.uid;
        let mut m = Metadata::new();
        if let (Some(uid), Some(c)) = (s.uid, s.id.as_deref().and_then(card)) {
            m.set_trackid(TrackId::try_from(format!("/encore/track/{uid}")).ok());
            m.set_title(Some(c.title));
            m.set_artist(Some([c.artist]));
            m.set_album(Some(c.album));
            m.set_length(Some(time(s.duration)));
            m.set_art_url(c.art.map(|a| format!("file://{}", a.display())));
        }
        p.set_metadata(m).await?;
    }
    p.set_playback_status(match (s.playing, s.uid) {
        (true, _) => PlaybackStatus::Playing,
        (false, Some(_)) => PlaybackStatus::Paused,
        _ => PlaybackStatus::Stopped,
    })
    .await?;
    p.set_shuffle(s.shuffle).await?;
    p.set_volume(s.volume as f64).await?;
    p.set_loop_status(match s.repeat {
        Repeat::Off => LoopStatus::None,
        Repeat::One => LoopStatus::Track,
        Repeat::All => LoopStatus::Playlist,
    })
    .await
}
