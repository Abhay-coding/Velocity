//! The readers behind [`super::unpack`]: ZIP, 7z and RAR have their own, Windows reads the rest.
use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::fs::FileExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::SystemTime,
};

use anyhow::{anyhow, bail, Context, Result};

use super::{
    system_reader::{self, rar_volumes, Format},
    unpack::{damage, from_filetime, from_unix, size_of, Listing, Output, Switches, Target, LOCKED},
};
use crate::file_jobs;

const CHUNK: usize = 256 * 1024;
const LINK: &str = "Links are not unpacked";
const UNREADABLE_NAME: &str = "Its name is not readable";
const WORKERS: usize = 4;

/// What the file really is. Many archives carry the wrong extension.
fn detect(path: &Path) -> Result<Format> {
    let mut start = [0; 8];
    let mut length = 0;
    let mut file = file_jobs::source_file(path)?;
    while length < start.len() {
        match file.read(&mut start[length..])? {
            0 => break,
            count => length += count,
        }
    }
    let start = &start[..length];
    if start.starts_with(b"PK\x03\x04") || start.starts_with(b"PK\x05\x06") {
        Ok(Format::Zip)
    } else if start.starts_with(b"7z\xBC\xAF\x27\x1C") {
        Ok(Format::SevenZip)
    } else if start.starts_with(b"Rar!\x1A\x07") {
        Ok(Format::Rar)
    } else {
        system_reader::format(path).context("Velocity cannot read this kind of archive")
    }
}

/// All files that belong to one archive, first part first.
pub(super) fn parts(path: &Path) -> Result<Vec<PathBuf>> {
    if matches!(system_reader::format(path), Some(Format::Rar)) && matches!(detect(path), Ok(Format::Rar)) {
        rar_volumes(path)
    } else {
        Ok(vec![path.to_owned()])
    }
}

/// Reads names and sizes where the format keeps them apart from the data.
pub(super) fn list(path: &Path, switches: &Switches) -> Result<Listing> {
    let mut listing = Listing::default();
    let mut add = |name: &str, size: u64| {
        let name = name.replace('\\', "/");
        let top = name.split('/').find(|part| !matches!(*part, "" | "."));
        listing.tops.get_or_insert_default().extend(top.map(str::to_owned));
        listing.bytes = Some(listing.bytes.unwrap_or(0).saturating_add(size));
    };
    match detect(path)? {
        Format::Zip => {
            let archive = open_zip(path, switches)?;
            for index in 0..archive.len() {
                let entry = archive.by_index_data(index)?;
                if let Ok(name) = entry.name() {
                    add(&name, entry.size());
                }
            }
        }
        Format::SevenZip => {
            for file in open_seven(&mut Disc::open(path, switches)?)?.files {
                add(&file.name, file.size);
            }
        }
        Format::Rar => {
            for volume in open_rar(path, switches)? {
                for member in volume.members().filter(|member| !member.meta.is_split_before) {
                    let size = if member.meta.is_directory { 0 } else { known_size(&member).unwrap_or(0) };
                    add(&old_name(&member.meta.name), size);
                }
            }
        }
        _ => {}
    }
    Ok(listing)
}

pub(super) fn unpack(path: &Path, output: &Arc<Output>) -> Result<()> {
    let result = match detect(path)? {
        Format::Zip => zip(path, output),
        Format::SevenZip => seven(path, output),
        Format::Rar => rar(path, output),
        _ => windows(path, output),
    };
    if output.ended() { bail!("Canceled") } else { result }
}

/// Memory for dictionaries: half of what is free now.
fn spare_memory() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: size_of_val(&MEMORYSTATUSEX::default()) as u32, ..Default::default() };
    let known = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
    if known { (status.ullAvailPhys / 2).max(64 << 20) } else { 1 << 30 }
}

fn too_large(needed: u64) -> anyhow::Error {
    anyhow!("This archive needs {} of memory to unpack, which is more than this PC has free", crate::format_bytes(needed))
}

/// An archive file that several workers can read at once. It stops when the job does.
struct Disc {
    file: Arc<File>,
    switches: Switches,
    length: u64,
    position: u64,
    /// Data around the last small read, so headers do not cost one read each.
    near: Vec<u8>,
    near_at: u64,
}

impl Disc {
    fn open(path: &Path, switches: &Switches) -> Result<Self> {
        let file = file_jobs::source_file(path)?;
        let length = file.metadata()?.len();
        Ok(Self { file: Arc::new(file), switches: switches.clone(), length, position: 0, near: vec![], near_at: 0 })
    }
}

