//! This user's Recycle Bin. Windows keeps a small record ($I…) beside each deleted item ($R…).
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result};
use slint::ComponentHandle;

use super::{
    model::{entry, sort, Listing, Location, ReadRequest},
    Browser,
};
use crate::{file_jobs, WorkspaceWindow};

pub(super) const ADDRESS: &str = "shell:RecycleBinFolder";
/// Seconds between 1601, where Windows starts counting, and 1970.
pub(super) const EPOCH: u64 = 11_644_473_600;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Deleted {
    record: PathBuf,
    item: PathBuf,
    original: PathBuf,
    size: u64,
    deleted: u64,
}

fn parse(bytes: &[u8]) -> Option<(u64, u64, PathBuf)> {
    let number = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    let name = match number(0)? {
        1 => bytes.get(24..)?,
        2 => {
            let units = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
            bytes.get(28..28 + units.checked_mul(2)?)?
        }
        _ => return None,
    };
    let units: Vec<u16> = name
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|&unit| unit != 0)
        .collect();
    use std::os::windows::ffi::OsStringExt;
    let original = PathBuf::from(std::ffi::OsString::from_wide(&units));
    original
        .is_absolute()
        .then_some((number(8)?, (number(16)? / 10_000_000).saturating_sub(EPOCH), original))
}

fn read(record: &Path) -> Option<Deleted> {
    let name = record.file_name()?.to_str()?;
    let item = record.with_file_name(format!("$R{}", name.strip_prefix("$I")?));
    item.symlink_metadata().ok()?;
    if record.symlink_metadata().ok()?.len() > 128 * 1024 {
        return None;
    }
    let (size, deleted, original) = parse(&fs::read(record).ok()?)?;
    Some(Deleted { record: record.into(), item, original, size, deleted })
}

/// The bin of each local drive. Every user has their own folder, named by their security identifier.
fn bins() -> Vec<PathBuf> {
    bins_on(|_| true)
}

/// Other drives are not touched, because one that sleeps takes seconds to answer.
fn bins_on(wanted: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    #[cfg(any(test, feature = "desktop-acceptance"))]
    if let Some(bin) = super::pretend_bin::folder() {
        return if bin.is_dir() { vec![bin] } else { vec![] };
    }
    use windows_sys::Win32::{
        Foundation::{CloseHandle, LocalFree},
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return vec![];
    }
    let mut buffer = [0u64; 32];
    let mut used = 0;
    let known = unsafe {
        GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &mut used)
    };
    unsafe { CloseHandle(token) };
    let mut text = std::ptr::null_mut();
    if known == 0
        || unsafe { ConvertSidToStringSidW((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text) } == 0
    {
        return vec![];
    }
    let sid = unsafe {
        let length = (0..).take_while(|&at| *text.add(at) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        sid
    };
    let drives = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|drive| drives & (1 << drive) != 0)
        .map(|drive| format!("{}:\\", char::from(b'A' + drive)))
        .filter(|root| wanted(root))
        .filter(|root| {
            let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
            unsafe { GetDriveTypeW(wide.as_ptr()) == 3 }
        })
        .map(|root| Path::new(&root).join("$Recycle.Bin").join(&sid))
        .filter(|bin| bin.is_dir())
        .collect()
}

fn deleted(bins: &[PathBuf], cancel: &AtomicBool) -> Vec<Deleted> {
    let mut found = Vec::new();
    for bin in bins {
        for child in fs::read_dir(bin).into_iter().flatten().flatten() {
            if cancel.load(Ordering::Acquire) {
                return found;
            }
            if child.file_name().to_string_lossy().starts_with("$I") {
                found.extend(read(&child.path()));
            }
        }
    }
    found
}

