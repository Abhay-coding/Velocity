use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use slint::{ComponentHandle, LogicalPosition, LogicalSize, Model, ModelRc, VecModel};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};

use crate::{
    file_jobs::{file_identity, Identity},
    preview, CascadePanel, CascadeRow, FileDesk, WorkspaceWindow,
};

const DWELL: Duration = Duration::from_millis(75);
const MAX_DEPTH: usize = 8;
const MAX_CHILDREN: usize = 400;
const WIDTH: f32 = 252.;
/// Around the rows. There is no title: a list hangs from the row that opened it.
const PAD: f32 = 4.;
const ROW: f32 = 26.;
const FOOTER: f32 = 27.;
const GAP: f32 = 4.;
/// Between the folder in the pane and the first list.
const FIRST_GAP: f32 = 8.;
const MAX_ROWS: usize = 12;
/// How long a list takes to fade away.
const LEAVING: Duration = Duration::from_millis(140);

#[derive(Clone, Copy)]
struct Rect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Rect {
    fn contains(self, at: LogicalPosition) -> bool {
        at.x >= self.x
            && at.x < self.x + self.width
            && at.y >= self.y
            && at.y < self.y + self.height
    }
}

struct Panel {
    path: PathBuf,
    rect: Rect,
    /// Where the list starts when there is room below it, and how far down the window goes.
    top: f32,
    floor: f32,
    /// The most rows that fit.
    rows: usize,
    start: usize,
    contents: Option<Result<Listing, String>>,
    cancel: Arc<AtomicBool>,
}

struct Listing {
    folder: Identity,
    children: Vec<(PathBuf, Identity)>,
    /// Names and kinds of the files. They show what the folder holds and are no destinations.
    files: Vec<(String, &'static str)>,
}

impl Listing {
    fn len(&self) -> usize {
        self.children.len() + self.files.len()
    }
}

impl Panel {
    fn listing(&self) -> Option<&Listing> {
        self.contents.as_ref().and_then(|contents| contents.as_ref().ok())
    }

    fn paged(&self) -> bool {
        self.listing().is_some_and(|listing| listing.len() > self.rows)
    }

    /// Rows on the current page.
    fn shown(&self) -> usize {
        self.listing().map_or(0, |listing| (listing.len() - self.start).min(self.rows))
    }

    /// Fits the list to what it holds. Pages keep the room for one more row, so their arrows never move.
    fn settle(&mut self, landing: bool) {
        let rows = (self.shown() + usize::from(landing || self.paged())).max(1);
        let height = |rows: usize| PAD * 2. + rows as f32 * ROW + if self.paged() { FOOTER } else { 0. };
        // The place already allows for the row that a file would add.
        let most = height((self.shown() + 1).max(1));
        self.rect.height = height(rows);
        self.rect.y = self.top.min(self.floor - most).max(0.);
    }

