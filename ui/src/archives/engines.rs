//! The readers behind [`super::unpack`] and the archive window: ZIP, 7z and RAR have their own,
//! Windows reads the rest.
use std::{
    collections::HashSet,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, Context, Result};

use super::{
    browse::{safe_name, Member},
    disc::{missing, next, numbered, parts, Disc},
    formats::{detect, single_name, Format},
    names::Encoding,
    system_reader,
    unpack::{damage, from_filetime, from_unix, size_of, Listing, Output, Switches, Target, LOCKED},
    zipfile::{self, Directory},
};
use crate::file_jobs;

const CHUNK: usize = 256 * 1024;
const LINK: &str = "Links are not unpacked";
const UNREADABLE_NAME: &str = "Its name is not readable";
const WRONG: &str = "This file has another password";
const WORKERS: usize = 4;

/// Whether an archive can be read with what is known.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Fit {
    Open,
    Needed,
    Wrong,
}

/// Checks a password on as little data as possible.
pub(super) fn fit(path: &Path, switches: &Switches) -> Result<Fit> {
    let parts = parts(path)?;
    match detect(&parts, switches)? {
        Format::Zip => zip_fit(&parts, switches),
        Format::SevenZip => seven_fit(&parts, switches),
        Format::Rar => rar_fit(&parts, switches),
        _ => Ok(Fit::Open),
    }
}

/// Reads names and sizes where the format keeps them apart from the data.
pub(super) fn list(path: &Path, switches: &Switches) -> Result<Listing> {
    let mut listing = Listing::default();
    let mut add = |name: &str, size: u64| {
        let mut name = name.replace('\\', "/");
        if let Some(only) = &switches.only {
            let Some(place) = only.place(&super::edit::tidy(&name)) else { return };
            name = place;
        }
        let top = name.split('/').find(|part| !matches!(*part, "" | "."));
        listing.tops.get_or_insert_default().extend(top.map(str::to_owned));
        listing.bytes = Some(listing.bytes.unwrap_or(0).saturating_add(size));
    };
    let parts = parts(path)?;
    match detect(&parts, switches)? {
        Format::Zip => open_zip(&parts, switches)?.1.entries.iter().for_each(|entry| add(&entry.name, entry.record.size)),
        Format::SevenZip => {
            for file in open_seven(&mut Disc::open(&parts, switches)?, &parts, switches)?.files {
                add(&file.name, file.size);
            }
        }
        Format::Rar => {
            let volumes = open_rar(&parts, switches)?;
            let names = rar_names(&volumes);
            for member in rar_members(&volumes) {
                let size = if member.meta.is_directory { 0 } else { known_size(&member).unwrap_or(0) };
                add(&names.read(&member.meta.name), size);
            }
        }
        _ => {}
    }
    Ok(listing)
}

pub(super) fn unpack(path: &Path, output: &Arc<Output>) -> Result<()> {
    let parts = parts(path)?;
    let result = match detect(&parts, output.switches())? {
        Format::Zip => zip(&parts, output),
        Format::SevenZip => seven(&parts, output),
        Format::Rar => rar(&parts, output),
        format => windows(path, &parts, format, output),
    };
    if output.ended() { bail!("Canceled") } else { result }
}

/// Every entry of an archive for the archive window, and how many were left out as unsafe.
pub(super) fn members(path: &Path, switches: &Switches) -> Result<(Vec<Member>, usize)> {
    let mut members = Vec::new();
    let mut skipped = 0;
    let mut add = |name: &str, special: bool, member: Member| {
        let name = name.replace('\\', "/");
        let name = name.strip_prefix("./").unwrap_or(&name).trim_end_matches('/');
        if member.folder && matches!(name, "" | ".") {
            return;
        }
        if special || !safe_name(name) {
            skipped += 1;
        } else {
            members.push(Member { name: name.into(), ..member });
        }
    };
    let parts = parts(path)?;
    match detect(&parts, switches)? {
        Format::Zip => {
            for (index, entry) in open_zip(&parts, switches)?.1.entries.iter().enumerate() {
                add(&entry.name, entry.special, Member {
                    index,
                    folder: entry.folder,
                    encrypted: entry.encrypted(),
                    size: Some(entry.record.size),
                    packed: Some(entry.record.packed),
                    modified: seconds(entry.modified),
                    crc: entry.record.crc,
                    ..Member::default()
                });
            }
        }
        Format::SevenZip => {
            let archive = open_seven(&mut Disc::open(&parts, switches)?, &parts, switches)?;
            for (index, file) in archive.files.iter().enumerate().filter(|(_, file)| !file.is_anti_item) {
                add(&file.name, seven_link(file), Member {
                    index,
                    folder: file.is_directory,
                    encrypted: archive.is_file_encrypted(index),
                    size: Some(file.size),
                    packed: if file.has_stream { Some(file.compressed_size).filter(|&size| size > 0) } else { Some(0) },
                    modified: seconds(seven_time(file)),
                    crc: file.crc as u32,
                    ..Member::default()
                });
            }
        }
        Format::Rar => {
            let volumes = open_rar(&parts, switches)?;
            let names = rar_names(&volumes);
            for (index, member) in rar_members(&volumes).enumerate() {
                let folder = member.meta.is_directory;
                let size = if folder { Some(0) } else { known_size(&member) };
                add(&names.read(&member.meta.name), member.meta.is_redirection, Member {
                    index,
                    folder,
                    encrypted: member.meta.is_encrypted,
                    size,
                    // The rest of a split file is in the next part.
                    packed: (!member.meta.is_split_after).then_some(member.meta.packed_size),
                    modified: member.meta.modification_time().and_then(|time| u64::try_from(time.unix_seconds()).ok()),
                    ..Member::default()
                });
            }
        }
        format => {
            let mut stream = system_reader::Stream::open(&parts, format)?;
            let mut index = 0;
            while let Some(entry) = stream.entry().context("The archive is damaged or cut off")? {
                anyhow::ensure!(!switches.stopped(), "Canceled");
                let name = if stream.single() { Some(single_name(path)) } else { entry.name };
                let special = entry.special || entry.copy_of.is_some();
                add(&name.unwrap_or_default(), special, Member {
                    index,
                    folder: entry.folder,
                    encrypted: entry.encrypted,
                    size: entry.size,
                    modified: entry.modified.and_then(|(time, _)| u64::try_from(time).ok()),
                    ..Member::default()
                });
                index += 1;
                stream.skip(|| switches.stopped())?;
            }
            if index == 0 && stream.empty() && stream.packed() {
                add(&single_name(path), false, Member { size: Some(0), ..Member::default() });
                index = 1;
            }
            anyhow::ensure!(index > 0, "There are no files in this archive, or its format is not supported");
        }
    }
    Ok((members, skipped))
}

