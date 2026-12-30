use std::{
    collections::HashSet,
    fs, io,
    os::windows::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};
use velocity_core::index_provider::SearchResults;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use crate::phones::Room;
use crate::{commands::Marks, format_bytes, format_timestamp, WorkspaceRow};

use super::{archive::{Lock, Summary}, panes::{self, Aim, Area}};
#[cfg(test)]
use super::panes::Side;

/// More rows than this are cut off, and the pane says so.
pub(super) const MAX_ITEMS: usize = 100_000;
/// A filter over subfolders stops looking after this many items.
const MAX_SCAN: usize = 500_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ReadKey {
    pub tab: i32,
    pub pane: u64,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Location {
    Folder { path: PathBuf },
    Indexed,
    Computer,
    /// The page with pins, recent places and drives.
    Home,
    Namespace { name: String, address: String },
    Tag { id: u32, name: String },
    /// A folder inside an archive. `inside` goes on through archives in the archive.
    Archive { path: PathBuf, inside: String },
    /// A place on a phone, written as `phones` describes.
    Phone { path: PathBuf },
}

impl Location {
    pub fn folder(path: PathBuf) -> Self {
        Self::Folder { path }
    }
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Folder { path } => Some(path),
            Self::Indexed | Self::Computer | Self::Home | Self::Namespace { .. } | Self::Tag { .. } | Self::Archive { .. } | Self::Phone { .. } => None,
        }
    }

    pub fn phone(&self) -> Option<&Path> {
        match self {
            Self::Phone { path } => Some(path),
            _ => None,
        }
    }

    pub fn archive(&self) -> Option<(&Path, &str)> {
        match self {
            Self::Archive { path, inside } => Some((path, inside)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Default, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ViewMode {
    #[default]
    Details,
    Grid,
    Compact,
    Columns,
    Thumbnails,
    Photos,
}

impl ViewMode {
    pub fn number(self) -> i32 {
        self as i32
    }

    pub fn from_number(number: i32) -> Self {
        [Self::Details, Self::Grid, Self::Compact, Self::Columns, Self::Thumbnails, Self::Photos]
            .into_iter()
            .find(|mode| mode.number() == number)
            .unwrap_or_default()
    }

    /// Items stand side by side and may show a picture.
    pub fn tiled(self) -> bool {
        matches!(self, Self::Grid | Self::Thumbnails | Self::Photos)
    }
}

#[derive(Clone, Copy, Default, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SortBy {
    #[default]
    Name,
    Modified,
    Size,
    Type,
    /// These two only exist in archives.
    Packed,
    Saved,
    Created,
}

impl SortBy {
    const ALL: [Self; 7] = [Self::Name, Self::Modified, Self::Size, Self::Type, Self::Packed, Self::Saved, Self::Created];

    pub fn number(self) -> i32 {
        self as i32
    }

    /// Files and folders lie between each other, under headings such as Today.
    pub fn is_date(self) -> bool {
        matches!(self, Self::Modified | Self::Created)
    }

    pub fn from_number(number: i32) -> Self {
        Self::ALL.into_iter().find(|sort| sort.number() == number).unwrap_or_default()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct ViewSettings {
    pub mode: ViewMode,
    pub sort: SortBy,
    pub grouped: bool,
    pub date: bool,
    pub created: bool,
    pub size: bool,
    pub kind: bool,
    /// Width of a thumbnail before Windows scaling.
    pub tile: u32,
    pub folder_sizes: bool,
    pub category: Category,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Category {
    #[default]
    All,
    Folders,
    Images,
    Documents,
    Videos,
    Audio,
    Archives,
    Other,
}

impl Category {
    pub fn from_number(number: i32) -> Self {
        [Self::All, Self::Folders, Self::Images, Self::Documents, Self::Videos, Self::Audio, Self::Archives, Self::Other]
            .get(number as usize).copied().unwrap_or_default()
    }

    fn of(path: &Path, folder: bool) -> Self {
        use velocity_core::file_kind::FileKind;
        if folder { return Self::Folders; }
        let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_ascii_lowercase();
        let has = |kind: FileKind| kind.extensions().contains(&extension.as_str());
        if has(FileKind::Image) { Self::Images }
        else if [FileKind::Pdf, FileKind::Document, FileKind::Spreadsheet, FileKind::Presentation].into_iter().any(has) { Self::Documents }
        else if has(FileKind::Video) { Self::Videos }
        else if has(FileKind::Audio) { Self::Audio }
        else if has(FileKind::Archive) { Self::Archives }
        else { Self::Other }
    }
}

pub(super) const TILE_RANGE: std::ops::RangeInclusive<u32> = 96..=320;

impl Default for ViewSettings {
    fn default() -> Self {
        Self {
            mode: ViewMode::Details,
            sort: SortBy::Name,
            grouped: false,
            date: true,
            created: false,
            size: true,
            kind: true,
            tile: 168,
            folder_sizes: false,
            category: Category::All,
        }
    }
}

pub(super) struct ReadRequest {
    pub key: ReadKey,
    pub view: Visit,
    pub descending: bool,
    pub layout: ViewSettings,
    pub cancelled: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(super) struct Entry {
    pub path: PathBuf,
    pub row: WorkspaceRow,
    pub shell: bool,
    pub modified: Option<u64>,
    pub created: Option<u64>,
    pub size: Option<u64>,
    /// What it takes in its archive.
    pub packed: Option<u64>,
}

impl Entry {
    pub fn set_created(&mut self, data: &fs::Metadata) {
        self.created = data.created().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok()).map(|time| time.as_secs());
        self.row.created = self.created.map(format_timestamp).unwrap_or_default().into();
    }

    /// How much smaller an archive made it, in percent.
    pub fn saved(&self) -> Option<u64> {
        let (size, packed) = self.size.zip(self.packed)?;
        (size > 0).then(|| (u128::from(size.saturating_sub(packed)) * 100 / u128::from(size)) as u64)
    }
}

#[derive(Default)]
pub(super) struct Listing {
    pub entries: Vec<Entry>,
    pub partial: bool,
    /// How many hidden items were left out.
    pub hidden: usize,
    pub siblings: Vec<Entry>,
    pub archive: Option<Summary>,
    /// Of the phone storage that is listed.
    pub room: Option<Room>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Visit {
    pub location: Location,
    pub query: String,
    pub recursive: bool,
    #[serde(default)]
    pub limits: super::folder_tools::Limits,
    pub selected: Option<PathBuf>,
    #[serde(default)]
    pub marks: Marks,
    pub scroll: f32,
    /// Results of the search box. The visit before it is where the search began.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub searching: bool,
}

impl Visit {
    fn new(location: Location) -> Self {
        Self {
            location,
            query: String::new(),
            recursive: false,
            limits: Default::default(),
            selected: None,
            marks: Marks::default(),
            scroll: 0.,
            searching: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct PaneSnapshot {
    pub history: Vec<Visit>,
    pub current: usize,
    pub descending: bool,
    #[serde(default)]
    pub layout: ViewSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_folder_layout: Option<(ViewSettings, bool)>,
    /// The other tabs of this pane, and where the shown one stands among them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub behind: Vec<PaneSnapshot>,
    #[serde(default)]
    pub place: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct TabSnapshot {
    pub panes: Vec<PaneSnapshot>,
    pub split: bool,
    pub active: usize,
    /// The panes were two tabs before.
    #[serde(default)]
    pub joined: bool,
    #[serde(default)]
    pub arrangement: PaneLayout,
    /// Where the panes are after they were docked or resized. Empty while the arrangement says it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub areas: Vec<Area>,
}

pub(super) const MAX_PANES: usize = 4;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PaneLayout {
    #[default]
    Automatic,
    Columns,
    Rows,
    Three,
    Quad,
}

impl PaneLayout {
    pub fn count(self, split: bool) -> usize {
        if !split { return 1; }
        match self {
            Self::Three => 3,
            Self::Quad => 4,
            _ => 2,
        }
    }

    pub fn from_choice(choice: i32) -> Option<Self> {
        [Self::Automatic, Self::Columns, Self::Rows, Self::Three, Self::Quad]
            .get(usize::try_from(choice).ok()?).copied()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub tabs: Vec<TabSnapshot>,
    pub active: usize,
}

pub(super) struct Pane {
    id: u64,
    generation: u64,
    pending: Option<Arc<AtomicBool>>,
    started: bool,
    pub index_revision: u64,
    history: Vec<Visit>,
    current: usize,
    pub descending: bool,
    pub layout: ViewSettings,
    base_folder_layout: Option<(ViewSettings, bool)>,
    pub entries: Vec<Entry>,
    pub siblings: Vec<Entry>,
    pub partial: bool,
    pub hidden: usize,
    pub problem: String,
    /// What is known about the archive that this pane shows.
    pub archive: Option<Summary>,
    pub room: Option<Room>,
    pub lock: Option<Lock>,
    /// The order of the folders around the open archive.
    outside: Option<(SortBy, bool)>,
    anchor: Option<PathBuf>,
    // Set when a file operation left new items here. True starts renaming the first one.
    pub arrival: Option<bool>,
    /// The folder is being read since before new items arrived, so that list may lack some of them.
    outdated: bool,
    /// The other tabs of this pane, and where this one stands among them.
    pub behind: Vec<Pane>,
    pub place: usize,
}

impl Pane {
    pub fn restore(id: u64, snapshot: PaneSnapshot) -> Self {
        Self {
            id,
            generation: 0,
            pending: None,
            started: false,
            index_revision: 0,
            history: snapshot.history,
            current: snapshot.current,
            descending: snapshot.descending,
            layout: snapshot.layout,
            base_folder_layout: snapshot.base_folder_layout,
            entries: vec![],
            siblings: vec![],
            partial: false,
            hidden: 0,
            problem: String::new(),
            archive: None,
            room: None,
            lock: None,
            outside: None,
            anchor: None,
            arrival: None,
            outdated: false,
            behind: vec![],
            place: snapshot.place,
        }
    }

    /// Every tab of this pane in order, and which one is shown.
    fn spread(mut self) -> (Vec<Pane>, usize) {
        let mut all = std::mem::take(&mut self.behind);
        let shown = self.place.min(all.len());
        all.insert(shown, self);
        (all, shown)
    }

    fn stack(mut all: Vec<Pane>, shown: usize) -> Pane {
        let mut front = all.remove(shown);
        all.iter_mut().for_each(Pane::reread);
        (front.behind, front.place) = (all, shown);
        front
    }

    pub fn tabs(&self) -> impl Iterator<Item = &Pane> {
        let place = self.place.min(self.behind.len());
        self.behind[..place].iter().chain(std::iter::once(self)).chain(&self.behind[place..])
    }

    pub fn snapshot(&self) -> PaneSnapshot {
        PaneSnapshot {
            history: self.history.clone(),
            current: self.current,
            descending: self.descending,
            layout: self.layout.clone(),
            base_folder_layout: self.base_folder_layout.clone(),
            behind: self.behind.iter().map(Pane::snapshot).collect(),
            place: self.place,
        }
    }

    /// A snapshot without selections and with a short history.
    fn brief(&self) -> PaneSnapshot {
        let first = self.current.saturating_sub(14);
        let history = self.history[first..].iter().take(20).map(|visit| Visit {
            location: visit.location.clone(),
            query: visit.query.clone(),
            recursive: visit.recursive,
            limits: visit.limits.clone(),
            selected: visit.selected.clone(),
            marks: Marks::default(),
            scroll: visit.scroll,
            searching: visit.searching,
        });
        PaneSnapshot {
            history: history.collect(),
            current: self.current - first,
            descending: self.descending,
            layout: self.layout.clone(),
            base_folder_layout: self.base_folder_layout.clone(),
            behind: self.behind.iter().map(Pane::brief).collect(),
            place: self.place,
        }
    }

    pub fn view(&self) -> &Visit {
        &self.history[self.current]
    }
    /// The place whose contents the search box can look through, if it has any.
    pub fn searchable_place(&self) -> Option<&Location> {
        let origin = if self.view().searching { self.current.checked_sub(1)? } else { self.current };
        Some(&self.history[origin].location)
            .filter(|place| matches!(place, Location::Folder { .. } | Location::Archive { .. } | Location::Phone { .. }))
    }

    /// Shows what matches `text`. Typing on changes the same visit, so that Back leaves the search.
    pub fn search(&mut self, text: String, everywhere: bool) -> bool {
        if text.trim().is_empty() {
            return self.leave_search();
        }
        let place = self.searchable_place().filter(|_| !everywhere).cloned();
        let mut next = Visit::new(place.unwrap_or(Location::Indexed));
        next.recursive = next.location != Location::Indexed;
        next.query = text;
        let view = self.view();
        if (&view.location, &view.query, view.recursive) == (&next.location, &next.query, next.recursive) {
            return false;
        }
        let replaces = view.searching || view.location == Location::Indexed;
        next.searching = view.searching || !replaces;
        if replaces {
            self.history.truncate(self.current);
            self.history.push(next);
        } else {
            self.layout.category = Category::All;
            self.push(next);
        }
        true
    }

    /// Goes back to where the search began.
    pub fn leave_search(&mut self) -> bool {
        if self.view().searching && self.current > 0 {
            self.history.truncate(self.current);
            self.current -= 1;
            return true;
        }
        self.view().location == Location::Indexed && !std::mem::take(&mut self.history[self.current].query).is_empty()
    }

    pub fn clear_filter(&mut self) -> bool {
        if self.view().searching {
            return self.leave_search();
        }
        let view = self.view();
        if view.query.is_empty() && !view.recursive && view.limits == Default::default() {
            return false;
        }
        if let Some(index) = self.history[..self.current].iter().rposition(|visit| {
            visit.location == view.location && visit.query.is_empty() && !visit.recursive && visit.limits == Default::default()
        }) {
            self.current = index;
        } else {
            self.push(Visit::new(view.location.clone()));
        }
        true
    }

    pub fn filter(&mut self, query: String, recursive: bool) -> bool {
        let view = self.view();
        let recursive = recursive && (view.location.path().is_some() || view.location.archive().is_some() || view.location.phone().is_some());
        if query.is_empty() && !recursive && view.limits == Default::default() {
            return self.clear_filter();
        }
        if query == view.query && recursive == view.recursive {
            return false;
        }
        let mut next = Visit::new(view.location.clone());
        next.query = query;
        next.recursive = recursive;
        next.limits = view.limits.clone();
        if view.searching {
            next.searching = true;
            self.history.truncate(self.current);
            self.history.push(next);
            return true;
        }
        self.push(next);
        true
    }

    pub fn highlight(&mut self, path: PathBuf) {
        self.history[self.current].selected = Some(path);
    }

    pub fn set_filter(&mut self, query: String, recursive: bool, category: Category, limits: super::folder_tools::Limits) -> bool {
        if self.view().location.path().is_none() { return false; }
        let mut next = Visit::new(self.view().location.clone());
        next.query = query;
        next.recursive = recursive;
        next.limits = limits;
        self.layout.category = category;
        self.push(next);
        true
    }

    pub fn apply_folder_view(&mut self) {
        if let Some((mut layout, descending)) = self.view().location.path().and_then(super::folder_tools::view) {
            if let Some((sort, descending)) = self.outside.take() {
                (self.layout.sort, self.descending) = (sort, descending);
            }
            self.base_folder_layout.get_or_insert_with(|| (self.layout.clone(), self.descending));
            layout.category = self.layout.category;
            self.layout = layout;
            self.descending = descending;
        } else if let Some((mut layout, descending)) = self.base_folder_layout.take() {
            layout.category = self.layout.category;
            self.layout = layout;
            self.descending = descending;
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn scroll(&self) -> f32 {
        self.history[self.current].scroll
    }
    /// An answer for the tab it was in would not find it any more.
    fn reread(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.store(true, Ordering::Relaxed);
            self.started = false;
        }
    }

    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }
    pub fn needs_read(&self) -> bool {
        !self.started
    }
    pub fn can_back(&self) -> bool {
        self.current > 0
    }
    pub fn can_forward(&self) -> bool {
        self.current + 1 < self.history.len()
    }

    pub fn selected(&self) -> Option<usize> {
        self.find(self.history[self.current].selected.as_ref()?)
    }

    fn find(&self, path: &Path) -> Option<usize> {
        // The same text is the same path, and comparing text is far quicker than comparing folder by folder.
        self.entries.iter().position(|entry| entry.path.as_os_str() == path.as_os_str())
            .or_else(|| self.entries.iter().position(|entry| entry.path == path))
    }

    pub fn set_scroll(&mut self, scroll: f32) {
        self.history[self.current].scroll = scroll.max(0.);
    }

    pub fn select(&mut self, index: usize) {
        self.history[self.current].selected =
            self.entries.get(index).map(|entry| entry.path.clone());
    }

    // Right-click keeps the marked group only when the target belongs to it.
    pub fn select_for_menu(&mut self, index: usize) -> bool {
        let Some(entry) = self.entries.get(index) else {
            return false;
        };
        let visit = &mut self.history[self.current];
        if !visit.marks.contains(&entry.path) {
            visit.marks = Marks::default();
        }
        visit.selected = Some(entry.path.clone());
        true
    }

    // Plain clicks replace the selection, Ctrl adds or removes one item, and Shift extends it.
    pub fn pick(&mut self, index: usize, toggle: bool, range: bool) {
        let Some(path) = self.entries.get(index).map(|entry| entry.path.clone()) else {
            self.clear_selection();
            return;
        };
        let cursor = self.selected();
        let anchor = self
            .anchor
            .as_ref()
            .and_then(|anchor| self.find(anchor))
            .or(cursor)
            .unwrap_or(index);
        let visit = &mut self.history[self.current];
        if range {
            visit.marks = Marks::default();
            for entry in &self.entries[anchor.min(index)..=anchor.max(index)] {
                visit.marks.insert(&entry.path);
            }
            self.anchor = Some(self.entries[anchor].path.clone());
            visit.selected = Some(path);
            return;
        }
        if toggle {
            if visit.marks.count() == 0 {
                if let Some(cursor) = cursor {
                    visit.marks.insert(&self.entries[cursor].path);
                }
            }
            visit.marks.toggle(&path);
            visit.selected = if visit.marks.contains(&path) {
                Some(path.clone())
            } else {
                visit.marks.last().cloned()
            };
        } else {
            visit.marks = Marks::default();
            visit.selected = Some(path.clone());
        }
        self.anchor = Some(path);
    }

    /// Selects items that the next listing is about to contain.
    pub fn expect(&mut self, paths: Vec<PathBuf>, rename: bool) {
        self.clear_selection();
        let visit = &mut self.history[self.current];
        visit.selected = paths.first().cloned();
        if paths.len() > 1 {
            paths.iter().for_each(|path| visit.marks.insert(path));
        }
        self.arrival = visit.selected.is_some().then_some(rename);
        self.outdated = self.loading();
    }

    pub fn selection_mut(&mut self) -> (&mut Marks, &mut Option<PathBuf>) {
        let visit = &mut self.history[self.current];
        (&mut visit.marks, &mut visit.selected)
    }

    pub fn set_anchor(&mut self, anchor: Option<PathBuf>) {
        self.anchor = anchor;
    }

    pub fn clear_selection(&mut self) {
        let visit = &mut self.history[self.current];
        visit.marks = Marks::default();
        visit.selected = None;
        self.anchor = None;
    }

    pub fn invert_selection(&mut self) {
        let single = self.view().marks.count() == 0;
        let cursor = self.selected();
        let visit = &mut self.history[self.current];
        let before = std::mem::take(&mut visit.marks);
        let mut left = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let was = if single { cursor == Some(index) } else { before.contains(&entry.path) };
            if !was {
                left.push(&entry.path);
            }
        }
        visit.selected = left.first().map(|path| (*path).clone());
        // One item is simply selected, as after a click.
        if left.len() > 1 {
            left.into_iter().for_each(|path| visit.marks.insert(path));
        }
        self.anchor = None;
    }

    pub fn select_all(&mut self) {
        let cursor = self.selected().unwrap_or(0);
        let visit = &mut self.history[self.current];
        visit.marks = Marks::default();
        for entry in &self.entries {
            visit.marks.insert(&entry.path);
        }
        visit.selected = self.entries.get(cursor).map(|entry| entry.path.clone());
    }

    /// Files and folders that an action applies to: the marked group, or else the current item.
    pub fn chosen(&self) -> Vec<PathBuf> {
        self.chosen_where(|entry| !entry.shell)
    }

    fn chosen_where(&self, suits: impl Fn(&Entry) -> bool) -> Vec<PathBuf> {
        let marks = &self.view().marks;
        // One plain selected item needs no list of the whole folder, and a few marked ones need a short list.
        let few = marks.count() < self.entries.len() / 4;
        let listed: HashSet<_> = if marks.count() == 0 { HashSet::new() } else {
            self.entries.iter().filter(|entry| suits(entry) && (!few || marks.contains(&entry.path))).map(|entry| entry.path.as_path()).collect()
        };
        let cursor = self.selected().map(|index| &self.entries[index]).filter(|entry| suits(entry)).map(|entry| entry.path.as_path());
        marks.paths(|path| listed.contains(path), cursor)
    }

    /// Selected items that are no files on a drive, such as those in the Recycle Bin or an archive.
    pub fn chosen_items(&self) -> Vec<PathBuf> {
        self.chosen_where(|_| true)
    }

    /// Finds the next item whose name starts with the typed text, wrapping at the end.
    pub fn jump(&self, typed: &str) -> Option<usize> {
        let typed = typed.to_lowercase();
        let first = typed.chars().next()?;
        let cursor = self.selected();
        let find = |prefix: &str, start: usize| {
            let count = self.entries.len();
            (0..count).map(|step| (start + step) % count).find(|&index| {
                begins(&self.entries[index].row.name, prefix)
            })
        };
        let next = cursor.map_or(0, |index| index + 1);
        if typed.chars().nth(1).is_none() {
            return find(&typed, next);
        }
        find(&typed, cursor.unwrap_or(0)).or_else(|| {
            // Repeating one letter steps through the names that begin with it.
            typed
                .chars()
                .all(|letter| letter == first)
                .then(|| find(&first.to_string(), next))
                .flatten()
        })
    }

    pub fn toggle_mark(&mut self, index: usize) {
        if let Some(entry) = self.entries.get(index) {
            self.history[self.current].marks.toggle(&entry.path);
        }
    }

    pub fn visit(&mut self, path: PathBuf) {
        self.visit_location(Location::folder(path));
    }

    pub fn visit_location(&mut self, location: Location) {
        if self.view().location != location
            || !self.view().query.is_empty()
            || self.view().recursive
            || self.view().limits != Default::default()
        {
            self.push(Visit::new(location));
        }
    }

    fn push(&mut self, visit: Visit) {
        self.history.truncate(self.current + 1);
        self.history.push(visit);
        if self.history.len() > 100 {
            self.history.remove(0);
        }
        self.current = self.history.len() - 1;
    }

    pub fn back(&mut self) -> bool {
        if !self.can_back() {
            return false;
        }
        self.current -= 1;
        true
    }

    pub fn forward(&mut self) -> bool {
        if !self.can_forward() {
            return false;
        }
        self.current += 1;
        true
    }

    pub fn key(&self, tab: i32) -> ReadKey {
        ReadKey {
            tab,
            pane: self.id,
            generation: self.generation,
        }
    }

    pub fn read(&mut self, tab: i32) -> ReadRequest {
        self.begin_read(tab, false)
    }

    pub fn reload_index(&mut self, tab: i32, revision: u64) -> ReadRequest {
        self.index_revision = revision;
        self.begin_read(tab, true)
    }

    fn begin_read(&mut self, tab: i32, preserve: bool) -> ReadRequest {
        self.cancel();
        self.started = true;
        self.generation += 1;
        if !preserve {
            self.entries.clear();
            self.siblings.clear();
            self.archive = None;
        }
        self.lock = None;
        if self.view().location.archive().is_some() {
            if self.outside.is_none() {
                self.outside = Some((self.layout.sort, self.descending));
                // Dates in an archive are often old or missing.
                if self.layout.sort.is_date() {
                    (self.layout.sort, self.descending) = (SortBy::Name, false);
                }
            }
        } else {
            if let Some((sort, descending)) = self.outside.take() {
                (self.layout.sort, self.descending) = (sort, descending);
            }
            if matches!(self.layout.sort, SortBy::Packed | SortBy::Saved) {
                self.layout.sort = SortBy::Size;
            }
        }
        self.problem.clear();
        self.partial = false;
        self.hidden = 0;
        self.outdated = false;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.pending = Some(cancelled.clone());
        ReadRequest {
            key: self.key(tab),
            view: self.view().clone(),
            descending: self.descending,
            layout: self.layout.clone(),
            cancelled,
        }
    }

    fn cancel(&mut self) {
        if let Some(cancelled) = self.pending.take() {
            cancelled.store(true, Ordering::Release);
        }
    }
}

/// Whether the lowercase form of `name` starts with `prefix`, which is lowercase already.
fn begins(name: &str, prefix: &str) -> bool {
    match name.as_bytes().get(..prefix.len()) {
        // Plain letters change their case one by one, so no copy is needed.
        Some(start) if start.is_ascii() => start.eq_ignore_ascii_case(prefix.as_bytes()),
        None if name.is_ascii() => false,
        _ => name.to_lowercase().starts_with(prefix),
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(super) struct Tab {
    pub id: i32,
    pub panes: Vec<Pane>,
    pub active: usize,
    pub split: bool,
    pub joined: bool,
    pub arrangement: PaneLayout,
    pub areas: Vec<Area>,
}

impl Tab {
    pub fn visible(&self) -> usize {
        self.arrangement.count(self.split)
    }

    /// Where the panes are. `rows` says which way an automatic split goes now.
    pub fn areas(&self, rows: bool) -> Vec<Area> {
        let count = self.visible();
        if self.areas.len() == count {
            return self.areas.clone();
        }
        let (half, beside) = (0.5, [[0., 0., 0.5, 1.], [0.5, 0., 0.5, 1.]]);
        match self.arrangement {
            _ if count == 1 => vec![panes::WHOLE],
            PaneLayout::Three => vec![beside[0], [half, 0., half, half], [half, half, half, half]],
            PaneLayout::Quad => vec![[0., 0., half, half], [half, 0., half, half], [0., half, half, half], [half, half, half, half]],
            PaneLayout::Rows => vec![[0., 0., 1., half], [0., half, 1., half]],
            PaneLayout::Automatic if rows => vec![[0., 0., 1., half], [0., half, 1., half]],
            _ => beside.to_vec(),
        }
    }

    /// Puts the panes in the order they are read in and keeps the active one.
    fn arrange_as(&mut self, areas: Vec<Area>) {
        let order = panes::order(&areas);
        let mut panes: Vec<_> = self.panes.drain(..).map(Some).collect();
        self.panes = order.iter().filter_map(|&slot| panes.get_mut(slot)?.take()).collect();
        self.panes.extend(panes.into_iter().flatten());
        self.active = order.iter().position(|&slot| slot == self.active).unwrap_or(0);
        self.areas = order.into_iter().map(|slot| areas[slot]).collect();
        self.split = true;
        self.arrangement = match self.areas.len() {
            4 => PaneLayout::Quad,
            3 => PaneLayout::Three,
            _ if self.areas[1][1] > 0.01 => PaneLayout::Rows,
            _ => PaneLayout::Columns,
        };
    }

    /// Takes a whole pane out of a split. One that stays alone is no split any more.
    fn take_pane(&mut self, slot: usize) -> Pane {
        let areas = panes::close(&self.areas(false), slot);
        let pane = self.panes.remove(slot);
        if self.active > slot || self.active == areas.len() {
            self.active = self.active.saturating_sub(1);
        }
        if areas.len() > 1 {
            self.arrange_as(areas);
        } else {
            (self.active, self.split, self.joined) = (0, false, false);
            self.areas.clear();
            self.arrangement = PaneLayout::Automatic;
        }
        pane
    }

    pub fn active(&self) -> &Pane {
        &self.panes[self.active]
    }
    pub fn active_mut(&mut self) -> &mut Pane {
        &mut self.panes[self.active]
    }
    pub fn snapshot(&self) -> TabSnapshot {
        TabSnapshot {
            panes: self.panes.iter().map(Pane::snapshot).collect(),
            split: self.split,
            active: self.active,
            joined: self.joined,
            arrangement: self.arrangement,
            areas: self.areas.clone(),
        }
    }
}

impl Tab {
    pub fn brief(&self) -> TabSnapshot {
        TabSnapshot {
            panes: self.panes.iter().map(Pane::brief).collect(),
            split: self.split,
            active: self.active,
            joined: self.joined,
            arrangement: self.arrangement,
            areas: self.areas.clone(),
        }
    }
}

impl TabSnapshot {
    pub fn at(location: Location) -> Self {
        // Names say more than dates in an archive.
        let (sort, descending) = if location.archive().is_some() { (SortBy::Name, false) } else { (SortBy::Modified, true) };
        let default = (ViewSettings { sort, ..ViewSettings::default() }, descending);
        let saved = location.path().and_then(super::folder_tools::view);
        let base_folder_layout = saved.as_ref().map(|_| default.clone());
        let (mut layout, descending) = saved.unwrap_or(default);
        layout.category = Category::All;
        Self {
            panes: vec![PaneSnapshot {
                history: vec![Visit::new(location)],
                current: 0,
                descending,
                layout,
                base_folder_layout,
                behind: vec![],
                place: 0,
            }],
            split: false,
            active: 0,
            joined: false,
            arrangement: PaneLayout::Automatic,
            areas: vec![],
        }
    }
}

/// What is dragged: a tab of the window, or one tab of a pane.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Grip {
    Tab(i32),
    Pane { slot: usize, index: usize },
}

/// Where it is dropped: among the tabs of the window, among those of a pane, or on the panes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Spot {
    Top(usize),
    Strip(usize, usize),
    At(Aim),
}

#[derive(Default)]
pub(super) struct Workspace {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub closed: Vec<TabSnapshot>,
    next_id: u64,
}

impl Workspace {
    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Every archive that a tab shows or can go back to.
    pub fn archives(&self) -> impl Iterator<Item = &Path> {
        let panes = self.tabs.iter().flat_map(|tab| &tab.panes).flat_map(Pane::tabs);
        panes.flat_map(|pane| &pane.history).filter_map(|visit| Some(visit.location.archive()?.0))
    }

    pub fn close_all(&mut self) {
        self.closed
            .extend(self.tabs.drain(..).map(|tab| tab.snapshot()));
        self.trim_closed();
        self.active = 0;
    }

    pub fn active(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }
    pub fn active_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    pub fn new_tab(&mut self, snapshot: TabSnapshot) {
        let id = self.id() as i32;
        let panes = snapshot.panes.into_iter().map(|pane| self.pane(pane)).collect();
        self.tabs.push(Tab {
            areas: snapshot.areas,
            id,
            panes,
            split: snapshot.split,
            active: snapshot.active,
            joined: snapshot.joined,
            arrangement: snapshot.arrangement,
        });
        self.active = self.tabs.len() - 1;
    }

    fn pane(&mut self, mut snapshot: PaneSnapshot) -> Pane {
        let behind = std::mem::take(&mut snapshot.behind);
        let mut pane = Pane::restore(self.id(), snapshot);
        pane.behind = behind.into_iter().map(|tab| self.pane(tab)).collect();
        pane
    }

    pub fn activate(&mut self, id: i32) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
            self.active = index;
        }
    }

    /// What the keyboard works on: the tab, the pane and the step in its history.
    pub fn place(&self) -> Option<(i32, u64, usize, Location, String)> {
        let tab = self.active()?;
        let pane = tab.active();
        Some((tab.id, pane.id, pane.current, pane.view().location.clone(), pane.view().query.clone()))
    }

    pub fn cycle(&mut self, backwards: bool) {
        let count = self.tabs.len();
        if count != 0 {
            self.active = (self.active + if backwards { count - 1 } else { 1 }) % count;
        }
    }

    pub fn move_tab(&mut self, left: bool) {
        let to = if left {
            self.active.checked_sub(1)
        } else {
            self.active.checked_add(1)
        };
        if let Some(to) = to.filter(|&to| to < self.tabs.len()) {
            self.tabs.swap(self.active, to);
            self.active = to;
        }
    }

    pub fn remove(&mut self, id: i32) -> Option<TabSnapshot> {
        let index = self.tabs.iter().position(|tab| tab.id == id)?;
        let removed = self.tabs.remove(index).snapshot();
        if index < self.active || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        Some(removed)
    }

    pub fn close(&mut self, id: i32) {
        if let Some(tab) = self.remove(id) {
            self.closed.push(tab);
            self.trim_closed();
        }
    }

    fn trim_closed(&mut self) {
        let oldest = self.closed.len().saturating_sub(20);
        self.closed.drain(..oldest);
    }

    /// The tabs of a pane as tabs of the window, from `index` on.
    fn insert_at(&mut self, index: usize, pane: Pane) {
        for (step, mut pane) in pane.spread().0.into_iter().enumerate() {
            pane.reread();
            let id = self.id() as i32;
            self.tabs.insert(index + step, Tab { id, panes: vec![pane], active: 0, split: false, joined: false, arrangement: PaneLayout::Automatic, areas: vec![] });
        }
    }

    /// The tabs of a pane that is alone stand at the top of the window.
    fn loosen(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index).filter(|tab| !tab.split && !tab.panes[0].behind.is_empty()) else { return };
        let (mut all, shown) = tab.panes.remove(0).spread();
        let after = all.split_off(shown + 1);
        tab.panes.insert(0, all.pop().unwrap());
        for pane in after.into_iter().rev() {
            self.insert_at(index + 1, pane);
        }
        let count = all.len();
        for pane in all.into_iter().rev() {
            self.insert_at(index, pane);
        }
        if self.active >= index {
            self.active += count;
        }
    }

    /// Shows another tab beside the active one. A pane that has to make room becomes a tab.
    pub fn join(&mut self, id: i32) -> bool {
        let Some(target) = self.active().map(|tab| tab.id).filter(|&target| target != id) else { return false };
        let Some(other) = self.tabs.iter().position(|tab| tab.id == id) else { return false };
        if self.tabs[other].panes.len() > 2 || self.active().is_some_and(|tab| tab.panes.len() > 2) {
            return false;
        }
        let mut moved = if self.tabs[other].split {
            let slot = self.tabs[other].active;
            let pane = self.tabs[other].take_pane(slot);
            self.loosen(other);
            pane
        } else {
            self.tabs.remove(other).panes.remove(0)
        };
        moved.reread();
        self.activate(target);
        let index = self.active;
        let tab = &mut self.tabs[index];
        let displaced = if tab.panes.len() > 1 { tab.panes.pop().filter(|_| tab.split) } else { None };
        tab.panes.push(moved);
        (tab.active, tab.split, tab.joined) = (1, true, true);
        tab.arrangement = PaneLayout::Automatic;
        tab.areas.clear();
        if let Some(pane) = displaced {
            self.insert_at(index + 1, pane);
        }
        true
    }

    /// Back to one pane. What was a tab before is one again.
    pub fn unsplit(&mut self) {
        let index = self.active;
        let Some(tab) = self.tabs.get_mut(index).filter(|tab| tab.split) else { return };
        let (shown, visible) = (tab.active, tab.visible());
        (tab.split, tab.active) = (false, 0);
        tab.areas.clear();
        if !std::mem::take(&mut tab.joined) && tab.panes.iter().all(|pane| pane.behind.is_empty()) {
            return;
        }
        tab.panes.truncate(visible);
        let others = tab.panes.split_off(1);
        let id = others.get(shown.wrapping_sub(1)).map(|pane| pane.id);
        for pane in others.into_iter().rev() {
            self.insert_at(index + 1, pane);
        }
        self.loosen(index);
        if let Some(at) = id.and_then(|id| self.tabs.iter().position(|tab| tab.panes[0].id == id)) {
            self.active = at;
        }
    }

    /// The tab that takes in what is dragged, or none if it cannot go there.
    fn host(&self, grip: Grip, copy: bool) -> Option<(usize, bool)> {
        match grip {
            Grip::Tab(id) if self.active()?.id == id => {
                let tab = self.active()?;
                if tab.split { return None; }
                // The tab leaves what is on the screen, so its neighbor shows up beside it.
                if copy || self.tabs.len() == 1 { return Some((self.active, true)); }
                Some((if self.active > 0 { self.active - 1 } else { 1 }, false))
            }
            _ => Some((self.active, copy)),
        }
    }

    /// Where the panes would be after a drop, and where the dragged one would be among them. Nothing changes yet.
    pub fn plan(&self, grip: Grip, aim: Aim, copy: bool, rows: bool) -> Option<Vec<Area>> {
        let (host, copy) = self.host(grip, copy)?;
        let tab = self.tabs.get(host)?;
        let mut areas = tab.areas(rows);
        let mut aim = aim;
        if host != self.active || matches!(grip, Grip::Tab(id) if id == tab.id) {
            aim = match aim {
                Aim::Beside(_, side) | Aim::Along(side) => Aim::Along(side),
                Aim::Into(_) => return None,
            };
        }
        if let Aim::Into(slot) = aim {
            return (slot < areas.len() && !matches!(grip, Grip::Pane { slot: from, .. } if from == slot)).then_some(areas);
        }
        if let Grip::Pane { slot, .. } = grip {
            if !copy && tab.panes.get(slot)?.behind.is_empty() {
                aim = match aim {
                    Aim::Beside(at, _) if at == slot => return None,
                    aim => aim,
                };
                // The other panes are counted anew once this one is gone.
                let closed = panes::close(&areas, slot);
                let order = panes::order(&closed);
                if let Aim::Beside(at, side) = aim {
                    let at = if at > slot { at - 1 } else { at };
                    aim = Aim::Beside(order.iter().position(|&old| old == at)?, side);
                }
                areas = order.into_iter().map(|old| closed[old]).collect();
            }
        }
        panes::cut(&areas, aim).filter(|areas| areas.len() <= MAX_PANES)
    }

    /// Takes the dragged tab out of its place, or copies it.
    fn lift(&mut self, grip: Grip, copy: bool) -> Option<Pane> {
        let (at, slot, index) = match grip {
            Grip::Tab(id) => {
                let at = self.tabs.iter().position(|tab| tab.id == id)?;
                if !copy && !self.tabs[at].split {
                    let pane = self.tabs.remove(at).panes.remove(0);
                    if at < self.active || self.active == self.tabs.len() {
                        self.active = self.active.saturating_sub(1);
                    }
                    return Some(pane);
                }
                (at, self.tabs[at].active, None)
            }
            Grip::Pane { slot, index } => (self.active, slot, Some(index)),
        };
        let pane = self.tabs.get(at)?.panes.get(slot)?;
        if copy {
            let mut snapshot = match index {
                Some(index) => pane.tabs().nth(index)?.snapshot(),
                None => pane.snapshot(),
            };
            if index.is_some() {
                snapshot.behind.clear();
            }
            return Some(self.pane(snapshot));
        }
        let more = !pane.behind.is_empty();
        let tab = &mut self.tabs[at];
        match index {
            Some(index) if more => {
                let (mut all, shown) = tab.panes.remove(slot).spread();
                if index >= all.len() {
                    tab.panes.insert(slot, Pane::stack(all, shown));
                    return None;
                }
                let taken = all.remove(index);
                let shown = if index < shown { shown - 1 } else { shown.min(all.len() - 1) };
                tab.panes.insert(slot, Pane::stack(all, shown));
                Some(taken)
            }
            _ => {
                let pane = tab.take_pane(slot);
                if index.is_none() {
                    self.loosen(at);
                }
                Some(pane)
            }
        }
    }

    /// Puts a tab among those of a pane and shows it.
    fn put_into(&mut self, slot: usize, index: Option<usize>, mut moved: Pane) {
        moved.reread();
        let Some(tab) = self.active_mut().filter(|tab| slot < tab.panes.len()) else { return };
        let (mut all, shown) = tab.panes.remove(slot).spread();
        let at = index.unwrap_or(shown + 1).min(all.len());
        let (moved, front) = moved.spread();
        all.splice(at..at, moved);
        tab.panes.insert(slot, Pane::stack(all, at + front));
        (tab.active, tab.joined) = (slot, true);
    }

    /// Moves or copies a tab to where it was dropped.
    pub fn drop_tab(&mut self, grip: Grip, spot: Spot, copy: bool, rows: bool) -> bool {
        match (spot, grip) {
            (Spot::Top(to), Grip::Tab(id)) => {
                let Some(from) = self.tabs.iter().position(|tab| tab.id == id) else { return false };
                let to = to.min(self.tabs.len());
                if copy {
                    let snapshot = self.tabs[from].snapshot();
                    self.new_tab(snapshot);
                    let tab = self.tabs.pop().unwrap();
                    self.tabs.insert(to, tab);
                    self.active = to;
                    return true;
                }
                let shown = self.active().map(|tab| tab.id);
                let tab = self.tabs.remove(from);
                let to = if to > from { to - 1 } else { to };
                self.tabs.insert(to, tab);
                self.activate(shown.unwrap_or(id));
                to != from
            }
            (Spot::Top(to), Grip::Pane { .. }) => {
                let host = self.active;
                let Some(pane) = self.lift(grip, copy) else { return false };
                self.loosen(host);
                let (to, id) = (to.min(self.tabs.len()), pane.id);
                self.insert_at(to, pane);
                self.active = self.tabs.iter().position(|tab| tab.panes[0].id == id).unwrap_or(to);
                true
            }
            (Spot::Strip(slot, to), Grip::Pane { slot: from, index }) if slot == from && !copy => {
                let Some(tab) = self.active_mut().filter(|tab| slot < tab.visible()) else { return false };
                let (mut all, shown) = tab.panes.remove(slot).spread();
                let id = all[shown].id;
                let to = (if to > index { to - 1 } else { to }).min(all.len() - 1);
                if index < all.len() {
                    let pane = all.remove(index);
                    all.insert(to, pane);
                }
                let shown = all.iter().position(|pane| pane.id == id).unwrap_or(0);
                tab.panes.insert(slot, Pane::stack(all, shown));
                to != index
            }
            (Spot::Strip(slot, to), _) => self.into_pane(grip, slot, Some(to), copy),
            (Spot::At(Aim::Into(slot)), _) => self.into_pane(grip, slot, None, copy),
            (Spot::At(aim), _) => {
                let Some(areas) = self.plan(grip, aim, copy, rows) else { return false };
                let Some((host, copy)) = self.host(grip, copy) else { return false };
                let host = self.tabs[host].id;
                self.activate(host);
                let Some(mut pane) = self.lift(grip, copy) else { return false };
                pane.reread();
                self.activate(host);
                let tab = self.active_mut().unwrap();
                let slot = areas.len() - 1;
                tab.panes.insert(slot, pane);
                (tab.active, tab.joined) = (slot, true);
                tab.arrange_as(areas);
                true
            }
        }
    }

    fn into_pane(&mut self, grip: Grip, slot: usize, index: Option<usize>, copy: bool) -> bool {
        let Some(host) = self.active().filter(|tab| tab.split && slot < tab.visible()) else { return false };
        let (host, shown) = (host.id, host.panes[slot].id);
        if matches!(grip, Grip::Tab(id) if id == host) || (matches!(grip, Grip::Pane { slot: from, .. } if from == slot) && index.is_none()) {
            return false;
        }
        let Some(pane) = self.lift(grip, copy) else { return false };
        self.activate(host);
        let tab = self.active_mut().unwrap();
        // A pane that is gone changes the numbers of the others.
        let slot = tab.panes.iter().position(|pane| pane.id == shown).unwrap_or(0);
        if !tab.split {
            // Only two panes were there, and both are one now.
            let at = self.active;
            let id = pane.id;
            let behind = self.tabs[at].panes[0].behind.len();
            self.loosen(at);
            let to = index.map_or(at + 1, |index| at + index.min(behind + 1));
            self.insert_at(to, pane);
            self.active = self.tabs.iter().position(|tab| tab.panes[0].id == id).unwrap_or(at);
            return true;
        }
        self.put_into(slot, index, pane);
        true
    }

    /// What goes to another window. With one tab left, only a copy can go.
    pub fn release(&mut self, grip: Grip, copy: bool) -> Option<TabSnapshot> {
        if let Grip::Tab(id) = grip {
            return if copy { Some(self.tabs.iter().find(|tab| tab.id == id)?.snapshot()) } else { self.remove(id) };
        }
        let host = self.active;
        let pane = self.lift(grip, copy)?;
        self.loosen(host);
        Some(TabSnapshot { panes: vec![pane.snapshot()], ..TabSnapshot::at(Location::Computer) })
    }

    /// Takes a tab from another window. Where it cannot be docked it becomes a tab of its own.
    pub fn take_in(&mut self, snapshot: TabSnapshot, spot: Spot, rows: bool) {
        let shown = self.active().map(|tab| tab.id);
        self.new_tab(snapshot);
        let id = self.tabs[self.active].id;
        if let Some(shown) = shown {
            self.activate(shown);
            let done = self.drop_tab(Grip::Tab(id), spot, false, rows);
            if done && !matches!(spot, Spot::Top(_)) {
                return;
            }
            self.activate(id);
        }
        self.loosen(self.active);
    }

    /// Shows one tab of a pane.
    pub fn show_in_pane(&mut self, slot: usize, index: usize) {
        let Some(tab) = self.active_mut().filter(|tab| slot < tab.visible()) else { return };
        tab.active = slot;
        let (all, shown) = tab.panes.remove(slot).spread();
        let shown = if index < all.len() { index } else { shown };
        tab.panes.insert(slot, Pane::stack(all, shown));
    }

    /// A new tab in one pane, right after the one that is shown.
    pub fn add_to_pane(&mut self, slot: usize, location: Location) {
        if self.active().is_some_and(|tab| tab.split && slot < tab.visible()) {
            let pane = TabSnapshot::at(location).panes.remove(0);
            let pane = self.pane(pane);
            self.put_into(slot, None, pane);
        }
    }

    fn remember(&mut self, pane: &Pane) {
        for tab in pane.tabs() {
            let mut snapshot = tab.snapshot();
            snapshot.behind.clear();
            self.closed.push(TabSnapshot { panes: vec![snapshot], ..TabSnapshot::at(Location::Computer) });
        }
        self.trim_closed();
    }

    /// Closes one tab of a pane. The last one takes the pane along.
    pub fn close_in_pane(&mut self, slot: usize, index: usize) {
        if !self.active().is_some_and(|tab| tab.split && slot < tab.visible()) { return; }
        let host = self.active;
        if let Some(mut pane) = self.lift(Grip::Pane { slot, index }, false) {
            pane.reread();
            self.remember(&pane);
            self.loosen(host);
        }
    }

    pub fn close_pane(&mut self, slot: usize) {
        let host = self.active;
        let Some(tab) = self.active_mut().filter(|tab| tab.split && slot < tab.visible()) else { return };
        let pane = tab.take_pane(slot);
        self.remember(&pane);
        self.loosen(host);
    }

    pub fn close_others(&mut self, id: i32, only_right: bool) {
        let Some(at) = self.tabs.iter().position(|tab| tab.id == id) else { return };
        let gone: Vec<_> = self.tabs.iter().enumerate().filter(|&(index, _)| index > at || (!only_right && index != at)).map(|(_, tab)| tab.id).collect();
        gone.into_iter().for_each(|id| self.close(id));
        self.activate(id);
    }

    pub fn slide(&mut self, line: usize, to: f32) {
        let Some(tab) = self.active_mut().filter(|tab| tab.split && tab.arrangement != PaneLayout::Automatic) else { return };
        let areas = tab.areas(false);
        if let Some(line) = panes::lines(&areas).get(line) {
            tab.areas = panes::slide(&areas, *line, to);
        }
    }

    pub fn swap_panes(&mut self) {
        if let Some(tab) = self.active_mut().filter(|tab| tab.visible() == 2) {
            tab.panes.swap(0, 1);
            tab.active = 1 - tab.active;
        }
    }

    pub fn split(&mut self) -> bool {
        let Some(tab) = self.active() else {
            return false;
        };
        if tab.split {
            return false;
        }
        self.arrange(0);
        true
    }

    pub fn arrange(&mut self, choice: i32) {
        if choice == -1 {
            self.unsplit();
            return;
        }
        let (Some(arrangement), Some(tab)) = (PaneLayout::from_choice(choice), self.active()) else { return };
        let count = arrangement.count(true);
        let copied = PaneSnapshot { behind: vec![], ..tab.active().snapshot() };
        for _ in tab.panes.len()..count {
            let pane = self.pane(copied.clone());
            self.active_mut().unwrap().panes.push(pane);
        }
        let index = self.active;
        let tab = self.active_mut().unwrap();
        tab.areas.clear();
        // Panes that were tabs before become tabs again where there is no room for them.
        if tab.joined && tab.panes.len() > count {
            let mut shown = tab.active;
            if shown >= count {
                tab.panes.swap(shown, count - 1);
                shown = count - 1;
            }
            tab.active = shown;
            for pane in tab.panes.split_off(count).into_iter().rev() {
                self.insert_at(index + 1, pane);
            }
        }
        let tab = self.active_mut().unwrap();
        tab.arrangement = arrangement;
        tab.split = true;
        tab.active = tab.active.min(count - 1);
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            tabs: self.tabs.iter().map(Tab::snapshot).collect(),
            active: self.active,
        }
    }

    pub fn restore(&mut self, snapshot: Snapshot) {
        self.close_all();
        for tab in snapshot.tabs {
            self.new_tab(tab);
        }
        self.active = snapshot.active;
    }

    /// Shows the rows that are ready while the others are still read.
    pub fn early(&mut self, key: ReadKey, entries: Vec<Entry>) -> Option<usize> {
        let tab = self.tabs.get_mut(self.active).filter(|tab| tab.id == key.tab)?;
        let slot = tab.panes.iter().position(|pane| pane.key(key.tab) == key && pane.loading())?;
        tab.panes[slot].entries = entries;
        (slot < tab.visible()).then_some(slot)
    }

    /// Every folder is read again when it is shown next.
    pub fn forget_folders(&mut self) {
        for pane in self.tabs.iter_mut().flat_map(|tab| &mut tab.panes) {
            pane.behind.iter_mut().for_each(|tab| tab.started = false);
            if !matches!(pane.view().location, Location::Folder { .. }) {
                continue;
            }
            pane.started = false;
            // A folder keeps its selected item in the list, which would keep a hidden one there.
            if pane.selected().is_some_and(|index| pane.entries[index].row.dim) {
                pane.history[pane.current].selected = None;
            }
        }
    }

    pub fn complete(&mut self, key: ReadKey, listing: io::Result<Listing>) -> Option<usize> {
        let index = self.tabs.iter().position(|tab| tab.id == key.tab)?;
        let slot = self.tabs[index]
            .panes
            .iter()
            .position(|pane| pane.key(key.tab) == key && pane.loading())?;
        let tab = &mut self.tabs[index];
        let pane = &mut tab.panes[slot];
        pane.pending = None;
        match listing {
            Ok(listing) => {
                pane.entries = listing.entries;
                pane.siblings = listing.siblings;
                pane.partial = listing.partial;
                pane.hidden = listing.hidden;
                pane.archive = listing.archive;
                pane.room = listing.room;
                // An item that has left the folder must not stay in a hidden selection.
                if !std::mem::take(&mut pane.outdated) && pane.view().marks.count() > 0 {
                    let listed: HashSet<_> =
                        pane.entries.iter().map(|entry| entry.path.as_path()).collect();
                    pane.history[pane.current]
                        .marks
                        .retain(|path| listed.contains(path));
                }
            }
            Err(error) if pane.view().location.archive().is_some() => {
                pane.entries.clear();
                pane.archive = None;
                match super::archive::locked(&error) {
                    Some(lead) => pane.lock = Some(Lock::new(lead)),
                    None => pane.problem = super::archive::trouble(&error),
                }
            }
            Err(error) if pane.view().location.phone().is_some() => {
                pane.entries.clear();
                pane.room = None;
                pane.problem = super::phones::trouble(&error);
            }
            Err(error) => {
                pane.problem = match error.kind() {
                    io::ErrorKind::NotFound => "Folder is unavailable".into(),
                    io::ErrorKind::PermissionDenied => "Access to this folder was denied".into(),
                    // The search says what is wrong with the text.
                    io::ErrorKind::InvalidInput if pane.view().location == Location::Indexed => error.to_string(),
                    _ => format!("Could not load this location · {error}"),
                };
            }
        }
        (self.active == index && slot < tab.visible()).then_some(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_begins_and_ends_in_its_folder() {
        let mut workspace = Workspace::default();
        workspace.new_tab(TabSnapshot::at(Location::folder(PathBuf::from(r"C:\One"))));
        let pane = workspace.active_mut().unwrap().active_mut();
        assert!(!pane.search("  ".into(), false));
        assert!(pane.search("a".into(), false) && pane.search("ab ".into(), false));
        assert!(!pane.search("ab ".into(), false), "The same text needs no new list");
        assert_eq!((pane.view().query.as_str(), pane.view().recursive, pane.history.len()), ("ab ", true, 2));
        assert!(pane.search("ab".into(), true));
        assert_eq!((&pane.view().location, pane.history.len()), (&Location::Indexed, 2));
        // The folder is still known when the search comes back to it.
        assert!(pane.search("ab".into(), false));
        assert_eq!(pane.view().location.path(), Some(Path::new(r"C:\One")));
        let saved: Snapshot = toml::from_str(&toml::to_string(&workspace.snapshot()).unwrap()).unwrap();
        assert!(super::super::sessions::valid(&saved));
        let pane = workspace.active_mut().unwrap().active_mut();
        assert!(pane.search(String::new(), false));
        assert_eq!((pane.view().query.as_str(), pane.view().searching, pane.history.len()), ("", false, 1));

        // Pages without files of their own search the whole PC.
        workspace.new_tab(TabSnapshot::at(Location::Computer));
        let pane = workspace.active_mut().unwrap().active_mut();
        assert!(pane.searchable_place().is_none() && pane.search("x".into(), false));
        assert_eq!(pane.view().location, Location::Indexed);
        assert!(pane.clear_filter());
        assert_eq!(pane.view().location, Location::Computer);
    }

    #[test]
    fn docking_keeps_panes_hidden_by_a_smaller_layout() {
        use super::panes::Side;
        let mut workspace = Workspace::default();
        workspace.new_tab(TabSnapshot::at(Location::Computer));
        let host = workspace.active().unwrap().id;
        workspace.arrange(4);
        let hidden: Vec<_> = workspace.active().unwrap().panes[2..].iter().map(|pane| pane.id).collect();
        workspace.arrange(2);
        workspace.new_tab(TabSnapshot::at(Location::Computer));
        let dragged = workspace.active().unwrap().id;
        workspace.activate(host);
        assert!(workspace.drop_tab(Grip::Tab(dragged), Spot::At(Aim::Along(Side::Right)), false, false));
        let tab = workspace.active().unwrap();
        assert_eq!(tab.visible(), 3);
        assert_eq!(tab.panes[3..].iter().map(|pane| pane.id).collect::<Vec<_>>(), hidden);
    }

    #[test]
    fn four_pane_session_roundtrips_and_dormant_panes_keep_history() {
        let mut workspace = Workspace::default();
        workspace.new_tab(TabSnapshot::at(Location::folder(PathBuf::from(r"C:\One"))));
        workspace.arrange(4);
        let tab = workspace.active_mut().unwrap();
        assert_eq!(tab.visible(), 4);
        tab.panes[3].visit(PathBuf::from(r"D:\Photos"));
        tab.active = 3;
        let snapshot: Snapshot = toml::from_str(&toml::to_string(&workspace.snapshot()).unwrap()).unwrap();
        assert!(super::super::sessions::valid(&snapshot));
        let mut restored = Workspace::default();
        restored.restore(snapshot);
        assert_eq!(restored.active().unwrap().active, 3);
        assert_eq!(restored.active().unwrap().active().view().location.path(), Some(Path::new(r"D:\Photos")));
        let id = restored.active().unwrap().panes[3].id;
        restored.arrange(1);
        assert_eq!(restored.active().unwrap().visible(), 2);
        restored.arrange(4);
        assert_eq!(restored.active().unwrap().panes[3].id, id);
        assert!(restored.active().unwrap().panes[3].can_back());
    }

    #[test]
    fn legacy_split_uses_the_automatic_arrangement() {
        let mut workspace = Workspace::default();
        workspace.new_tab(TabSnapshot::at(Location::folder(PathBuf::from(r"C:\One"))));
        workspace.split();
        let encoded = toml::to_string(&workspace.snapshot()).unwrap();
        let legacy = encoded.lines().filter(|line| !line.starts_with("arrangement =")).collect::<Vec<_>>().join("\n");
        let restored: Snapshot = toml::from_str(&legacy).unwrap();
        assert_eq!(restored.tabs[0].arrangement, PaneLayout::Automatic);
        assert!(super::super::sessions::valid(&restored));
    }

    #[test]
    fn recursive_category_search_publishes_matches_and_photos_hide_non_images() {
        let dir = tempfile::tempdir().unwrap();
        let deeper = dir.path().join("deeper");
        fs::create_dir(&deeper).unwrap();
        for i in 0..65 {
            fs::write(deeper.join(format!("sample-{i}.png")), "fixture").unwrap();
        }
        fs::write(deeper.join("sample-rules.pdf"), "fixture").unwrap();
        let mut workspace = Workspace::default();
        workspace.new_tab(TabSnapshot::at(Location::folder(dir.path().into())));
        let tab = workspace.active_mut().unwrap();
        let id = tab.id;
        let pane = tab.active_mut();
        pane.filter("sample".into(), true);
        pane.layout.category = Category::Images;
        let batch_size = std::cell::Cell::new(0);
        let listing = list_progressive(&pane.read(id), |batch| batch_size.set(batch.len())).unwrap();
        assert_eq!(listing.entries.len(), 65);
        assert_eq!(batch_size.get(), 64);
        pane.layout.category = Category::Documents;
        pane.layout.mode = ViewMode::Photos;
        let photos = list(&pane.read(id)).unwrap();
        assert_eq!(photos.entries.len(), 65);
        assert!(!photos.entries[0].row.date_group.is_empty());
    }

    fn folders(names: &[&str]) -> Workspace {
        let mut workspace = Workspace::default();
        names.iter().for_each(|name| workspace.new_tab(TabSnapshot::at(Location::folder(Path::new(r"C:\").join(name)))));
        workspace
    }

    /// Every tab with its panes, and the tabs of each pane. A star stands before the shown one.
    fn picture(workspace: &Workspace) -> String {
        let tab = |tab: &Tab| {
            let pane = |pane: &Pane| {
                let name = |one: &Pane| format!("{}{}", if one.id == pane.id && !pane.behind.is_empty() { "*" } else { "" }, one.view().location.path().unwrap().file_name().unwrap().to_string_lossy());
                pane.tabs().map(name).collect::<Vec<_>>().join("+")
            };
            tab.panes[..tab.visible()].iter().map(pane).collect::<Vec<_>>().join("|")
        };
        let all: Vec<_> = workspace.tabs.iter().enumerate().map(|(index, one)| format!("{}{}", if index == workspace.active { ">" } else { "" }, tab(one))).collect();
        all.join(" ")
    }

    fn saved(workspace: &mut Workspace) {
        let snapshot: Snapshot = toml::from_str(&toml::to_string(&workspace.snapshot()).unwrap()).unwrap();
        assert!(super::super::sessions::valid(&snapshot), "{snapshot:?}");
        let before = picture(workspace);
        workspace.restore(snapshot);
        assert_eq!(picture(workspace), before);
    }

    #[test]
    fn a_dragged_tab_becomes_a_pane_on_any_side_and_a_tab_again() {
        use Side::{Bottom, Left, Right};
        let mut workspace = folders(&["a", "b", "c", "d", "e"]);
        let ids: Vec<_> = workspace.tabs.iter().map(|tab| tab.id).collect();
        // The open tab goes beside the one next to it.
        assert!(workspace.drop_tab(Grip::Tab(ids[4]), Spot::At(Aim::Beside(0, Left)), false, false));
        assert_eq!(picture(&workspace), "a b c >e|d");
        assert!(!workspace.drop_tab(Grip::Tab(ids[3]), Spot::At(Aim::Beside(0, Left)), false, false), "A split tab does not dock on itself");
        assert!(workspace.drop_tab(Grip::Tab(ids[0]), Spot::At(Aim::Beside(0, Bottom)), false, false));
        assert_eq!(picture(&workspace), "b c >e|d|a");
        assert_eq!(workspace.active().unwrap().areas(false), [[0., 0., 0.5, 0.5], [0.5, 0., 0.5, 1.], [0., 0.5, 0.5, 0.5]]);
        assert!(workspace.drop_tab(Grip::Tab(ids[1]), Spot::At(Aim::Along(Right)), false, false));
        assert_eq!((picture(&workspace).as_str(), workspace.active().unwrap().active), ("c >e|d|b|a", 2));
        saved(&mut workspace);
        // A fifth pane has no room, and nothing is lost by trying.
        let other = workspace.tabs[0].id;
        assert!(!workspace.drop_tab(Grip::Tab(other), Spot::At(Aim::Along(Right)), false, false));
        assert!(workspace.drop_tab(Grip::Tab(other), Spot::At(Aim::Into(1)), false, false));
        assert_eq!(picture(&workspace), ">e|d+*c|b|a");
        saved(&mut workspace);
        // A pane that moves gives up its old place first.
        assert!(workspace.drop_tab(Grip::Pane { slot: 0, index: 0 }, Spot::At(Aim::Along(Bottom)), false, false));
        assert_eq!(workspace.active().unwrap().visible(), 4);
        workspace.unsplit();
        assert_eq!(workspace.tabs.len(), 5);
        assert_eq!(workspace.active().unwrap().active().view().location.path(), Some(Path::new(r"C:\e")));
    }

    #[test]
    fn panes_have_tabs_of_their_own() {
        let mut workspace = folders(&["a", "b", "c", "d"]);
        let ids: Vec<_> = workspace.tabs.iter().map(|tab| tab.id).collect();
        workspace.drop_tab(Grip::Tab(ids[2]), Spot::At(Aim::Beside(0, Side::Right)), false, false);
        workspace.drop_tab(Grip::Tab(ids[1]), Spot::Strip(1, 0), false, false);
        assert_eq!(picture(&workspace), "a >d|*b+c");
        workspace.show_in_pane(1, 1);
        assert_eq!(picture(&workspace), "a >d|b+*c");
        assert!(workspace.drop_tab(Grip::Pane { slot: 1, index: 1 }, Spot::Strip(1, 0), false, false));
        assert_eq!(picture(&workspace), "a >d|*c+b");
        workspace.add_to_pane(0, Location::folder(r"C:\n".into()));
        assert_eq!(picture(&workspace), "a >d+*n|*c+b");
        workspace.close_in_pane(0, 1);
        assert_eq!((picture(&workspace).as_str(), workspace.closed.len()), ("a >d|*c+b", 1));
        // Out to the top, and a copy to the other pane.
        assert!(workspace.drop_tab(Grip::Pane { slot: 1, index: 1 }, Spot::Top(0), false, false));
        assert_eq!(picture(&workspace), ">b a d|c");
        workspace.activate(ids[3]);
        assert!(workspace.drop_tab(Grip::Pane { slot: 0, index: 0 }, Spot::At(Aim::Into(1)), true, false));
        assert_eq!(picture(&workspace), "b a >d|c+*d");
        saved(&mut workspace);
        // The pane goes with its last tab, and the tabs of the other one move to the top.
        workspace.close_in_pane(0, 0);
        assert_eq!(picture(&workspace), "b a c >d");
        assert!(workspace.closed.last().unwrap().panes[0].behind.is_empty());
        let id = workspace.tabs[1].id;
        assert!(workspace.drop_tab(Grip::Tab(id), Spot::At(Aim::Beside(0, Side::Left)), false, false));
        workspace.close_pane(1);
        assert_eq!(picture(&workspace), "b c >a");
    }

    #[test]
    fn joining_the_only_two_panes_gives_two_tabs() {
        let mut workspace = folders(&["a", "b"]);
        let id = workspace.tabs[0].id;
        workspace.drop_tab(Grip::Tab(id), Spot::At(Aim::Beside(0, Side::Right)), false, false);
        assert_eq!(picture(&workspace), ">b|a");
        assert!(workspace.drop_tab(Grip::Pane { slot: 1, index: 0 }, Spot::At(Aim::Into(0)), false, false));
        assert_eq!(picture(&workspace), "b >a");
    }

    #[test]
    fn tabs_are_sorted_copied_and_sent_to_another_window() {
        let mut workspace = folders(&["a", "b", "c"]);
        let ids: Vec<_> = workspace.tabs.iter().map(|tab| tab.id).collect();
        assert!(workspace.drop_tab(Grip::Tab(ids[0]), Spot::Top(3), false, false));
        assert_eq!(picture(&workspace), "b >c a", "The open tab stays open");
        assert!(!workspace.drop_tab(Grip::Tab(ids[1]), Spot::Top(1), false, false), "Dropped where it was");
        assert!(workspace.drop_tab(Grip::Tab(ids[1]), Spot::Top(3), true, false));
        assert_eq!(picture(&workspace), "b c a >b");
        let mut other = folders(&["x"]);
        let sent = workspace.release(Grip::Tab(ids[2]), false).unwrap();
        other.take_in(sent, Spot::At(Aim::Beside(0, Side::Bottom)), false);
        assert_eq!((picture(&workspace), picture(&other)), ("b a >b".into(), ">x|c".into()));
        let copy = other.release(Grip::Pane { slot: 1, index: 0 }, true).unwrap();
        workspace.take_in(copy, Spot::Top(1), false);
        assert_eq!((picture(&workspace), picture(&other)), ("b >c a b".into(), ">x|c".into()));
        let last = other.release(Grip::Pane { slot: 1, index: 0 }, false).unwrap();
        assert_eq!((picture(&other), last.panes.len()), (">x".into(), 1));
        workspace.close_others(ids[1], true);
        assert_eq!((picture(&workspace).as_str(), workspace.closed.len()), (">b", 3));
        // A tab that is alone shows its own copy beside itself.
        let id = workspace.tabs[0].id;
        assert!(workspace.drop_tab(Grip::Tab(id), Spot::At(Aim::Beside(0, Side::Right)), false, false));
        assert_eq!(picture(&workspace), ">b|b");
    }

    #[test]
    fn a_line_between_docked_panes_moves_and_stays_after_a_restart() {
        let mut workspace = folders(&["a"]);
        workspace.arrange(3);
        workspace.slide(0, 0.7);
        saved(&mut workspace);
        assert_eq!(workspace.active().unwrap().areas(false)[0], [0., 0., 0.7, 1.]);
        workspace.arrange(4);
        assert_eq!(workspace.active().unwrap().areas(false)[0], [0., 0., 0.5, 0.5], "A chosen layout starts even");
    }

    fn empty() -> io::Result<Listing> {
        Ok(Listing::default())
    }

    #[test]
    fn two_tabs_share_one_and_become_two_again() {
        let mut workspace = Workspace::default();
        let places = |workspace: &Workspace| -> Vec<Vec<String>> {
            let name = |pane: &Pane| pane.view().location.path().unwrap().to_string_lossy().into_owned();
            workspace.tabs.iter().map(|tab| tab.panes.iter().map(name).collect()).collect()
        };
        for name in ["a", "b", "c"] {
            workspace.new_tab(TabSnapshot::at(Location::folder(name.into())));
        }
        let ids: Vec<_> = workspace.tabs.iter().map(|tab| tab.id).collect();
        // A folder that is still read when its tab moves is read again.
        workspace.tabs[0].panes[0].read(ids[0]);
        assert!(!workspace.join(ids[2]), "A tab cannot stand beside itself");
        assert!(workspace.join(ids[0]));
        assert_eq!(places(&workspace), [vec!["b"], vec!["c", "a"]]);
        assert!(workspace.active().unwrap().split && workspace.active == 1);
        assert!(workspace.tabs[1].panes[1].needs_read());
        // The pane that makes room is not lost.
        assert!(workspace.join(ids[1]));
        assert_eq!(places(&workspace), [vec!["c", "b"], vec!["a"]]);
        workspace.swap_panes();
        assert_eq!((places(&workspace)[0].clone(), workspace.tabs[0].active), (vec!["b".to_owned(), "c".into()], 0));
        // It is still known after a restart.
        let saved = workspace.snapshot();
        workspace.restore(saved);
        workspace.unsplit();
        assert_eq!(places(&workspace), [vec!["b"], vec!["c"], vec!["a"]]);
        assert_eq!(workspace.active, 0);
        // Panes that were never two tabs just close.
        assert!(workspace.split());
        workspace.unsplit();
        assert_eq!(workspace.tabs.len(), 3);
    }

    fn read_active(workspace: &mut Workspace) -> ReadRequest {
        let tab = workspace.active_mut().unwrap();
        {
            let id = tab.id;
            tab.active_mut().read(id)
        }
    }

    #[test]
    fn windows_collections_keep_native_history_without_filesystem_paths() {
        let mut workspace = Workspace::default();
        workspace.new_tab(TabSnapshot::at(Location::Computer));
        let pane = workspace.active_mut().unwrap().active_mut();
        let libraries = Location::Namespace {
            name: "Libraries".into(),
            address: "shell:Libraries".into(),
        };
        pane.visit_location(libraries.clone());
        assert!(pane.view().location.path().is_none());
        assert!(pane.can_back());
        assert!(pane.back());
        assert_eq!(pane.view().location, Location::Computer);
        assert!(pane.forward());
        assert_eq!(pane.view().location, libraries);
    }

    #[test]
    fn numbers_in_names_sort_by_value() {
        let sorted = |descending| {
            let mut entries: Vec<_> = ["Lake 10.jpg", "lake 2.jpg", "Lake.jpg", "Lake 02.jpg", "Lake 1.jpg", "2026", "300", "9a", "Zoo", "Lake 2b.jpg", "Ärger", "1.10", "1.9", "99999999999999999999999", "100000000000000000000000"]
                .map(|name| entry(PathBuf::from(name), name.into(), false, None, None, false))
                .into_iter()
                .collect();
            sort(&mut entries, descending, &ViewSettings::default());
            entries.iter().map(|entry| entry.row.name.to_string()).collect::<Vec<_>>()
        };
        let mut names = sorted(false);
        assert_eq!(names, ["1.9", "1.10", "9a", "300", "2026", "99999999999999999999999", "100000000000000000000000", "Lake 1.jpg", "lake 2.jpg", "Lake 02.jpg", "Lake 2b.jpg", "Lake 10.jpg", "Lake.jpg", "Zoo", "Ärger"]);
        names.reverse();
        assert_eq!(sorted(true), names);
    }

    #[test]
    fn file_menu_preserves_only_the_targeted_group() {
        let mut workspace = Workspace::default();
        workspace.new_tab(TabSnapshot::at(Location::folder(PathBuf::from(r"C:\Studio"))));
        let pane = workspace.active_mut().unwrap().active_mut();
        pane.entries = ["a", "b", "c"]
            .map(|name| entry(PathBuf::from(name), name.into(), false, None, None, false))
            .into_iter()
            .collect();
        pane.toggle_mark(0);
        pane.toggle_mark(1);
        assert!(pane.select_for_menu(1));
        assert_eq!(pane.selected(), Some(1));
        assert_eq!(pane.view().marks.paths(|_| true, None).len(), 2);
        assert!(!pane.select_for_menu(99));
        assert_eq!(pane.selected(), Some(1));
        assert!(pane.select_for_menu(2));
        assert_eq!(pane.selected(), Some(2));
        assert!(pane.view().marks.paths(|_| true, None).is_empty());
    }

    fn pane_with(names: &[&str]) -> Pane {
        let mut pane = Pane::restore(
            1,
            TabSnapshot::at(Location::folder(PathBuf::from(r"C:\Studio"))).panes[0].clone(),
        );
        pane.entries = names
            .iter()
            .map(|name| entry(PathBuf::from(name), name.to_string(), false, None, None, false))
            .collect();
        pane
    }

    fn names(pane: &Pane) -> Vec<String> {
        pane.chosen()
            .iter()
            .map(|path| path.display().to_string())
            .collect()
    }

    #[test]
    fn clicks_select_like_file_explorer() {
        let mut pane = pane_with(&["a", "b", "c", "d", "e"]);
        pane.pick(1, false, false);
        pane.pick(3, true, false);
        assert_eq!(names(&pane), ["b", "d"]);
        pane.pick(3, true, false);
        assert_eq!((names(&pane), pane.selected()), (vec!["b".into()], Some(1)));
        pane.pick(1, true, false);
        assert!(names(&pane).is_empty());

        pane.pick(3, false, false);
        pane.pick(1, false, true);
        assert_eq!(names(&pane), ["b", "c", "d"]);
        pane.pick(4, false, true);
        assert_eq!(names(&pane), ["d", "e"]);
        pane.pick(0, false, false);
        assert_eq!(names(&pane), ["a"]);

        pane.select_all();
        assert_eq!(names(&pane).len(), 5);
        pane.clear_selection();
        assert!(names(&pane).is_empty());
        assert_eq!(pane.selected(), None);
    }

    #[test]
    fn typing_jumps_to_matching_names() {
        let mut pane = pane_with(&["Album", "Beta", "Bravo", "Budget", "Élan"]);
        assert_eq!(pane.jump("b"), Some(1));
        pane.pick(1, false, false);
        assert_eq!(pane.jump("b"), Some(2));
        assert_eq!(pane.jump("bu"), Some(3));
        pane.pick(3, false, false);
        assert_eq!(pane.jump("bb"), Some(1));
        assert_eq!(pane.jump("é"), Some(4));
        assert_eq!(pane.jump("z"), None);
        assert_eq!(pane_with(&[]).jump("a"), None);
        // Every name gives the answer that a lowercase copy of it would give.
        let names = ["", "a", "É", "ÉCLAIR", "eclair", "İstanbul", "\u{212a}elvin", "ΟΔΟΣ", "Straße", "ab\u{301}c", "A\u{1f600}", "预算.TXT"];
        for name in names {
            for other in names {
                for prefix in other.to_lowercase().char_indices().map(|(at, ch)| other.to_lowercase()[..at + ch.len_utf8()].to_owned()) {
                    assert_eq!(begins(name, &prefix), name.to_lowercase().starts_with(&prefix), "{name} {prefix}");
                }
            }
        }
    }

    /// The way a selection was resolved before, as a reference.
    fn chosen_slowly(pane: &Pane, shell: bool) -> Vec<PathBuf> {
        let suits = |path: &Path| pane.entries.iter().any(|entry| entry.path == path && (shell || !entry.shell));
        pane.view().marks.paths(suits, pane.view().selected.as_deref().filter(|path| suits(path)))
    }

    #[test]
    fn a_selection_resolves_the_same_as_item_by_item() {
        let names: Vec<_> = (0..12).map(|at| format!(r"C:\Studio\Item {at}")).collect();
        let mut pane = pane_with(&names.iter().map(String::as_str).collect::<Vec<_>>());
        for at in [2, 7] { pane.entries[at].shell = true; }
        for at in [0, 5] { pane.entries[at].row.folder = true; }
        let mut state = 7_u64;
        for step in 0..3000 {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let at = (state >> 40) as usize % 13;
            match (state >> 33) % 12 {
                0..=2 => pane.pick(at, false, false),
                3..=6 => pane.pick(at, true, false),
                7 | 8 => pane.pick(at, false, true),
                9 => pane.invert_selection(),
                10 => pane.select_all(),
                // An item can leave the folder while it is chosen.
                _ if pane.entries.len() > 9 => drop(pane.entries.remove(at % 9)),
                _ => pane.clear_selection(),
            }
            assert_eq!(pane.chosen(), chosen_slowly(&pane, false), "step {step}");
            assert_eq!(pane.chosen_items(), chosen_slowly(&pane, true), "step {step}");
        }
    }

    /// A list that was read while files still arrived must not take the selection from the last ones.
    #[test]
    fn an_older_list_keeps_what_has_just_arrived() {
        let mut workspace = Workspace::default();
        workspace.new_tab(TabSnapshot::at(Location::folder(PathBuf::from(r"C:\First"))));
        let list = |names: &[&str]| empty().map(|listing| Listing { entries: std::mem::take(&mut pane_with(names).entries), ..listing });
        let two = [r"C:\First\a", r"C:\First\b"];
        let old = read_active(&mut workspace);
        workspace.active_mut().unwrap().active_mut().expect(two.map(PathBuf::from).to_vec(), false);
        workspace.complete(old.key, list(&two[..1]));
        let new = read_active(&mut workspace);
        workspace.complete(new.key, list(&two));
        assert_eq!(workspace.active().unwrap().active().chosen(), two.map(PathBuf::from));
        // Later lists take away what is really gone.
        let last = read_active(&mut workspace);
        workspace.complete(last.key, list(&two[1..]));
        assert_eq!(workspace.active().unwrap().active().chosen(), [PathBuf::from(two[1])]);
    }

    #[test]
    fn files_are_acted_on_in_the_order_they_were_chosen() {
        let mut pane = pane_with(&["a", "b", "c", "d"]);
        pane.pick(3, false, false);
        pane.pick(0, true, false);
        pane.pick(2, true, false);
        assert_eq!(names(&pane), ["d", "a", "c"]);
        pane.pick(0, true, false);
        pane.pick(0, true, false);
        assert_eq!(names(&pane), ["d", "c", "a"]);
        // The order of the list does not matter.
        pane.entries.reverse();
        assert_eq!(names(&pane), ["d", "c", "a"]);
        pane.invert_selection();
        assert_eq!(names(&pane), ["b"]);
    }

    #[test]
    #[ignore = "measures the time of selections, run it alone with --release"]
    fn selection_speed() {
        const ROUNDS: usize = 15;
        for count in [1, 100, 1000, 10_000, 50_000] {
            let names: Vec<_> = (0..count).map(|at| format!(r"C:\Users\Someone\Pictures\Holiday\Photo {at:05}.jpg")).collect();
            let mut pane = pane_with(&names.iter().map(String::as_str).collect::<Vec<_>>());
            let mut line = format!("selection,{count}");
            let mut time = |label: &str, prepare: &dyn Fn(&mut Pane), act: &dyn Fn(&mut Pane)| {
                let mut times: Vec<_> = (0..ROUNDS).map(|_| {
                    prepare(&mut pane);
                    let started = std::time::Instant::now();
                    act(&mut pane);
                    started.elapsed()
                }).collect();
                times.sort_unstable();
                line.push_str(&format!(",{label}={:.1}us", times[ROUNDS / 2].as_secs_f64() * 1e6));
            };
            let last = count - 1;
            let nothing = |_: &mut Pane| {};
            time("click", &nothing, &|pane| pane.pick(last, false, false));
            // How it was done before: a list of the whole folder, whatever was chosen.
            let before = |pane: &mut Pane| {
                let files: HashSet<_> = pane.entries.iter().filter(|entry| !entry.shell).map(|entry| entry.path.as_path()).collect();
                let selected = pane.view().selected.as_ref().and_then(|path| pane.entries.iter().position(|entry| &entry.path == path));
                drop(std::hint::black_box(pane.view().marks.paths(|path| files.contains(path), selected.map(|index| pane.entries[index].path.as_path()))));
            };
            time("one-chosen-before", &nothing, &before);
            time("one-chosen", &nothing, &|pane| drop(std::hint::black_box(pane.chosen())));
            time("find-row-before", &nothing, &|pane| {
                let path = pane.view().selected.as_ref().unwrap();
                std::hint::black_box(pane.entries.iter().position(|entry| &entry.path == path));
            });
            time("find-row", &nothing, &|pane| { std::hint::black_box(pane.selected()); });
            time("shift", &|pane| pane.pick(0, false, false), &|pane| pane.pick(last, false, true));
            time("ctrl-off", &|pane| pane.select_all(), &|pane| pane.pick(last / 2, true, false));
            time("select-all", &|pane| pane.clear_selection(), &|pane| pane.select_all());
            time("all-chosen-before", &nothing, &before);
            time("all-chosen", &nothing, &|pane| drop(std::hint::black_box(pane.chosen())));
            time("invert-to-none", &|pane| pane.select_all(), &|pane| pane.invert_selection());
            time("invert-to-all", &|pane| pane.clear_selection(), &|pane| pane.invert_selection());
            time("type-no-match-before", &nothing, &|pane| assert!(!pane.entries.iter().any(|entry| entry.row.name.to_lowercase().starts_with("zz"))));
            time("type-no-match", &nothing, &|pane| assert_eq!(pane.jump("zz"), None));
            println!("{line}");
        }
    }

    #[test]
    fn late_reads_cannot_target_a_closed_tab_or_a_new_generation() {
        let mut workspace = Workspace::default();
        workspace.new_tab(TabSnapshot::at(Location::folder(PathBuf::from(
            r"C:\First",
        ))));
        let original = read_active(&mut workspace);
        let refresh = read_active(&mut workspace);
        assert!(original.cancelled.load(Ordering::Acquire));
        assert_eq!(workspace.complete(original.key, empty()), None);
        assert!(workspace.active().unwrap().active().loading());
        let mut wrong_pane = refresh.key;
        wrong_pane.pane += 1;
        assert_eq!(workspace.complete(wrong_pane, empty()), None);
        workspace.new_tab(TabSnapshot::at(Location::folder(PathBuf::from(
            r"C:\Second",
        ))));
        let second = read_active(&mut workspace);
        workspace.close(refresh.key.tab);
        assert!(refresh.cancelled.load(Ordering::Acquire));
        assert_eq!(workspace.complete(refresh.key, empty()), None);
        assert_eq!(workspace.complete(second.key, empty()), Some(0));
        assert_eq!(
            workspace.active().unwrap().active().view().location.path(),
            Some(Path::new(r"C:\Second"))
        );
    }
}

pub(super) fn list(request: &ReadRequest) -> io::Result<Listing> {
    list_progressive(request, |_| {})
}

pub(super) fn list_progressive(request: &ReadRequest, publish: impl Fn(Vec<Entry>)) -> io::Result<Listing> {
    if request.view.location == Location::Home {
        return Ok(Listing::default());
    }
    if request.view.location.is_bin() {
        return super::recycle_bin::list(request);
    }
    if let Location::Archive { path, inside } = &request.view.location {
        return super::archive::list(request, path, inside);
    }
    if let Location::Phone { path } = &request.view.location {
        return super::phones::list(request, path, &|_| {});
    }
    if let Location::Tag { id, .. } = &request.view.location {
        return super::tags::list(request, *id);
    }
    if let Location::Namespace { address, .. } = &request.view.location {
        return super::places::namespace(request, address);
    }
    if request.view.location == Location::Computer {
        return super::places::computer(request);
    }
    let root = request
        .view
        .location
        .path()
        .ok_or(io::ErrorKind::InvalidInput)?;
    #[cfg(feature = "desktop-acceptance")]
    crate::desktop_acceptance::hold_slow_listing(root, &request.cancelled);
    let mut entries = Vec::new();
    let mut next_batch = 64;
    let wanted = if request.layout.mode == ViewMode::Photos { Category::Images } else { request.layout.category };
    let mut partial = false;
    let mut left_out = 0;
    let mut pending = vec![root.to_path_buf()];
    let mut scanned = 0usize;
    let terms: Vec<_> = request
        .view
        .query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    'scan: while let Some(folder) = pending.pop() {
        if request.cancelled.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let listing = match fs::read_dir(&folder) {
            Ok(listing) => listing,
            Err(error) if folder == root => return Err(error),
            Err(_) => {
                partial = true;
                continue;
            }
        };
        for item in listing {
            if request.cancelled.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            scanned += 1;
            if entries.len() == MAX_ITEMS || scanned > MAX_SCAN {
                partial = true;
                break 'scan;
            }
            let Ok(item) = item else {
                partial = true;
                continue;
            };
            let Ok(kind) = item.file_type() else {
                partial = true;
                continue;
            };
            let name = item.file_name().to_string_lossy().into_owned();
            // Running copies and undone files wait in these folders. Moving one would break redo.
            if kind.is_dir()
                && [".velocity-copy-", ".velocity-extract-", ".velocity-undo-"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            {
                continue;
            }
            let directory = kind.is_dir() || kind.is_symlink_dir();
            let metadata = item.metadata().ok();
            let path = item.path();
            let (hidden, skip) = super::hidden::check(metadata.as_ref().map_or(0, |data| data.file_attributes()));
            // Search and "Open containing folder" still lead to a hidden file.
            if skip && request.view.selected.as_ref() != Some(&path) {
                left_out += 1;
                continue;
            }
            if request.view.recursive
                && kind.is_dir()
                && metadata
                    .as_ref()
                    .is_some_and(|data| data.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
            {
                pending.push(path.clone());
            }
            if !terms.is_empty() {
                let folded = name.to_lowercase();
                if !terms.iter().all(|term| folded.contains(term)) {
                    continue;
                }
            }
            if wanted != Category::All && wanted != Category::of(&path, directory) { continue; }
            let size = metadata
                .as_ref()
                .filter(|_| !directory)
                .map(|meta| meta.len());
            let modified = metadata
                .as_ref()
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|time| time.as_secs());
            if !request.view.limits.includes(size, modified) { continue; }
            let mut found = entry(path, name, directory, size, modified, request.view.recursive);
            found.row.dim = hidden;
            if let Some(data) = &metadata {
                found.set_created(data);
            }
            entries.push(found);
            if request.view.recursive && entries.len() == next_batch && request.layout.mode != ViewMode::Photos {
                let mut visible = entries.clone();
                sort(&mut visible, request.descending, &request.layout);
                publish(visible);
                next_batch *= 4;
            }
        }
    }
    sort(&mut entries, request.descending, &request.layout);
    if request.layout.mode == ViewMode::Photos {
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.modified));
        let mut previous = String::new();
        for entry in &mut entries {
            let label = entry.modified.and_then(|time| chrono::DateTime::from_timestamp(i64::try_from(time).ok()?, 0))
                .map_or_else(|| "Unknown date".to_owned(), |date| date.with_timezone(&chrono::Local).format("%B %Y").to_string());
            entry.row.date_group = if previous == label { "".into() } else {
                previous = label;
                previous.as_str().into()
            };
            entry.row.date_sections = 0;
        }
    }
    let siblings = if request.layout.mode == ViewMode::Columns {
        root.parent()
            .filter(|path| path.is_absolute())
            .and_then(|parent| {
                let request = ReadRequest {
                    key: request.key,
                    view: Visit::new(Location::folder(parent.to_path_buf())),
                    descending: false,
                    layout: ViewSettings::default(),
                    cancelled: request.cancelled.clone(),
                };
                list(&request).ok().map(|listing| {
                    listing
                        .entries
                        .into_iter()
                        .filter(|entry| entry.row.folder)
                        .collect()
                })
            })
            .unwrap_or_default()
    } else {
        vec![]
    };
    Ok(Listing {
        entries,
        partial,
        hidden: left_out,
        siblings,
        ..Listing::default()
    })
}

pub(super) fn folder_size(root: &Path) -> io::Result<(u64, bool)> {
    if fs::symlink_metadata(root)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok((0, true));
    }
    let mut pending = vec![root.to_path_buf()];
    let mut bytes = 0u64;
    let mut count = 0;
    let mut partial = false;
    while let Some(folder) = pending.pop() {
        let children = match fs::read_dir(&folder) {
            Ok(children) => children,
            Err(error) if folder == root => return Err(error),
            Err(_) => {
                partial = true;
                continue;
            }
        };
        for item in children {
            count += 1;
            if count > 100_000 {
                return Ok((bytes, true));
            }
            let Ok(item) = item else {
                partial = true;
                continue;
            };
            let Ok(metadata) = item.metadata() else {
                partial = true;
                continue;
            };
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                partial = true;
            } else if metadata.is_dir() {
                pending.push(item.path());
            } else {
                bytes = bytes.saturating_add(metadata.len());
            }
        }
    }
    Ok((bytes, partial))
}

pub(super) fn indexed(results: SearchResults, descending: bool, layout: &ViewSettings) -> Listing {
    let mut entries: Vec<_> = results
        .results
        .into_iter()
        .filter(|item| item.suggested_name.is_empty())
        .map(|item| {
            entry(
                item.path,
                item.name,
                item.is_directory,
                item.size,
                item.modified,
                true,
            )
        })
        .collect();
    // The index does not keep this date.
    if layout.created || layout.sort == SortBy::Created {
        for entry in &mut entries {
            if let Ok(data) = entry.path.symlink_metadata() {
                entry.set_created(&data);
            }
        }
    }
    sort(&mut entries, descending, layout);
    Listing {
        entries,
        partial: results.partial,
        ..Listing::default()
    }
}

pub(super) fn entry(
    path: PathBuf,
    name: String,
    folder: bool,
    size: Option<u64>,
    modified: Option<u64>,
    show_parent: bool,
) -> Entry {
    // Like File Explorer, a shortcut goes by its name alone.
    let shortcut = !folder && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
    let name = if shortcut && name.len() > 4 && name.is_char_boundary(name.len() - 4) { name[..name.len() - 4].to_owned() } else { name };
    let kind = if folder {
        "Folder".into()
    } else if shortcut {
        "Shortcut".into()
    } else {
        path.extension()
            .filter(|ext| !ext.is_empty())
            .map(|ext| format!("{} file", ext.to_string_lossy().to_uppercase()))
            .unwrap_or_else(|| "File".into())
    };
    let row = WorkspaceRow {
        folder_color: if folder { super::decorations::color(&path) } else { 0 },
        category: crate::file_icon_category(&path).into(),
        kind: kind.into(),
        group: "".into(),
        date_group: "".into(),
        date_sections: 0,
        marked: false,
        dim: false,
        used: 0.,
        tags: 0,
        tag_names: "".into(),
        name: name.into(),
        folder,
        size: size.map(format_bytes).unwrap_or_default().into(),
        packed: "".into(),
        saved: "".into(),
        modified: modified.map(format_timestamp).unwrap_or_default().into(),
        created: "".into(),
        parent: if show_parent {
            path.parent()
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned()
                .into()
        } else {
            "".into()
        },
    };
    Entry {
        path,
        row,
        size,
        modified,
        created: None,
        packed: None,
        shell: false,
    }
}

/// A sort key that puts "Lake 2" before "Lake 10", as File Explorer does.
fn natural(name: &str) -> String {
    let lower = name.to_lowercase();
    if !lower.bytes().any(|byte| byte.is_ascii_digit()) {
        return lower;
    }
    let mut key = String::with_capacity(lower.len() + 8);
    let mut padded = false;
    let mut rest = lower.as_str();
    while let Some(start) = rest.find(|ch: char| ch.is_ascii_digit()) {
        key.push_str(&rest[..start]);
        let end = rest[start..].find(|ch: char| !ch.is_ascii_digit()).map_or(rest.len(), |end| start + end);
        let digits = rest[start..end].trim_start_matches('0');
        padded |= digits.len() < end - start;
        // A number still sorts where digits do. A longer one is larger.
        key.push('0');
        key.push(char::from_u32(digits.len() as u32 + 1).unwrap_or(char::MAX));
        key.push_str(digits);
        rest = &rest[end..];
    }
    key.push_str(rest);
    if padded {
        // "1" and "01" are the same number, but their order must not depend on chance.
        key.push('\0');
        key.push_str(&lower);
    }
    key
}

pub(super) fn sort(entries: &mut [Entry], descending: bool, layout: &ViewSettings) {
    let key = |entry: &Entry| {
        let kind = entry.row.kind.to_lowercase();
        let group = if layout.grouped {
            kind.clone()
        } else {
            String::new()
        };
        let name = natural(&entry.row.name);
        let (number, text) = match layout.sort {
            SortBy::Modified => (entry.modified, name.clone()),
            SortBy::Created => (entry.created, name.clone()),
            SortBy::Size => (entry.size, name.clone()),
            SortBy::Packed => (entry.packed, name.clone()),
            SortBy::Saved => (entry.saved(), name.clone()),
            SortBy::Type => (None, kind),
            SortBy::Name => (None, name.clone()),
        };
        (!layout.sort.is_date() && !entry.row.folder, group, number, text, name)
    };
    use std::cmp::Reverse;
    if descending {
        entries.sort_by_cached_key(|entry| {
            let (file, group, number, text, name) = key(entry);
            (file, group, Reverse(number), Reverse(text), Reverse(name))
        });
    } else {
        entries.sort_by_cached_key(key);
    }
    // Drives and storages have no dates at all, so a heading would tell nothing.
    let date = |entry: &Entry| if layout.sort == SortBy::Created { entry.created } else { entry.modified };
    if layout.sort.is_date() && !layout.grouped && entries.iter().any(|entry| date(entry).is_some()) {
        let today = chrono::Local::now().date_naive();
        let mut last = "";
        let mut sections = 0;
        for item in entries.iter_mut() {
            let label = date(item)
                .and_then(|time| chrono::DateTime::from_timestamp(i64::try_from(time).ok()?, 0))
                .map(|date| today.signed_duration_since(date.with_timezone(&chrono::Local).date_naive()).num_days());
            let label = match label {
                Some(..=-1) => "Future dates",
                Some(0) => "Today",
                Some(1) => "Yesterday",
                Some(2..=7) => "Last 7 days",
                Some(8..=30) => "Last 30 days",
                Some(_) => "Older",
                None => "Date unavailable",
            };
            item.row.date_group = if label == last { "".into() } else {
                sections += 1;
                last = label;
                label.into()
            };
            item.row.date_sections = sections;
        }
    }
    if layout.grouped {
        let mut last = None;
        for entry in entries {
            if last.as_ref() != Some(&entry.row.kind) {
                entry.row.group = entry.row.kind.clone();
                last = Some(entry.row.kind.clone());
            }
        }
    }
}
