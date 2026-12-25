//! Opens files before their turn. A virus scanner makes each one wait, and small ones wait together.
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    thread::JoinHandle,
};

use anyhow::{Context, Result};

use crate::file_jobs;

/// Longer files show only their beginning ahead of time.
const HEAD: u64 = 1 << 20;
const MOST_FILES: usize = 64;
const MOST_BYTES: u64 = 32 << 20;
const THREADS: usize = 8;

pub(super) struct Opened {
    /// Nobody can write to the file while this is open.
    pub file: File,
    pub size: u64,
    pub head: Vec<u8>,
    /// Nothing follows the head.
    pub ended: bool,
}

struct State {
    /// The next file to open, and the one whose turn it is.
    next: usize,
    turn: usize,
    bytes: u64,
    ready: HashMap<usize, Result<Opened>>,
    stop: bool,
}

struct Shared {
    files: Vec<(PathBuf, u64)>,
    most_bytes: u64,
    state: Mutex<State>,
    changed: Condvar,
}

/// Files come out in the order in which they went in.
pub(super) struct Ahead {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

fn weight(size: u64) -> u64 {
    size.min(HEAD)
}

fn open(path: &std::path::Path) -> Result<Opened> {
    let file = file_jobs::source_file(path)?;
    let size = file.metadata()?.len();
    let mut head = Vec::with_capacity(weight(size) as usize + 1);
    (&file).take(HEAD).read_to_end(&mut head)?;
    let ended = (head.len() as u64) < HEAD;
    Ok(Opened { file, size, head, ended })
}

impl Shared {
    fn work(&self) {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.stop || state.next == self.files.len() {
                return;
            }
            let (path, size) = &self.files[state.next];
            // The one that is waited for always gets through.
            let room = state.next == state.turn || (state.next - state.turn < MOST_FILES && state.bytes + weight(*size) <= self.most_bytes);
            if !room {
                state = self.changed.wait(state).unwrap();
                continue;
            }
            let number = state.next;
            state.next += 1;
            state.bytes += weight(*size);
            drop(state);
            let opened = std::panic::catch_unwind(|| open(path)).unwrap_or_else(|_| Err(anyhow::anyhow!("It could not be read")));
            state = self.state.lock().unwrap();
            state.ready.insert(number, opened);
            self.changed.notify_all();
        }
    }
}

impl Ahead {
    pub fn new(files: Vec<(PathBuf, u64)>) -> Self {
        Self::shared(files, 1)
    }

    /// With a part of the usual threads and memory, for `share` of these at the same time.
    pub fn shared(files: Vec<(PathBuf, u64)>, share: usize) -> Self {
        let threads = THREADS.div_ceil(share).max(2).min(files.len());
        let state = State { next: 0, turn: 0, bytes: 0, ready: HashMap::new(), stop: false };
        let shared = Arc::new(Shared { files, most_bytes: MOST_BYTES / share as u64, state: Mutex::new(state), changed: Condvar::new() });
        let threads = (0..threads)
            .map(|_| {
                let shared = shared.clone();
                std::thread::spawn(move || shared.work())
            })
            .collect();
        Self { shared, threads }
    }

    /// Each file can be taken once, one after the other.
    pub fn take(&self, number: usize) -> Result<Opened> {
        let size = self.shared.files.get(number).context("There is no such file")?.1;
        let mut state = self.shared.state.lock().unwrap();
        anyhow::ensure!(number == state.turn, "The files are out of order");
        let opened = loop {
            match state.ready.remove(&number) {
                Some(opened) => break opened,
                None => state = self.shared.changed.wait(state).unwrap(),
            }
        };
        state.turn += 1;
        state.bytes -= weight(size);
        self.shared.changed.notify_all();
        opened
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().stop = true;
        self.shared.changed.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_come_in_order_and_stopping_early_is_fine() {
        let room = tempfile::tempdir().unwrap();
        let content = |number: usize| vec![number as u8; if number % 50 == 7 { (HEAD as usize) + number } else { number }];
        let mut files = Vec::new();
        for number in 0..300 {
            let path = room.path().join(number.to_string());
            if number != 5 {
                std::fs::write(&path, content(number)).unwrap();
            }
            files.push((path, content(number).len() as u64));
        }
        let ahead = Ahead::new(files.clone());
        for number in 0..files.len() {
            let opened = ahead.take(number);
            if number == 5 {
                assert!(opened.is_err());
                continue;
            }
            let mut opened = opened.unwrap();
            assert_eq!(opened.ended, opened.size < HEAD);
            opened.file.read_to_end(&mut opened.head).unwrap();
            assert!(opened.head == content(number), "{number}");
        }
        assert!(ahead.take(files.len()).is_err());
        drop(ahead);
        let ahead = Ahead::new(files);
        ahead.take(0).unwrap();
        assert!(ahead.take(3).is_err());
        drop(ahead);
        drop(Ahead::new(vec![]));
    }
}