impl Clone for Disc {
    fn clone(&self) -> Self {
        Self { file: self.file.clone(), switches: self.switches.clone(), near: vec![], ..*self }
    }
}

impl Read for Disc {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        const NEAR: usize = 64 * 1024;
        if self.switches.cancel.load(Ordering::Acquire) {
            return Err(io::Error::other("Canceled"));
        }
        let cached = |disc: &Self| disc.position.checked_sub(disc.near_at).filter(|&at| at < disc.near.len() as u64);
        let count = if output.len() >= NEAR && cached(self).is_none() {
            self.file.seek_read(output, self.position)?
        } else {
            if cached(self).is_none() {
                self.near.resize(NEAR, 0);
                let count = self.file.seek_read(&mut self.near, self.position)?;
                self.near.truncate(count);
                self.near_at = self.position;
            }
            let rest = cached(self).map_or(&[][..], |at| &self.near[at as usize..]);
            let count = rest.len().min(output.len());
            output[..count].copy_from_slice(&rest[..count]);
            count
        };
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for Disc {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let place = match to {
            SeekFrom::Start(place) => Some(place),
            SeekFrom::End(step) => self.length.checked_add_signed(step),
            SeekFrom::Current(step) => self.position.checked_add_signed(step),
        };
        self.position = place.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.position)
    }
}

fn open_zip(path: &Path, switches: &Switches) -> Result<zip::ZipArchive<Disc>> {
    zip::ZipArchive::new(Disc::open(path, switches)?).map_err(|_| anyhow!("This ZIP file is damaged or incomplete"))
}

fn zip(path: &Path, output: &Arc<Output>) -> Result<()> {
    let archive = open_zip(path, output.switches())?;
    if archive.has_duplicate_names() {
        output.problem("Repeated names", "The archive has some names twice. The last ones were kept");
    }
    // Folders first, so every worker finds them.
    let mut files = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index_data(index)?;
        let Ok(name) = entry.name() else {
            output.problem(&format!("Entry {}", index + 1), UNREADABLE_NAME);
            continue;
        };
        if entry.is_dir() {
            output.folder(&name)?;
        } else if entry.is_symlink() || entry.unix_mode().is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000)) {
            output.problem(&name, LINK);
        } else if entry.encrypted() {
            output.problem(&name, LOCKED);
        } else {
            files.push(index);
        }
    }
    let next = AtomicUsize::new(0);
    let failure = Mutex::new(None);
    let workers = WORKERS.min(files.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let mut archive = archive.clone();
            let (next, files, failure) = (&next, &files, &failure);
            scope.spawn(move || {
                let mut buffer = vec![0; CHUNK];
                while let Some(&index) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Err(error) = zip_file(&mut archive, index, output, &mut buffer) {
                        failure.lock().unwrap().get_or_insert(error);
                        break;
                    }
                }
            });
        }
    });
    failure.into_inner().unwrap().map_or(Ok(()), |error| Err(error.into()))
}

fn zip_file(archive: &mut zip::ZipArchive<Disc>, index: usize, output: &Arc<Output>, buffer: &mut [u8]) -> io::Result<()> {
    let (name, size) = {
        let entry = archive.by_index_data(index)?;
        (entry.name()?.into_owned(), entry.size())
    };
    match archive.by_index(index) {
        Ok(mut data) => {
            let modified = zip_time(&data);
            output.pour(&name, Some(size), modified, &mut data, buffer)?;
        }
        Err(error) if output.halted() => return Err(io::Error::other(error)),
        Err(zip::result::ZipError::CompressionMethodNotSupported(_)) => {
            output.problem(&name, "Its compression method is not supported");
        }
        Err(error) => output.problem(&name, damage(&error)),
    }
    Ok(())
}

/// The most exact date that a ZIP entry has. The oldest kind is in local time.
fn zip_time(entry: &zip::read::ZipFile<'_, Disc>) -> Option<SystemTime> {
    use chrono::TimeZone;
    use zip::ExtraField;
    let mut exact = None;
    for field in entry.extra_data_fields() {
        match field {
            ExtraField::Ntfs(times) => return from_filetime(times.mtime()),
            ExtraField::ExtendedTimestamp(times) => exact = times.mod_time(),
            _ => {}
        }
    }
    if let Some(seconds) = exact {
        return from_unix(seconds.into(), 0);
    }
    let date = entry.last_modified()?;
    chrono::Local
        .with_ymd_and_hms(date.year().into(), date.month().into(), date.day().into(), date.hour().into(), date.minute().into(), date.second().into())
        .earliest()
        .map(Into::into)
}