fn seconds(time: Option<SystemTime>) -> Option<u64> {
    time.and_then(|time| time.duration_since(UNIX_EPOCH).ok()).map(|time| time.as_secs())
}

/// Writes the data of one entry. Its checksum was right when this returns.
pub(super) fn member(path: &Path, member: &Member, switches: &Switches, mut output: Box<dyn Write>) -> Result<()> {
    let parts = parts(path)?;
    let index = member.index;
    let gone = "The archive changed. Refresh and select the file again";
    match detect(&parts, switches)? {
        Format::Zip => {
            let (mut archive, directory) = open_zip(&parts, switches)?;
            let entry = directory.entries.get(index).context(gone)?;
            let mut data = zip_data(&mut archive, entry, index, switches).map_err(|error| anyhow!("{}", zip_error(&error)))?;
            io::copy(&mut data, &mut output)?;
        }
        Format::SevenZip => {
            let mut disc = Disc::open(&parts, switches)?;
            let archive = open_seven(&mut disc, &parts, switches)?;
            let Some(block) = archive.stream_map.file_block_index.get(index).context(gone)? else { return Ok(()) };
            let before = index - archive.stream_map.block_first_file_index[*block];
            let password = switches.secret.seven();
            let mut at = 0;
            let mut failure = None;
            sevenz_rust2::BlockDecoder::new_with_memory_limit(1, memory_kb(), *block, &archive, &password, &mut disc)
                .for_each_entries(&mut |_, data| {
                    at += 1;
                    if at <= before {
                        io::copy(data, &mut io::sink())?;
                        return Ok(true);
                    }
                    failure = io::copy(data, &mut output).err();
                    Ok(false)
                })
                .map_err(|error| seven_error(error, switches))?;
            failure.map_or(Ok(()), Err)?;
        }
        Format::Rar => rar_member(&parts, index, switches, output)?,
        format => {
            let mut stream = system_reader::Stream::open(&parts, format)?;
            for number in 0..=index {
                if number > 0 {
                    stream.skip(|| switches.stopped())?;
                }
                anyhow::ensure!(!switches.stopped(), "Canceled");
                if stream.entry()?.is_none() {
                    // A packed file without content has no entry.
                    anyhow::ensure!(stream.empty() && stream.packed(), gone);
                    return Ok(());
                }
            }
            io::copy(&mut stream, &mut output)?;
        }
    }
    Ok(())
}

/// Memory for dictionaries: half of what is free now.
pub(super) fn spare_memory() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: size_of_val(&MEMORYSTATUSEX::default()) as u32, ..Default::default() };
    let known = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
    if known { (status.ullAvailPhys / 2).max(64 << 20) } else { 1 << 30 }
}

fn too_large(needed: u64) -> anyhow::Error {
    anyhow!("This archive needs {} of memory to unpack, which is more than this PC has free", crate::format_bytes(needed))
}

type ZipData = zip::ZipArchive<Disc>;

pub(super) fn open_zip(parts: &[PathBuf], switches: &Switches) -> Result<(ZipData, Directory)> {
    let mut disc = Disc::open(parts, switches)?;
    let directory = zipfile::read(&mut disc).map_err(|error| match next(parts) {
        Some(next) => missing(&next),
        None => error,
    })?;
    // The reader stays the only one, so the new directory can follow the data.
    Ok((zipfile::data(disc, &directory)?, directory))
}

