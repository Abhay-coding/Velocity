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

use slint::{ComponentHandle, LogicalPosition, LogicalSize, ModelRc, SharedString, VecModel};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};

use crate::{
    file_jobs::{file_identity, Identity},
    preview, CascadePanel, FileDesk, WorkspaceWindow,
};

const DWELL: Duration = Duration::from_millis(75);
const MAX_DEPTH: usize = 8;
const MAX_CHILDREN: usize = 400;
const WIDTH: f32 = 252.;
const HEADER: f32 = 32.;
const ROW: f32 = 26.;
const FOOTER: f32 = 27.;
const GAP: f32 = 5.;
const MAX_ROWS: usize = 10;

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
    rows: usize,
    start: usize,
    contents: Option<Result<Listing, String>>,
    cancel: Arc<AtomicBool>,
}

struct Listing {
    folder: Identity,
    children: Vec<(PathBuf, Identity)>,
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
}

pub(super) enum Hit {
    Outside,
    Blocked,
    Folder(PathBuf, Identity),
}

impl Cascade {
    pub(super) fn clear(&mut self, ui: &WorkspaceWindow) {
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
            state.arm(shared, ui, at, path, 0, runtime);
        }
    }

    pub(super) fn hit(
        shared: &Arc<Mutex<Self>>,
        ui: &WorkspaceWindow,
        at: LogicalPosition,
        releasing: bool,
        runtime: &tokio::runtime::Handle,
    ) -> Hit {
        let mut state = shared.lock().unwrap();
        let Some(depth) = state
            .panels
            .iter()
            .rposition(|panel| panel.rect.contains(at))
        else {
            // Crossing the narrow gap between panels should never drop onto the view underneath.
            for panel in state.panels.iter().skip(1) {
                let bridge = Rect {
                    x: panel.rect.x - GAP,
                    width: panel.rect.width + GAP * 2.,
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
        if y >= HEADER + panel.rows as f32 * ROW && listing.children.len() > panel.rows {
            if !releasing
                && state
                    .last_page
                    .is_none_or(|last| last.elapsed() >= Duration::from_millis(200))
            {
                state.armed = None;
                state.panels.truncate(depth + 1);
                let panel = &mut state.panels[depth];
                let count = panel
                    .contents
                    .as_ref()
                    .and_then(|contents| contents.as_ref().ok())
                    .map_or(0, |listing| listing.children.len());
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
        let row = ((y - HEADER) / ROW).floor();
        let child = if row >= 0. && (row as usize) < panel.rows {
            listing.children.get(panel.start + row as usize).cloned()
        } else {
            None
        };
        let (target, identity) = child
            .clone()
            .unwrap_or_else(|| (panel.path.clone(), listing.folder));
        if releasing {
            return Hit::Folder(target, identity);
        }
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
            state.arm(shared, ui, at, child, depth + 1, runtime);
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
        at: LogicalPosition,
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
                    let parent = state.panels.last().map(|panel| panel.rect);
                    let (rect, rows) = place(size, at, parent);
                    state.panels.push(Panel {
                        path: path.clone(),
                        rect,
                        rows,
                        start: 0,
                        contents: None,
                        cancel: listing.clone(),
                    });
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

    fn paint(&self, ui: &WorkspaceWindow) {
        let panels: Vec<_> = self
            .panels
            .iter()
            .enumerate()
            .map(|(depth, panel)| {
                let (items, status, count) = match &panel.contents {
                    None => (Vec::new(), "Loading folders…".into(), 0),
                    Some(Err(error)) => (Vec::new(), SharedString::from(error.as_str()), 0),
                    Some(Ok(listing)) => {
                        let children = &listing.children;
                        let items = children
                            .iter()
                            .skip(panel.start)
                            .take(panel.rows)
                            .map(|(path, _)| SharedString::from(super::folder_name(path)))
                            .collect();
                        let label = if children.is_empty() {
                            "Drop here".into()
                        } else {
                            "".into()
                        };
                        (items, label, children.len())
                    }
                };
                CascadePanel {
                    x: panel.rect.x,
                    y: panel.rect.y,
                    width: panel.rect.width,
                    height: panel.rect.height,
                    title: super::folder_name(&panel.path).into(),
                    status,
                    rows: ModelRc::new(VecModel::from(items)),
                    page: if count > panel.rows {
                        format!(
                            "‹    {}–{} of {}    ›",
                            panel.start + 1,
                            (panel.start + panel.rows).min(count),
                            count
                        )
                        .into()
                    } else {
                        "".into()
                    },
                    selected: self
                        .highlight
                        .filter(|(level, _)| *level == depth)
                        .map_or(-1, |(_, row)| row as i32),
                }
            })
            .collect();
        ui.global::<FileDesk>()
            .set_cascade_panels(ModelRc::new(VecModel::from(panels)));
    }
}

fn place(size: LogicalSize, at: LogicalPosition, parent: Option<Rect>) -> (Rect, usize) {
    let width = WIDTH.min(size.width);
    let rows = (((size.height - 64. - HEADER - FOOTER) / ROW).floor() as usize).clamp(1, MAX_ROWS);
    let height = HEADER + rows as f32 * ROW + FOOTER;
    let right = parent.map_or(at.x, |rect| rect.x + rect.width) + GAP;
    let left = parent.map_or(at.x, |rect| rect.x) - GAP - width;
    let x = if right + width <= size.width {
        right
    } else if left >= 0. {
        left
    } else {
        parent.map_or(at.x, |rect| {
            if rect.x < size.width / 2. {
                rect.x + 24.
            } else {
                rect.x - 24.
            }
        })
    };
    (
        Rect {
            x: x.clamp(0., (size.width - width).max(0.)),
            y: (at.y - 12.).clamp(0., (size.height - height).max(0.)),
            width,
            height,
        },
        rows,
    )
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
    for entry in entries.take(4096) {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            break;
        }
        let entry = entry.map_err(|_| "Folder listing interrupted".to_owned())?;
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let Ok(data) = entry.metadata() else { continue };
        let attrs = data.file_attributes();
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
    Ok(Listing { folder, children })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_flips_at_a_right_edge_and_preserves_a_gap() {
        let size = LogicalSize::new(1000., 700.);
        let (right, _) = place(size, LogicalPosition::new(690., 500.), None);
        let (left, _) = place(size, LogicalPosition::new(820., 500.), Some(right));
        assert_eq!(left.x + left.width + GAP, right.x);
        assert!(left.y + left.height <= size.height);
    }

    #[test]
    fn four_panels_fit_in_a_wide_workspace() {
        let size = LogicalSize::new(1280., 720.);
        let at = LogicalPosition::new(30., 160.);
        let mut parent: Option<Rect> = None;
        for _ in 0..4 {
            let (panel, _) = place(size, at, parent);
            if let Some(previous) = parent {
                assert!(panel.x >= previous.x + previous.width + GAP);
            }
            assert!(panel.x + panel.width <= size.width);
            parent = Some(panel);
        }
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
        let (path, expected) = &listing.children[0];
        assert_eq!(path, &child);
        assert!(file_identity(&child).unwrap().same_object(*expected));
    }
}
