//! Archives as folders for the Workspace.
//!
//! An archive is read once and kept while a tab shows it. A place in it is written like `docs/letters`,
//! and goes on inside an archive that lies there: `docs/old.zip/letters`.
use std::{
    cmp::Ordering as Order,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{anyhow, ensure, Context, Result};

use super::{
    browse::{self, Archive, Member},
    edit,
    unpack::{self, Switches, LOCKED},
    Secret,
};

/// Files taken out for a preview or to be opened. More than this many replace the oldest.
const HELD: usize = 12;

#[derive(Default)]
pub(crate) struct Node {
    pub name: Box<str>,
    parent: u32,
    pub children: Vec<u32>,
    /// None for folders that are only known from the names in them.
    member: Option<u32>,
    pub folder: bool,
    pub encrypted: bool,
    /// Folders have the sum of their files, as far as it is known.
    pub size: Option<u64>,
    pub packed: Option<u64>,
    pub modified: Option<u64>,
    crc: u32,
    pub files: usize,
}

pub(crate) struct Opened {
    /// The archive on disk. For an archive in an archive this is a copy.
    pub file: PathBuf,
    pub nodes: Vec<Node>,
    /// Links, unsafe names and names that come up again.
    pub skipped: usize,
    pub locked: bool,
    pub editable: bool,
    /// What the archive takes on disk.
    pub bytes: u64,
    archive: Archive,
    outer: Option<(Arc<Opened>, Arc<Held>)>,
    held: Mutex<Vec<(usize, Arc<Held>)>>,
}

/// A file from an archive or a phone that exists as long as someone needs it.
pub(crate) struct Held {
    pub path: PathBuf,
    hold: tempfile::TempDir,
}

const EDITED: &str = "velocity-edited";

impl Held {
    pub fn new(path: PathBuf, hold: tempfile::TempDir) -> Self {
        Self { path, hold }
    }

    /// The copy has changes that are not in the archive. If it is left behind, no later start removes it.
    pub fn treasure(&self) {
        let _ = std::fs::write(self.path.with_file_name(EDITED), "");
    }

    /// Removes the copy now, even while a finished job still knows it.
    pub fn discard(&self) {
        let _ = std::fs::remove_file(self.path.with_file_name(EDITED));
        let _ = std::fs::remove_dir_all(self.hold.path());
    }
}

/// A folder of an archive.
#[derive(Clone)]
pub(crate) struct Spot {
    pub opened: Arc<Opened>,
    pub node: usize,
    /// Where the archive itself lies in the outer one. Empty for the outer one.
    pub lead: String,
}

/// The archive at this place needs a password first.
#[derive(Debug)]
pub(crate) struct Locked(pub String);

impl std::fmt::Display for Locked {
    fn fmt(&self, form: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        form.write_str(LOCKED)
    }
}

impl std::error::Error for Locked {}

struct Known {
    path: PathBuf,
    lead: String,
    secret: Secret,
    opened: Option<Arc<Opened>>,
}

static KNOWN: Mutex<Vec<Known>> = Mutex::new(Vec::new());

fn known<T>(path: &Path, lead: &str, read: impl FnOnce(&mut Known) -> T) -> T {
    let mut all = KNOWN.lock().unwrap();
    let index = all.iter().position(|known| known.path == path && known.lead == lead).unwrap_or_else(|| {
        all.push(Known { path: path.into(), lead: lead.into(), secret: Secret::default(), opened: None });
        all.len() - 1
    });
    read(&mut all[index])
}

/// Forgets archives and their passwords once no tab leads to them.
pub(crate) fn keep_only(shown: &HashSet<PathBuf>) {
    let mut all = KNOWN.lock().unwrap();
    let gone: Vec<_> = all.extract_if(.., |known| !shown.contains(&known.path)).collect();
    drop(all);
    drop(gone);
}

pub(crate) fn secret(path: &Path, lead: &str) -> Secret {
    let all = KNOWN.lock().unwrap();
    all.iter().find(|known| known.path == path && known.lead == lead).map(|known| known.secret.clone()).unwrap_or_default()
}

/// Keeps the password when it is right.
pub(crate) fn unlock(path: &Path, lead: &str, text: &str, switches: &Switches) -> Result<bool> {
    let secret = Secret::new(text);
    let file = if lead.is_empty() {
        path.to_owned()
    } else {
        let (folder, name) = split(lead);
        let outer = visit(path, folder, switches)?;
        let node = outer.child(name).context("The archive changed")?;
        outer.opened.fetch(node, &outer.switches(path, switches), u64::MAX)?.path.clone()
    };
    let fits = !secret.is_empty() && unpack::fits(&file, &Switches { secret: secret.clone(), ..switches.clone() })?;
    if fits {
        known(path, lead, |known| known.secret = secret);
    }
    Ok(fits)
}

pub(crate) fn split(inside: &str) -> (&str, &str) {
    inside.rsplit_once('/').unwrap_or(("", inside))
}

pub(crate) fn join(folder: &str, name: &str) -> String {
    match (folder, name) {
        ("", _) => name.into(),
        (_, "") => folder.into(),
        _ => format!("{folder}/{name}"),
    }
}

/// Finds a folder of an archive, and opens the archives on the way there.
pub(crate) fn visit(path: &Path, inside: &str, switches: &Switches) -> Result<Spot> {
    let mut opened = open(path, "", None, switches)?;
    let mut lead = String::new();
    let mut node = 0;
    for name in inside.split('/').filter(|name| !name.is_empty()) {
        let missing = || std::io::Error::from(std::io::ErrorKind::NotFound);
        node = opened.child(node, name).ok_or_else(missing)?;
        if opened.nodes[node].folder {
            continue;
        }
        let spot = Spot { opened: opened.clone(), node, lead: lead.clone() };
        let place = join(&lead, &opened.name(node));
        ensure!(super::opens(Path::new(name)), "{name} is not an archive");
        let inner = opened.fetch(node, &spot.switches(path, switches), u64::MAX).map_err(|error| told(error, &lead))?;
        opened = open(path, &place, Some((opened, inner)), switches)?;
        lead = place;
        node = 0;
    }
    Ok(Spot { opened, node, lead })
}

fn told(error: anyhow::Error, lead: &str) -> anyhow::Error {
    if unpack::locked(&error) && error.downcast_ref::<Locked>().is_none() { Locked(lead.into()).into() } else { error }
}

fn open(path: &Path, lead: &str, outer: Option<(Arc<Opened>, Arc<Held>)>, switches: &Switches) -> Result<Arc<Opened>> {
    let (secret, kept) = known(path, lead, |known| (known.secret.clone(), known.opened.clone()));
    let same = |old: &Arc<Opened>| match (&old.outer, &outer) {
        (Some((old, _)), Some((new, _))) => Arc::ptr_eq(old, new),
        (None, None) => old.archive.current(),
        _ => false,
    };
    if let Some(kept) = kept.filter(same) {
        return Ok(kept);
    }
    let file = outer.as_ref().map_or_else(|| path.to_owned(), |(_, held)| held.path.clone());
    file.symlink_metadata()?;
    let switches = Switches { secret, ..switches.clone() };
    let archive = browse::list(file.clone(), &switches).map_err(|error| told(error, lead))?;
    let editable = outer.is_none() && edit::editable(&file);
    let opened = Arc::new(Opened::new(archive, editable, outer));
    known(path, lead, |known| known.opened = Some(opened.clone()));
    Ok(opened)
}

/// Names in the order that people expect, whatever their case.
fn order(a: &str, b: &str) -> Order {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

impl Spot {
    pub fn child(&self, name: &str) -> Option<usize> {
        self.opened.child(self.node, name)
    }

    /// The place of a node, seen from the outer archive.
    #[cfg(test)]
    pub fn place(&self, node: usize) -> String {
        join(&self.lead, &self.opened.name(node))
    }

    /// The same switches, with the password of this archive.
    pub fn switches(&self, path: &Path, switches: &Switches) -> Switches {
        Switches { secret: secret(path, &self.lead), ..switches.clone() }
    }
}

impl Opened {
    fn new(mut archive: Archive, editable: bool, outer: Option<(Arc<Opened>, Arc<Held>)>) -> Self {
        let mut nodes = vec![Node { folder: true, ..Node::default() }];
        let mut places: HashMap<String, u32> = HashMap::new();
        let mut skipped = archive.skipped;
        for member in std::mem::take(&mut archive.members) {
            let Some(parent) = folder(&mut nodes, &mut places, split(&member.name).0) else {
                skipped += 1;
                continue;
            };
            let name = split(&member.name).1.into();
            let index = match places.get(&member.name).copied() {
                Some(old) if member.folder && nodes[old as usize].folder => old,
                // Unpacking keeps the first one of two names as well.
                Some(_) => {
                    skipped += 1;
                    continue;
                }
                None => {
                    let index = nodes.len() as u32;
                    nodes.push(Node { parent, ..Node::default() });
                    nodes[parent as usize].children.push(index);
                    places.insert(member.name.clone(), index);
                    index
                }
            };
            let node = &mut nodes[index as usize];
            node.name = name;
            node.member = Some(member.index as u32);
            node.folder = member.folder;
            node.encrypted = member.encrypted;
            node.modified = member.modified;
            node.crc = member.crc;
            if !member.folder {
                (node.size, node.packed, node.files) = (member.size, member.packed, 1);
            }
        }
        drop(places);
        let names: Vec<Box<str>> = nodes.iter().map(|node| node.name.to_lowercase().into()).collect();
        for index in 0..nodes.len() {
            let mut children = std::mem::take(&mut nodes[index].children);
            children.sort_unstable_by(|&a, &b| {
                let (a, b) = (a as usize, b as usize);
                names[a].cmp(&names[b]).then_with(|| nodes[a].name.cmp(&nodes[b].name))
            });
            nodes[index].children = children;
        }
        for node in nodes.iter_mut().filter(|node| node.folder) {
            (node.size, node.packed) = (Some(0), Some(0));
        }
        // A folder always has a smaller number than what it holds.
        for index in (1..nodes.len()).rev() {
            let (size, packed, files, modified) = {
                let node = &nodes[index];
                (node.size, node.packed, node.files, node.modified)
            };
            let above = nodes[index].parent as usize;
            let above = &mut nodes[above];
            above.size = above.size.zip(size).map(|(a, b)| a.saturating_add(b));
            above.packed = above.packed.zip(packed).map(|(a, b)| a.saturating_add(b));
            above.files += files;
            // Folders that the archive never mentions are as new as their newest file.
            if above.member.is_none() {
                above.modified = above.modified.max(modified);
            }
        }
        Self {
            file: archive.path.clone(),
            locked: nodes.iter().any(|node| node.encrypted),
            nodes,
            skipped,
            editable,
            bytes: archive.bytes(),
            archive,
            outer,
            held: Mutex::default(),
        }
    }

    pub fn child(&self, folder: usize, name: &str) -> Option<usize> {
        let children = &self.nodes.get(folder)?.children;
        let at = children.binary_search_by(|&child| order(&self.nodes[child as usize].name, name)).ok()?;
        Some(children[at] as usize)
    }

    /// The full name in this archive.
    pub fn name(&self, node: usize) -> String {
        let mut parts = Vec::new();
        let mut at = node;
        while at != 0 {
            parts.push(&*self.nodes[at].name);
            at = self.nodes[at].parent as usize;
        }
        parts.reverse();
        parts.join("/")
    }

    fn member(&self, node: usize) -> Result<Member> {
        let found = self.nodes.get(node).filter(|node| !node.folder).ok_or_else(|| anyhow!("Choose a file"))?;
        Ok(Member {
            index: found.member.unwrap_or_default() as usize,
            name: self.name(node),
            encrypted: found.encrypted,
            size: found.size,
            packed: found.packed,
            modified: found.modified,
            crc: found.crc,
            folder: false,
        })
    }

    /// Unpacks one file into a folder of its own, unless it is there already.
    pub fn fetch(&self, node: usize, switches: &Switches, most: u64) -> Result<Arc<Held>> {
        let ready = |held: &Held| held.path.symlink_metadata().is_ok();
        {
            let mut held = self.held.lock().unwrap();
            if let Some(at) = held.iter().position(|(known, held)| *known == node && ready(held)) {
                let found = held.remove(at);
                held.push(found);
                return Ok(held.last().unwrap().1.clone());
            }
        }
        let member = self.member(node)?;
        ensure!(member.size.is_none_or(|size| size <= most), browse::TOO_LONG);
        let folder = tempfile::Builder::new().prefix(super::HOLD).tempdir()?;
        let path = browse::take(&self.archive, &member, switches, folder.path(), most)?;
        let taken = Arc::new(Held { path, hold: folder });
        let mut held = self.held.lock().unwrap();
        held.push((node, taken.clone()));
        if held.len() > HELD {
            held.remove(0);
        }
        Ok(taken)
    }

    /// A file was handed to another app, which may write to it. The next reader gets a fresh copy.
    pub fn give(&self, node: usize) {
        self.held.lock().unwrap().retain(|(known, _)| *known != node);
    }
}

/// The folder with this name, made with everything above it when it is not there yet.
fn folder(nodes: &mut Vec<Node>, places: &mut HashMap<String, u32>, name: &str) -> Option<u32> {
    if name.is_empty() {
        return Some(0);
    }
    if let Some(&index) = places.get(name) {
        return nodes[index as usize].folder.then_some(index);
    }
    let (above, last) = split(name);
    let parent = folder(nodes, places, above)?;
    let index = nodes.len() as u32;
    nodes.push(Node { name: last.into(), parent, folder: true, ..Node::default() });
    nodes[parent as usize].children.push(index);
    places.insert(name.into(), index);
    Some(index)
}

/// Removes copies that an earlier run could not, because another app still had them open.
pub(crate) fn sweep() {
    let old = std::time::Duration::from_secs(24 * 60 * 60);
    for entry in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(super::HOLD);
        let aged = entry.metadata().ok().filter(|data| data.is_dir()).and_then(|data| data.modified().ok()).and_then(|time| time.elapsed().ok());
        if ours && aged.is_some_and(|age| age > old) && !entry.path().join(EDITED).exists() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut out = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, data) in files {
            if name.ends_with('/') {
                out.add_directory(*name, zip::write::SimpleFileOptions::default()).unwrap();
            } else {
                out.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                out.write_all(data).unwrap();
            }
        }
        out.finish().unwrap();
    }

    fn names(spot: &Spot) -> Vec<String> {
        spot.opened.nodes[spot.node].children.iter().map(|&child| spot.opened.nodes[child as usize].name.to_string()).collect()
    }

    #[test]
    fn archives_read_like_folders_and_lead_into_each_other() {
        let root = tempfile::tempdir().unwrap();
        let (inner, outer) = (root.path().join("inner.zip"), root.path().join("outer.zip"));
        zip(&inner, &[("deep/letter.txt", b"hello")]);
        let packed = std::fs::read(&inner).unwrap();
        zip(&outer, &[("docs/b.txt", b"12345"), ("docs/A.txt", b"123"), ("docs/old/inner.zip", &packed), ("empty/", b"")]);
        let switches = Switches::default();
        let top = visit(&outer, "", &switches).unwrap();
        assert_eq!(names(&top), ["docs", "empty"]);
        let docs = visit(&outer, "docs", &switches).unwrap();
        assert!(Arc::ptr_eq(&docs.opened, &top.opened));
        assert_eq!(names(&docs), ["A.txt", "b.txt", "old"]);
        let node = &docs.opened.nodes[docs.node];
        assert_eq!((node.files, node.size), (3, Some(8 + packed.len() as u64)));
        assert!(docs.opened.editable && !docs.opened.locked);
        // The path goes on through the archive inside.
        let deep = visit(&outer, "docs/old/inner.zip/deep", &switches).unwrap();
        assert_eq!((names(&deep), deep.lead.as_str()), (vec!["letter.txt".to_owned()], "docs/old/inner.zip"));
        assert!(!deep.opened.editable);
        let letter = deep.child("letter.txt").unwrap();
        assert_eq!(deep.place(letter), "docs/old/inner.zip/deep/letter.txt");
        let held = deep.opened.fetch(letter, &switches, u64::MAX).unwrap();
        assert_eq!(std::fs::read(&held.path).unwrap(), b"hello");
        let missing = visit(&outer, "docs/none", &switches).err().unwrap();
        assert_eq!(missing.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::NotFound);
        assert!(visit(&outer, "docs/b.txt", &switches).is_err());
        // A changed archive is read again, and everything goes when no tab shows it.
        zip(&outer, &[("new name.txt", b"1")]);
        assert_eq!(names(&visit(&outer, "", &switches).unwrap()), ["new name.txt"]);
        let copy = held.path.clone();
        drop((held, deep, docs, top));
        keep_only(&HashSet::new());
        assert!(!copy.exists());
    }

    #[test]
    fn a_huge_archive_opens_fast() {
        let members = (0..100_000).map(|index| Member { index, name: format!("folder {}/file {index}.txt", index % 100), size: Some(10), packed: Some(4), ..Member::default() });
        let archive = Archive::fake(members.collect());
        let start = std::time::Instant::now();
        let opened = Opened::new(archive, false, None);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
        assert_eq!((opened.nodes.len(), opened.nodes[0].files, opened.nodes[0].size), (100_101, 100_000, Some(1_000_000)));
        let folder = opened.child(0, "folder 42").unwrap();
        assert_eq!(opened.nodes[folder].children.len(), 1000);
        assert_eq!(opened.name(opened.child(folder, "file 42.txt").unwrap()), "folder 42/file 42.txt");
    }
}