/// Finds what was just deleted. A bin can hold thousands of older items, whose records are not opened.
pub(crate) fn in_bin_since(gone: &file_jobs::Reviewed, since: std::time::SystemTime) -> Vec<(PathBuf, PathBuf)> {
    if gone.is_empty() {
        return vec![];
    }
    let since = since - std::time::Duration::from_secs(2);
    let mut folders = std::collections::HashMap::new();
    for folder in gone.keys().filter_map(|path| path.parent()) {
        folders.entry(folder.to_owned()).or_insert_with(|| file_jobs::long_name(folder));
    }
    let same = |path: &Path| {
        let folder = path.parent().and_then(|folder| folders.get(folder));
        let long = folder.zip(path.file_name()).map(|(folder, name)| folder.join(name));
        super::display(long.as_deref().unwrap_or(path)).to_lowercase()
    };
    let mut expected = std::collections::HashMap::<_, Vec<_>>::new();
    for (path, identity) in gone {
        expected.entry(same(path)).or_default().push((path, *identity));
    }
    let starts: std::collections::HashSet<_> = expected.keys().map(|path| path.chars().take(3).collect::<String>()).collect();
    let mut found = std::collections::HashMap::new();
    for bin in bins_on(|root| starts.contains(&root.to_lowercase())) {
        for child in fs::read_dir(bin).into_iter().flatten().flatten() {
            let new = child.file_name().to_string_lossy().starts_with("$I")
                && child.metadata().and_then(|data| data.created()).is_ok_and(|created| created >= since);
            if let Some(item) = new.then(|| read(&child.path())).flatten() {
                let key = same(&item.original);
                let Some(candidates) = expected.get(&key) else { continue };
                let Ok(current) = file_jobs::recycle_identity(&item.item) else { continue };
                let Some(&(original, _)) = candidates.iter().find(|(_, identity)| *identity == current) else { continue };
                let place = found.entry(original).or_insert_with(|| item.clone());
                if item.deleted > place.deleted {
                    *place = item;
                }
            }
        }
    }
    found.into_iter().map(|(original, item)| (original.clone(), item.item)).collect()
}

/// Puts one item of the bin back and returns where it is now.
pub(crate) fn undelete(item: &Path) -> Result<PathBuf> {
    let bin = item.parent().context("This item is not in the Recycle Bin")?.to_owned();
    Ok(restore(&find(&[bin], item)?)?.0)
}

/// Replacement Undo must restore to the original name, or leave the item in the bin.
pub(crate) fn undelete_exact(item: &Path, destination: &Path) -> Result<PathBuf> {
    let bin = item.parent().context("This item is not in the Recycle Bin")?.to_owned();
    let entry = find(&[bin], item)?;
    let folder = destination.parent().context("Missing original folder")?;
    anyhow::ensure!(entry.original.parent().is_some_and(|original| super::clipboard::same_folder(folder, original))
        && destination.file_name() == entry.original.file_name(), "The Recycle Bin record moved");
    let _parents = file_jobs::pin_folders(folder)?;
    file_jobs::publish(item, destination).context("The original name is no longer available")?;
    let _ = fs::remove_file(entry.record);
    Ok(destination.to_owned())
}

pub(super) fn list(request: &ReadRequest) -> io::Result<Listing> {
    const MOST: usize = 10_000;
    let mut items = deleted(&bins(), &request.cancelled);
    if request.cancelled.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.deleted));
    let query = request.view.query.to_lowercase();
    items.retain(|item| {
        item.original.file_name().is_some_and(|name| name.to_string_lossy().to_lowercase().contains(&query))
    });
    let partial = items.len() > MOST;
    items.truncate(MOST);
    let mut entries: Vec<_> = items
        .into_iter()
        .map(|item| {
            let name = item.original.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let folder = item.item.symlink_metadata().is_ok_and(|data| data.is_dir());
            let mut row = entry(item.item, name, folder, Some(item.size), Some(item.deleted), false);
            row.row.parent = super::display(item.original.parent().unwrap_or(&item.original)).into();
            row.shell = true;
            row
        })
        .collect();
    sort(&mut entries, request.descending, &request.layout);
    Ok(Listing { entries, partial, ..Listing::default() })
}

fn find(bins: &[PathBuf], path: &Path) -> Result<Deleted> {
    anyhow::ensure!(
        path.parent().is_some_and(|parent| bins.iter().any(|bin| bin == parent)),
        "This item is not in the Recycle Bin"
    );
    let name = path.file_name().and_then(|name| name.to_str()).and_then(|name| name.strip_prefix("$R"));
    let record = path.with_file_name(format!("$I{}", name.context("This item has no record")?));
    read(&record).context("This item is no longer in the Recycle Bin")
}

/// Puts an item back. A name that is taken again is never replaced.
fn restore(item: &Deleted) -> Result<(PathBuf, bool)> {
    let folder = item.original.parent().context("The original folder is unknown")?;
    let drive = folder.ancestors().last().unwrap_or(folder);
    anyhow::ensure!(drive.is_dir(), "The original drive is not available");
    fs::create_dir_all(folder)
        .with_context(|| format!("Could not open the original folder {}", folder.display()))?;
    let place = file_jobs::put_back(&item.item, folder, item.original.file_name().unwrap_or_default())?;
    let _ = fs::remove_file(&item.record);
    let renamed = place != item.original;
    Ok((place, renamed))
}

/// The cleanup window can only remove entries from its own preview.
#[derive(Clone, Debug, Default)]
pub(crate) struct BinPreview(Vec<(Deleted, file_jobs::Identity)>);