fn zip_error(error: &zip::result::ZipError) -> String {
    use zip::result::ZipError;
    match error {
        ZipError::CompressionMethodNotSupported(_) => "Its compression method is not supported".into(),
        ZipError::InvalidPassword => WRONG.into(),
        error => damage(error),
    }
}

type ZipFile<'a> = zip::read::ZipFile<'a, Disc>;

pub(super) fn zip_data<'a>(archive: &'a mut ZipData, entry: &zipfile::Entry, index: usize, switches: &Switches) -> zip::result::ZipResult<ZipFile<'a>> {
    let ways = switches.secret.zip();
    if !entry.encrypted() || ways.is_empty() {
        return archive.by_index(index);
    }
    let fits = |way: &&zeroize::Zeroizing<Vec<u8>>| !matches!(archive.by_index_decrypt(index, way), Err(zip::result::ZipError::InvalidPassword));
    let way = if ways.len() == 1 { &ways[0] } else { ways.iter().find(fits).unwrap_or(&ways[0]) };
    archive.by_index_decrypt(index, way)
}

fn zip_fit(parts: &[PathBuf], switches: &Switches) -> Result<Fit> {
    let (mut archive, directory) = open_zip(parts, switches)?;
    let mut locked: Vec<_> = directory.entries.iter().enumerate().filter(|(_, entry)| entry.encrypted() && !entry.folder && !entry.special).collect();
    if switches.secret.is_empty() {
        return Ok(if locked.is_empty() { Fit::Open } else { Fit::Needed });
    }
    locked.sort_by_key(|(_, entry)| entry.record.size);
    // Some archives have files with different passwords. One that fits is enough.
    for (index, entry) in locked.iter().take(8) {
        let Ok(mut data) = zip_data(&mut archive, entry, *index, switches) else { continue };
        // One in 256 wrong passwords passes the first check of the old encryption, so read a little too.
        if entry.aes() || io::copy(&mut data, &mut io::sink()).is_ok() {
            return Ok(Fit::Open);
        }
        anyhow::ensure!(!switches.stopped(), "Canceled");
    }
    Ok(if locked.is_empty() { Fit::Open } else { Fit::Wrong })
}

fn zip(parts: &[PathBuf], output: &Arc<Output>) -> Result<()> {
    let (archive, directory) = open_zip(parts, output.switches())?;
    // Folders first, so every worker finds them.
    let mut files = Vec::new();
    for (index, entry) in directory.entries.iter().enumerate().filter(|(_, entry)| output.wants(&entry.name)) {
        if entry.special {
            output.problem(&entry.name, LINK);
        } else if entry.folder {
            output.folder(&entry.name)?;
        } else if entry.encrypted() && output.switches().secret.is_empty() {
            output.problem(&entry.name, LOCKED);
        } else {
            files.push(index);
        }
    }
    let next = AtomicUsize::new(0);
    let failure = Mutex::new(None);
    // The first file with a name stays, so repeated names need the order of the archive.
    let workers = if zipfile::repeated(&directory.entries) { 1 } else { WORKERS.min(files.len()) };
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let mut archive = archive.clone();
            let (next, files, failure, directory) = (&next, &files, &failure, &directory);
            scope.spawn(move || {
                let mut buffer = vec![0; CHUNK];
                while let Some(&index) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Err(error) = zip_file(&mut archive, directory, index, output, &mut buffer) {
                        failure.lock().unwrap().get_or_insert(error);
                        break;
                    }
                }
            });
        }
    });
    failure.into_inner().unwrap().map_or(Ok(()), |error| Err(error.into()))
}

fn zip_file(archive: &mut ZipData, directory: &Directory, index: usize, output: &Arc<Output>, buffer: &mut [u8]) -> io::Result<()> {
    let entry = &directory.entries[index];
    match zip_data(archive, entry, index, output.switches()) {
        Ok(mut data) => {
            output.pour(&entry.name, Some(entry.record.size), entry.modified, &mut data, buffer)?;
        }
        Err(error) if output.halted() => return Err(io::Error::other(error)),
        Err(error) => output.problem(&entry.name, zip_error(&error)),
    }
    Ok(())
}

/// `Needs a password` is only true before one is known. After that it is damage.
fn seven_error(error: sevenz_rust2::Error, switches: &Switches) -> anyhow::Error {
    use sevenz_rust2::Error;
    match error {
        Error::PasswordRequired | Error::MaybeBadPassword(_) if switches.secret.is_empty() => anyhow!(LOCKED),
        Error::PasswordRequired | Error::MaybeBadPassword(_) => anyhow!("Damaged. Its data does not match its checksum"),
        Error::MaxMemLimited { actaul_kb, .. } => too_large(actaul_kb as u64 * 1024),
        Error::UnsupportedCompressionMethod(method) => anyhow!("Its compression method is not supported ({method})"),
        error => anyhow!("{}", damage(&error)),
    }
}

fn memory_kb() -> usize {
    (spare_memory() / 1024) as usize
}

