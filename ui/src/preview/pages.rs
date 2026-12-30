//! A multipage document on screen. Only pages in view are rendered.
use std::{
    any::Any,
    cell::{Cell, RefCell},
    collections::HashMap,
    path::Path,
    rc::{Rc, Weak},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    time::Duration,
};

use slint::{Image, Model, ModelNotify, ModelRc, ModelTracker};

use super::{
    cache::{self, FileKey},
    worker::{Pages, Reply},
    Pixels,
};
use crate::PreviewPage;

/// Space between pages, in document units.
const GAP: f32 = 14.;
/// The width used most recently, so the first page usually arrives at the right size.
static LAST_WIDTH: AtomicU32 = AtomicU32::new(700);
static NEXT: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static OPEN: RefCell<HashMap<u64, Weak<PageModel>>> = RefCell::default();
}

pub(super) struct Book {
    pub key: FileKey,
    pub sizes: Vec<(f32, f32)>,
    pub slides: bool,
    first_width: u32,
    /// Kept for the first viewer, so opening a file starts one process only.
    worker: Mutex<Option<Pages>>,
}

impl Book {
    /// The copy kept in the cache. It never keeps a process running.
    pub fn shelved(&self) -> Arc<Self> {
        Arc::new(Self { key: self.key.clone(), sizes: self.sizes.clone(), slides: self.slides, first_width: self.first_width, worker: Mutex::default() })
    }
}

/// Opens a document and renders its first page.
pub(super) fn open(path: &Path, key: FileKey, slides: bool, cancelled: &AtomicBool) -> Result<Arc<Book>, String> {
    let failed = || "This document is damaged or took too long to open.".to_owned();
    let mut worker = Pages::open(path, cancelled).map_err(|_| failed())?;
    let sizes = match worker.wait(Duration::from_secs(8), cancelled) {
        Some(Reply::Sizes(sizes)) => sizes,
        Some(Reply::Failed(reason)) => return Err(reason),
        _ => return Err(failed()),
    };
    let width = LAST_WIDTH.load(Ordering::Relaxed);
    let first = worker.render(0, width, cancelled).ok_or_else(failed)?;
    cache::keep_page(key.clone(), 0, width, first);
    Ok(Arc::new(Book { key, sizes, slides, first_width: width, worker: Mutex::new(Some(worker)) }))
}

/// The first page alone, without keeping the document open.
pub(super) fn cover(path: &Path, edge: u32, cancelled: &AtomicBool) -> Option<Pixels> {
    let mut worker = Pages::open(path, cancelled).ok()?;
    let Some(Reply::Sizes(sizes)) = worker.wait(Duration::from_secs(8), cancelled) else { return None };
    let (width, height) = *sizes.first()?;
    let width = if height > width { edge as f32 * width / height } else { edge as f32 };
    worker.render(0, width.round().max(16.) as u32, cancelled)
}

#[derive(Default)]
struct Queue {
    wanted: Mutex<Vec<(u32, u32)>>,
    changed: Condvar,
    closed: AtomicBool,
}

pub(super) struct PageModel {
    id: u64,
    book: Arc<Book>,
    pages: RefCell<Vec<PreviewPage>>,
    widths: RefCell<HashMap<usize, u32>>,
    desired: RefCell<Vec<(u32, u32)>>,
    failed: RefCell<HashMap<usize, u32>>,
    notify: ModelNotify,
    queue: Arc<Queue>,
    running: Cell<bool>,
}

