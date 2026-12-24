//! Adds, renames and deletes files inside a ZIP.
//!
//! The packed data of everything else is copied as it is, so nothing is packed twice and locked files
//! stay locked. The new ZIP is checked before it takes the place of the old one, which stays beside it.
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Mutex},
};

use anyhow::{bail, ensure, Context, Result};

use super::{
    disc::{self, Disc},
    engines,
    formats::{self, Format},
    pack::{self, zipper::Zipper, Effort, Plan},
    unpack::{self, Switches},
    zipfile::{self, Directory, Record},
};
use crate::file_jobs::{self, Identity, Problem};

/// Names are paths in the archive, with `/`.
#[derive(Clone, Debug)]
pub(crate) enum Change {
    /// Files and folders from this PC, and the folder in the archive that gets them.
    Add { paths: Vec<PathBuf>, inside: String, replace: bool },
    Rename { from: String, to: String },
    Delete(Vec<String>),
}

pub(crate) struct Changed {
    /// The archive as it was. None when an earlier change of the same archive already kept it.
    pub backup: Option<PathBuf>,
    /// Files that were added, renamed or deleted.
    pub count: usize,
}

/// Archives that this run of the app already changed, as it left them. Their first version is kept.
static OURS: Mutex<Vec<(PathBuf, Identity)>> = Mutex::new(Vec::new());

/// Other files are ZIPs inside too, but they are signed or belong to an app.
pub(super) fn editable(path: &Path) -> bool {
    let ext = path.extension().unwrap_or_default().to_ascii_lowercase();
    ["zip", "zipx", "cbz"].iter().any(|known| ext == *known)
        && disc::parts(path).is_ok_and(|parts| parts.len() == 1 && matches!(formats::detect(&parts, &Switches::default()), Ok(Format::Zip)))
}

pub(super) fn tidy(name: &str) -> String {
    let name = name.replace('\\', "/");
    let mut name = name.as_str();
    while let Some(rest) = name.strip_prefix("./") {
        name = rest;
    }
    name.trim_matches('/').to_owned()
}