fn read_seven(disc: &mut Disc, switches: &Switches) -> std::result::Result<sevenz_rust2::Archive, sevenz_rust2::Error> {
    disc.seek(SeekFrom::Start(0))?;
    sevenz_rust2::Archive::read_with_memory_limit(disc, &switches.secret.seven(), memory_kb())
}

fn open_seven(disc: &mut Disc, parts: &[PathBuf], switches: &Switches) -> Result<sevenz_rust2::Archive> {
    whole_seven(disc, parts)?;
    read_seven(disc, switches).map_err(|error| seven_error(error, switches)).context("This 7z file cannot be opened")
}

/// The first bytes say how long the archive is.
fn whole_seven(disc: &mut Disc, parts: &[PathBuf]) -> Result<()> {
    let mut start = [0; 32];
    disc.seek(SeekFrom::Start(0))?;
    disc.read_exact(&mut start).context("This 7z file is cut off")?;
    let number = |at: usize| u64::from_le_bytes(start[at..at + 8].try_into().unwrap());
    let end = number(12).saturating_add(number(20)).saturating_add(32);
    if end > disc.length() && start.starts_with(b"7z") {
        return Err(next(parts).map_or_else(|| anyhow!("This 7z file is cut off. The end is missing"), |next| missing(&next)));
    }
    Ok(())
}

fn seven_link(entry: &sevenz_rust2::ArchiveEntry) -> bool {
    let attributes = entry.windows_attributes;
    let mode = if attributes & 0x8000 != 0 { attributes >> 16 & 0o170000 } else { 0 };
    attributes & 0x400 != 0 || !matches!(mode, 0 | 0o040000 | 0o100000)
}

fn seven_time(entry: &sevenz_rust2::ArchiveEntry) -> Option<SystemTime> {
    entry.has_last_modified_date.then(|| from_filetime(entry.last_modified_date.into())).flatten()
}

fn seven_fit(parts: &[PathBuf], switches: &Switches) -> Result<Fit> {
    use sevenz_rust2::Error;
    let mut disc = Disc::open(parts, switches)?;
    whole_seven(&mut disc, parts)?;
    let open = Switches { secret: Default::default(), ..switches.clone() };
    let archive = match read_seven(&mut disc, &open) {
        Ok(archive) => archive,
        Err(Error::PasswordRequired | Error::MaybeBadPassword(_)) if switches.secret.is_empty() => return Ok(Fit::Needed),
        // The names are hidden, so a password that shows them is the right one.
        Err(Error::PasswordRequired | Error::MaybeBadPassword(_)) => {
            return match read_seven(&mut disc, switches) {
                Ok(_) => Ok(Fit::Open),
                Err(error @ Error::MaxMemLimited { .. }) => Err(seven_error(error, switches)),
                Err(_) => {
                    anyhow::ensure!(!switches.stopped(), "Canceled");
                    Ok(Fit::Wrong)
                }
            };
        }
        Err(error) => return Err(seven_error(error, switches)).context("This 7z file cannot be opened"),
    };
    // The first file of each locked block, smallest first.
    let first = |block: usize| {
        let from = archive.stream_map.block_first_file_index[block];
        archive.files[from..].iter().zip(from..).find(|(file, _)| file.has_stream).map(|(file, index)| (file.size, index))
    };
    let mut locked: Vec<_> = (0..archive.blocks.len())
        .filter_map(|block| first(block).filter(|&(_, index)| archive.is_file_encrypted(index)).map(|(size, _)| (size, block)))
        .collect();
    if locked.is_empty() {
        return Ok(Fit::Open);
    }
    if switches.secret.is_empty() {
        return Ok(Fit::Needed);
    }
    locked.sort_unstable();
    let password = switches.secret.seven();
    for (_, block) in locked.into_iter().take(3) {
        let decoder = sevenz_rust2::BlockDecoder::new_with_memory_limit(1, memory_kb(), block, &archive, &password, &mut disc);
        let result = decoder.for_each_entries(&mut |file, data| {
            if !file.has_stream {
                return Ok(true);
            }
            // Wrong data fails at once in nearly every format. The checksum at the end settles the rest.
            io::copy(&mut data.take(256 << 20), &mut io::sink())?;
            Ok(false)
        });
        match result {
            Ok(_) => return Ok(Fit::Open),
            Err(error @ Error::MaxMemLimited { .. }) => return Err(seven_error(error, switches)),
            Err(_) => anyhow::ensure!(!switches.stopped(), "Canceled"),
        }
    }
    Ok(Fit::Wrong)
}