    /// The row where a file with this name would be, which is always below the folders.
    fn landing(&self, name: &str) -> Option<usize> {
        let listing = self.listing()?;
        let name = name.to_lowercase();
        let at = listing.children.len() + listing.files.partition_point(|(other, _)| other.to_lowercase() < name);
        Some(at.saturating_sub(self.start).min(self.shown()))
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

struct Armed {
    path: PathBuf,
    depth: usize,
    cancel: Arc<AtomicBool>,
}

impl Drop for Armed {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub(super) struct Cascade {
    panels: Vec<Panel>,
    armed: Option<Armed>,
    last_page: Option<Instant>,
    highlight: Option<(usize, usize)>,
    /// The list below the pointer when it is not on one of its folders.
    over: Option<usize>,
    landing: Option<(usize, String)>,
}

pub(super) enum Hit {
    Outside,
    Blocked,
    Folder(PathBuf, Identity),
}

impl Cascade {
    pub(super) fn clear(&mut self, ui: &WorkspaceWindow) {
        self.over = None;
        self.landing = None;
        if !self.panels.is_empty() {
            self.panels.clear();
            self.paint(ui);
        }
        self.armed = None;
        self.highlight = None;
        self.last_page = None;
    }

    pub(super) fn root(
        shared: &Arc<Mutex<Self>>,
        ui: &WorkspaceWindow,
        at: LogicalPosition,
        tile: Option<(f32, f32, f32, f32)>,
        path: Option<PathBuf>,
        runtime: &tokio::runtime::Handle,
    ) {
        let mut state = shared.lock().unwrap();
        if path.as_ref().is_some_and(|path| {
            state
                .panels
                .first()
                .is_some_and(|panel| &panel.path == path)
        }) {
            return;
        }
        if state.panels.is_empty()
            && path.as_ref().is_some_and(|path| {
                state
                    .armed
                    .as_ref()
                    .is_some_and(|armed| armed.depth == 0 && &armed.path == path)
            })
        {
            return;
        }
        state.clear(ui);
        if let Some(path) = path {
            let tile = tile.map(|(x, y, width, height)| Rect { x, y, width, height });
            state.arm(shared, ui, from(at, tile), path, 0, runtime);
        }
    }

    /// Shows where the dragged files would go, or nothing when they cannot.
    pub(super) fn land(shared: &Arc<Mutex<Self>>, ui: &WorkspaceWindow, name: Option<String>) {
        let mut state = shared.lock().unwrap();
        let landing = state.over.zip(name).filter(|(depth, _)| *depth < state.panels.len());
        if state.landing == landing {
            return;
        }
        state.landing = landing;
        state.paint(ui);
    }

    pub(super) fn hit(
        shared: &Arc<Mutex<Self>>,
        ui: &WorkspaceWindow,
        at: LogicalPosition,
        releasing: bool,
        runtime: &tokio::runtime::Handle,
    ) -> Hit {
        let mut state = shared.lock().unwrap();
        state.over = None;
        let Some(depth) = state
            .panels
            .iter()
            .rposition(|panel| panel.rect.contains(at))
        else {
            // Crossing the narrow gap between panels should never drop onto the view underneath.
            for (depth, panel) in state.panels.iter().enumerate() {
                let gap = if depth == 0 { FIRST_GAP } else { GAP };
                let bridge = Rect {
                    x: panel.rect.x - gap,
                    width: panel.rect.width + gap * 2.,
                    ..panel.rect
                };
                if bridge.contains(at) {
                    return Hit::Blocked;
                }
            }
            return Hit::Outside;
        };
        let panel = &state.panels[depth];
        let listing = match &panel.contents {
            Some(Ok(listing)) => listing,
            _ => return Hit::Blocked,
        };
        let y = at.y - panel.rect.y;
        if panel.paged() && y >= panel.rect.height - FOOTER {
            if !releasing
                && state
                    .last_page
                    .is_none_or(|last| last.elapsed() >= Duration::from_millis(200))
            {
                state.armed = None;
                state.panels.truncate(depth + 1);
                let panel = &mut state.panels[depth];
                let count = panel.listing().map_or(0, Listing::len);
                panel.start = if at.x < panel.rect.x + panel.rect.width / 2. {
                    panel.start.saturating_sub(panel.rows)
                } else {
                    (panel.start + panel.rows).min(count.saturating_sub(panel.rows))
                };
                state.last_page = Some(Instant::now());
                state.highlight = None;
                state.paint(ui);
            }
            return Hit::Blocked;
        }
        let row = ((y - PAD) / ROW).floor();
        let child = if row >= 0. && (row as usize) < panel.shown() {
            listing.children.get(panel.start + row as usize).cloned()
        } else {
            None
        };
        let (rect, on_list) = (panel.rect, child.is_none());
        let (target, identity) = child
            .clone()
            .unwrap_or_else(|| (panel.path.clone(), listing.folder));
        if releasing {
            return Hit::Folder(target, identity);
        }
        state.over = on_list.then_some(depth);
        let highlight = child.as_ref().map(|_| (depth, row as usize));
        let same_branch = child.as_ref().is_some_and(|(path, _)| {
            state
                .panels
                .get(depth + 1)
                .is_some_and(|next| &next.path == path)
        });
        let changed =
            state.highlight != highlight || (!same_branch && state.panels.len() > depth + 1);
        if !same_branch {
            state.panels.truncate(depth + 1);
        }
        state.highlight = highlight;
        if let Some((child, _)) = child.filter(|_| !same_branch && depth + 1 < MAX_DEPTH) {
            let beside = From { left: rect.x, right: rect.x + rect.width, y: rect.y + row * ROW, gap: GAP };
            state.arm(shared, ui, beside, child, depth + 1, runtime);
        } else {
            state.armed = None;
        }
        if changed {
            state.paint(ui);
        }
        Hit::Folder(target, identity)
    }

    fn arm(
        &mut self,
        shared: &Arc<Mutex<Self>>,
        ui: &WorkspaceWindow,
        beside: From,
        path: PathBuf,
        depth: usize,
        runtime: &tokio::runtime::Handle,
    ) {
        if self
            .armed
            .as_ref()
            .is_some_and(|armed| armed.depth == depth && armed.path == path)
        {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.armed = Some(Armed {
            path: path.clone(),
            depth,
            cancel: cancel.clone(),
        });
        let weak = ui.as_weak();
        let state = Arc::downgrade(shared);
        let worker = runtime.clone();
        runtime.spawn(async move {
            tokio::time::sleep(DWELL).await;
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let Some(shared) = state.upgrade() else {
                    return;
                };
                if cancel.load(Ordering::Acquire) || !ui.global::<FileDesk>().get_dropping() {
                    return;
                }
                let listing = Arc::new(AtomicBool::new(false));
                {
                    let mut state = shared.lock().unwrap();
                    if state.panels.len() != depth {
                        return;
                    }
                    let size = ui.window().size().to_logical(ui.window().scale_factor());
                    let leftward = matches!(&state.panels[..], [.., before, last] if last.rect.x < before.rect.x);
                    let (rect, rows) = place(size, beside, leftward);
                    let mut panel = Panel {
                        path: path.clone(),
                        rect,
                        top: rect.y,
                        floor: size.height - PAD,
                        rows,
                        start: 0,
                        contents: None,
                        cancel: listing.clone(),
                    };
                    panel.settle(false);
                    state.panels.push(panel);
                    state.paint(&ui);
                }
                let weak = ui.as_weak();
                let shared = Arc::downgrade(&shared);
                let show_hidden = super::hidden::shown();
                worker.spawn_blocking(move || {
                    let result = list(&path, show_hidden, &listing);
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let Some(shared) = shared.upgrade() else {
                            return;
                        };
                        let mut state = shared.lock().unwrap();
                        if let Some(panel) = state
                            .panels
                            .get_mut(depth)
                            .filter(|panel| Arc::ptr_eq(&panel.cancel, &listing))
                        {
                            panel.contents = Some(result);
                            state.paint(&ui);
                        }
                    });
                });
            });
        });
    }

