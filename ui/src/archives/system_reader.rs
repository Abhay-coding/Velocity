use std::{
    ffi::{c_char, c_void, CStr, CString},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    ptr::{null, null_mut, NonNull},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use windows::core::w;
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ},
    System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
};

use super::zip_reader::{
    available, check_job, safe_name, stamp, Archive, Member, Stamp, MAX_ARCHIVE, MAX_ENTRIES,
};

type Ptr = *mut c_void;
type ReaderFn = unsafe extern "C" fn(Ptr) -> i32;
type LinkFn = unsafe extern "C" fn(Ptr) -> *const u16;

#[derive(Clone, Copy)]
pub(super) enum Format {
    SevenZip,
    Rar,
    Tar,
    Iso,
    Zip,
}

pub(super) fn format(path: &Path) -> Option<Format> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let ext = name.rsplit_once('.')?.1;
    match ext {
        "7z" => Some(Format::SevenZip),
        "zip" => Some(Format::Zip),
        "rar" => Some(Format::Rar),
        "iso" => Some(Format::Iso),
        "tar" | "tgz" | "tbz" | "tbz2" | "txz" | "tzst" => Some(Format::Tar),
        "gz" | "bz2" | "xz" | "zst" if name.contains(".tar.") => Some(Format::Tar),
        _ if ext.len() == 3
            && ext.starts_with('r')
            && ext[1..].bytes().all(|ch| ch.is_ascii_digit()) =>
        {
            Some(Format::Rar)
        }
        _ => None,
    }
}

pub(super) fn supports(path: &Path) -> bool {
    format(path).is_some()
}

struct Dll(HMODULE);
impl Drop for Dll {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

type TextFn = unsafe extern "C" fn(Ptr) -> *const c_char;

struct Api {
    _dll: Dll,
    create: unsafe extern "C" fn() -> Ptr,
    free: ReaderFn,
    tar: ReaderFn,
    zip: ReaderFn,
    iso: ReaderFn,
    seven_zip: ReaderFn,
    rar: ReaderFn,
    rar5: ReaderFn,
    filters: ReaderFn,
    open: unsafe extern "C" fn(Ptr, *const *const u16, usize) -> i32,
    next: unsafe extern "C" fn(Ptr, *mut Ptr) -> i32,
    error: unsafe extern "C" fn(Ptr) -> *const c_char,
    pathname: LinkFn,
    raw_pathname: TextFn,
    symlink: LinkFn,
    hardlink: LinkFn,
    raw_hardlink: TextFn,
    kind: unsafe extern "C" fn(Ptr) -> u32,
    size: unsafe extern "C" fn(Ptr) -> i64,
    size_known: ReaderFn,
    modified: unsafe extern "C" fn(Ptr) -> i64,
    modified_part: unsafe extern "C" fn(Ptr) -> i32,
    modified_known: ReaderFn,
    consumed: unsafe extern "C" fn(Ptr, i32) -> i64,
    encrypted: ReaderFn,
    password: unsafe extern "C" fn(Ptr, *const c_char) -> i32,
    read: unsafe extern "C" fn(Ptr, Ptr, usize) -> isize,
}

impl Api {
    /// A name of an entry. Copy it before the next entry, because the reader owns it.
    fn text(row: Ptr, raw: TextFn, wide: LinkFn) -> Option<String> {
        const LONGEST: usize = 32_768;
        unsafe {
            // Old tar headers do not say how a name is written. Nearly all of them mean UTF-8,
            // where Windows assumes the language of this PC.
            let start = raw(row).cast::<u8>();
            if !start.is_null() {
                let length = (0..LONGEST).find(|&at| *start.add(at) == 0)?;
                match std::str::from_utf8(std::slice::from_raw_parts(start, length)) {
                    Ok(name) if !name.is_ascii() => return Some(name.to_owned()),
                    _ => {}
                }
            }
            let start = wide(row);
            if start.is_null() {
                return None;
            }
            let length = (0..LONGEST).find(|&at| *start.add(at) == 0)?;
            String::from_utf16(std::slice::from_raw_parts(start, length)).ok()
        }
    }

