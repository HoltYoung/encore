//! What plays next. No audio in here, just ordering rules.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Unique per queue entry, since one song may be queued twice.
    pub uid: u64,
    pub id: String,
    /// Added by endless play, not by the listener.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Queue {
    pub items: Vec<Item>,
    pub pos: usize,
    pub shuffle: bool,
    pub repeat: Repeat,
    /// uids in their un-shuffled order, kept while shuffle is on.
    original: Vec<u64>,
    next_uid: u64,
    #[serde(skip)]
    seed: u64,
}

impl Queue {
    fn make(&mut self, ids: Vec<String>) -> Vec<Item> {
        ids.into_iter()
            .map(|id| {
                self.next_uid += 1;
                Item { uid: self.next_uid, id, auto: false }
            })
            .collect()
    }

    fn random(&mut self, below: usize) -> usize {
        if self.seed == 0 {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            self.seed = t.map_or(1, |d| d.as_nanos() as u64) | 1;
        }
        // xorshift64
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed % below.max(1) as u64) as usize
    }

    fn shuffle_from(&mut self, from: usize) {
        for i in (from + 1..self.items.len()).rev() {
            let j = from + self.random(i - from + 1);
            self.items.swap(i, j);
        }
    }

    /// Replace the queue. With shuffle on and no chosen song, start anywhere.
    pub fn play(&mut self, ids: Vec<String>, start: Option<usize>, shuffle: Option<bool>) {
        self.items = self.make(ids);
        self.original = self.items.iter().map(|i| i.uid).collect();
        self.shuffle = shuffle.unwrap_or(self.shuffle);
        self.pos = start.unwrap_or(0).min(self.items.len().saturating_sub(1));
        if self.shuffle && !self.items.is_empty() {
            if start.is_none() {
                self.pos = self.random(self.items.len());
            }
            self.items.swap(0, self.pos);
            self.pos = 0;
            self.shuffle_from(1);
        }
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if on == self.shuffle {
            return;
        }
        self.shuffle = on;
        if on {
            self.original = self.items.iter().map(|i| i.uid).collect();
            self.shuffle_from(self.pos + 1);
        } else {
            let current = self.current().map(|i| i.uid);
            let rank: std::collections::HashMap<u64, usize> =
                self.original.iter().enumerate().map(|(n, u)| (*u, n)).collect();
            self.items.sort_by_key(|i| rank.get(&i.uid).copied().unwrap_or(usize::MAX));
            self.pos = current.and_then(|u| self.index_of(u)).unwrap_or(0);
        }
    }

    pub fn insert_next(&mut self, ids: Vec<String>) {
        let new = self.make(ids);
        let uids: Vec<u64> = new.iter().map(|i| i.uid).collect();
        let current = self.current().map(|i| i.uid);
        let at = if self.items.is_empty() { 0 } else { self.pos + 1 };
        self.items.splice(at..at, new);
        let at = current
            .and_then(|c| self.original.iter().position(|u| *u == c))
            .map_or(self.original.len(), |i| i + 1);
        self.original.splice(at..at, uids);
    }

    /// Add to the end of what the listener queued, ahead of endless play's additions.
    pub fn append(&mut self, ids: Vec<String>) {
        let new = self.make(ids);
        self.original.extend(new.iter().map(|i| i.uid));
        let first = (self.pos + 1).min(self.items.len());
        let at = self.items[first..].iter().position(|i| i.auto).map_or(self.items.len(), |n| first + n);
        self.items.splice(at..at, new);
    }

    /// Songs endless play adds, last of all.
    pub fn append_auto(&mut self, ids: Vec<String>) {
        let mut new = self.make(ids);
        for i in &mut new {
            i.auto = true;
        }
        self.original.extend(new.iter().map(|i| i.uid));
        self.items.extend(new);
    }

    /// Drop what endless play added after the current song.
    pub fn clear_auto(&mut self) {
        let first = (self.pos + 1).min(self.items.len());
        let gone: Vec<u64> = self.items[first..].iter().filter(|i| i.auto).map(|i| i.uid).collect();
        self.items.retain(|i| !gone.contains(&i.uid));
        self.original.retain(|u| !gone.contains(u));
    }

    /// Remove an entry. The one playing now cannot be removed.
    pub fn remove(&mut self, uid: u64) {
        let Some(i) = self.index_of(uid) else { return };
        if i == self.pos {
            return;
        }
        self.items.remove(i);
        self.original.retain(|u| *u != uid);
        if i < self.pos {
            self.pos -= 1;
        }
    }

    /// Move an entry so it sits just before `before` (or last).
    pub fn reorder(&mut self, uid: u64, before: Option<u64>) {
        if before == Some(uid) {
            return;
        }
        let current = self.current().map(|i| i.uid);
        let Some(i) = self.index_of(uid) else { return };
        let item = self.items.remove(i);
        let to = before.and_then(|b| self.index_of(b)).unwrap_or(self.items.len());
        self.items.insert(to, item);
        self.pos = current.and_then(|u| self.index_of(u)).unwrap_or(0);
    }

    /// Drop everything after the current song.
    pub fn clear_upcoming(&mut self) {
        self.items.truncate(self.pos + 1);
        let keep: Vec<u64> = self.items.iter().map(|i| i.uid).collect();
        self.original.retain(|u| keep.contains(u));
    }

    /// Forget songs whose files are gone.
    pub fn retain(&mut self, exists: impl Fn(&str) -> bool) {
        let current = self.current().cloned();
        let gone_before = self.items[..self.pos.min(self.items.len())].iter().filter(|i| !exists(&i.id)).count();
        self.items.retain(|i| exists(&i.id));
        let keep: std::collections::HashSet<u64> = self.items.iter().map(|i| i.uid).collect();
        self.original.retain(|u| keep.contains(u));
        self.pos = current
            .and_then(|c| self.index_of(c.uid))
            .unwrap_or(self.pos - gone_before.min(self.pos))
            .min(self.items.len().saturating_sub(1));
    }

    pub fn index_of(&self, uid: u64) -> Option<usize> {
        self.items.iter().position(|i| i.uid == uid)
    }

    pub fn current(&self) -> Option<&Item> {
        self.items.get(self.pos)
    }

    /// What follows `uid` when it finishes by itself.
    pub fn after(&self, uid: u64) -> Option<&Item> {
        let i = self.index_of(uid)?;
        match self.repeat {
            Repeat::One => self.items.get(i),
            Repeat::All => self.items.get((i + 1) % self.items.len()),
            Repeat::Off => self.items.get(i + 1),
        }
    }

    /// Step for the next/previous buttons, which ignore repeat-one.
    pub fn step(&self, forward: bool) -> Option<usize> {
        let n = self.items.len();
        if n == 0 {
            return None;
        }
        match (forward, self.repeat != Repeat::Off) {
            (true, wrap) if self.pos + 1 >= n => wrap.then_some(0),
            (true, _) => Some(self.pos + 1),
            (false, wrap) if self.pos == 0 => Some(if wrap { n - 1 } else { 0 }),
            (false, _) => Some(self.pos - 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(n: usize) -> Queue {
        let mut q = Queue::default();
        q.play((0..n).map(|i| i.to_string()).collect(), Some(0), Some(false));
        q
    }
    fn ids(q: &Queue) -> String {
        q.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn shuffle_keeps_the_song_and_restores_order() {
        let mut q = q(30);
        q.pos = 12;
        q.set_shuffle(true);
        assert_eq!(q.current().unwrap().id, "12");
        assert_ne!(ids(&q), ids(&self::q(30)));
        q.insert_next(vec!["new".into()]);
        q.set_shuffle(false);
        assert_eq!(q.current().unwrap().id, "12");
        assert_eq!(q.items[13].id, "new");
        assert_eq!(q.items.len(), 31);
    }

    #[test]
    fn shuffled_play_starts_with_the_chosen_song() {
        let mut q = Queue::default();
        q.play((0..20).map(|i| i.to_string()).collect(), Some(7), Some(true));
        assert_eq!((q.pos, q.current().unwrap().id.as_str()), (0, "7"));
        let mut all: Vec<_> = q.items.iter().map(|i| i.id.parse::<u32>().unwrap()).collect();
        all.sort();
        assert_eq!(all, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn repeat_modes() {
        let mut q = q(3);
        let uid = |q: &Queue, i: usize| q.items[i].uid;
        assert_eq!(q.after(uid(&q, 2)), None);
        assert_eq!(q.step(true), Some(1));
        q.repeat = Repeat::All;
        assert_eq!(q.after(uid(&q, 2)).unwrap().id, "0");
        assert_eq!(q.step(false), Some(2));
        q.repeat = Repeat::One;
        assert_eq!(q.after(uid(&q, 1)).unwrap().id, "1");
        assert_eq!(q.step(true), Some(1));
    }

    #[test]
    fn endless_songs_stay_behind_chosen_ones() {
        let mut q = q(2);
        q.append_auto(vec!["a".into(), "b".into()]);
        q.append(vec!["mine".into()]);
        assert_eq!(ids(&q), "0 1 mine a b");
        // Once an added song is playing, new choices still come before the rest.
        q.pos = 3;
        q.append(vec!["more".into()]);
        assert_eq!(ids(&q), "0 1 mine a more b");
        q.clear_auto();
        assert_eq!((ids(&q).as_str(), q.current().unwrap().id.as_str()), ("0 1 mine a more", "a"));
    }

    #[test]
    fn editing_never_changes_the_current_song() {
        let mut q = q(6);
        q.pos = 3;
        let u: Vec<u64> = q.items.iter().map(|i| i.uid).collect();
        q.remove(u[1]);
        q.remove(u[3]);
        assert_eq!((ids(&q).as_str(), q.current().unwrap().id.as_str()), ("0 2 3 4 5", "3"));
        q.reorder(u[5], Some(u[0]));
        assert_eq!((ids(&q).as_str(), q.current().unwrap().id.as_str()), ("5 0 2 3 4", "3"));
        q.reorder(u[0], None);
        assert_eq!((ids(&q).as_str(), q.current().unwrap().id.as_str()), ("5 2 3 4 0", "3"));
        q.retain(|id| id != "2" && id != "3");
        assert_eq!((ids(&q).as_str(), q.current().unwrap().id.as_str()), ("5 4 0", "4"));
        q.clear_upcoming();
        assert_eq!(ids(&q), "5 4");
        q.retain(|_| false);
        assert_eq!((q.pos, q.current()), (0, None));
    }
}
