use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    sync::Arc,
};

use velocity_core::index_provider::FileEventKind;
use windows_sys::Win32::{
    Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    },
    System::Ioctl::{
        USN_REASON_CLOSE, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
        USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
    },
};

use super::activity::ObservedFile;
use super::{open_directory, Exclusions, Record, ScopedLink};
use crate::{query::Term, Entry};

const MAX_NAMES: usize = 256;
const MAX_EVENTS: usize = 512;
const NAME_REASONS: u32 = USN_REASON_FILE_CREATE
    | USN_REASON_FILE_DELETE
    | USN_REASON_RENAME_NEW_NAME
    | USN_REASON_RENAME_OLD_NAME;

#[derive(Default)]
pub(super) struct RenameEvents {
    records: Vec<Record>,
    pub(super) overflow: bool,
}

impl RenameEvents {
    pub(super) fn record(&mut self, record: Record) {
        // Close records summarize earlier changes. They are not another rename.
        if record.reason & USN_REASON_CLOSE != 0 {
            return;
        }
        if self.records.len() < MAX_EVENTS {
            self.records.push(record);
        } else {
            self.overflow = true;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PreviousNames(Arc<Vec<PreviousName>>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct PreviousName {
    id: u64,
    parent: u64,
    old_name: OsString,
    old_key: String,
    target: Arc<Entry>,
}

impl PreviousNames {
    pub(super) fn reconcile(
        &mut self,
        before: &[ScopedLink],
        after: &[ScopedLink],
        events: RenameEvents,
        exclusions: &Exclusions,
    ) -> Vec<ObservedFile> {
        if events.overflow {
            *self = Self::default();
            return Vec::new();
        }
        if self.is_empty()
            && !events.records.iter().any(|record| {
                record.reason & (USN_REASON_RENAME_OLD_NAME | USN_REASON_FILE_CREATE) != 0
            })
        {
            return Vec::new();
        }
        if events.records.is_empty() {
            return Vec::new();
        }
        let mut ids: HashSet<_> = events.records.iter().map(|record| record.id).collect();
        ids.extend(self.0.iter().map(|name| name.id));
        let before = unique_links(before, &ids);
        let after_by_id = unique_links(after, &ids);
        let mut names = self.0.as_ref().clone();
        let mut positions: HashMap<_, _> = before
            .iter()
            .filter_map(|(&id, link)| Some((id, link.as_ref()?.entry.name.clone())))
            .collect();
        let mut pending = HashMap::new();
        let mut observed = Vec::new();
        for record in events.records {
            let reason = record.reason & NAME_REASONS;
            if reason & (USN_REASON_FILE_CREATE | USN_REASON_RENAME_NEW_NAME) != 0 {
                let key = record.name.to_string_lossy().to_lowercase();
                names.retain(|name| name.parent != record.parent_id || name.old_key != key);
            }
            let previous = pending.remove(&record.id);
            let start = before.get(&record.id).and_then(|link| *link);
            if reason == USN_REASON_RENAME_OLD_NAME
                && previous.is_none()
                && start.is_some_and(|link| link.parent_id == record.parent_id)
                && positions.get(&record.id) == Some(&record.name)
            {
                pending.insert(record.id, (record.parent_id, record.name));
                continue;
            }
            let target = after_by_id.get(&record.id).and_then(|link| *link);
            if reason == USN_REASON_FILE_CREATE && !before.contains_key(&record.id) {
                if let Some(target) = target.filter(|link| {
                    link.parent_id == record.parent_id && link.entry.name == record.name
                }) {
                    observed.extend(ObservedFile::new(
                        target,
                        FileEventKind::Appeared,
                        record.timestamp,
                    ));
                }
            }
            if let (Some((old_parent, old_name)), Some(target)) = (previous, target) {
                let old_key = old_name.to_string_lossy().to_lowercase();
                if reason & USN_REASON_RENAME_NEW_NAME != 0
                    && reason & (USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE) == 0
                    && target.parent_id == record.parent_id
                    && Path::new(&record.name).file_name() == Some(record.name.as_os_str())
                    && !exclusions.matches(&target.entry.parent.join(&record.name), false)
                {
                    if old_parent != record.parent_id {
                        if target.entry.name == record.name {
                            observed.extend(ObservedFile::new(
                                target,
                                FileEventKind::Appeared,
                                record.timestamp,
                            ));
                        }
                        positions.remove(&record.id);
                        names.retain(|name| name.id != record.id);
                        continue;
                    }
                    if exclusions.matches(&target.entry.parent.join(&old_name), false) {
                        positions.remove(&record.id);
                        names.retain(|name| name.id != record.id);
                        continue;
                    }
                    if old_name != record.name {
                        observed.extend(ObservedFile::new(
                            target,
                            FileEventKind::Renamed,
                            record.timestamp,
                        ));
                    }
                    if old_key != record.name.to_string_lossy().to_lowercase() {
                        names.push(PreviousName {
                            id: record.id,
                            parent: record.parent_id,
                            old_name,
                            old_key,
                            target: target.entry.clone(),
                        });
                    }
                    positions.insert(record.id, record.name);
                    continue;
                }
            }
            positions.remove(&record.id);
            names.retain(|name| name.id != record.id);
        }
        let mut candidates: HashMap<_, HashSet<_>> = HashMap::new();
        for name in &names {
            candidates
                .entry(name.parent)
                .or_default()
                .insert(name.old_key.as_str());
        }
        let occupied: HashSet<_> = after
            .iter()
            .map(|link| (link.parent_id, link.entry.name_key.as_str()))
            .filter(|(parent, name)| {
                candidates
                    .get(parent)
                    .is_some_and(|keys| keys.contains(name))
            })
            .collect();
        names.retain_mut(|name| {
            if let Some(Some(link)) = after_by_id.get(&name.id) {
                if !pending.contains_key(&name.id)
                    && name.parent == link.parent_id
                    && name.target.parent == link.entry.parent
                    && positions.get(&name.id) == Some(&link.entry.name)
                    && !occupied.contains(&(name.parent, name.old_key.as_str()))
                {
                    name.target = link.entry.clone();
                    return true;
                }
            }
            false
        });
        names.drain(..names.len().saturating_sub(MAX_NAMES));
        self.0 = Arc::new(names);
        observed.retain(|event| {
            !pending.contains_key(&event.link.id)
                && (event.kind() != FileEventKind::Renamed
                    || positions.get(&event.link.id) == Some(&event.link.entry.name))
        });
        observed
    }

    pub(crate) fn matches(
        &self,
        root: &Path,
        serial: u32,
        terms: &[Term],
    ) -> Vec<(Arc<Entry>, String)> {
        self.0
            .iter()
            .rev()
            .filter_map(|name| {
                let target = &name.target;
                if terms
                    .iter()
                    .all(|term| term.matches(&target.name_key, &target.path_key, false))
                    || !terms.iter().all(|term| {
                        term.matches_previous_name(
                            &name.old_key,
                            &target.name_key,
                            &target.path_key,
                        )
                    })
                    || !name.is_accessible(root, serial)
                {
                    return None;
                }
                Some((target.clone(), name.old_name.to_string_lossy().into_owned()))
            })
            .collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

pub(super) fn unique_links<'a>(
    links: &'a [ScopedLink],
    ids: &HashSet<u64>,
) -> HashMap<u64, Option<&'a ScopedLink>> {
    let mut unique = HashMap::new();
    for link in links.iter().filter(|link| ids.contains(&link.id)) {
        unique
            .entry(link.id)
            .and_modify(|value| *value = None)
            .or_insert((!link.entry.is_directory).then_some(link));
    }
    unique
}

impl PreviousName {
    fn is_accessible(&self, root: &Path, serial: u32) -> bool {
        matches!(
            fs::symlink_metadata(self.target.parent.join(&self.old_name)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        ) && live_file(root, serial, self.id, self.parent, &self.target)
    }
}

pub(super) fn live_file(root: &Path, serial: u32, id: u64, parent: u64, entry: &Entry) -> bool {
    if !entry.parent.starts_with(root) {
        return false;
    }
    for directory in entry
        .parent
        .ancestors()
        .take_while(|path| path.starts_with(root))
    {
        let Ok((_, directory_id)) = open_directory(directory, serial) else {
            return false;
        };
        if directory == entry.parent.as_ref() && directory_id != parent {
            return false;
        }
    }
    let current = entry.parent.join(&entry.name);
    let Ok(handle) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(current)
    else {
        return false;
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // Recheck the identity under the search token. A recycled path cannot inherit a match.
    (unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) }) != 0
        && info.dwVolumeSerialNumber == serial
        && info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0
        && (u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)) == id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::make_entry;

    fn link(id: u64, parent: u64, name: &str) -> ScopedLink {
        ScopedLink {
            id,
            parent_id: parent,
            entry: make_entry(&Arc::from(Path::new(r"X:ixtures")), name.into(), false),
        }
    }

    fn event(link: &ScopedLink, reason: u32) -> Record {
        Record {
            id: link.id,
            parent_id: link.parent_id,
            name: link.entry.name.clone(),
            reason,
            usn: 0,
            timestamp: 0,
            attributes: 0,
        }
    }

    fn events(records: impl IntoIterator<Item = Record>) -> RenameEvents {
        let mut events = RenameEvents::default();
        for record in records {
            events.record(record);
        }
        events
    }

    #[test]
    fn rename_chain_follows_current_file_and_reuse_retires_only_the_reused_name() {
        let first = link(3, 7, "first.txt");
        let second = link(3, 7, "second.txt");
        let current = link(3, 7, "current.pdf");
        let reused = link(4, 7, "FIRST.txt");
        let exclusions = Exclusions::new(&[]).unwrap();
        let mut names = PreviousNames::default();
        names.reconcile(
            std::slice::from_ref(&first),
            std::slice::from_ref(&current),
            events([
                event(&first, USN_REASON_RENAME_OLD_NAME),
                event(&second, USN_REASON_RENAME_NEW_NAME),
                event(
                    &second,
                    USN_REASON_CLOSE | USN_REASON_RENAME_OLD_NAME | USN_REASON_RENAME_NEW_NAME,
                ),
                event(&second, USN_REASON_RENAME_OLD_NAME),
                event(&current, USN_REASON_RENAME_NEW_NAME),
            ]),
            &exclusions,
        );
        assert_eq!(names.0.len(), 2);
        assert!(names.0.iter().all(|alias| alias.target == current.entry));
        let terms = Term::parse("second ext:pdf").unwrap();
        assert!(terms.iter().all(|term| term.matches_previous_name(
            "second.txt",
            &current.entry.name_key,
            &current.entry.path_key
        )));
        let terms = Term::parse("second ext:txt").unwrap();
        assert!(!terms.iter().all(|term| term.matches_previous_name(
            "second.txt",
            &current.entry.name_key,
            &current.entry.path_key
        )));

        // Reuse still retires the alias if the new occupant was deleted before publication.
        names.reconcile(
            std::slice::from_ref(&current),
            std::slice::from_ref(&current),
            events([
                event(&reused, USN_REASON_FILE_CREATE),
                event(&reused, USN_REASON_FILE_DELETE),
            ]),
            &exclusions,
        );
        assert_eq!(names.0.len(), 1);
        assert_eq!(names.0[0].old_name, "second.txt");
    }

    #[test]
    fn incomplete_pairs_moves_duplicate_links_and_overflows_do_not_publish_aliases() {
        let first = link(3, 7, "first.txt");
        let current = link(3, 7, "current.txt");
        let moved = link(3, 8, "current.txt");
        let exclusions = Exclusions::new(&[]).unwrap();
        let mut names = PreviousNames::default();
        for (before, after, records) in [
            (
                vec![first.clone()],
                vec![current.clone()],
                vec![event(&current, USN_REASON_RENAME_NEW_NAME)],
            ),
            (
                vec![first.clone()],
                vec![moved.clone()],
                vec![
                    event(&first, USN_REASON_RENAME_OLD_NAME),
                    event(&moved, USN_REASON_RENAME_NEW_NAME),
                ],
            ),
            (
                vec![first.clone(), link(3, 7, "hardlink.txt")],
                vec![current.clone()],
                vec![
                    event(&first, USN_REASON_RENAME_OLD_NAME),
                    event(&current, USN_REASON_RENAME_NEW_NAME),
                ],
            ),
        ] {
            names.reconcile(&before, &after, events(records), &exclusions);
            assert!(names.is_empty());
        }

        names.reconcile(
            std::slice::from_ref(&first),
            std::slice::from_ref(&current),
            events([
                event(&first, USN_REASON_RENAME_OLD_NAME),
                event(&current, USN_REASON_RENAME_NEW_NAME),
            ]),
            &exclusions,
        );
        assert!(!names.is_empty());
        names.reconcile(
            std::slice::from_ref(&current),
            std::slice::from_ref(&current),
            events(std::iter::repeat_n(
                event(&current, USN_REASON_FILE_CREATE),
                MAX_EVENTS + 1,
            )),
            &exclusions,
        );
        assert!(names.is_empty());
    }
}