    fn load() -> Result<Self> {
        // Resolve the OS-supplied implementation only from System32.
        let dll = Dll(unsafe {
            LoadLibraryExW(
                w!("archiveint.dll").as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        });
        anyhow::ensure!(
            !dll.0.is_null(),
            "This Windows build does not provide the archive reader"
        );
        macro_rules! symbol {
            ($name:ident) => {{
                let name = concat!(stringify!($name), "\0");
                let address = unsafe { GetProcAddress(dll.0, name.as_ptr()) }.ok_or_else(|| {
                    anyhow!("This Windows build does not provide {}", stringify!($name))
                })?;
                // Each symbol is bound to its libarchive C header declaration above.
                unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(address) }
            }};
        }
        Ok(Self {
            create: symbol!(archive_read_new),
            free: symbol!(archive_read_free),
            zip: symbol!(archive_read_support_format_zip),
            tar: symbol!(archive_read_support_format_tar),
            iso: symbol!(archive_read_support_format_iso9660),
            seven_zip: symbol!(archive_read_support_format_7zip),
            rar: symbol!(archive_read_support_format_rar),
            rar5: symbol!(archive_read_support_format_rar5),
            filters: symbol!(archive_read_support_filter_all),
            open: symbol!(archive_read_open_filenames_w),
            next: symbol!(archive_read_next_header),
            error: symbol!(archive_error_string),
            pathname: symbol!(archive_entry_pathname_w),
            symlink: symbol!(archive_entry_symlink_w),
            hardlink: symbol!(archive_entry_hardlink_w),
            raw_pathname: symbol!(archive_entry_pathname),
            raw_hardlink: symbol!(archive_entry_hardlink),
            kind: symbol!(archive_entry_filetype),
            size: symbol!(archive_entry_size),
            size_known: symbol!(archive_entry_size_is_set),
            modified: symbol!(archive_entry_mtime),
            modified_part: symbol!(archive_entry_mtime_nsec),
            modified_known: symbol!(archive_entry_mtime_is_set),
            consumed: symbol!(archive_filter_bytes),
            encrypted: symbol!(archive_entry_is_encrypted),
            password: symbol!(archive_read_add_passphrase),
            read: symbol!(archive_read_data),
            _dll: dll,
        })
    }
}

struct Reader {
    api: Api,
    reader: NonNull<c_void>,
    _files: Vec<File>,
    volumes: Vec<(PathBuf, Stamp)>,
    _paths: Vec<Vec<u16>>,
    _names: Vec<*const u16>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { (self.api.free)(self.reader.as_ptr()) };
    }
}

impl Reader {
    fn open(path: &Path, password: &str) -> Result<Self> {
        Self::open_limited(path, password, MAX_ARCHIVE)
    }

