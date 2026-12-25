//! Creates archives from files and folders of any size.
//!
//! The archive grows in a hidden folder beside its final place. It is read again from start to end
//! before it gets its name, so an archive that appears is known to be whole.
use std::{
    cell::Cell,
    collections::HashSet,
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, BufWriter, Read, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{atomic::{AtomicBool, Ordering}, Arc},
    time::SystemTime,
};

use anyhow::{bail, ensure, Context, Result};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::{
    engines,
    unpack::{self, Switches},
    Secret,
};
use crate::file_jobs::{self, Problem, Receipt};

mod ahead;
mod seven;
mod tar;
mod volumes;
pub(super) mod zipper;

use ahead::{Ahead, Opened};
use volumes::Volumes;

/// Windows, 7-Zip and Velocity number parts with three digits.
const MOST_PARTS: u64 = 999;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Container {
    #[default]
    Zip,
    SevenZip,
    TarZst,
}

impl Container {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZip => "7z",
            Self::TarZst => "tar.zst",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Effort {
    Fast,
    #[default]
    Balanced,
    Smallest,
}

/// What the archive should be like.
#[derive(Clone, Debug, Default)]
pub(crate) struct Recipe {
    /// Without the extension.
    pub name: String,
    pub container: Container,
    pub effort: Effort,
    pub secret: Secret,
    /// Only 7z can also lock the names of the files.
    pub hide_names: bool,
    /// The size of one part, when the archive is split.
    pub part: Option<u64>,
}

/// One file or folder for the archive.
#[derive(Clone, Debug)]
pub(super) struct Source {
    base: Arc<Path>,
    /// Its path below `base`, with the separator of Windows.
    inside: String,
    /// Its place in the archive, with `/`.
    pub name: String,
    pub folder: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub attributes: u32,
}

impl Plan {
    /// These files get no smaller, so the archive needs at least this much space.
    pub fn least(&self) -> u64 {
        self.sources.iter().filter(|source| packed_already(&source.name)).map(|source| source.size).sum()
    }
}

impl Source {
    pub fn path(&self) -> PathBuf {
        self.base.join(&self.inside)
    }
}

/// Everything that goes into an archive, found before the first byte is written.
#[derive(Default)]
pub(crate) struct Plan {
    pub(super) sources: Vec<Source>,
    pub bytes: u64,
    /// Changes when any of the files or folders does.
    pub print: u64,
}

/// Files that shrink no further. Trying costs time and gains nothing.
const PACKED: [&str; 47] = [
    "7z", "aac", "ape", "apk", "avi", "avif", "br", "bz2", "cab", "cbr", "cbz", "docx", "epub", "flac", "gif", "gz", "heic", "heif", "jar", "jpeg", "jpg",
    "jxl", "m4a", "m4v", "mkv", "mov", "mp3", "mp4", "mpeg", "mpg", "msix", "odt", "ogg", "opus", "png", "pptx", "rar", "tgz", "txz", "webm", "webp", "whl",
    "wma", "wmv", "xlsx", "xz", "zst",
];

pub(super) fn packed_already(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default();
    ext == "zip" || PACKED.binary_search(&ext.as_str()).is_ok()
}

/// Gives a second item with the same name a number, like Explorer does.
pub(super) fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(&name.to_lowercase()) {
        return name.to_owned();
    }
    let (stem, ext) = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map_or((name, String::new()), |(stem, ext)| (stem, format!(".{ext}")));
    (2..).map(|number| format!("{stem} ({number}){ext}")).find(|name| !taken(&name.to_lowercase())).unwrap_or_default()
}