    fn paint(&mut self, ui: &WorkspaceWindow) {
        self.landing.take_if(|(depth, _)| *depth >= self.panels.len());
        let next: Vec<_> = self.panels.iter().map(|panel| panel.path.clone()).collect();
        let desk = ui.global::<FileDesk>();
        let mut kept = 0;
        while desk.get_cascade_panels().row_data(kept).is_some_and(|old| {
            next.get(kept).is_some_and(|path| old.key == path.to_string_lossy().as_ref())
        }) {
            kept += 1;
        }
        leave(ui, kept);
        let drawn = crate::models::with_rows(desk.get_cascade_panels(), |model: &VecModel<CascadePanel>| {
            for (depth, panel) in self.panels.iter_mut().enumerate() {
                let landing = self.landing.as_ref().filter(|(level, _)| *level == depth).map(|(_, name)| name.as_str());
                panel.settle(landing.is_some());
                let opened = next.get(depth + 1);
                let lit = self.highlight.filter(|(level, _)| *level == depth).map(|(_, row)| row);
                let old = model.row_data(depth);
                let rows = old.as_ref().map(|old| old.rows.clone()).unwrap_or_default();
                let rows = crate::models::with_rows(rows, |rows: &VecModel<CascadeRow>| {
                    crate::models::sync(rows, draw_rows(panel, landing, opened, lit), |old, new| {
                        old.name == new.name && old.folder == new.folder && old.landing == new.landing
                    });
                });
                let count = panel.listing().map_or(0, Listing::len);
                let shown = CascadePanel {
                    x: panel.rect.x,
                    y: panel.rect.y,
                    width: panel.rect.width,
                    height: panel.rect.height,
                    key: panel.path.to_string_lossy().as_ref().into(),
                    title: super::folder_name(&panel.path).into(),
                    status: match &panel.contents {
                        None => "Loading folders…".into(),
                        Some(Err(error)) => error.as_str().into(),
                        Some(Ok(_)) if count == 0 && landing.is_none() => "Empty · drop here".into(),
                        Some(Ok(_)) => "".into(),
                    },
                    page: if panel.paged() {
                        format!("‹    {}–{} of {count}    ›", panel.start + 1, panel.start + panel.shown()).into()
                    } else {
                        "".into()
                    },
                    target: landing.is_some(),
                    rows,
                };
                match old {
                    None => model.push(shown),
                    Some(old) if old != shown => model.set_row_data(depth, shown),
                    Some(_) => {}
                }
            }
        });
        desk.set_cascade_panels(drawn);
    }
}

fn draw_rows(panel: &Panel, landing: Option<&str>, opened: Option<&PathBuf>, lit: Option<usize>) -> Vec<CascadeRow> {
    let Some(listing) = panel.listing() else { return Vec::new() };
    let folders = listing.children.iter().map(|(path, _)| CascadeRow {
        name: super::folder_name(path).into(),
        folder: true,
        lit: opened == Some(path),
        ..CascadeRow::default()
    });
    let files = listing.files.iter().map(|(name, category)| CascadeRow {
        name: name.into(),
        category: (*category).into(),
        ..CascadeRow::default()
    });
    let mut rows: Vec<_> = folders.chain(files).skip(panel.start).take(panel.rows).collect();
    if let Some(row) = lit.and_then(|at| rows.get_mut(at)) {
        row.lit = true;
    }
    if let Some((name, at)) = landing.and_then(|name| Some((name, panel.landing(name)?))) {
        let category = crate::file_icon_category(Path::new(name)).into();
        rows.insert(at, CascadeRow { name: name.into(), category, landing: true, ..CascadeRow::default() });
    }
    rows
}

/// Lets the lists from this level on fade away. They take no part in the drag any more.
pub(super) fn leave(ui: &WorkspaceWindow, from: usize) {
    let desk = ui.global::<FileDesk>();
    let panels = desk.get_cascade_panels();
    let Some(model) = panels.as_any().downcast_ref::<VecModel<CascadePanel>>() else { return };
    let mut gone = Vec::new();
    while model.row_count() > from {
        gone.push(model.remove(from));
    }
    if gone.is_empty() || ui.global::<crate::Theme>().get_reduce_motion() {
        return;
    }
    desk.set_cascade_leaving(ModelRc::new(VecModel::from(gone)));
    let weak = ui.as_weak();
    let shown = desk.get_cascade_leaving();
    slint::Timer::single_shot(LEAVING, move || {
        if let Some(ui) = weak.upgrade() {
            let desk = ui.global::<FileDesk>();
            // Newer ones have their own timer.
            if desk.get_cascade_leaving() == shown {
                desk.set_cascade_leaving(ModelRc::default());
            }
        }
    });
}

/// What a list opens beside.
#[derive(Clone, Copy)]
struct From {
    left: f32,
    right: f32,
    y: f32,
    gap: f32,
}

/// The first list opens beside the tile, or at the pointer when the folder is a long row.
fn from(at: LogicalPosition, tile: Option<Rect>) -> From {
    match tile {
        Some(tile) => From { left: tile.x, right: tile.x + tile.width, y: tile.y, gap: FIRST_GAP },
        None => From { left: at.x, right: at.x, y: at.y - 12., gap: FIRST_GAP },
    }
}

/// Lists go on in the direction they started, so none covers the one before.
fn place(size: LogicalSize, beside: From, leftward: bool) -> (Rect, usize) {
    let width = WIDTH.min(size.width);
    let rows = (((size.height - 64. - PAD * 2. - FOOTER) / ROW).floor() as usize).clamp(2, MAX_ROWS + 1) - 1;
    let right = Some(beside.right + beside.gap).filter(|x| x + width <= size.width);
    let left = Some(beside.left - beside.gap - width).filter(|x| *x >= 0.);
    let x = if leftward { left.or(right) } else { right.or(left) }.unwrap_or(if beside.left < size.width / 2. {
        beside.left + 24.
    } else {
        beside.left - 24.
    });
    let rect = Rect { x: x.clamp(0., (size.width - width).max(0.)), y: beside.y.max(0.), width, height: PAD * 2. + ROW };
    (rect, rows)
}

fn list(path: &Path, show_hidden: bool, cancel: &AtomicBool) -> Result<Listing, String> {
    if !preview::can_read_local(path)
        || path.ancestors().any(|part| {
            fs::symlink_metadata(part).map_or(true, |data| {
                preview::attributes_block_preview(data.file_attributes())
            })
        })
    {
        return Err("Folder unavailable".into());
    }
    let folder = file_identity(path).map_err(|_| "Cannot identify this folder".to_owned())?;
    let _held = crate::file_jobs::pin_reviewed_folder(path, folder)
        .map_err(|_| "Folder unavailable".to_owned())?;
    let entries = fs::read_dir(path).map_err(|_| "Cannot read this folder".to_owned())?;
    let deadline = Instant::now() + Duration::from_millis(160);
    let mut children = Vec::new();
    let mut files = Vec::new();
    for entry in entries.take(4096) {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            break;
        }
        let entry = entry.map_err(|_| "Folder listing interrupted".to_owned())?;
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let Ok(data) = entry.metadata() else { continue };
        let attrs = data.file_attributes();
        if !kind.is_dir() {
            if files.len() < MAX_CHILDREN && (show_hidden || attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) == 0) {
                let name = entry.file_name().to_string_lossy().into_owned();
                let category = crate::file_icon_category(Path::new(&name));
                files.push((name, category));
            }
            continue;
        }
        if !preview::attributes_block_preview(attrs)
            && (show_hidden || attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) == 0)
        {
            let path = entry.path();
            if let Ok(identity) = file_identity(&path) {
                children.push((path, identity));
            }
            if children.len() == MAX_CHILDREN {
                break;
            }
        }
    }
    children.sort_by_cached_key(|(path, _)| super::folder_name(path).to_lowercase());
    files.sort_by_cached_key(|(name, _)| name.to_lowercase());
    Ok(Listing { folder, children, files })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(panel: Rect) -> From {
        From { left: panel.x, right: panel.x + panel.width, y: panel.y, gap: GAP }
    }

    #[test]
    fn lists_turn_at_a_right_edge_and_go_on_that_way() {
        let size = LogicalSize::new(1100., 700.);
        let (first, _) = place(size, from(LogicalPosition::new(800., 500.), None), false);
        let (second, _) = place(size, next(first), false);
        assert_eq!(second.x + second.width + GAP, first.x);
        let (third, _) = place(size, next(second), true);
        assert_eq!(third.x + third.width + GAP, second.x);
    }

    #[test]
    fn four_lists_fit_in_a_wide_workspace() {
        let size = LogicalSize::new(1280., 720.);
        let (mut panel, _) = place(size, from(LogicalPosition::new(30., 160.), None), false);
        for _ in 0..3 {
            let (following, _) = place(size, next(panel), false);
            assert_eq!(following.x, panel.x + panel.width + GAP);
            assert!(following.x + following.width <= size.width);
            panel = following;
        }
    }

    fn panel(folders: usize, files: &[&str], rows: usize) -> Panel {
        let root = tempfile::tempdir().unwrap();
        let folder = file_identity(root.path()).unwrap();
        Panel {
            path: root.path().to_owned(),
            rect: Rect { x: 0., y: 0., width: WIDTH, height: 0. },
            top: 600.,
            floor: 696.,
            rows,
            start: 0,
            contents: Some(Ok(Listing {
                folder,
                children: (0..folders).map(|at| (PathBuf::from(format!("C:/f/{at}")), folder)).collect(),
                files: files.iter().map(|name| (name.to_string(), "file")).collect(),
            })),
            cancel: Arc::default(),
        }
    }

    #[test]
    fn a_list_is_as_tall_as_its_contents_and_stays_in_the_window() {
        let mut small = panel(2, &["geyser.jpg", "waterfall.jpg"], 12);
        small.settle(false);
        assert_eq!(small.rect.height, PAD * 2. + 4. * ROW);
        let y = small.rect.y;
        small.settle(true);
        assert_eq!(small.rect.height, PAD * 2. + 5. * ROW);
        assert_eq!(small.rect.y, y, "The rows stay below the pointer when one is added");
        assert!(small.rect.y + small.rect.height <= 696.);
        // Arrows that moved away from the pointer would close the list.
        let mut long = panel(20, &["one.txt"], 12);
        long.settle(false);
        let height = long.rect.height;
        long.settle(true);
        assert_eq!(long.rect.height, height);
    }

    #[test]
    fn a_file_lands_between_its_neighbors_and_never_among_the_folders() {
        let list = panel(2, &["geyser.jpg", "waterfall.jpg"], 12);
        assert_eq!(list.landing("Whale.jpg"), Some(4));
        assert_eq!(list.landing("Lake.jpg"), Some(3));
        assert_eq!(list.landing("alps.jpg"), Some(2));
        let rows = draw_rows(&list, Some("Lake.jpg"), None, Some(1));
        let names: Vec<_> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["0", "1", "geyser.jpg", "Lake.jpg", "waterfall.jpg"]);
        assert!(rows[1].lit && rows[3].landing);
        let mut paged = panel(20, &["one.txt"], 12);
        assert_eq!(paged.landing("a.txt"), Some(12), "Below the folders of this page");
        paged.start = 9;
        assert_eq!(paged.landing("a.txt"), Some(11));
    }

    #[test]
    fn listing_returns_only_immediate_folders_for_destination_review() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        fs::create_dir_all(child.join("descendant")).unwrap();
        fs::write(root.path().join("file.txt"), "not a destination").unwrap();
        let cancel = AtomicBool::new(false);
        let listing = list(root.path(), true, &cancel).unwrap();
        assert_eq!(listing.children.len(), 1);
        assert_eq!(listing.files, [("file.txt".to_owned(), crate::file_icon_category(Path::new("file.txt")))]);
        let (path, expected) = &listing.children[0];
        assert_eq!(path, &child);
        assert!(file_identity(&child).unwrap().same_object(*expected));
    }
}
