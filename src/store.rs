//! Small JSON files on disk.

use serde::{Serialize, de::DeserializeOwned};
use std::path::Path;

/// Read a file, or start fresh. A file that no longer parses is kept aside.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    let Ok(text) = std::fs::read(path) else { return T::default() };
    serde_json::from_slice(&text).unwrap_or_else(|e| {
        eprintln!("{}: {e}", path.display());
        let _ = std::fs::rename(path, path.with_extension("broken"));
        T::default()
    })
}

/// Write to a temporary file and swap it in, so a crash cannot truncate it.
pub fn save<T: Serialize>(path: &Path, value: &T) {
    let tmp = path.with_extension("tmp");
    let done = serde_json::to_vec(value)
        .map_err(std::io::Error::other)
        .and_then(|b| std::fs::write(&tmp, b))
        .and_then(|_| std::fs::rename(&tmp, path));
    if let Err(e) = done {
        eprintln!("saving {}: {e}", path.display());
    }
}