/// Finds all files. What cannot be packed is noted, and the rest goes on. `taken` knows names that are
/// already in the archive, in small letters, and is told whether the new one is a folder.
pub(super) fn plan(paths: &[PathBuf], inside: &str, taken: &dyn Fn(&str, bool) -> bool, switches: &Switches, problems: &mut Vec<Problem>) -> Result<Plan> {
    let mut plan = Plan::default();
    let mut names = HashSet::new();
    let mut note = |path: &Path, reason: String| {
        problems.push(Problem { source: path.into(), folder: path.parent().unwrap_or(path).into(), reason, retry: false });
    };
    for path in paths {
        let Some(name) = path.file_name() else {
            note(path, "A whole drive cannot be packed. Choose folders in it".into());
            continue;
        };
        let Some(name) = name.to_str() else {
            note(path, BAD_NAME.into());
            continue;
        };
        let base: Arc<Path> = path.parent().unwrap_or(path).into();
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                note(path, error.to_string());
                continue;
            }
        };
        let within = |name: &str| if inside.is_empty() { name.to_owned() } else { format!("{inside}/{name}") };
        let top = free_name(name, |name| names.contains(name) || taken(&within(name).to_lowercase(), metadata.is_dir()));
        names.insert(top.to_lowercase());
        let place = within(&top);
        let mut waiting = vec![(name.to_owned(), place, metadata)];
        while let Some((inside, name, metadata)) = waiting.pop() {
            ensure!(!switches.stopped(), "Canceled");
            let folder = metadata.is_dir();
            let source = Source {
                base: base.clone(),
                inside,
                name,
                folder,
                size: if folder { 0 } else { metadata.len() },
                modified: metadata.modified().ok(),
                attributes: metadata.file_attributes() & 0x3F,
            };
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                note(&source.path(), "Links and files that are only online are left out".into());
                continue;
            }
            let mut print = DefaultHasher::new();
            (&source.name, folder, source.size).hash(&mut print);
            if !folder {
                metadata.last_write_time().hash(&mut print);
            }
            plan.print = plan.print.wrapping_add(print.finish());
            plan.bytes += source.size;
            if folder {
                let mut children = Vec::new();
                match fs::read_dir(source.path()) {
                    Ok(entries) => {
                        for entry in entries {
                            let found = entry.and_then(|entry| Ok((entry.file_name(), entry.metadata()?)));
                            match found {
                                Ok((name, metadata)) => match name.to_str() {
                                    // Work in progress of this app, like the new archive itself.
                                    Some(name) if name.starts_with(".velocity-") => {}
                                    Some(name) => children.push((format!("{}\\{name}", source.inside), format!("{}/{name}", source.name), metadata)),
                                    None => note(&source.path().join(&name), BAD_NAME.into()),
                                },
                                Err(error) => note(&source.path(), error.to_string()),
                            }
                        }
                    }
                    Err(error) => note(&source.path(), format!("This folder could not be opened. {error}")),
                }
                // The last one is taken first. Files come before folders, which keeps related data together.
                children.sort_by(|a, b| (b.2.is_dir(), &b.1).cmp(&(a.2.is_dir(), &a.1)));
                waiting.append(&mut children);
            }
            plan.sources.push(source);
        }
    }
    Ok(plan)
}

const BAD_NAME: &str = "Its name has characters that no archive can hold";

pub(crate) fn plan_for(paths: &[PathBuf], switches: &Switches, problems: &mut Vec<Problem>) -> Result<Plan> {
    plan(paths, "", &|_, _| false, switches, problems)
}

/// A locked archive with hidden names, for the picture tour.
#[cfg(feature = "desktop-acceptance")]
pub(crate) fn tour(folder: &Path, name: &str, file: &Path, secret: Secret) -> Result<()> {
    let (switches, mut problems) = (Switches::default(), Vec::new());
    let plan = plan_for(&[file.to_owned()], &switches, &mut problems)?;
    let recipe = Recipe { name: name.into(), container: Container::SevenZip, secret, hide_names: true, ..Recipe::default() };
    create(plan, &recipe, folder, &switches, &mut problems).map(drop)
}

/// True while the files are exactly as they were when `print` was taken.
pub(crate) fn unchanged(paths: &[PathBuf], print: u64, switches: &Switches) -> bool {
    let mut problems = Vec::new();
    plan(paths, "", &|_, _| false, switches, &mut problems).is_ok_and(|plan| plan.print == print) && problems.is_empty()
}

/// Reads one file for a writer. It counts what was read, waits while the job is paused and notes why it failed.
struct Feed {
    path: PathBuf,
    number: usize,
    opened: Option<Opened>,
    file: Option<File>,
    buffer: Vec<u8>,
    at: usize,
    /// Nothing follows the buffer.
    ended: bool,
    done: bool,
    switches: Switches,
    shared: Rc<Reading>,
}

#[derive(Default)]
struct Reading {
    pub count: Cell<u64>,
    /// The file that could not be read, and why.
    pub failed: Cell<Option<(usize, String)>>,
    /// Set when another thread has failed and the rest is not needed.
    pub over: Arc<AtomicBool>,
    /// Where files without one of their own come from.
    pub ahead: Option<Ahead>,
}

impl Feed {
    const BUFFER: usize = 256 * 1024;

    pub fn new(source: &Source, number: usize, opened: Option<Opened>, switches: &Switches, shared: &Rc<Reading>) -> Self {
        let (switches, shared) = (switches.clone(), shared.clone());
        Self { path: source.path(), number, opened, file: None, buffer: vec![], at: 0, ended: false, done: false, switches, shared }
    }