impl PageModel {
    pub fn show(book: Arc<Book>) -> ModelRc<PreviewPage> {
        let mut top = 0.;
        let pages = book
            .sizes
            .iter()
            .map(|&(width, height)| {
                let page = PreviewPage { top, width, height, image: Image::default(), ready: false, failed: false };
                top += height + GAP;
                page
            })
            .collect();
        let model = Rc::new(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            book,
            pages: RefCell::new(pages),
            widths: RefCell::default(),
            desired: RefCell::default(),
            failed: RefCell::default(),
            notify: ModelNotify::default(),
            queue: Arc::default(),
            running: Cell::new(false),
        });
        let width = LAST_WIDTH.load(Ordering::Relaxed);
        // A different pane may have changed LAST_WIDTH since the document opened.
        // Show the first bitmap already available while the new size renders.
        for width in [width, model.book.first_width] {
            if let Some(pixels) = cache::page(&model.book.key, 0, width) {
                model.set(0, width, pixels);
                break;
            }
        }
        OPEN.with_borrow_mut(|open| open.insert(model.id, Rc::downgrade(&model)));
        ModelRc::from(model)
    }

    fn set(&self, index: usize, width: u32, pixels: Pixels) {
        if let Some(page) = self.pages.borrow_mut().get_mut(index) {
            page.image = Image::from_rgba8(pixels);
            page.ready = true;
            page.failed = false;
        }
        self.widths.borrow_mut().insert(index, width);
        self.notify.row_changed(index);
    }

    fn reply(&self, page: u32, width: u32, pixels: Option<Pixels>) {
        if !self.desired.borrow().contains(&(page, width)) {
            return;
        }
        let index = page as usize;
        match pixels {
            Some(pixels) => self.set(index, width, pixels),
            None => {
                self.failed.borrow_mut().insert(index, width);
                if let Some(page) = self.pages.borrow_mut().get_mut(index) {
                    page.failed = !page.ready;
                }
                self.notify.row_changed(index);
            }
        }
    }

    /// Asks for the visible pages and one on each side, at the size on screen.
    pub fn want(&self, first: usize, last: usize, scale: f32) {
        let count = self.book.sizes.len();
        if !scale.is_finite() || scale <= 0. || first >= count {
            return;
        }
        let last = last.clamp(first, count - 1);
        let mut order: Vec<usize> = (first..=last).take(12).collect();
        order.extend([last + 1].into_iter().filter(|page| *page < count));
        order.extend(first.checked_sub(1));
        let mut wanted = Vec::new();
        let mut desired = Vec::with_capacity(order.len());
        for (place, index) in order.into_iter().enumerate() {
            let width = (self.book.sizes[index].0 * scale).round().clamp(16., 8000.) as u32;
            desired.push((index as u32, width));
            if place == 0 {
                LAST_WIDTH.store(width.min(2400), Ordering::Relaxed);
            }
            if self.widths.borrow().get(&index) == Some(&width) || self.failed.borrow().get(&index) == Some(&width) {
                continue;
            }
            match cache::page(&self.book.key, index as u32, width) {
                Some(pixels) => self.set(index, width, pixels),
                None => wanted.push((index as u32, width)),
            }
        }
        // Pages far from view give their bitmaps back. Recent ones stay in the shared cache.
        let far: Vec<usize> = self
            .widths
            .borrow()
            .keys()
            .copied()
            .filter(|page| page + 3 < first || *page > last + 3)
            .collect();
        for index in far {
            self.widths.borrow_mut().remove(&index);
            if let Some(page) = self.pages.borrow_mut().get_mut(index) {
                page.image = Image::default();
                page.ready = false;
            }
            self.notify.row_changed(index);
        }
        *self.desired.borrow_mut() = desired;
        let start = !wanted.is_empty() && !self.running.replace(self.running.get() || !wanted.is_empty());
        // Replacing the list drops pages that scrolled past before they were drawn.
        *self.queue.wanted.lock().unwrap() = wanted;
        self.queue.changed.notify_one();
        if start {
            let (id, book, queue) = (self.id, self.book.clone(), self.queue.clone());
            std::thread::spawn(move || run(id, &book, &queue));
        }
    }
}

impl Drop for PageModel {
    fn drop(&mut self) {
        self.queue.closed.store(true, Ordering::Release);
        self.queue.changed.notify_all();
        self.book.worker.lock().unwrap().take();
        let id = self.id;
        let _ = OPEN.try_with(|open| {
            if let Ok(mut open) = open.try_borrow_mut() {
                open.remove(&id);
            }
        });
    }
}