    fn open_limited(path: &Path, password: &str, limit: u64) -> Result<Self> {
        let format = format(path).context("Unsupported archive format")?;
        let volumes = if matches!(format, Format::Rar) {
            rar_volumes(path)?
        } else {
            vec![path.to_owned()]
        };
        let mut files = Vec::new();
        let mut validated = Vec::new();
        let mut total = 0u64;
        for volume in &volumes {
            let file = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(volume)?;
            let metadata = file.metadata()?;
            anyhow::ensure!(
                metadata.is_file() && available(&metadata),
                "Archive volume is unavailable or is a link"
            );
            total = total.saturating_add(metadata.len());
            anyhow::ensure!(
                total <= limit,
                "Archive volumes exceed the 512 MiB browsing limit"
            );
            files.push(file);
            validated.push((
                volume.to_owned(),
                stamp(volume).context("Archive volume is unavailable")?,
            ));
        }
        let api = Api::load()?;
        let reader =
            NonNull::new(unsafe { (api.create)() }).context("Could not create archive reader")?;
        let paths = volumes
            .iter()
            .map(|path| {
                path.as_os_str()
                    .encode_wide()
                    .chain(Some(0))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let names = paths
            .iter()
            .map(|path| path.as_ptr())
            .chain(Some(null()))
            .collect::<Vec<_>>();
        let stream = Self {
            api,
            reader,
            _files: files,
            volumes: validated,
            _paths: paths,
            _names: names,
        };
        let raw = reader.as_ptr();
        unsafe {
            stream.check((stream.api.filters)(raw))?;
            match format {
                Format::Zip => stream.check((stream.api.zip)(raw))?,
                Format::Tar => stream.check((stream.api.tar)(raw))?,
                Format::Iso => stream.check((stream.api.iso)(raw))?,
                Format::SevenZip => stream.check((stream.api.seven_zip)(raw))?,
                Format::Rar => {
                    stream.check((stream.api.rar)(raw))?;
                    stream.check((stream.api.rar5)(raw))?;
                }
            }
            if !password.is_empty() {
                let password = CString::new(password)?;
                stream.check((stream.api.password)(raw, password.as_ptr()))?;
            }
            stream.check((stream.api.open)(raw, stream._names.as_ptr(), 64 * 1024))?;
        }
        Ok(stream)
    }

    fn check(&self, status: i32) -> Result<()> {
        if status >= 0 {
            return Ok(());
        }
        let error = unsafe { (self.api.error)(self.reader.as_ptr()) };
        let message = if error.is_null() {
            "Archive could not be read".into()
        } else {
            unsafe { CStr::from_ptr(error) }.to_string_lossy()
        };
        bail!("{message}")
    }

    fn next_row(&mut self) -> Result<Option<Ptr>> {
        const WARNING: i32 = -20;
        let mut row = null_mut();
        let code = unsafe { (self.api.next)(self.reader.as_ptr(), &mut row) };
        if code == 1 {
            return Ok(None);
        }
        if code != WARNING {
            self.check(code)?;
        }
        anyhow::ensure!(!row.is_null(), "Archive reader returned an empty header");
        Ok(Some(row))
    }

    fn next(&mut self, index: usize) -> Result<Option<Option<Member>>> {
        let Some(row) = self.next_row()? else { return Ok(None) };
        let Some(name) = Api::text(row, self.api.raw_pathname, self.api.pathname) else {
            return Ok(Some(None));
        };
        let name = name.replace('\\', "/");
        let name = name.strip_prefix("./").unwrap_or(&name);
        let name = name.strip_suffix('/').unwrap_or(name);
        let kind = unsafe { (self.api.kind)(row) };
        let linked =
            unsafe { !(self.api.symlink)(row).is_null() || !(self.api.hardlink)(row).is_null() };
        if name.len() >= 4096 || linked || !matches!(kind, 0o040000 | 0o100000) || !safe_name(name) {
            return Ok(Some(None));
        }
        Ok(Some(Some(Member {
            index,
            name: name.to_owned(),
            folder: kind == 0o040000,
            encrypted: unsafe { (self.api.encrypted)(row) } > 0,
            size: unsafe { (self.api.size)(row) }
                .try_into()
                .context("Invalid member size")?,
            crc: 0,
        })))
    }
}

impl Read for Reader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let size = unsafe {
            (self.api.read)(
                self.reader.as_ptr(),
                output.as_mut_ptr().cast(),
                output.len(),
            )
        };
        if size >= 0 {
            return Ok(size as usize);
        }
        Err(io::Error::other(self.check(size as i32).unwrap_err()))
    }
}

use std::io;