/// True for the item itself and for everything in it.
fn within(name: &str, item: &str) -> bool {
    name.strip_prefix(item).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn parent(name: &str) -> &str {
    name.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Where one entry of the new archive comes from.
struct Kept {
    old: Option<Record>,
    record: Record,
}

struct Draft {
    kept: Vec<Kept>,
    add: Plan,
    count: usize,
}

fn draft(directory: &Directory, change: &Change, switches: &Switches, problems: &mut Vec<Problem>) -> Result<Draft> {
    let names: Vec<String> = directory.entries.iter().map(|entry| tidy(&entry.name)).collect();
    // Every name that is in use, folders without an entry of their own included.
    let mut used = HashMap::new();
    for (entry, name) in directory.entries.iter().zip(&names) {
        used.insert(name.to_lowercase(), entry.folder);
        let mut folder = parent(name);
        while !folder.is_empty() && used.insert(folder.to_lowercase(), true).is_none() {
            folder = parent(folder);
        }
    }
    let mut draft = Draft { kept: vec![], add: Plan::default(), count: 0 };
    let twice = |item: &str| directory.entries.iter().zip(&names).filter(|(entry, name)| !entry.folder && *name == item).count() > 1;
    let copy = |record: &Record| Kept { old: Some(record.clone()), record: record.clone() };
    match change {
        Change::Delete(items) => {
            ensure!(!items.iter().any(|item| twice(item)), TWICE);
            for (entry, name) in directory.entries.iter().zip(&names) {
                if items.iter().any(|item| within(name, item)) {
                    draft.count += usize::from(!entry.folder);
                } else {
                    draft.kept.push(copy(&entry.record));
                }
            }
            ensure!(draft.kept.len() < names.len(), GONE);
            // A folder stays when its last file goes, like everywhere in Windows.
            let left: HashSet<_> = directory.entries.iter().zip(&names).filter(|(_, name)| !items.iter().any(|item| within(name, item))).map(|(_, name)| name.as_str()).collect();
            let mut emptied: Vec<_> = items.iter().map(|item| parent(item)).filter(|folder| !folder.is_empty()).collect();
            emptied.sort_unstable();
            emptied.dedup();
            for folder in emptied {
                if !items.iter().any(|item| within(folder, item)) && !left.iter().any(|name| within(name, folder)) {
                    let record = Record::new(&format!("{folder}/"), 0, 0x10, Some(std::time::SystemTime::now()));
                    draft.kept.push(Kept { old: None, record });
                }
            }
        }
        Change::Rename { from, to } => {
            ensure!(to.split('/').all(super::valid_filename), "Windows cannot use this name");
            ensure!(from.to_lowercase() == to.to_lowercase() || !used.contains_key(&to.to_lowercase()), "This name is already in the archive");
            ensure!(!twice(from), TWICE);
            ensure!(!within(to, from) || to == from, "A folder cannot go into itself");
            for (entry, name) in directory.entries.iter().zip(&names) {
                let mut kept = copy(&entry.record);
                if within(name, from) {
                    let slash = if entry.folder { "/" } else { "" };
                    kept.record.rename(&format!("{to}{}{slash}", &name[from.len()..]));
                    draft.count += 1;
                }
                draft.kept.push(kept);
            }
            ensure!(draft.count > 0, GONE);
        }
        Change::Add { paths, inside, replace } => {
            // A file never takes the place of a folder, or the other way round.
            let taken = |name: &str, folder: bool| used.get(name).is_some_and(|&there| !replace || there != folder);
            draft.add = pack::plan(paths, inside, &taken, switches, problems)?;
            ensure!(!draft.add.sources.is_empty(), "None of these files can be added");
            let new: HashMap<_, _> = draft.add.sources.iter().map(|source| (source.name.to_lowercase(), source.folder)).collect();
            for (entry, name) in directory.entries.iter().zip(&names) {
                match new.get(&name.to_lowercase()) {
                    // The new file takes its place.
                    Some(false) if !entry.folder => {}
                    Some(&folder) if folder != entry.folder => bail!("{name} is a file in one place and a folder in the other"),
                    _ => draft.kept.push(copy(&entry.record)),
                }
            }
            // Folders that are already there need no second entry.
            let there: HashSet<_> = directory.entries.iter().zip(&names).filter(|(entry, _)| entry.folder).map(|(_, name)| name.to_lowercase()).collect();
            draft.add.sources.retain(|source| !source.folder || !there.contains(&source.name.to_lowercase()));
            let files: HashSet<_> = directory.entries.iter().zip(&names).filter(|(entry, _)| !entry.folder).map(|(_, name)| name.to_lowercase()).collect();
            for source in &draft.add.sources {
                let mut folder = parent(&source.name);
                while !folder.is_empty() {
                    ensure!(!files.contains(&folder.to_lowercase()), "{folder} is a file in the archive and a folder here");
                    folder = parent(folder);
                }
            }
        }
    }
    Ok(draft)
}

const TWICE: &str = "The archive has this name twice, so it is not clear which file is meant";
const GONE: &str = "This file is no longer in the archive";

/// Counts everything that has to be read, for the progress.
pub(crate) fn work(archive: &Path, change: &Change, switches: &Switches) -> Result<u64> {
    let mut disc = Disc::open(&[archive.to_owned()], switches)?;
    let directory = zipfile::read(&mut disc)?;
    let draft = draft(&directory, change, switches, &mut Vec::new())?;
    Ok(draft.kept.iter().map(|kept| kept.record.packed).sum::<u64>() + draft.add.bytes)
}

pub(crate) fn change(archive: &Path, change: &Change, switches: &Switches, problems: &mut Vec<Problem>) -> Result<Changed> {
    ensure!(editable(archive), "Only ZIP files in one piece can be changed");
    let folder = archive.parent().context("The archive has no folder")?;
    let _place = file_jobs::pin_folders(folder)?;
    // Nobody else can write to it while this is open.
    let (held, identity) = file_jobs::open_for_replacement(archive)?;
    ensure!(!held.metadata()?.permissions().readonly(), "The archive is read-only");
    let parts = [archive.to_owned()];
    let mut disc = Disc::open(&parts, switches)?;
    let directory = zipfile::read(&mut disc)?;
    let mut draft = draft(&directory, change, switches, problems)?;
    let locks = matches!(change, Change::Add { .. }) && directory.entries.iter().any(zipfile::Entry::encrypted);
    if locks {
        ensure!(!switches.secret.is_empty() && unpack::fits(archive, switches)?, unpack::LOCKED);
    }
    let hidden = tempfile::Builder::new()
        .prefix(".velocity-zip-")
        .tempdir_in(folder)
        .with_context(|| format!("Could not write to {}", folder.display()))?;
    unpack::hide(hidden.path());
    let stage = hidden.path().join("changed.zip");
    let mut output = BufWriter::with_capacity(1 << 20, File::options().read(true).write(true).create_new(true).open(&stage)?);
    let unwritten = || format!("Could not write to {}", folder.display());

    // A program in front of the archive that unpacks it stays there.
    let first = directory.entries.iter().map(|entry| entry.record.offset).min().unwrap_or(directory.start);
    let mut at = 0;
    copy(&mut disc, 0, first, &mut output, switches, false)?;
    at += first;
    for kept in &mut draft.kept {
        let Some(old) = &kept.old else {
            kept.record.offset = at;
            let header = kept.record.local(false);
            output.write_all(&header).with_context(unwritten)?;
            at += header.len() as u64;
            continue;
        };
        let data = zipfile::data_start(&mut disc, old)?;
        kept.record.offset = at;
        kept.record.settle();
        let header = kept.record.local(kept.record.is_wide());
        output.write_all(&header).with_context(unwritten)?;
        copy(&mut disc, data, old.packed, &mut output, switches, true)?;
        let end = kept.record.descriptor().unwrap_or_default();
        output.write_all(&end).with_context(unwritten)?;
        at += header.len() as u64 + old.packed + end.len() as u64;
    }
    let plain = super::Secret::default();
    let zipper = Zipper { switches, secret: if locks { &switches.secret } else { &plain }, effort: Effort::Balanced };
    let added = zipper.run(&draft.add.sources, at, &mut output, problems)?;
    ensure!(draft.add.sources.is_empty() || !added.is_empty(), "None of these files could be read");
    let start = added.last().map_or(at, |(_, _, end)| *end);
    output.seek(SeekFrom::Start(start))?;
    let records = draft.kept.iter().map(|kept| &kept.record).chain(added.iter().map(|(_, record, _)| record));
    output.write_all(&zipfile::ending(records, start, &directory.comment)).with_context(unwritten)?;
    let output = output.into_inner().map_err(|error| error.into_error()).with_context(unwritten)?;
    let end = (&output).stream_position()?;
    output.set_len(end)?;
    output.sync_all()?;
    drop(output);
    let new: Vec<_> = added.into_iter().map(|(_, record, _)| record).collect();
    check(&stage, &mut disc, &draft.kept, &new, switches).context("The changed archive did not pass its check, so the old one stays")?;
    drop(disc);
    let count = draft.count + new.iter().filter(|record| !record.name.ends_with(b"/")).count();
    let known = OURS.lock().unwrap().iter().any(|(path, left)| path == archive && *left == identity);
    let backup = replace(archive, &stage, hidden.path(), known, identity, held)?;
    let mut ours = OURS.lock().unwrap();
    ours.retain(|(path, _)| path != archive);
    if let Ok(identity) = file_jobs::file_identity(archive) {
        ours.push((archive.to_owned(), identity));
    }
    Ok(Changed { backup, count })
}

fn replace(archive: &Path, stage: &Path, hidden: &Path, known: bool, identity: Identity, held: File) -> Result<Option<PathBuf>> {
    let name = archive.file_name().context("The archive has no name")?;
    let kept = if known {
        None
    } else {
        let folder = archive.parent().context("The archive has no folder")?;
        Some(tempfile::Builder::new().prefix("Velocity ZIP backup ").tempdir_in(folder)?)
    };
    let backup = kept.as_ref().map_or(hidden, tempfile::TempDir::path).join(name);
    // The identity is compared again, so the short moment without the lock is safe.
    drop(held);
    file_jobs::replace_with_backup(archive, stage, &backup, identity)?;
    Ok(kept.map(|kept| kept.keep().join(name)))
}

fn copy(disc: &mut Disc, from: u64, length: u64, output: &mut impl Write, switches: &Switches, counts: bool) -> Result<()> {
    let mut buffer = vec![0; 1 << 20];
    let mut left = length;
    disc.seek(SeekFrom::Start(from))?;
    while left > 0 {
        ensure!(!switches.halted(), "Canceled");
        let wanted = usize::try_from(left).unwrap_or(usize::MAX).min(buffer.len());
        let count = disc.read(&mut buffer[..wanted])?;
        ensure!(count > 0, "This ZIP file is damaged or incomplete");
        output.write_all(&buffer[..count]).context("Could not write the changed archive")?;
        left -= count as u64;
        if counts {
            switches.progress.copied.fetch_add(count as u64, Ordering::Relaxed);
        }
    }
    Ok(())
}

/// Old files must be the same to the last byte, and new ones must unpack.
fn check(stage: &Path, old: &mut Disc, kept: &[Kept], new: &[Record], switches: &Switches) -> Result<()> {
    let parts = [stage.to_owned()];
    let (mut archive, directory) = engines::open_zip(&parts, switches)?;
    ensure!(directory.entries.len() == kept.len() + new.len(), "Files are missing");
    let mut disc = Disc::open(&parts, switches)?;
    let mut buffers = (vec![0; 1 << 18], vec![0; 1 << 18]);
    for (index, entry) in directory.entries.iter().enumerate() {
        ensure!(!switches.halted(), "Canceled");
        let wanted = kept.get(index).map_or_else(|| &new[index - kept.len()], |kept| &kept.record);
        let same = |record: &Record| (&record.name, record.method, record.crc, record.packed, record.size, record.offset) == (&wanted.name, wanted.method, wanted.crc, wanted.packed, wanted.size, wanted.offset);
        ensure!(same(&entry.record), "{} is different", entry.name);
        match kept.get(index) {
            Some(Kept { old: Some(record), .. }) => {
                let (from, to) = (zipfile::data_start(old, record)?, zipfile::data_start(&mut disc, &entry.record)?);
                old.seek(SeekFrom::Start(from))?;
                disc.seek(SeekFrom::Start(to))?;
                let mut left = record.packed;
                while left > 0 {
                    ensure!(!switches.halted(), "Canceled");
                    let count = usize::try_from(left).unwrap_or(usize::MAX).min(buffers.0.len());
                    old.read_exact(&mut buffers.0[..count])?;
                    disc.read_exact(&mut buffers.1[..count])?;
                    ensure!(buffers.0[..count] == buffers.1[..count], "{} is different", entry.name);
                    left -= count as u64;
                    switches.progress.checked.fetch_add(count as u64, Ordering::Relaxed);
                }
            }
            Some(_) => {}
            None if entry.folder => {}
            None => {
                let mut data = engines::zip_data(&mut archive, entry, index, switches)?;
                let size = io::copy(&mut data, &mut io::sink()).with_context(|| format!("{} is damaged", entry.name))?;
                ensure!(size == entry.record.size, "{} is not complete", entry.name);
                switches.progress.checked.fetch_add(size, Ordering::Relaxed);
            }
        }
    }
    Ok(())
}

/// How many of these names are already used in a folder of the archive.
pub(super) fn clashes<'a>(members: impl Iterator<Item = &'a str>, paths: &[PathBuf], inside: &str) -> usize {
    let prefix = if inside.is_empty() { String::new() } else { format!("{}/", inside.to_lowercase()) };
    let used: HashSet<String> = members.filter_map(|name| Some(name.to_lowercase().strip_prefix(&prefix)?.split('/').next()?.to_owned())).collect();
    paths.iter().filter_map(|path| path.file_name()).filter(|name| used.contains(&name.to_string_lossy().to_lowercase())).count()
}

#[cfg(test)]
#[path = "edit_tests.rs"]
mod tests;