pub(crate) enum BinOutcome {
    Removed(u64),
    Changed,
    Failed,
}

pub(crate) fn preview_bin(cancel: &AtomicBool) -> Result<BinPreview> {
    scan_for_cleanup(&bins(), cancel)
}

fn scan_for_cleanup(roots: &[PathBuf], cancel: &AtomicBool) -> Result<BinPreview> {
    let mut entries = Vec::new();
    for root in roots {
        for child in fs::read_dir(root)? {
            anyhow::ensure!(!cancel.load(Ordering::Acquire), "Scan stopped");
            let child = child?;
            if child.file_name().to_string_lossy().starts_with("$I") {
                let entry = read(&child.path()).context("Recycle Bin changed during scan")?;
                let identity = file_jobs::file_identity(&entry.item)?;
                entries.push((entry, identity));
            }
        }
    }
    Ok(BinPreview(entries))
}

impl BinPreview {
    pub(crate) fn totals(&self) -> (u64, u64) {
        (self.0.len() as u64, self.0.iter().fold(0u64, |n, (item, _)| n.saturating_add(item.size)))
    }

    pub(crate) fn clean(&self, cancel: &AtomicBool, mut report: impl FnMut(BinOutcome)) {
        for (entry, identity) in &self.0 {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            if read(&entry.record).as_ref() != Some(entry)
                || file_jobs::file_identity(&entry.item).ok().as_ref() != Some(identity)
            {
                report(BinOutcome::Changed);
            } else if purge(entry).is_ok() {
                report(BinOutcome::Removed(entry.size));
            } else {
                report(BinOutcome::Failed);
            }
        }
    }
}

/// Deletes for good. Links are removed without touching what they point to.
fn purge(item: &Deleted) -> io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let kind = item.item.symlink_metadata()?.file_type();
    if kind.is_dir() {
        fs::remove_dir_all(&item.item)?;
    } else if kind.is_symlink_dir() {
        fs::remove_dir(&item.item)?;
    } else {
        fs::remove_file(&item.item)?;
    }
    fs::remove_file(&item.record)
}

fn each(
    paths: &[PathBuf],
    cancel: &AtomicBool,
    mut action: impl FnMut(&Deleted) -> Result<()>,
) -> (usize, Vec<String>) {
    let bins = bins();
    let (mut done, mut problems) = (0, Vec::new());
    for path in paths {
        if cancel.load(Ordering::Acquire) {
            problems.push(format!("Canceled with {} left", paths.len() - done - problems.len()));
            break;
        }
        match find(&bins, path) {
            Ok(item) => match action(&item) {
                Ok(()) => done += 1,
                Err(error) => problems.push(format!(
                    "{} · {error:#}",
                    item.original.file_name().unwrap_or_default().to_string_lossy()
                )),
            },
            Err(error) => problems.push(format!("{error:#}")),
        }
    }
    (done, problems)
}

fn told(mut parts: Vec<String>, problems: Vec<String>) -> String {
    if !problems.is_empty() {
        parts.push(format!("{} failed", problems.len()));
        parts.extend(problems.into_iter().take(3));
    }
    parts.join(" · ")
}

impl Location {
    pub fn is_bin(&self) -> bool {
        matches!(self, Self::Namespace { address, .. } if address == ADDRESS)
    }
}

fn count(items: usize) -> String {
    format!("{items} {}", if items == 1 { "item" } else { "items" })
}

impl Browser {
    pub(super) fn in_bin(&self) -> bool {
        self.state.lock().unwrap().active().is_some_and(|tab| tab.active().view().location.is_bin())
    }