fn seven(parts: &[PathBuf], output: &Arc<Output>) -> Result<()> {
    let switches = output.switches();
    let mut disc = Disc::open(parts, switches)?;
    let archive = open_seven(&mut disc, parts, switches)?;
    let limit = memory_kb();
    let mut buffer = vec![0; CHUNK];
    for entry in archive.files.iter().filter(|entry| !entry.has_stream && !entry.is_anti_item) {
        if entry.is_directory {
            output.folder(&entry.name)?;
        } else if seven_link(entry) {
            output.problem(&entry.name, LINK);
        } else {
            output.pour(&entry.name, Some(0), seven_time(entry), &mut io::empty(), &mut buffer)?;
        }
    }
    // The first file with a name stays, so repeated names need the order of the archive.
    let mut seen = HashSet::new();
    let repeated = archive.files.iter().any(|entry| !seen.insert(entry.name.to_lowercase()));
    drop(seen);
    let needed = archive.blocks.iter().map(seven_memory).max().unwrap_or(0);
    let room = (spare_memory() / needed.max(1)).min(WORKERS as u64) as usize;
    let workers = if repeated { 1 } else { room.clamp(1, archive.blocks.len().max(1)) };
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (mut disc, archive, next) = (disc.clone(), &archive, &next);
            scope.spawn(move || {
                let mut buffer = vec![0; CHUNK];
                loop {
                    let block = next.fetch_add(1, Ordering::Relaxed);
                    if block >= archive.blocks.len() || output.ended() {
                        return;
                    }
                    seven_block(archive, block, &mut disc, limit / workers, output, &mut buffer);
                }
            });
        }
    });
    Ok(())
}

/// Memory for one block, or more than there is when that is not known.
fn seven_memory(block: &sevenz_rust2::Block) -> u64 {
    let coder = |coder: &sevenz_rust2::Coder| {
        let method = sevenz_rust2::EncoderMethod::by_id(coder.encoder_method_id());
        let properties = coder.properties();
        match method.map(|method| method.name()) {
            Some("LZMA2") => properties.first().map(|&size| if size >= 40 { u64::from(u32::MAX) } else { u64::from(2 | size & 1) << (size / 2 + 11) }),
            Some("LZMA") => properties.get(1..5).map(|size| u64::from(u32::from_le_bytes(size.try_into().unwrap()))),
            Some("PPMD") => None,
            _ => Some(1 << 20),
        }
    };
    block.coders.iter().map(coder).sum::<Option<u64>>().map_or(u64::MAX, |size| size + (8 << 20))
}

fn seven_block(archive: &sevenz_rust2::Archive, block: usize, disc: &mut Disc, limit: usize, output: &Arc<Output>, buffer: &mut [u8]) {
    let switches = output.switches();
    let password = switches.secret.seven();
    let mut handled = 0;
    let decoder = sevenz_rust2::BlockDecoder::new_with_memory_limit(1, limit, block, archive, &password, disc);
    let count = decoder.entry_count();
    let first = archive.stream_map.block_first_file_index[block];
    // Files after the last chosen one need not be read.
    let Some(last) = archive.files[first..first + count].iter().rposition(|entry| entry.has_stream && output.wants(&entry.name)) else { return };
    let result = decoder.for_each_entries(&mut |entry, data| {
        if handled > last {
            return Ok(false);
        }
        handled += 1;
        if !entry.has_stream {
            return Ok(true);
        }
        // The data of a skipped file still has to pass, because the next one follows it.
        let whole = if seven_link(entry) {
            output.problem(&entry.name, LINK);
            drain(data, output, buffer)?;
            true
        } else {
            output.pour(&entry.name, Some(entry.size), seven_time(entry), data, buffer)?
        };
        if whole { Ok(true) } else { Err(sevenz_rust2::Error::Other(AFTER.into())) }
    });
    let Err(error) = result else { return };
    if output.halted() {
        return;
    }
    let reason = match error {
        sevenz_rust2::Error::Other(text) if text == AFTER => AFTER.to_owned(),
        error => seven_error(error, switches).to_string(),
    };
    for entry in archive.files[first..first + count].iter().skip(handled).filter(|entry| entry.has_stream) {
        output.problem(&entry.name, reason.as_str());
    }
}

const AFTER: &str = "It comes after damaged data that it depends on";

fn drain(data: &mut dyn Read, output: &Output, buffer: &mut [u8]) -> io::Result<()> {
    while data.read(buffer)? > 0 {
        if output.halted() {
            return Err(io::Error::other("Canceled"));
        }
    }
    Ok(())
}

fn rar_error(error: &rars::Error) -> String {
    use rars::ErrorKind;
    match error.kind() {
        ErrorKind::PasswordRequired => LOCKED.into(),
        ErrorKind::BadPassword => WRONG.into(),
        ErrorKind::ChecksumMismatch => "Damaged. Its data does not match its checksum".into(),
        ErrorKind::ResourceLimit => match error.limit_detail() {
            Some(limit) => too_large(limit.required).to_string(),
            None => error.to_string(),
        },
        ErrorKind::UnsupportedFeature | ErrorKind::UnsupportedFormat => format!("Not supported ({error})"),
        _ => damage(error),
    }
}

/// Old archives do not know the size of files that were packed from a stream.
fn known_size(member: &rars::ArchiveMember) -> Option<u64> {
    Some(member.meta.unpacked_size).filter(|&size| size < u64::MAX >> 1 && size != u64::from(u32::MAX))
}

fn rar_members(volumes: &[rars::Archive]) -> impl Iterator<Item = rars::ArchiveMember> + '_ {
    volumes.iter().flat_map(rars::Archive::members).filter(|member| !member.meta.is_split_before)
}

