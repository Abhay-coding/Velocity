use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use slint::{ComponentHandle, Image, Model, SharedPixelBuffer, SharedString};
use tokio::{runtime::Handle, sync::Semaphore};

use crate::{
    preview::shell_picture::{self, has_icon},
    WorkspaceWindow,
};

/// Pictures kept for each pane. Scrolling back loads the ones that left again.
const MOST_BYTES: usize = 64 * 1024 * 1024;

const WORKERS: usize = 2;

#[derive(Default)]
struct Held {
    revision: SharedString,
    /// Row, picture bytes and the edge it was made for. No picture is remembered as zero bytes.
    rows: HashMap<usize, (usize, u32)>,
    bytes: usize,
}

impl Held {
    fn record(&mut self, row: usize, bytes: usize, edge: u32) {
        let previous = self.rows.insert(row, (bytes, edge)).map_or(0, |entry| entry.0);
        self.bytes = self.bytes - previous + bytes;
    }

    /// Takes the rows that are furthest from the visible ones until the rest fits.
    fn trim(&mut self, visible: (usize, usize), most: usize) -> Vec<usize> {
        if self.bytes <= most {
            return vec![];
        }
        let away = |row: usize| if row < visible.0 { visible.0 - row } else { (row + 1).saturating_sub(visible.1) };
        let mut far: Vec<_> = self.rows.iter().filter(|(row, held)| held.0 > 0 && away(**row) > 0).map(|(row, _)| *row).collect();
        far.sort_by_key(|row| std::cmp::Reverse(away(*row)));
        let mut gone = vec![];
        for row in far {
            if self.bytes <= most {
                break;
            }
            self.bytes -= self.rows.remove(&row).map_or(0, |(bytes, _)| bytes);
            gone.push(row);
        }
        gone
    }
}

/// The pictures a pane still needs. Scrolling on changes what comes next, and what is under way goes on
/// as long as it is wanted, so that pictures also arrive while the list moves.
#[derive(Default)]
struct Queue {
    revision: SharedString,
    edge: u32,
    visible: (usize, usize),
    next: VecDeque<(usize, PathBuf)>,
    running: HashMap<usize, Arc<AtomicBool>>,
    workers: usize,
}

impl Queue {
    /// Returns how many workers have to start.
    fn want(&mut self, revision: SharedString, edge: u32, visible: (usize, usize), mut files: VecDeque<(usize, PathBuf)>) -> usize {
        let same = self.revision == revision && self.edge == edge;
        let wanted: HashSet<_> = files.iter().map(|(row, _)| *row).collect();
        self.running.retain(|row, stop| {
            let stays = same && wanted.contains(row);
            if !stays {
                stop.store(true, Ordering::Release);
            }
            stays
        });
        files.retain(|(row, _)| !self.running.contains_key(row));
        (self.revision, self.edge, self.visible, self.next) = (revision, edge, visible, files);
        let more = WORKERS.saturating_sub(self.workers).min(self.next.len());
        self.workers += more;
        more
    }