pub(super) fn rar_volumes(path: &Path) -> Result<Vec<PathBuf>> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("Invalid RAR filename")?;
    let lower = name.to_ascii_lowercase();
    let stem = lower.rsplit_once('.').unwrap().0;
    let new = stem
        .rsplit_once(".part")
        .filter(|(_, number)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()));
    let parent = path.parent().context("RAR has no containing folder")?;
    let mut volumes = Vec::new();
    for entry in fs::read_dir(parent)?.take(75_000) {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let number = if let Some((base, _)) = new {
            name.strip_suffix(".rar")
                .and_then(|name| name.rsplit_once(".part"))
                .filter(|(prefix, _)| *prefix == base)
                .and_then(|(_, number)| number.parse::<u16>().ok())
        } else {
            let Some((base, extension)) = name.rsplit_once('.') else {
                continue;
            };
            if base != stem {
                continue;
            }
            if extension == "rar" {
                Some(1)
            } else {
                extension
                    .strip_prefix('r')
                    .filter(|digits| digits.len() == 2)
                    .and_then(|digits| digits.parse::<u16>().ok())
                    .map(|index| index + 2)
            }
        };
        if let Some(number) = number {
            volumes.push((number, entry.path()));
        }
    }
    volumes.sort_unstable_by_key(|volume| volume.0);
    anyhow::ensure!(
        !volumes.is_empty() && volumes.len() <= 128,
        "RAR volume set is unavailable or too large"
    );
    for (position, (number, _)) in volumes.iter().enumerate() {
        anyhow::ensure!(
            *number as usize == position + 1,
            "Missing or ambiguous RAR volume {}",
            position + 1
        );
    }
    Ok(volumes.into_iter().map(|(_, path)| path).collect())
}

/// Reads every entry of an archive in order, without the limits of a preview.
pub(super) struct Stream(Reader);

/// One entry with its name as stored. The caller decides whether the name is safe.
pub(super) struct Entry {
    pub name: Option<String>,
    pub folder: bool,
    /// A link or a device.
    pub special: bool,
    /// The archive stores this file only once and names it here.
    pub copy_of: Option<String>,
    pub encrypted: bool,
    pub size: Option<u64>,
    pub modified: Option<(i64, u32)>,
}

impl Stream {
    pub(super) fn open(path: &Path) -> Result<Self> {
        Reader::open_limited(path, "", u64::MAX).map(Self)
    }

    pub(super) fn entry(&mut self) -> Result<Option<Entry>> {
        let Some(row) = self.0.next_row()? else { return Ok(None) };
        let api = &self.0.api;
        let copy_of = Api::text(row, api.raw_hardlink, api.hardlink);
        unsafe {
            let kind = (api.kind)(row);
            Ok(Some(Entry {
                name: Api::text(row, api.raw_pathname, api.pathname),
                folder: kind == 0o040000,
                special: !(api.symlink)(row).is_null() || (copy_of.is_none() && !matches!(kind, 0o040000 | 0o100000)),
                copy_of,
                encrypted: (api.encrypted)(row) > 0,
                size: ((api.size_known)(row) != 0).then(|| (api.size)(row)).and_then(|size| size.try_into().ok()),
                modified: ((api.modified_known)(row) != 0)
                    .then(|| ((api.modified)(row), (api.modified_part)(row).max(0) as u32)),
            }))
        }
    }

    /// Bytes of the archive file that were read so far.
    pub(super) fn consumed(&self) -> u64 {
        unsafe { (self.0.api.consumed)(self.0.reader.as_ptr(), -1) }.max(0) as u64
    }
}

impl Read for Stream {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.0.read(output)
    }
}

pub(super) fn list(path: PathBuf, cancel: &AtomicBool) -> Result<Archive> {
    let deadline = Instant::now() + Duration::from_secs(8);
    let stamp = stamp(&path).context("Archive is unavailable")?;
    let mut reader = Reader::open(&path, "")?;
    let mut members = Vec::new();
    let mut skipped = 0;
    let mut expanded = 0u64;
    for index in 0..=MAX_ENTRIES {
        check_job(cancel, deadline)?;
        let Some(member) = reader
            .next(index)
            .context("Could not list archive. Check encryption and any missing volumes")?
        else {
            return Ok(Archive {
                path,
                stamp,
                members,
                skipped,
                duplicates: false,
                system: true,
                volumes: reader.volumes.clone(),
            });
        };
        if let Some(member) = member {
            expanded = expanded.saturating_add(member.size);
            anyhow::ensure!(
                expanded <= 1024 * 1024 * 1024,
                "Archive exceeds the 1 GiB expanded listing limit"
            );
            members.push(member);
        } else {
            skipped += 1;
        }
    }
    bail!("Archive exceeds the 50,000-member browsing limit")
}