/// Very old archives hold names in the encoding of the PC that made them.
fn rar_names(volumes: &[rars::Archive]) -> Encoding {
    let names: Vec<_> = rar_members(volumes).map(|member| member.meta.name).collect();
    Encoding::of(names.iter().map(Vec::as_slice))
}

type Skip = fn(&rars::ArchiveMember, &rars::Error) -> rars::Result<rars::ExtractionErrorAction>;

fn read_rar(parts: &[PathBuf], switches: &Switches, cut_off: bool) -> Result<Vec<rars::Archive>, (String, rars::Error)> {
    let stop = rars::ReadCancellation::from(switches.stop_flag());
    // With a handler the reader also accepts archives that are cut off.
    let go_on: Skip = |_, _| Ok(rars::ExtractionErrorAction::Continue);
    let options = rars::ArchiveReadOptions::with_optional_password(switches.secret.bytes()).with_cancellation(&stop);
    let options = if cut_off { options.with_member_error_handler(&go_on) } else { options };
    let name = |part: &Path| part.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if numbered(&name(&parts[0])).is_some() {
        let disc = Disc::open(parts, switches).map_err(|error| (name(&parts[0]), rars::Error::from(io::Error::other(format!("{error:#}")))))?;
        return match rars::ArchiveReader::read_reader_with_options(disc, options) {
            Ok(archive) => Ok(vec![archive]),
            Err(error) => Err((name(&parts[0]), error)),
        };
    }
    parts.iter().map(|part| rars::ArchiveReader::read_path_with_options(part, options).map_err(|error| (name(part), error))).collect()
}

fn open_rar(parts: &[PathBuf], switches: &Switches) -> Result<Vec<rars::Archive>> {
    let volumes = read_rar(parts, switches, true).map_err(|(name, error)| anyhow!("{}", rar_error(&error)).context(format!("{name} cannot be opened")))?;
    if let (Some(member), Some(next)) = (volumes.last().and_then(|last| last.members().last()), next(parts)) {
        anyhow::ensure!(!member.meta.is_split_after, missing(&next));
    }
    Ok(volumes)
}

fn rar_fit(parts: &[PathBuf], switches: &Switches) -> Result<Fit> {
    use rars::{password_check, ErrorKind};
    let open = Switches { secret: Default::default(), ..switches.clone() };
    let secret = switches.secret.bytes();
    let volumes = match read_rar(parts, &open, true) {
        Ok(volumes) => volumes,
        Err((_, error)) if error.kind() == ErrorKind::PasswordRequired => {
            if secret.is_none() {
                return Ok(Fit::Needed);
            }
            // The names are hidden, so a password that shows them is the right one.
            let right = read_rar(&parts[..1], switches, false).is_ok_and(|volumes| volumes[0].members().next().is_some());
            anyhow::ensure!(!switches.stopped(), "Canceled");
            return Ok(if right { Fit::Open } else { Fit::Wrong });
        }
        Err((name, error)) => return Err(anyhow!("{}", rar_error(&error)).context(format!("{name} cannot be opened"))),
    };
    let mut locked: Vec<_> = rar_members(&volumes)
        .enumerate()
        .filter(|(_, member)| member.meta.is_encrypted && !member.meta.is_directory && !member.meta.is_redirection)
        .map(|(index, member)| (if member.is_solid() { index as u64 } else { member.meta.unpacked_size }, index))
        .collect();
    if locked.is_empty() {
        return Ok(Fit::Open);
    }
    let Some(secret) = secret else { return Ok(Fit::Needed) };
    match password_check::fits_any_member(&volumes, secret, rars::ArchiveReadOptions::default()) {
        Ok(password_check::PasswordVerdict::Correct) => return Ok(Fit::Open),
        Ok(password_check::PasswordVerdict::Wrong) => return Ok(Fit::Wrong),
        _ => {}
    }
    // Older archives have no such check. Only a file that comes out right proves the password.
    locked.sort_unstable();
    for (_, index) in locked.into_iter().take(3) {
        if rar_member(parts, index, switches, Box::new(io::sink())).is_ok() {
            return Ok(Fit::Open);
        }
        anyhow::ensure!(!switches.stopped(), "Canceled");
    }
    Ok(Fit::Wrong)
}

/// Knows when the one wanted file has arrived with the right checksum.
struct Wanted {
    output: Box<dyn Write>,
    arrived: Arc<AtomicBool>,
}

impl Write for Wanted {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.output.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.arrived.store(true, Ordering::Release);
        self.output.flush()
    }
}