fn seven_error(error: sevenz_rust2::Error) -> anyhow::Error {
    use sevenz_rust2::Error;
    match error {
        Error::PasswordRequired | Error::MaybeBadPassword(_) => anyhow!(LOCKED),
        Error::MaxMemLimited { actaul_kb, .. } => too_large(actaul_kb as u64 * 1024),
        Error::UnsupportedCompressionMethod(method) => anyhow!("Its compression method is not supported ({method})"),
        error => anyhow!("{}", damage(&error)),
    }
}

fn memory_kb() -> usize {
    (spare_memory() / 1024) as usize
}

fn open_seven(disc: &mut Disc) -> Result<sevenz_rust2::Archive> {
    sevenz_rust2::Archive::read_with_memory_limit(disc, &sevenz_rust2::Password::empty(), memory_kb())
        .map_err(seven_error)
        .context("This 7z file cannot be opened")
}

fn seven(path: &Path, output: &Arc<Output>) -> Result<()> {
    use sevenz_rust2::{ArchiveEntry, BlockDecoder, Password};
    let mut disc = Disc::open(path, output.switches())?;
    let archive = open_seven(&mut disc)?;
    let limit = memory_kb();
    let mut buffer = vec![0; CHUNK];
    let link = |entry: &ArchiveEntry| {
        let attributes = entry.windows_attributes;
        let mode = if attributes & 0x8000 != 0 { attributes >> 16 & 0o170000 } else { 0 };
        attributes & 0x400 != 0 || !matches!(mode, 0 | 0o040000 | 0o100000)
    };
    let modified = |entry: &ArchiveEntry| entry.has_last_modified_date.then(|| from_filetime(entry.last_modified_date.into())).flatten();
    for entry in archive.files.iter().filter(|entry| !entry.has_stream && !entry.is_anti_item) {
        if entry.is_directory {
            output.folder(&entry.name)?;
        } else if link(entry) {
            output.problem(&entry.name, LINK);
        } else {
            output.pour(&entry.name, Some(0), modified(entry), &mut io::empty(), &mut buffer)?;
        }
    }
    let password = Password::empty();
    for block in 0..archive.blocks.len() {
        let mut handled = 0;
        let decoder = BlockDecoder::new_with_memory_limit(1, limit, block, &archive, &password, &mut disc);
        let count = decoder.entry_count();
        let result = decoder.for_each_entries(&mut |entry, data| {
            handled += 1;
            if !entry.has_stream {
                return Ok(true);
            }
            // The data of a skipped file still has to pass, because the next one follows it.
            let whole = if link(entry) {
                output.problem(&entry.name, LINK);
                drain(data, output, &mut buffer)?;
                true
            } else {
                output.pour(&entry.name, Some(entry.size), modified(entry), data, &mut buffer)?
            };
            if whole { Ok(true) } else { Err(sevenz_rust2::Error::Other(AFTER.into())) }
        });
        let Err(error) = result else { continue };
        if output.halted() {
            break;
        }
        let reason = match error {
            sevenz_rust2::Error::Other(text) if text == AFTER => AFTER.to_owned(),
            error => seven_error(error).to_string(),
        };
        let first = archive.stream_map.block_first_file_index[block];
        for entry in archive.files[first..first + count].iter().skip(handled).filter(|entry| entry.has_stream) {
            output.problem(&entry.name, reason.as_str());
        }
    }
    Ok(())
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
        ErrorKind::PasswordRequired | ErrorKind::BadPassword => LOCKED.into(),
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

/// A name as it was meant. Very old archives hold names in the encoding of the PC.
pub(super) fn old_name(name: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
    if let Ok(name) = std::str::from_utf8(name) {
        return name.into();
    }
    let mut wide = vec![0; name.len()];
    let length = name.len() as i32;
    let count = unsafe { MultiByteToWideChar(CP_OEMCP, 0, name.as_ptr(), length, wide.as_mut_ptr(), length) };
    String::from_utf16_lossy(&wide[..count.max(0) as usize])
}

type Skip = fn(&rars::ArchiveMember, &rars::Error) -> rars::Result<rars::ExtractionErrorAction>;

fn open_rar(path: &Path, switches: &Switches) -> Result<Vec<rars::Archive>> {
    let stop = rars::ReadCancellation::from(switches.cancel.clone());
    // With a handler the reader also accepts archives that are cut off.
    let go_on: Skip = |_, _| Ok(rars::ExtractionErrorAction::Continue);
    let options = rars::ArchiveReadOptions::with_optional_password(None).with_cancellation(&stop).with_member_error_handler(&go_on);
    parts(path)?
        .iter()
        .map(|part| {
            rars::ArchiveReader::read_path_with_options(part, options)
                .map_err(|error| anyhow!("{}", rar_error(&error)))
                .with_context(|| format!("{} cannot be opened", part.file_name().unwrap_or_default().to_string_lossy()))
        })
        .collect()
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

fn rar(path: &Path, output: &Arc<Output>) -> Result<()> {
    use rars::ExtractionErrorAction;
    // Nobody can change the parts while these are open.
    let _open = parts(path)?.iter().map(|part| file_jobs::source_file(part)).collect::<Result<Vec<_>>>()?;
    let volumes = open_rar(path, output.switches())?;
    // Everything the archive promises. What is left at the end was missing.
    let mut sizes = std::collections::HashMap::new();
    let mut expected = Vec::new();
    let mut copies = Vec::new();
    for member in volumes.iter().flat_map(rars::Archive::members).filter(|member| !member.meta.is_split_before) {
        let name = old_name(&member.meta.name);
        if let Some(link) = member.readable_redirection() {
            if matches!(link.redirection_type, 4 | 5) {
                copies.push((name, old_name(&link.target_name), member.meta.modification_time()));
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
    let stop = rars::ReadCancellation::from(output.switches().cancel.clone());
    let failed = |member: &rars::ArchiveMember, error: &rars::Error| {
        if output.halted() {
            return Ok(ExtractionErrorAction::Abort);
        }
        seen.lock().unwrap().insert(member.meta.name.clone());
        let reason = trouble.lock().unwrap().take().unwrap_or_else(|| rar_error(error));
        output.problem(&old_name(&member.meta.name), reason);
        Ok(ExtractionErrorAction::Continue)
    };
    let options = rars::ArchiveReadOptions::with_optional_password(None)
        .with_cancellation(&stop)
        .with_max_rar50_dictionary_bytes(spare_memory())
        .with_strict_member_sizes(true)
        .with_member_error_handler(&failed);
    let open = |entry: &rars::ExtractedEntryMeta| -> rars::Result<Box<dyn Write>> {
        let name = old_name(&entry.name);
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
    let result = if let [archive] = volumes.as_slice() {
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
fn only_note(path: &Path) -> Result<bool> {
    const SECTOR: usize = 2048;
    let mut file = file_jobs::source_file(path)?;
    file.seek(SeekFrom::Start(16 * SECTOR as u64))?;
    let mut labels = Vec::new();
    Read::by_ref(&mut file).take(48 * SECTOR as u64).read_to_end(&mut labels)?;
    if !labels.chunks(SECTOR).any(|sector| sector.get(1..5) == Some(b"NSR0")) {
        return Ok(false);
    }
    let Ok(mut stream) = system_reader::Stream::open(path) else { return Ok(true) };
    let mut bytes = 0;
    while let Ok(Some(entry)) = stream.entry() {
        bytes += entry.size.unwrap_or(0);
    }
    Ok(bytes < size_of(&[path.to_owned()]) / 4)
}

fn windows(path: &Path, output: &Arc<Output>) -> Result<()> {
    if matches!(system_reader::format(path), Some(Format::Iso)) && only_note(path)? {
        bail!("Velocity cannot read this kind of disc image yet. Open it in File Explorer to see its files");
    }
    let mut stream = system_reader::Stream::open(path)?;
    let mut buffer = vec![0; CHUNK];
    let mut copies = Vec::new();
    let total = size_of(&[path.to_owned()]);
    let mut number = 0;
    while let Some(entry) = stream.entry().context("The archive is damaged or cut off, so files after that point are missing")? {
        if output.halted() {
            return Ok(());
        }
        output.consumed(stream.consumed().min(total));
        number += 1;
        let modified = entry.modified.and_then(|(seconds, part)| from_unix(seconds, part));
        let Some(name) = entry.name else {
            output.problem(&format!("Entry {number}"), UNREADABLE_NAME);
            continue;
        };
        if let Some(original) = entry.copy_of {
            copies.push((name, original, modified));
        } else if entry.special {
            output.problem(&name, LINK);
        } else if entry.folder {
            output.folder(&name)?;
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
    if number == 0 && total > 0 {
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