    /// 0 restores the selection, 1 deletes it for good, 2 empties the bin.
    pub(super) fn bin_action(&self, ui: &WorkspaceWindow, action: i32) {
        let paths = {
            let state = self.state.lock().unwrap();
            let Some(pane) = state.active().map(|tab| tab.active()).filter(|pane| pane.view().location.is_bin()) else {
                return;
            };
            if action == 2 {
                vec![]
            } else {
                pane.chosen_items()
            }
        };
        if paths.is_empty() && action != 2 {
            ui.set_action_notice("Select deleted items first".into());
            return;
        }
        match action {
            0 => self.single_job(ui, "Restoring…", move |cancel| {
                let mut renamed = 0;
                let (done, problems) = each(&paths, cancel, |item| {
                    renamed += usize::from(restore(item)?.1);
                    Ok(())
                });
                let mut parts = vec![format!("{} restored", count(done))];
                if renamed > 0 {
                    parts.push(format!("{renamed} got a new name because the old one is in use"));
                }
                Ok((told(parts, problems), None))
            }),
            1 => {
                let text = format!("Permanently delete {}? This cannot be undone.", count(paths.len()));
                self.ask(ui, &text, "Delete permanently", move |this, ui| this.purge_items(ui, paths));
            }
            _ => {
                let (weak, this) = (ui.as_weak(), self.clone());
                // Only items that are counted here can be deleted after the answer.
                let count_items = self.services.runtime.spawn_blocking(|| {
                    let items = deleted(&bins(), &AtomicBool::new(false));
                    items.into_iter().map(|item| item.item).collect::<Vec<_>>()
                });
                let _ = slint::spawn_local(async move {
                    let (Ok(items), Some(ui)) = (count_items.await, weak.upgrade()) else { return };
                    if items.is_empty() {
                        ui.set_action_notice("The Recycle Bin is empty".into());
                        return;
                    }
                    let text = format!(
                        "Empty the Recycle Bin? {} will be permanently deleted. This cannot be undone.",
                        count(items.len())
                    );
                    this.ask(&ui, &text, "Empty Recycle Bin", move |this, ui| this.purge_items(ui, items));
                });
            }
        }
    }

    fn purge_items(&self, ui: &WorkspaceWindow, paths: Vec<PathBuf>) {
        self.single_job(ui, "Deleting permanently…", move |cancel| {
            let (done, problems) = each(&paths, cancel, |item| Ok(purge(item)?));
            Ok((told(vec![format!("{} permanently deleted", count(done))], problems), None))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bury(bin: &Path, code: &str, original: &Path, text: &str) -> Deleted {
        fs::create_dir_all(bin).unwrap();
        let mut record = 2u64.to_le_bytes().to_vec();
        record.extend((text.len() as u64).to_le_bytes());
        record.extend(((1_700_000_000 + EPOCH) * 10_000_000).to_le_bytes());
        use std::os::windows::ffi::OsStrExt;
        let name: Vec<u16> = original.as_os_str().encode_wide().chain(Some(0)).collect();
        record.extend((name.len() as u32).to_le_bytes());
        record.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
        fs::write(bin.join(format!("$I{code}")), record).unwrap();
        fs::write(bin.join(format!("$R{code}")), text).unwrap();
        read(&bin.join(format!("$I{code}"))).unwrap()
    }

    #[test]
    fn cleanup_keeps_new_changed_and_canceled_items() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let put = |name| bury(&bin, name, &root.path().join(name), "old");
        let a = put("AAAAAA");
        let b = put("BBBBBB");
        let cancel = AtomicBool::new(false);
        let snapshot = scan_for_cleanup(&[bin.clone()], &cancel).unwrap();
        let c = put("CCCCCC");
        fs::write(&b.item, "changed after preview").unwrap();
        let mut seen = Vec::new();
        snapshot.clean(&AtomicBool::new(true), |outcome| seen.push(outcome));
        assert!(seen.is_empty());
        snapshot.clean(&cancel, |outcome| seen.push(outcome));
        assert_eq!(seen.len(), 2);
        assert!(!a.item.exists() && !a.record.exists());
        assert!(b.item.exists() && c.item.exists());
        assert_eq!(fs::read(b.item).unwrap(), b"changed after preview");
    }

    #[test]
    fn deleted_items_return_to_their_folder_without_replacing_anything() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let original = root.path().join("gone/notes पत्र.txt");
        let first = bury(&bin, "AAAAAA.txt", &original, "first");
        assert_eq!((first.size, first.deleted, &first.original), (5, 1_700_000_000, &original));
        let second = bury(&bin, "BBBBBB.txt", &original, "second");
        assert_eq!(deleted(&[bin.clone()], &AtomicBool::new(false)).len(), 2);
        assert_eq!(restore(&first).unwrap(), (original.clone(), false));
        let (place, renamed) = restore(&second).unwrap();
        assert!(renamed);
        assert_eq!(fs::read(&original).unwrap(), b"first");
        assert_eq!(fs::read(place).unwrap(), b"second");
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 0);
        // Only records inside the bin are accepted.
        assert!(find(&[bin.clone()], &original).is_err());
        let third = bury(&bin, "CCCCCC.txt", &original, "third");
        assert_eq!(find(&[bin.clone()], &third.item).unwrap(), third);
        purge(&third).unwrap();
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 0);
        assert_eq!(fs::read(&original).unwrap(), b"first");
    }

    #[test]
    fn damaged_records_are_ignored() {
        assert!(parse(b"").is_none());
        assert!(parse(&[2; 27]).is_none());
        let mut huge = vec![0; 28];
        huge[0] = 2;
        huge[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&huge).is_none());
    }
}