fn rar_member(parts: &[PathBuf], wanted: usize, switches: &Switches, output: Box<dyn Write>) -> Result<()> {
    use rars::ExtractionDecision;
    let volumes = open_rar(parts, switches)?;
    let stop = rars::ReadCancellation::from(switches.stop_flag());
    let options = rars::ArchiveReadOptions::with_optional_password(switches.secret.bytes())
        .with_cancellation(&stop)
        .with_max_rar50_dictionary_bytes(spare_memory());
    let arrived = Arc::new(AtomicBool::new(false));
    let mut target = Some(Wanted { output, arrived: arrived.clone() });
    let result = if let [archive] = volumes.as_slice() {
        let mut at = 0;
        archive
            .extract_with_control(options.with_solid_skip_budget(u64::MAX), |_| {
                at += 1;
                Ok(match at - 1 {
                    now if now < wanted => ExtractionDecision::Skip,
                    now if now == wanted => ExtractionDecision::Extract(Box::new(target.take().unwrap())),
                    _ => ExtractionDecision::Stop,
                })
            })
            .map(drop)
    } else {
        // Files in several parts only come in order. Equal names are told apart by counting them.
        let names: Vec<_> = rar_members(&volumes).take(wanted + 1).map(|member| member.meta.name).collect();
        let name = names.last().context("The archive changed. Refresh and select the file again")?;
        let mut before = names[..wanted].iter().filter(|other| *other == name).count();
        rars::extract_volumes_to_with_options(&volumes, options, |entry| {
            if arrived.load(Ordering::Acquire) {
                return Err(io::Error::other("Done").into());
            }
            if entry.name != *name {
                return Ok(Box::new(io::sink()));
            }
            if before > 0 {
                before -= 1;
                return Ok(Box::new(io::sink()));
            }
            Ok(target.take().map_or_else(|| Box::new(io::sink()) as Box<dyn Write>, |target| Box::new(target)))
        })
    };
    if arrived.load(Ordering::Acquire) {
        return Ok(());
    }
    result.map_err(|error| anyhow!("{}", rar_error(&error)))?;
    bail!("The file could not be read from this archive")
}

/// The RAR reader flushes a file once, after its checksum was right. Until then it is not finished.
struct Checked {
    target: Option<Target>,
    trouble: Arc<Mutex<Option<String>>>,
}