fn run(id: u64, book: &Book, queue: &Queue) {
    let mut worker = book.worker.lock().unwrap().take();
    let mut crashes = 0;
    loop {
        let (page, width) = {
            let mut wanted = queue.wanted.lock().unwrap();
            loop {
                if queue.closed.load(Ordering::Acquire) {
                    return;
                }
                if !wanted.is_empty() {
                    break wanted.remove(0);
                }
                wanted = queue.changed.wait_timeout(wanted, Duration::from_millis(500)).unwrap().0;
            }
        };
        if worker.as_mut().is_none_or(|worker| !worker.alive()) {
            // A document that keeps crashing its worker is left alone.
            worker = if crashes < 3 { reopen(book, &queue.closed) } else { None };
            crashes += 1;
        }
        let pixels = worker.as_mut().and_then(|worker| worker.render(page, width, &queue.closed));
        if queue.closed.load(Ordering::Acquire) {
            return;
        }
        match &pixels {
            Some(pixels) => cache::keep_page(book.key.clone(), page, width, pixels.clone()),
            // The reply may still be on its way. A new worker cannot mix them up.
            None => worker = None,
        }
        let _ = slint::invoke_from_event_loop(move || {
            let model = OPEN.with_borrow(|open| open.get(&id).and_then(Weak::upgrade));
            let Some(model) = model else { return };
            model.reply(page, width, pixels);
        });
    }
}

#[test]
fn late_page_replies_do_not_replace_visible_bitmaps() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let key = FileKey::new(file.path(), &file.as_file().metadata().unwrap());
    let book = Arc::new(Book { key, sizes: vec![(600., 800.); 2], slides: false, first_width: 200, worker: Mutex::default() });
    let pages = PageModel::show(book);
    let model = pages.as_any().downcast_ref::<PageModel>().unwrap();
    *model.desired.borrow_mut() = vec![(0, 200), (1, 200)];
    model.reply(0, 200, Some(Pixels::new(2, 2)));
    model.reply(1, 200, None);
    *model.desired.borrow_mut() = vec![(0, 350)];
    model.reply(0, 350, Some(Pixels::new(3, 3)));
    model.reply(0, 200, Some(Pixels::new(2, 2)));
    model.reply(1, 500, Some(Pixels::new(5, 5)));
    assert_eq!(model.widths.borrow().get(&0), Some(&350));
    assert!(!model.pages.borrow()[1].ready);
}

fn reopen(book: &Book, closed: &AtomicBool) -> Option<Pages> {
    let metadata = std::fs::symlink_metadata(&book.key.path).ok()?;
    if FileKey::new(&book.key.path, &metadata) != book.key {
        return None;
    }
    let worker = Pages::open(&book.key.path, closed).ok()?;
    matches!(worker.wait(Duration::from_secs(8), closed), Some(Reply::Sizes(_))).then_some(worker)
}

impl Model for PageModel {
    type Data = PreviewPage;

    fn row_count(&self) -> usize {
        self.pages.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<PreviewPage> {
        self.pages.borrow().get(row).cloned()
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(super) fn want(pages: &ModelRc<PreviewPage>, first: i32, last: i32, scale: f32) {
    if let Some(model) = pages.as_any().downcast_ref::<PageModel>() {
        model.want(first.max(0) as usize, last.max(0) as usize, scale);
    }
}

/// The page at a document position, found without touching every page.
pub(super) fn page_at(pages: &ModelRc<PreviewPage>, position: f32) -> i32 {
    let (mut low, mut high) = (0, pages.row_count());
    while high - low > 1 {
        let middle = (low + high) / 2;
        if pages.row_data(middle).is_some_and(|page| page.top <= position) {
            low = middle;
        } else {
            high = middle;
        }
    }
    low as i32
}
