//! Files from archives that other apps have open. When one of them changes, it can go back in.
use std::{
    cell::RefCell,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use slint::ComponentHandle;

use crate::{
    archives::{edit::Change, tree::Held, unpack::Switches},
    FileDesk, WorkspaceWindow,
};

use super::{
    archive::{self, Here},
    queue::Request,
    Browser,
};

const LOOK_EVERY: Duration = Duration::from_millis(1500);
const MOST: usize = 64;

type Stamp = Option<(u64, SystemTime)>;

pub(super) struct Handed {
    here: Here,
    item: PathBuf,
    held: Arc<Held>,
    /// The file as it is in the archive, or as the user last answered about it.
    known: Stamp,
    /// The file at the last look. It is finished once two looks see the same.
    last: Stamp,
}

static HANDED: Mutex<Vec<Handed>> = Mutex::new(Vec::new());

thread_local! {
    static LOOK: RefCell<slint::Timer> = RefCell::default();
}

fn stamp(path: &Path) -> Stamp {
    let data = path.metadata().ok()?;
    Some((data.len(), data.modified().ok()?))
}

fn seconds(stamp: Stamp) -> Option<(u64, u64)> {
    stamp.and_then(|(size, time)| Some((size, time.duration_since(UNIX_EPOCH).ok()?.as_secs())))
}

/// Unpacks a file and opens it. A copy that is still up to date is used again, so edits stay together.
pub(super) fn take(here: &Here, item: &Path) -> io::Result<Handed> {
    let switches = Switches::default();
    let (spot, node) = archive::visit(&here.path, item, &switches)?;
    let inside = &spot.opened.nodes[node];
    let known = {
        let all = HANDED.lock().unwrap();
        all.iter().find(|old| old.item == item && old.held.path.is_file()).and_then(|old| {
            let edited = stamp(&old.held.path) != old.known;
            // ZIP files keep times in steps of two seconds.
            let same = seconds(old.known).is_some_and(|(size, time)| inside.size == Some(size) && inside.modified.is_some_and(|other| other.abs_diff(time) <= 2));
            (edited || same).then(|| (old.held.clone(), old.known))
        })
    };
    let (held, known) = match known {
        Some(known) => known,
        None => {
            let (spot, node, held) = archive::fetch(&here.path, item, &switches, u64::MAX)?;
            // From now on another app may write to this copy.
            spot.opened.give(node);
            if !here.editable() {
                let mut access = held.path.metadata()?.permissions();
                access.set_readonly(true);
                std::fs::set_permissions(&held.path, access)?;
            }
            let known = stamp(&held.path);
            (held, known)
        }
    };
    open(&held.path)?;
    Ok(Handed { here: here.clone(), item: item.to_owned(), held, known, last: known })
}

#[cfg(not(test))]
fn open(path: &Path) -> io::Result<()> {
    #[cfg(feature = "desktop-acceptance")]
    crate::desktop_acceptance::record_open(path);
    super::open_from_worker(path).map_err(|error| match error {
        crate::OpenError::Missing => io::ErrorKind::NotFound.into(),
        crate::OpenError::Other(message) => io::Error::other(message),
    })
}

/// Tests look at the copy instead of starting an app.
#[cfg(test)]
pub(super) static OPENED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[cfg(test)]
fn open(path: &Path) -> io::Result<()> {
    OPENED.lock().unwrap().push(path.to_owned());
    Ok(())
}

/// Removes the copies. One with changes that were never saved into the archive stays in the temporary folder.
pub(super) fn close() {
    for old in HANDED.lock().unwrap().drain(..) {
        if stamp(&old.held.path) != old.known {
            std::mem::forget(old.held);
        }
    }
}

impl Browser {
    pub(super) fn watch_handed(&self, ui: &WorkspaceWindow, handed: Handed) {
        {
            let mut all = HANDED.lock().unwrap();
            all.retain(|old| !Arc::ptr_eq(&old.held, &handed.held));
            all.push(handed);
            if all.len() > MOST {
                if let Some(at) = all.iter().position(|old| stamp(&old.held.path) == old.known) {
                    all.remove(at);
                }
            }
        }
        let (weak, this) = (ui.as_weak(), self.clone());
        LOOK.with_borrow(|timer| {
            timer.start(slint::TimerMode::Repeated, LOOK_EVERY, move || {
                if let Some(ui) = weak.upgrade() {
                    this.look_for_edits(&ui);
                }
            });
        });
    }

    fn look_for_edits(&self, ui: &WorkspaceWindow) {
        if !ui.global::<FileDesk>().get_question().is_empty() || ui.get_renaming() {
            return;
        }
        let found = HANDED.lock().unwrap().iter_mut().find_map(|handed| {
            let now = stamp(&handed.held.path);
            let ready = now.is_some() && now != handed.known && now == handed.last;
            handed.last = now;
            if !ready || !handed.here.editable() {
                return None;
            }
            handed.known = now;
            Some((handed.here.clone(), handed.item.clone(), handed.held.clone()))
        });
        let Some((here, item, held)) = found else { return };
        let text = format!("{} was changed. Save it back into {}?", super::folder_name(&item), here.title());
        self.offer(ui, &text, "Save", move |this, ui| {
            let name = here.name(&item);
            let inside = name.rsplit_once('/').map(|(folder, _)| folder.to_owned()).unwrap_or_default();
            let change = Change::Add { paths: vec![held.path.clone()], inside, replace: true };
            this.enqueue(ui, Request { keep: Some(held), ..here.change(change) });
        });
    }
}