impl Write for Checked {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match &mut self.target {
            Some(target) => target.write(bytes),
            None => Ok(bytes.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.target.take().map_or(Ok(()), |target| {
            target.finish().inspect_err(|error| *self.trouble.lock().unwrap() = Some(error.to_string()))
        })
    }
}

fn rar(parts: &[PathBuf], output: &Arc<Output>) -> Result<()> {
    use rars::ExtractionErrorAction;
    // Nobody can change the parts while these are open.
    let _open = parts.iter().map(|part| file_jobs::source_file(part)).collect::<Result<Vec<_>>>()?;
    let volumes = open_rar(parts, output.switches())?;
    let names = rar_names(&volumes);
    // Everything the archive promises. What is left at the end was missing.
    let mut sizes = std::collections::HashMap::new();
    let mut expected = Vec::new();
    let mut copies = Vec::new();
    for member in rar_members(&volumes) {
        let name = names.read(&member.meta.name);
        if let Some(link) = member.readable_redirection() {
            if matches!(link.redirection_type, 4 | 5) {
                copies.push((name, names.read(&link.target_name), member.meta.modification_time()));
            } else {
                output.problem(&name, LINK);
            }
        } else if member.meta.is_redirection {
            output.problem(&name, LINK);
        } else if !member.meta.is_directory {
            sizes.insert(member.meta.name.clone(), known_size(&member));
            expected.push((member.meta.name.clone(), name));
        }
    }
    let seen = Mutex::new(HashSet::new());
    let trouble = Arc::new(Mutex::new(None));
    let stop = rars::ReadCancellation::from(output.switches().stop_flag());
    let failed = |member: &rars::ArchiveMember, error: &rars::Error| {
        if output.halted() {
            return Ok(ExtractionErrorAction::Abort);
        }
        seen.lock().unwrap().insert(member.meta.name.clone());
        let reason = trouble.lock().unwrap().take().unwrap_or_else(|| rar_error(error));
        output.problem(&names.read(&member.meta.name), reason);
        Ok(ExtractionErrorAction::Continue)
    };
    let options = rars::ArchiveReadOptions::with_optional_password(output.switches().secret.bytes())
        .with_cancellation(&stop)
        .with_max_rar50_dictionary_bytes(spare_memory())
        .with_strict_member_sizes(true)
        .with_member_error_handler(&failed);
    let open = |entry: &rars::ExtractedEntryMeta| -> rars::Result<Box<dyn Write>> {
        let name = names.read(&entry.name);
        if entry.is_directory {
            output.folder(&name)?;
            return Ok(Box::new(io::sink()));
        }
        seen.lock().unwrap().insert(entry.name.clone());
        let modified = entry.modified.and_then(|time| from_unix(time.unix_seconds(), time.nanoseconds()));
        let size = sizes.get(&entry.name).copied().flatten();
        let target = output.file(&name, size, modified)?;
        Ok(Box::new(Checked { target, trouble: trouble.clone() }))
    };
    let result = if let ([archive], true) = (volumes.as_slice(), output.switches().only.is_some()) {
        // Only what was chosen is read, as far as the archive allows it.
        let mut left = expected.iter().filter(|(_, name)| output.wants(name)).count();
        let mut folders = rar_members(&volumes).filter(|member| member.meta.is_directory).count();
        let decide = |member: &rars::ArchiveMember| {
            use rars::ExtractionDecision::{Extract, Skip, Stop};
            let name = names.read(&member.meta.name);
            if member.meta.is_directory {
                folders = folders.saturating_sub(1);
                output.folder(&name)?;
                return Ok(Skip);
            }
            if member.meta.is_redirection || !output.wants(&name) {
                return Ok(if left == 0 && folders == 0 { Stop } else { Skip });
            }
            left = left.saturating_sub(1);
            seen.lock().unwrap().insert(member.meta.name.clone());
            let modified = member.meta.modification_time().and_then(|time| from_unix(time.unix_seconds(), time.nanoseconds()));
            let target = output.file(&name, known_size(member), modified)?;
            Ok(Extract(Box::new(Checked { target, trouble: trouble.clone() })))
        };
        archive.extract_with_control_and_errors(options.with_solid_skip_budget(u64::MAX), decide, failed).map(drop)
    } else if let [archive] = volumes.as_slice() {
        archive.extract_to_with_options(options, open)
    } else {
        rars::extract_volumes_to_with_options(&volumes, options, open)
    };
    if output.halted() {
        return Ok(());
    }
    for (name, original, modified) in copies {
        output.copy(&name, &original, modified.and_then(|time| from_unix(time.unix_seconds(), time.nanoseconds())))?;
    }
    let seen = seen.into_inner().unwrap();
    for (_, name) in expected.iter().filter(|(stored, _)| !seen.contains(stored)) {
        output.problem(name, "It could not be reached, because the archive is damaged before it");
    }
    result.map_err(|error| anyhow!("{}", rar_error(&error)))?;
    if volumes.last().is_some_and(|last| last.has_next_volume() == Some(true)) {
        bail!("Part {} of this archive is missing", volumes.len() + 1);
    }
    if volumes.iter().any(|volume| volume.truncation().is_some_and(|cut| !cut.members_complete)) {
        bail!("The archive is cut off, so files after that point are missing");
    }
    Ok(())
}

/// Many discs keep their files in a newer form (UDF), often beside a lone note that says so.
fn only_note(parts: &[PathBuf], switches: &Switches) -> Result<bool> {
    const SECTOR: usize = 2048;
    let mut file = Disc::open(parts, switches)?;
    file.seek(SeekFrom::Start(16 * SECTOR as u64))?;
    let mut labels = Vec::new();
    Read::by_ref(&mut file).take(48 * SECTOR as u64).read_to_end(&mut labels)?;
    if !labels.chunks(SECTOR).any(|sector| sector.get(1..5) == Some(b"NSR0")) {
        return Ok(false);
    }
    let Ok(mut stream) = system_reader::Stream::open(parts, Format::Iso) else { return Ok(true) };
    let mut bytes = 0;
    while let Ok(Some(entry)) = stream.entry() {
        bytes += entry.size.unwrap_or(0);
    }
    Ok(bytes < size_of(parts) / 4)
}

fn windows(path: &Path, parts: &[PathBuf], format: Format, output: &Arc<Output>) -> Result<()> {
    if format == Format::Iso && only_note(parts, output.switches())? {
        bail!("Velocity cannot read this kind of disc image yet. Open it in File Explorer to see its files");
    }
    let mut stream = system_reader::Stream::open(parts, format)?;
    let mut buffer = vec![0; CHUNK];
    let mut copies = Vec::new();
    let total = size_of(parts);
    let mut number = 0;
    while let Some(entry) = stream.entry().context("The archive is damaged or cut off, so files after that point are missing")? {
        if output.halted() {
            return Ok(());
        }
        output.consumed(stream.consumed().min(total));
        number += 1;
        let modified = entry.modified.and_then(|(seconds, part)| from_unix(seconds, part));
        let name = if stream.single() { Some(single_name(path)) } else { entry.name };
        let Some(name) = name else {
            output.problem(&format!("Entry {number}"), UNREADABLE_NAME);
            continue;
        };
        if let Some(original) = entry.copy_of {
            copies.push((name, original, modified));
        } else if entry.special {
            output.problem(&name, LINK);
        } else if entry.folder {
            output.folder(&name)?;
        } else if !output.wants(&name) {
            stream.skip(|| output.halted())?;
        } else if entry.encrypted {
            output.problem(&name, LOCKED);
        } else {
            let mut counted = Counted { stream: &mut stream, output, total };
            output.pour(&name, entry.size, modified, &mut counted, &mut buffer)?;
        }
    }
    for (name, original, modified) in copies {
        output.copy(&name, &original, modified)?;
    }
    if number == 0 && stream.empty() && stream.packed() {
        // A packed file without content.
        output.pour(&single_name(path), Some(0), None, &mut io::empty(), &mut buffer)?;
    } else if number == 0 && total > 0 {
        bail!("There are no files in this archive, or its format is not supported");
    }
    Ok(())
}

struct Counted<'a> {
    stream: &'a mut system_reader::Stream,
    output: &'a Output,
    total: u64,
}

impl Read for Counted<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.stream.read(buffer)?;
        self.output.consumed(self.stream.consumed().min(self.total));
        Ok(count)
    }
}
