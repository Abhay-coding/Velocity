//! Windows brings a reader for many archive formats. It is loaded only when one of them is opened.
use std::{
    ffi::{c_char, c_void, CStr},
    fs::File,
    io::{self, Read},
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    ptr::{null, null_mut, NonNull},
};

use anyhow::{anyhow, bail, Context, Result};
use windows::core::w;
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
};

use super::formats::Format;
use crate::file_jobs;

type Ptr = *mut c_void;
type ReaderFn = unsafe extern "C" fn(Ptr) -> i32;
type LinkFn = unsafe extern "C" fn(Ptr) -> *const u16;

struct Dll(HMODULE);
impl Drop for Dll {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

impl Dll {
    fn load() -> Result<Self> {
        // Resolve the OS-supplied implementation only from System32.
        let dll = Self(unsafe { LoadLibraryExW(w!("archiveint.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) });
        anyhow::ensure!(!dll.0.is_null(), "This Windows build does not provide the archive reader");
        Ok(dll)
    }

    /// The name ends with a zero.
    fn find(&self, name: &'static str) -> Result<unsafe extern "system" fn() -> isize> {
        unsafe { GetProcAddress(self.0, name.as_ptr()) }
            .ok_or_else(|| anyhow!("This Windows build does not provide {}", name.trim_end_matches('\0')))
    }
}

type TextFn = unsafe extern "C" fn(Ptr) -> *const c_char;

struct Api {
    _dll: Dll,
    create: unsafe extern "C" fn() -> Ptr,
    free: ReaderFn,
    tar: ReaderFn,
    iso: ReaderFn,
    cabinet: ReaderFn,
    /// Takes any data as one file. It only wins when nothing else fits.
    raw: ReaderFn,
    empty: ReaderFn,
    format: ReaderFn,
    filters_used: ReaderFn,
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
        let dll = Dll::load()?;
        macro_rules! symbol {
            ($name:ident) => {
                // Each symbol is bound to its libarchive C header declaration above.
                unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(dll.find(concat!(stringify!($name), "\0"))?) }
            };
        }
        Ok(Self {
            create: symbol!(archive_read_new),
            free: symbol!(archive_read_free),
            tar: symbol!(archive_read_support_format_tar),
            iso: symbol!(archive_read_support_format_iso9660),
            cabinet: symbol!(archive_read_support_format_cab),
            raw: symbol!(archive_read_support_format_raw),
            empty: symbol!(archive_read_support_format_empty),
            format: symbol!(archive_format),
            filters_used: symbol!(archive_filter_count),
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
            read: symbol!(archive_read_data),
            _dll: dll,
        })
    }
}

struct Reader {
    api: Api,
    reader: NonNull<c_void>,
    _files: Vec<File>,
    _paths: Vec<Vec<u16>>,
    _names: Vec<*const u16>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { (self.api.free)(self.reader.as_ptr()) };
    }
}

impl Reader {
    fn open(parts: &[PathBuf], format: Format) -> Result<Self> {
        // Nobody can change the parts while these are open.
        let files = parts.iter().map(|part| file_jobs::source_file(part)).collect::<Result<Vec<_>>>()?;
        let api = Api::load()?;
        let reader = NonNull::new(unsafe { (api.create)() }).context("Could not create archive reader")?;
        let paths: Vec<Vec<u16>> = parts.iter().map(|path| path.as_os_str().encode_wide().chain(Some(0)).collect()).collect();
        let names = paths.iter().map(|path| path.as_ptr()).chain(Some(null())).collect();
        let stream = Self { api, reader, _files: files, _paths: paths, _names: names };
        let raw = reader.as_ptr();
        unsafe {
            stream.check((stream.api.filters)(raw))?;
            match format {
                Format::Iso => stream.check((stream.api.iso)(raw))?,
                Format::Cabinet => stream.check((stream.api.cabinet)(raw))?,
                _ => {
                    stream.check((stream.api.tar)(raw))?;
                    stream.check((stream.api.raw)(raw))?;
                    stream.check((stream.api.empty)(raw))?;
                }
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
    pub(super) fn open(parts: &[PathBuf], format: Format) -> Result<Self> {
        Reader::open(parts, format).map(Self)
    }

    fn format(&self) -> i32 {
        const FAMILY: i32 = 0xFF_0000;
        unsafe { (self.0.api.format)(self.0.reader.as_ptr()) & FAMILY }
    }

    /// The data is one packed file without a name. Only true after the first entry was read.
    pub(super) fn single(&self) -> bool {
        self.format() == 0x9_0000
    }

    pub(super) fn empty(&self) -> bool {
        self.format() == 0x6_0000
    }

    /// Something had to be unpacked to get here.
    pub(super) fn packed(&self) -> bool {
        unsafe { (self.0.api.filters_used)(self.0.reader.as_ptr()) > 1 }
    }

    pub(super) fn entry(&mut self) -> Result<Option<Entry>> {
        let Some(row) = self.0.next_row()? else { return Ok(None) };
        // The reader takes a damaged tar file as one unknown file.
        anyhow::ensure!(!self.single() || self.packed(), "This is not an archive, or it is damaged");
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

    /// Passes over the data of this entry. The library does that too, but nobody can stop it,
    /// and a small packed archive can hold an enormous file.
    pub(super) fn skip(&mut self, mut stopped: impl FnMut() -> bool) -> Result<()> {
        if !self.packed() {
            return Ok(());
        }
        let mut buffer = vec![0; 256 * 1024];
        loop {
            anyhow::ensure!(!stopped(), "Canceled");
            // The next entry reports what is damaged.
            if !matches!(self.0.read(&mut buffer), Ok(count) if count > 0) {
                return Ok(());
            }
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
