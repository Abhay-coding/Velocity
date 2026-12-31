//! Saves frequently changed preferences away from the window thread.
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    path::PathBuf,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde::Serialize;

const WAIT: Duration = Duration::from_millis(200);
type Write = Box<dyn FnOnce(&std::path::Path) + Send>;

enum Request {
    Save(PathBuf, Write),
    Finish,
}

struct Writer {
    send: Sender<Request>,
    thread: JoinHandle<()>,
}

impl Writer {
    fn start() -> io::Result<Self> {
        let (send, receive) = mpsc::channel();
        let thread = thread::Builder::new().name("velocity-settings".into()).spawn(move || run(receive))?;
        Ok(Self { send, thread })
    }

    fn finish(self) {
        let _ = self.send.send(Request::Finish);
        if self.thread.join().is_err() {
            tracing::warn!("The settings writer stopped before saving all changes");
        }
    }
}

fn run(receive: Receiver<Request>) {
    let mut pending: HashMap<PathBuf, (Instant, Write)> = HashMap::new();
    loop {
        let next = pending.iter().min_by_key(|(_, (when, _))| *when);
        let request = if let Some((path, (when, _))) = next {
            match receive.recv_timeout(when.saturating_duration_since(Instant::now())) {
                Err(RecvTimeoutError::Timeout) => {
                    let path = path.clone();
                    if let Some((_, write)) = pending.remove(&path) {
                        write(&path);
                    }
                    continue;
                }
                other => other.ok(),
            }
        } else {
            receive.recv().ok()
        };
        match request {
            Some(Request::Save(path, write)) => {
                pending.insert(path, (Instant::now() + WAIT, write));
            }
            Some(Request::Finish) | None => {
                for (path, (_, write)) in pending {
                    write(&path);
                }
                return;
            }
        }
    }
}

thread_local! {
    static WRITER: RefCell<Option<Writer>> = const { RefCell::new(None) };
}

pub(crate) fn save<T: Serialize + Send + 'static>(
    path: PathBuf,
    value: T,
    report: impl FnOnce(Option<String>) + Send + 'static,
) -> io::Result<()> {
    later(path, move |path| {
        let error = crate::folder_setup::save(path, &value).err().map(|error| error.to_string());
        report(error);
    })
}

/// Runs `write` a moment from now, unless a newer one for the same file comes first.
pub(crate) fn later(path: PathBuf, write: impl FnOnce(&std::path::Path) + Send + 'static) -> io::Result<()> {
    WRITER.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Some(Writer::start()?);
        }
        let request = Request::Save(path, Box::new(write));
        slot.as_ref().unwrap().send.send(request).map_err(|_| io::ErrorKind::BrokenPipe.into())
    })
}

/// Drain the worker after the UI has taken its last settings snapshot.
pub(crate) fn flush() {
    if let Some(writer) = WRITER.take() {
        writer.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, fs};

    #[test]
    fn shutdown_flushes_the_newest_value_for_each_file() {
        let root = tempfile::tempdir().unwrap();
        let appearance = root.path().join("appearance.toml");
        let layout = root.path().join("layout.toml");
        for choice in 0..100 {
            save(appearance.clone(), BTreeMap::from([("theme", choice)]), |_| {}).unwrap();
            save(layout.clone(), BTreeMap::from([("width", 400 + choice)]), |_| {}).unwrap();
        }
        flush();
        let read = |path| toml::from_str::<BTreeMap<String, i32>>(&fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(read(appearance)["theme"], 99);
        assert_eq!(read(layout)["width"], 499);
    }

    #[test]
    fn write_failure_is_reported_and_does_not_block_another_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("missing").join("appearance.toml");
        let (send, receive) = mpsc::channel();
        save(path, BTreeMap::from([("theme", 1)]), move |error| { let _ = send.send(error); }).unwrap();
        let layout = root.path().join("layout.toml");
        save(layout.clone(), BTreeMap::from([("width", 450)]), |_| {}).unwrap();
        flush();
        assert!(receive.try_recv().unwrap().is_some());
        assert!(layout.is_file());
    }
}
