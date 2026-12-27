use std::{
    ffi::c_void,
    io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::GlobalFree,
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
            IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
        },
        Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE},
    },
};

const FILE_DROP: u32 = 15;
const DROP_COPY: u32 = 1;
const DROP_MOVE: u32 = 2;
const DROP_LINK: u32 = 4;

struct Open;

impl Open {
    fn new() -> io::Result<Self> {
        for _ in 0..10 {
            if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                return Ok(Self);
            }
            // Another app can hold the clipboard for a moment.
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::last_os_error())
    }

    fn put(&self, format: u32, bytes: &[u8]) -> io::Result<()> {
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if memory.is_null() {
                return Err(io::Error::last_os_error());
            }
            let target = GlobalLock(memory).cast::<u8>();
            if target.is_null() {
                let error = io::Error::last_os_error();
                GlobalFree(memory);
                return Err(error);
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
            GlobalUnlock(memory);
            // Windows owns the memory once this succeeds.
            if SetClipboardData(format, memory).is_null() {
                let error = io::Error::last_os_error();
                GlobalFree(memory);
                return Err(error);
            }
        }
        Ok(())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

fn effect_format() -> u32 {
    let name: Vec<u16> = "Preferred DropEffect\0".encode_utf16().collect();
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

fn drop_list(paths: &[PathBuf]) -> Vec<u8> {
    // DROPFILES: offset of the names, a point, a flag, then the Unicode flag.
    let mut bytes: Vec<u8> = [20u32, 0, 0, 0, 1]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let mut push = |unit: u16| bytes.extend(unit.to_le_bytes());
    for path in paths {
        path.as_os_str().encode_wide().for_each(&mut push);
        push(0);
    }
    push(0);
    bytes
}

/// Puts files on the clipboard in the form that File Explorer reads and writes.
pub(super) fn put(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    let format = effect_format();
    if format == 0 {
        return Err(io::Error::last_os_error());
    }
    let clipboard = Open::new()?;
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error());
    }
    let effect = if cut {
        DROP_MOVE
    } else {
        DROP_COPY | DROP_LINK
    };
    // The effect goes first: a file list without it would turn a cut into a copy.
    clipboard.put(format, &effect.to_le_bytes())?;
    clipboard.put(FILE_DROP, &drop_list(paths))
}

pub(super) fn has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(FILE_DROP) != 0 }
}

/// The files on the clipboard, with a token when they were cut. An error means that another app is using it.
pub(crate) fn get() -> io::Result<Option<(Vec<PathBuf>, Option<u32>)>> {
    // Windows and other apps read a new list right after it was copied. A long one keeps them busy for a while.
    let deadline = Instant::now() + Duration::from_millis(700);
    loop {
        if !has_files() {
            return Ok(None);
        }
        if let Some(found) = read() {
            return Ok(Some(found));
        }
        if Instant::now() > deadline {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn read() -> Option<(Vec<PathBuf>, Option<u32>)> {
    let before = unsafe { GetClipboardSequenceNumber() };
    let paths = arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.get().file_list())
        .ok()?;
    let _clipboard = Open::new().ok()?;
    if unsafe { GetClipboardSequenceNumber() } != before {
        return None;
    }
    Some((
        paths,
        (effect() & (DROP_MOVE | DROP_COPY) == DROP_MOVE).then_some(before),
    ))
}

fn effect() -> u32 {
    unsafe {
        let memory: *mut c_void = GetClipboardData(effect_format());
        if memory.is_null() || GlobalSize(memory) < 4 {
            return DROP_COPY;
        }
        let source = GlobalLock(memory).cast::<u32>();
        if source.is_null() {
            return DROP_COPY;
        }
        let effect = source.read_unaligned();
        GlobalUnlock(memory);
        effect
    }
}

/// Clears cut files after they moved, unless something else was copied meanwhile.
pub(super) fn finish_cut(token: u32) {
    if let Ok(_clipboard) = Open::new() {
        unsafe {
            if GetClipboardSequenceNumber() == token {
                EmptyClipboard();
            }
        }
    }
}

pub(super) fn same_folder(left: &Path, right: &Path) -> bool {
    left == right
        || matches!((left.canonicalize(), right.canonicalize()), (Ok(left), Ok(right)) if left == right)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_list_matches_the_windows_layout() {
        let bytes = drop_list(&[PathBuf::from("C:\\é"), PathBuf::from("D:\\b")]);
        assert_eq!(bytes[..4], 20u32.to_le_bytes());
        assert_eq!(bytes[16..20], 1u32.to_le_bytes());
        let units: Vec<_> = bytes[20..]
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), "C:\\é\0D:\\b\0\0");
    }
}

/// Keeps the clipboard open, as another app might.
#[cfg(test)]
pub(super) fn hold(time: Duration) {
    let _clipboard = Open::new().unwrap();
    std::thread::sleep(time);
}