    /// The next picture. Without one this worker is done.
    fn take(&mut self) -> Option<Job> {
        let Some((row, path)) = self.next.pop_front() else {
            self.workers -= 1;
            return None;
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.running.insert(row, stop.clone());
        Some(Job { row, path, stop, revision: self.revision.clone(), edge: self.edge })
    }

    fn done(&mut self, job: &Job) {
        if self.running.get(&job.row).is_some_and(|stop| Arc::ptr_eq(stop, &job.stop)) {
            self.running.remove(&job.row);
        }
    }
}

struct Job {
    row: usize,
    path: PathBuf,
    stop: Arc<AtomicBool>,
    revision: SharedString,
    edge: u32,
}

type Queues = Arc<[Mutex<Queue>; super::model::MAX_PANES]>;

/// A damaged picture that ends its worker must not count as one that still works.
struct Worker {
    queues: Queues,
    slot: usize,
    ended: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if !self.ended {
            if let Ok(mut queue) = self.queues[self.slot].lock() {
                queue.workers -= 1;
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Thumbnails {
    jobs: Arc<Mutex<[Option<Arc<AtomicBool>>; super::model::MAX_PANES]>>,
    held: Arc<Mutex<[Held; super::model::MAX_PANES]>>,
    queues: Queues,
    slots: Arc<Semaphore>,
    limit: u64,
}

pub(super) struct Wanted {
    pub slot: usize,
    pub revision: SharedString,
    /// The most wanted ones come first.
    pub files: VecDeque<(usize, PathBuf)>,
    /// Longest side in screen pixels.
    pub edge: u32,
    pub visible: (usize, usize),
}

/// A few steps, so dragging the size slider does not decode every file again and again.
pub(super) fn edge_for(pixels: f32) -> u32 {
    [160, 256, 400, 640].into_iter().find(|step| *step as f32 >= pixels).unwrap_or(640)
}

impl Thumbnails {
    pub(super) fn preview_budget(&self) -> (Arc<Semaphore>, u64) {
        (self.slots.clone(), self.limit)
    }

    pub fn new(limit_mb: u64) -> Self {
        Self {
            jobs: Arc::default(),
            held: Arc::default(),
            queues: Arc::default(),
            slots: Arc::new(Semaphore::new(3)),
            limit: limit_mb * 1024 * 1024,
        }
    }

    pub fn supersede(&self, slot: usize) -> Arc<AtomicBool> {
        let new = Arc::new(AtomicBool::new(false));
        if let Some(old) = self.jobs.lock().unwrap()[slot].replace(new.clone()) {
            old.store(true, Ordering::Release);
        }
        new
    }

    /// Rows that already have a picture of at least this size.
    pub fn ready(&self, slot: usize, revision: &SharedString, edge: u32, wanted: std::ops::Range<usize>) -> HashSet<usize> {
        let mut held = self.held.lock().unwrap();
        let held = &mut held[slot];
        if held.revision != *revision {
            *held = Held { revision: revision.clone(), ..Held::default() };
        }
        wanted.filter(|row| held.rows.get(row).is_some_and(|(_, made)| *made >= edge)).collect()
    }

    /// Nothing of this pane is in view any more.
    pub fn stop(&self, slot: usize) {
        self.queues[slot].lock().unwrap().want("".into(), 0, (0, 0), VecDeque::new());
    }

    pub fn load(&self, ui: &WorkspaceWindow, wanted: Wanted, runtime: &Handle) {
        let Wanted { slot, revision, files, edge, visible } = wanted;
        let workers = self.queues[slot].lock().unwrap().want(revision, edge, visible, files);
        for _ in 0..workers {
            let (weak, slots, limit, held) = (ui.as_weak(), self.slots.clone(), self.limit, self.held.clone());
            let worker = Worker { queues: self.queues.clone(), slot, ended: false };
            runtime.spawn(async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let Ok(permit) = slots.acquire_owned().await else {
                    return;
                };
                tokio::task::spawn_blocking(move || {
                    // As a whole, because the closure would otherwise change a copy of its flag.
                    let mut worker = worker;
                    let _permit = permit;
                    loop {
                        let next = worker.queues[slot].lock().unwrap().take();
                        let Some(job) = next else {
                            worker.ended = true;
                            return;
                        };
                        let (path, edge, stop) = (&job.path, job.edge, &job.stop);
                        #[cfg(feature = "desktop-acceptance")]
                        if std::env::var_os("VELOCITY_CONTROLS_ACCEPTANCE").is_some() {
                            REQUESTS.lock().unwrap().push(path.clone());
                        }
                        let image = if crate::phones::is_phone(path) {
                            crate::phones::thumbnail(path, stop).and_then(|picture| crate::preview::small_picture(&picture, edge))
                        } else if path.is_dir() {
                            super::decorations::picture(path, limit, edge, stop)
                        } else {
                            picture(path, limit, edge, stop)
                        };
                        let image = image.map(|image| {
                            SharedPixelBuffer::clone_from_slice(image.as_raw(), image.width(), image.height())
                        });
                        let (queues, held) = (worker.queues.clone(), held.clone());
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            let visible = {
                                let mut queue = queues[slot].lock().unwrap();
                                queue.done(&job);
                                queue.visible
                            };
                            if !job.stop.load(Ordering::Acquire) {
                                show(&ui, slot, &job.revision, (job.row, image, job.edge), visible, &held);
                            }
                        });
                    }
                });
            });
        }
    }
}

fn picture(path: &std::path::Path, limit: u64, edge: u32, token: &AtomicBool) -> Option<image::RgbaImage> {
    if has_icon(path) {
        shell_picture::icon(path, edge)
    } else {
        crate::preview::load_thumbnail(path, limit, edge, token)
    }
}

/// The picture of one file outside of a pane.
pub(crate) fn card_picture(path: &std::path::Path, limit: u64, edge: u32) -> Option<image::RgbaImage> {
    picture(path, limit, edge, &AtomicBool::new(false))
}

fn show(
    ui: &WorkspaceWindow,
    slot: usize,
    revision: &SharedString,
    (index, image, edge): (usize, Option<SharedPixelBuffer<slint::Rgba8Pixel>>, u32),
    visible: (usize, usize),
    held: &Mutex<[Held; super::model::MAX_PANES]>,
) {
    let pane = super::pane_model(ui, slot);
    let held = &mut held.lock().unwrap()[slot];
    if pane.revision != *revision || held.revision != *revision || index >= pane.thumbnails.row_count() {
        return;
    }
    held.record(index, image.as_ref().map_or(0, |image| image.width() as usize * image.height() as usize * 4), edge);
    if let Some(image) = image {
        pane.thumbnails.set_row_data(index, Image::from_rgba8(image));
    }
    for row in held.trim(visible, MOST_BYTES) {
        pane.thumbnails.set_row_data(row, Image::default());
    }
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) static REQUESTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_go_on_loading_while_the_list_moves() {
        let files = |rows: std::ops::Range<usize>| rows.map(|row| (row, PathBuf::from(row.to_string()))).collect::<VecDeque<_>>();
        let mut queue = Queue::default();
        assert_eq!(queue.want("one".into(), 160, (0, 4), files(0..8)), WORKERS);
        let (first, second) = (queue.take().unwrap(), queue.take().unwrap());
        // The list moves on by one row. What is still in view goes on, and is not asked for twice.
        assert_eq!(queue.want("one".into(), 160, (1, 5), files(1..9)), 0);
        assert!(first.stop.load(Ordering::Acquire) && !second.stop.load(Ordering::Acquire));
        assert_eq!(queue.next.iter().map(|(row, _)| *row).collect::<Vec<_>>(), (2..9).collect::<Vec<_>>());
        queue.done(&second);
        assert!(queue.running.is_empty());
        // Another folder starts anew, and both workers go on with it until nothing is left.
        let third = queue.take().unwrap();
        assert_eq!(queue.want("two".into(), 160, (0, 1), files(2..3)), 0);
        assert!(third.stop.load(Ordering::Acquire));
        let again = queue.take().unwrap();
        queue.done(&third);
        assert_eq!((again.row, queue.running.len()), (2, 1));
        assert!(queue.take().is_none() && queue.take().is_none());
        assert_eq!((queue.workers, queue.want("two".into(), 160, (0, 1), files(3..4))), (0, 1));
    }

    #[test]
    fn pictures_far_from_the_visible_rows_leave_first() {
        let mut held = Held::default();
        for row in 0..100 {
            held.record(row, 10, 160);
        }
        let gone = held.trim((40, 60), 300);
        assert_eq!(gone.len(), 70);
        assert!((40..60).all(|row| held.rows.contains_key(&row)));
        assert!(gone.contains(&0) && gone.contains(&99));
        // Visible pictures stay, even when they alone are over the limit.
        assert_eq!(held.trim((40, 60), 50).len(), 10);
        assert_eq!(held.rows.len(), 20);
        assert_eq!([edge_for(100.), edge_for(300.), edge_for(5000.)], [160, 400, 640]);
    }
}