    fn fill(&mut self) -> Result<()> {
        self.at = 0;
        if self.file.is_none() {
            let opened = match (self.opened.take(), &self.shared.ahead) {
                (Some(opened), _) => opened,
                (None, Some(ahead)) => ahead.take(self.number)?,
                (None, None) => bail!("It could not be read"),
            };
            ensure!(!opened.head.is_empty(), "It changed while the archive was made");
            show(&self.path, &self.switches);
            (self.file, self.buffer, self.ended) = (Some(opened.file), opened.head, opened.ended);
        } else {
            self.buffer.clear();
            if !self.ended {
                self.file.as_mut().unwrap().take(Self::BUFFER as u64).read_to_end(&mut self.buffer)?;
            }
        }
        self.done = self.buffer.is_empty();
        self.shared.count.set(self.shared.count.get() + self.buffer.len() as u64);
        self.switches.progress.copied.fetch_add(self.buffer.len() as u64, Ordering::Relaxed);
        Ok(())
    }
}

impl Read for Feed {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.at == self.buffer.len() && !self.done {
            if self.switches.halted() || self.shared.over.load(Ordering::Relaxed) {
                return Err(io::Error::other("Canceled"));
            }
            if let Err(error) = self.fill() {
                self.shared.failed.set(Some((self.number, format!("{error:#}"))));
                return Err(io::Error::other("Unreadable"));
            }
            if self.done {
                // Thousands of these can wait in one list.
                (self.file, self.buffer, self.at) = (None, vec![], 0);
            }
        }
        let count = (self.buffer.len() - self.at).min(output.len());
        output[..count].copy_from_slice(&self.buffer[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

pub(super) fn show(path: &Path, switches: &Switches) {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    *switches.progress.current.lock().unwrap() = name;
}

/// Whether a large file gets smaller. A few samples answer that long before all of it is read.
pub(super) fn shrinks(file: &File, size: u64) -> io::Result<bool> {
    use std::os::windows::fs::FileExt;
    const SAMPLE: usize = 64 * 1024;
    let mut buffer = vec![0; SAMPLE];
    let (mut before, mut after) = (0, 0);
    for part in [0, 1, 3] {
        let count = file.seek_read(&mut buffer, size / 4 * part)?;
        let mut packer = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(3));
        packer.write_all(&buffer[..count])?;
        before += count;
        after += packer.finish()?.len();
    }
    Ok(after < before - before / 32)
}

/// What was made.
pub(crate) struct Made {
    /// The archive, or its parts.
    pub files: Vec<PathBuf>,
    pub receipts: Vec<Receipt>,
    /// Files in the archive.
    pub count: u64,
    pub size: u64,
}

/// Threads for the packing itself. More of them would mostly wait for the drive.
pub(super) fn cores() -> usize {
    std::thread::available_parallelism().map_or(2, |cores| cores.get()).clamp(1, 16)
}

/// Writes the archive, checks it and gives it its name.
pub(crate) fn create(plan: Plan, recipe: &Recipe, folder: &Path, switches: &Switches, problems: &mut Vec<Problem>) -> Result<Made> {
    let _place = file_jobs::pin_folders(folder)?;
    let name = format!("{}.{}", recipe.name, recipe.container.extension());
    ensure!(super::valid_filename(&name), "Windows cannot use the name {name}");
    ensure!(!plan.sources.is_empty(), "None of these files can be packed");
    if let Some(part) = recipe.part {
        ensure!(part > 0 && (plan.bytes / 4).div_ceil(part) <= MOST_PARTS, TOO_MANY);
    }
    let hidden = tempfile::Builder::new()
        .prefix(".velocity-archive-")
        .tempdir_in(folder)
        .with_context(|| format!("Could not write to {}", folder.display()))?;
    unpack::hide(hidden.path());
    let mut output = BufWriter::with_capacity(1 << 20, Volumes::new(hidden.path(), &name, recipe.part));
    let unwritten = || format!("Could not write to {}", folder.display());
    let expected = match recipe.container {
        Container::Zip => zip(&plan, recipe, switches, &mut output, problems),
        Container::SevenZip => seven::write(plan, recipe, switches, &mut output, problems),
        Container::TarZst => tar::write(&plan, recipe, switches, &mut output, problems),
    };
    if switches.stopped() {
        bail!("Canceled");
    }
    let expected = expected.with_context(unwritten)?;
    ensure!(expected.entries > 0, "None of these files could be read");
    let parts = output.into_inner().map_err(|error| error.into_error()).and_then(Volumes::finish).with_context(unwritten)?;
    check(&parts, recipe, &expected, switches)?;
    let size = unpack::size_of(&parts);
    let (files, receipts) = publish(&parts, &recipe.name, recipe.container.extension(), folder)?;
    Ok(Made { files, receipts, count: expected.files, size })
}

const TOO_MANY: &str = "This would make more than 999 parts. Choose a larger size for each part";

/// What the finished archive has to hold.
#[derive(Default)]
pub(super) struct Expected {
    pub entries: usize,
    pub files: u64,
    /// Size of all files together.
    pub bytes: u64,
    /// Length and checksum of everything before compression, for formats without checksums of their own.
    pub whole: Option<(u64, u32)>,
}

fn zip(plan: &Plan, recipe: &Recipe, switches: &Switches, output: &mut BufWriter<Volumes>, problems: &mut Vec<Problem>) -> Result<Expected> {
    let records = zipper::Zipper { switches, secret: &recipe.secret, effort: recipe.effort }.run(&plan.sources, 0, output, problems)?;
    let start = records.last().map_or(0, |(_, _, end)| *end);
    output.write_all(&super::zipfile::ending(records.iter().map(|(_, record, _)| record), start, &[]))?;
    output.flush()?;
    let mut expected = Expected::default();
    for (index, record, _) in &records {
        expected.entries += 1;
        expected.files += u64::from(!plan.sources[*index].folder);
        expected.bytes += record.size;
    }
    Ok(expected)
}

/// Reads the new archive from start to end, like any program that gets it.
fn check(parts: &[PathBuf], recipe: &Recipe, expected: &Expected, switches: &Switches) -> Result<()> {
    let switches = Switches { secret: recipe.secret.clone(), checking: true, ..switches.clone() };
    let result = (|| {
        if let Some(whole) = expected.whole {
            ensure!(tar::whole(parts, &switches)? == whole, "Its content is different");
            return Ok(());
        }
        let (members, skipped) = engines::members(&parts[0], &switches)?;
        let bytes: u64 = members.iter().filter_map(|member| member.size).sum();
        // Names that Windows can store but few programs accept are counted, not compared.
        ensure!(members.len() + skipped == expected.entries && (skipped > 0 || bytes == expected.bytes), "Files are missing");
        ensure!(members.iter().all(|member| member.folder || member.size == Some(0) || member.encrypted != recipe.secret.is_empty()), "The password does not protect every file");
        let outcome = unpack::test(&parts[0], Some(expected.bytes), &switches);
        if let Some(error) = outcome.failure {
            return Err(error);
        }
        match outcome.problems.first() {
            Some(problem) => bail!("{} · {}", problem.source.file_name().unwrap_or_default().to_string_lossy(), problem.reason),
            None => Ok(()),
        }
    })();
    ensure!(!switches.stopped(), "Canceled");
    result.context("The new archive did not pass its check, so it was removed")
}

/// Gives the parts their names. An archive that is already there always stays.
fn publish(parts: &[PathBuf], stem: &str, ext: &str, folder: &Path) -> Result<(Vec<PathBuf>, Vec<Receipt>)> {
    let endings: Vec<String> = match parts.len() {
        1 => vec![String::new()],
        count => (1..=count).map(|number| format!(".{number:03}")).collect(),
    };
    // Parts of an older set with the same name would be taken for ours.
    let mut there = HashSet::new();
    if parts.len() > 1 {
        for entry in fs::read_dir(folder)? {
            let name = entry?.file_name().to_string_lossy().to_lowercase();
            if let Some((set, _)) = super::disc::numbered(&name) {
                there.insert(set.to_owned());
            }
        }
    }
    for number in 1..=1000 {
        let stem = if number == 1 { stem.to_owned() } else { format!("{stem} ({number})") };
        let names: Vec<_> = endings.iter().map(|ending| folder.join(format!("{stem}.{ext}{ending}"))).collect();
        let taken = |path: &PathBuf| path.symlink_metadata().is_ok();
        if names.iter().any(taken) || there.contains(&format!("{stem}.{ext}").to_lowercase()) {
            continue;
        }
        let mut receipts: Vec<Receipt> = Vec::new();
        for (part, name) in parts.iter().zip(&names) {
            match Receipt::publish_new(part, name) {
                Ok(receipt) => receipts.push(receipt),
                Err(error) => {
                    for (part, name) in parts.iter().zip(&names).take(receipts.len()) {
                        let _ = file_jobs::publish(name, part);
                    }
                    return Err(error.context("The archive could not get its name"));
                }
            }
        }
        return Ok((names, receipts));
    }
    bail!("Too many archives with this name")
}

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;
