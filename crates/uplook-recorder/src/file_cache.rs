//! What a file held when it was last read, for screens that ask on every frame.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// When the file was written, and how long it is. None if there is no file.
type Stamp = Option<(SystemTime, u64)>;

/// Reads a file again only once it has changed.
pub struct FileCache<T> {
    held: Option<(PathBuf, Stamp, T)>,
}

impl<T> Default for FileCache<T> {
    fn default() -> Self {
        Self { held: None }
    }
}

impl<T: Clone> FileCache<T> {
    pub fn get(&mut self, file: &Path, read: impl FnOnce() -> T) -> T {
        // Taken first, so that a change made while reading is noticed next time.
        let stamp = fs::metadata(file)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        match &self.held {
            Some((path, at, held)) if path == file && *at == stamp => held.clone(),
            _ => {
                let fresh = read();
                self.held = Some((file.to_owned(), stamp, fresh.clone()));
                fresh
            }
        }
    }
}