pub(super) fn copy_member(
    archive: &Archive,
    member: &Member,
    password: &str,
    cancel: &AtomicBool,
    deadline: Instant,
    maximum: u64,
    mut output: impl Write,
) -> Result<u64> {
    anyhow::ensure!(
        stamp(&archive.path) == Some(archive.stamp),
        "Archive changed. Refresh and select the member again"
    );
    let mut reader = Reader::open(&archive.path, password)?;
    anyhow::ensure!(
        reader.volumes == archive.volumes,
        "An archive volume changed. Refresh and select the member again"
    );
    let mut skipped = 0u64;
    for index in 0..=member.index {
        check_job(cancel, deadline)?;
        let current = reader
            .next(index)
            .context("Could not read archive volume")?
            .context("Member is no longer available")?;
        if index < member.index {
            skipped = skipped.saturating_add(current.map_or(0, |member| member.size));
            anyhow::ensure!(
                skipped <= 256 * 1024 * 1024,
                "Too much expanded data before this member"
            );
        } else {
            anyhow::ensure!(
                current.as_ref() == Some(member),
                "Archive changed. Refresh and select the member again"
            );
        }
    }
    super::zip_reader::copy_bounded(reader, &mut output, member.size, maximum, cancel, deadline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn rejects_missing_rar_volumes_before_reading() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("example.part01.rar");
        fs::write(&first, b"volume 1").unwrap();
        fs::write(temp.path().join("example.part03.rar"), b"volume 3").unwrap();
        let error = list(first, &AtomicBool::new(false)).err().unwrap();
        assert!(error.to_string().contains("volume 2"), "{error:#}");
    }

    #[test]
    #[ignore = "requires the multipart libarchive test fixture in VELOCITY_RAR_FIXTURE"]
    fn reads_a_member_that_spans_rar_volumes() {
        let fixture = PathBuf::from(std::env::var_os("VELOCITY_RAR_FIXTURE").unwrap());
        let cancel = AtomicBool::new(false);
        let archive = list(fixture, &cancel).unwrap();
        let member = archive
            .members
            .iter()
            .find(|member| !member.folder)
            .unwrap();
        let output = tempfile::tempdir().unwrap();
        let path = super::super::zip_reader::extract(&archive, member, "", output.path(), &cancel)
            .unwrap();
        assert!(member.size > 0);
        assert_eq!(fs::metadata(path).unwrap().len(), member.size);
        println!(
            "Read {} across multiple volumes ({} bytes)",
            member.name, member.size
        );
    }

    #[test]
    fn reads_and_extracts_supported_system_formats() {
        // The OS reader is optional on older Windows builds.
        if Api::load().is_err() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("notes.txt"), b"archive document").unwrap();
        for (name, options) in [
            ("project.tar", vec!["--format=ustar", "-cf"]),
            ("project.tar.gz", vec!["--format=ustar", "-czf"]),
            ("project.tar.bz2", vec!["--format=ustar", "-cjf"]),
            ("project.tar.xz", vec!["--format=ustar", "-cJf"]),
            ("project.tar.zst", vec!["--format=ustar", "--zstd", "-cf"]),
            ("project.7z", vec!["--format=7zip", "-cf"]),
            ("project.iso", vec!["--format=iso9660", "-cf"]),
        ] {
            let archive = temp.path().join(name);
            let tar =
                PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/tar.exe");
            let result = Command::new(&tar)
                .args(options)
                .arg(&archive)
                .arg("-C")
                .arg(&source)
                .arg("notes.txt")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            let cancel = AtomicBool::new(false);
            let listing =
                list(archive, &cancel).unwrap_or_else(|error| panic!("{name}: {error:#}"));
            let member = listing
                .members
                .iter()
                .find(|member| member.name.eq_ignore_ascii_case("notes.txt"))
                .unwrap();
            let destination = temp.path().join(format!("out-{name}"));
            fs::create_dir(&destination).unwrap();
            let output =
                super::super::zip_reader::extract(&listing, member, "", &destination, &cancel)
                    .unwrap();
            assert_eq!(fs::read(output).unwrap(), b"archive document");
        }
    }
}
