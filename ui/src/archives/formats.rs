//! Which files are archives, by name and by content.
use std::{
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use super::{
    disc::{numbered, Disc},
    unpack::Switches,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Format {
    SevenZip,
    Rar,
    Zip,
    Iso,
    Cabinet,
    /// A tar file or a single packed file, under any of the usual compressions.
    Stream,
}

/// ZIP files with a purpose of their own. A double-click belongs to their app.
const CONTAINERS: [&str; 15] =
    ["jar", "war", "ear", "apk", "xpi", "ipa", "whl", "nupkg", "vsix", "appx", "msix", "cbz", "cbr", "cb7", "cbt"];
/// Files that only look like archives inside. Nobody wants to unpack those by accident.
const DOCUMENTS: [&str; 17] = [
    "docx", "docm", "dotx", "xlsx", "xlsm", "xltx", "pptx", "pptm", "potx", "odt", "ods", "odp", "odg", "epub", "xps", "exe", "dll",
];

/// Endings of the archives whose names the main search can show. Program packages and comic books
/// are left out, because their parts mean nothing on their own.
pub(super) const SEARCHED: [&str; 17] = [
    "zip", "zipx", "7z", "rar", "iso", "cab", "tar", "tgz", "tbz", "tbz2", "txz", "tzst", "gz", "bz2", "xz", "zst", "001",
];

fn extension(path: &Path) -> String {
    path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}

pub(super) fn by_name(path: &Path) -> Option<Format> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let (rest, ext) = name.rsplit_once('.')?;
    let digits = |from: usize| ext.len() > from && ext[from..].bytes().all(|digit| digit.is_ascii_digit());
    Some(match ext {
        "7z" | "cb7" => Format::SevenZip,
        "zip" | "zipx" | "jar" | "war" | "ear" | "apk" | "xpi" | "ipa" | "whl" | "nupkg" | "vsix" | "appx" | "msix" | "cbz" => Format::Zip,
        "rar" | "cbr" => Format::Rar,
        "iso" => Format::Iso,
        "cab" => Format::Cabinet,
        "tar" | "tgz" | "tbz" | "tbz2" | "txz" | "tzst" | "cbt" | "gz" | "bz2" | "xz" | "zst" | "lzma" => Format::Stream,
        _ if ext.len() == 3 && ext.starts_with('r') && digits(1) => Format::Rar,
        _ if ext.len() >= 3 && ext.starts_with('z') && digits(1) => Format::Zip,
        _ if numbered(&name).is_some() => return by_name(Path::new(rest)),
        _ => return None,
    })
}

fn by_start(start: &[u8]) -> Option<Format> {
    let starts = |sign: &[u8]| start.starts_with(sign);
    if starts(b"PK\x03\x04") || starts(b"PK\x05\x06") || starts(b"PK\x07\x08PK") {
        Some(Format::Zip)
    } else if starts(b"7z\xBC\xAF\x27\x1C") {
        Some(Format::SevenZip)
    } else if starts(b"Rar!\x1A\x07") {
        Some(Format::Rar)
    } else if starts(b"MSCF\0\0\0\0") {
        Some(Format::Cabinet)
    } else if starts(b"\x1F\x8B\x08") || starts(b"\xFD7zXZ\0") || starts(b"\x28\xB5\x2F\xFD") || (starts(b"BZh") && start.get(4..10) == Some(b"1AY&SY"))
        || start.get(257..262) == Some(b"ustar")
    {
        Some(Format::Stream)
    } else {
        None
    }
}

/// What the file really is. Many archives carry the wrong extension.
pub(super) fn detect(parts: &[PathBuf], switches: &Switches) -> Result<Format> {
    let mut disc = Disc::open(parts, switches)?;
    sniff(&mut disc)?.or_else(|| by_name(&parts[0])).context("Velocity cannot read this kind of archive")
}

fn sniff(disc: &mut Disc) -> Result<Option<Format>> {
    const LABEL: u64 = 16 * 2048 + 1;
    let mut start = Vec::new();
    Read::by_ref(disc).take(512).read_to_end(&mut start)?;
    if let Some(format) = by_start(&start) {
        return Ok(Some(format));
    }
    let mut label = [0; 5];
    disc.seek(SeekFrom::Start(LABEL))?;
    Ok((disc.read_exact(&mut label).is_ok() && &label == b"CD001").then_some(Format::Iso))
}

/// True for archives by name, and for one with an unknown name when its content says so.
pub(crate) fn recognises(path: &Path) -> bool {
    by_name(path).is_some()
        || (!DOCUMENTS.contains(&extension(path).as_str())
            && Disc::open(&[path.to_owned()], &Switches::default()).is_ok_and(|mut disc| matches!(sniff(&mut disc), Ok(Some(_)))))
}

/// Whether a double-click opens the file in the archive window.
pub(crate) fn opens(path: &Path) -> bool {
    let ext = extension(path);
    by_name(path).is_some() && (!CONTAINERS.contains(&ext.as_str()) || !has_app(&ext))
}

fn has_app(ext: &str) -> bool {
    use windows::{
        core::{HSTRING, PCWSTR, PWSTR},
        Win32::UI::Shell::{AssocQueryStringW, ASSOCF_NOTRUNCATE, ASSOCSTR_EXECUTABLE},
    };
    let mut path = [0; 1024];
    let mut length = path.len() as u32;
    let ext = HSTRING::from(format!(".{ext}"));
    let found = unsafe { AssocQueryStringW(ASSOCF_NOTRUNCATE, ASSOCSTR_EXECUTABLE, &ext, PCWSTR::null(), PWSTR(path.as_mut_ptr()), &mut length) };
    let app = String::from_utf16_lossy(&path[..(length as usize).saturating_sub(1).min(path.len())]).to_ascii_lowercase();
    found.is_ok() && !app.is_empty() && !app.ends_with("openwith.exe")
}

/// The name of the file inside a single packed file: `notes.txt.gz` holds `notes.txt`.
pub(super) fn single_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let name = numbered(&name).map_or(name.as_str(), |(rest, _)| rest);
    let Some((stem, ext)) = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) else { return format!("{name} unpacked") };
    match ext.to_ascii_lowercase().as_str() {
        "tgz" | "tbz" | "tbz2" | "txz" | "tzst" => format!("{stem}.tar"),
        "gz" | "bz2" | "xz" | "zst" | "lzma" => stem.to_owned(),
        _ => format!("{name} unpacked"),
    }
}
