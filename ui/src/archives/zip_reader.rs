use std::{
    fs::{File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

const UNAVAILABLE: u32 = FILE_ATTRIBUTE_REPARSE_POINT
    | FILE_ATTRIBUTE_OFFLINE
    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    | FILE_ATTRIBUTE_RECALL_ON_OPEN;
pub(super) const MAX_ENTRIES: usize = 50_000;
pub(super) const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
const MAX_OUTPUT: u64 = 128 * 1024 * 1024;
const MAX_PREVIEW: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Member {
    pub index: usize,
    pub name: String,
    pub folder: bool,
    pub encrypted: bool,
    pub size: u64,
    pub crc: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp(u64, SystemTime, u64);

impl Stamp {
    fn from_metadata(metadata: &Metadata) -> io::Result<Self> {
        Ok(Self(
            metadata.len(),
            metadata.modified()?,
            metadata.creation_time(),
        ))
    }
}

#[derive(Clone)]
pub(super) struct Archive {
    pub path: PathBuf,
    pub stamp: Stamp,
    pub members: Vec<Member>,
    pub skipped: usize,
    pub duplicates: bool,
    pub system: bool,
    pub volumes: Vec<(PathBuf, Stamp)>,
}

pub(super) fn available(metadata: &Metadata) -> bool {
    metadata.file_attributes() & UNAVAILABLE == 0
}

pub(super) fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

fn open(path: &Path) -> Result<(zip::ZipArchive<File>, Stamp)> {
    let entry = path.symlink_metadata()?;
    anyhow::ensure!(
        entry.is_file() && available(&entry),
        "Archive is unavailable or is a link"
    );
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let actual = file.metadata()?;
    anyhow::ensure!(
        actual.is_file() && available(&actual),
        "Archive is unavailable or is a link"
    );
    anyhow::ensure!(
        actual.len() <= MAX_ARCHIVE,
        "Archive exceeds the 512 MiB browsing limit"
    );
    let stamp = Stamp::from_metadata(&actual)?;
    let archive = zip::ZipArchive::new(file)
        .context("Could not read ZIP directory. Check the archive and any missing volumes")?;
    anyhow::ensure!(
        archive.len() <= MAX_ENTRIES,
        "Archive exceeds the 50,000-member browsing limit"
    );
    Ok((archive, stamp))
}

pub(super) fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = path.symlink_metadata().ok()?;
    (metadata.is_file() && available(&metadata))
        .then(|| Stamp::from_metadata(&metadata).ok())
        .flatten()
}

pub(super) fn list(path: PathBuf, cancel: &AtomicBool) -> Result<Archive> {
    let limit = Instant::now() + Duration::from_secs(6);
    let (archive, stamp) = open(&path)?;
    let duplicates = archive.has_duplicate_names();
    if duplicates {
        drop(archive);
        if let Ok(streamed) = super::system_reader::list(path.clone(), cancel) {
            return Ok(streamed);
        }
        return list_without_streaming(path, cancel);
    }
    read_directory(path, archive, stamp, cancel, limit)
}

fn list_without_streaming(path: PathBuf, cancel: &AtomicBool) -> Result<Archive> {
    let limit = Instant::now() + Duration::from_secs(6);
    let (archive, stamp) = open(&path)?;
    read_directory(path, archive, stamp, cancel, limit)
}

fn read_directory(
    path: PathBuf,
    archive: zip::ZipArchive<File>,
    stamp: Stamp,
    cancel: &AtomicBool,
    limit: Instant,
) -> Result<Archive> {
    let duplicates = archive.has_duplicate_names();
    let mut members = Vec::with_capacity(archive.len());
    let mut skipped = 0;
    for index in 0..archive.len() {
        check_job(cancel, limit)?;
        let file = archive.by_index_data(index)?;
        let raw = file.name()?;
        let name = raw.replace('\\', "/");
        let name = name.strip_suffix('/').unwrap_or(&name);
        let folder = file.is_dir();
        let special = file
            .unix_mode()
            .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o040000 | 0o100000));
        if special || file.is_symlink() || !safe_name(name) {
            skipped += 1;
            continue;
        }
        members.push(Member {
            index,
            name: name.into(),
            folder,
            encrypted: file.encrypted(),
            size: file.size(),
            crc: file.crc32(),
        });
    }
    Ok(Archive {
        path,
        stamp,
        members,
        skipped,
        duplicates,
        system: false,
        volumes: Vec::new(),
    })
}

pub(super) fn safe_name(name: &str) -> bool {
    name.len() <= 4096 && name.split('/').count() <= 32 && name.split('/').all(safe_part)
}

/// One file or folder name that Windows can store as it is written.
pub(super) fn safe_part(part: &str) -> bool {
    if part.is_empty() || part.ends_with(['.', ' ']) || part.encode_utf16().count() > 255 ||
        part.chars().any(|ch| ch.is_control() || matches!(ch, ':' | '<' | '>' | '"' | '|' | '?' | '*' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
        return false;
    }
    let stem = part.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(|suffix| {
            matches!(suffix, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        })
}

pub(super) fn check_job(cancel: &AtomicBool, limit: Instant) -> Result<()> {
    anyhow::ensure!(!cancel.load(Ordering::Relaxed), "Canceled");
    anyhow::ensure!(Instant::now() < limit, "Archive operation timed out");
    Ok(())
}

fn copy_member(
    archive: &Archive,
    member: &Member,
    password: &str,
    cancel: &AtomicBool,
    limit: Instant,
    maximum: u64,
    mut output: impl Write,
) -> Result<u64> {
    check_job(cancel, limit)?;
    anyhow::ensure!(
        !member.folder && safe_name(&member.name),
        "Choose a regular archive member"
    );
    anyhow::ensure!(
        member.size <= maximum,
        "Member exceeds the {} MiB limit",
        maximum / 1024 / 1024
    );
    if archive.system {
        return super::system_reader::copy_member(
            archive, member, password, cancel, limit, maximum, output,
        );
    }
    let (mut zip, stamp) = open(&archive.path)?;
    anyhow::ensure!(
        stamp == archive.stamp,
        "Archive changed. Refresh and select the member again"
    );
    anyhow::ensure!(
        !archive.duplicates && !zip.has_duplicate_names(),
        "Archive has duplicate names. Velocity cannot identify the intended member safely"
    );
    let mut input = if member.encrypted {
        anyhow::ensure!(!password.is_empty(), "Enter the archive password");
        zip.by_index_decrypt(member.index, password.as_bytes())
            .context("Could not unlock ZIP member")?
    } else {
        zip.by_index(member.index)?
    };
    anyhow::ensure!(
        input.crc32() == member.crc && input.size() == member.size,
        "Archive member changed. Refresh and select it again"
    );
    copy_bounded(&mut input, &mut output, member.size, maximum, cancel, limit)
}

pub(super) fn copy_bounded(
    mut input: impl Read,
    mut output: impl Write,
    expected: u64,
    maximum: u64,
    cancel: &AtomicBool,
    limit: Instant,
) -> Result<u64> {
    let mut buffer = [0u8; 32 * 1024];
    let mut written = 0;
    loop {
        check_job(cancel, limit)?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        written += count as u64;
        anyhow::ensure!(
            written <= expected && written <= maximum,
            "Expanded size exceeds the declared size"
        );
        output.write_all(&buffer[..count])?;
    }
    anyhow::ensure!(written == expected, "Incomplete member data");
    check_job(cancel, limit)?;
    Ok(written)
}

pub(super) fn preview(
    archive: &Archive,
    member: &Member,
    password: &str,
    cancel: &AtomicBool,
) -> Result<crate::preview::Loaded> {
    let limit = Instant::now() + Duration::from_secs(3);
    let mut bytes = Vec::new();
    copy_member(
        archive,
        member,
        password,
        cancel,
        limit,
        MAX_PREVIEW,
        &mut bytes,
    )?;
    let preview = crate::preview::archive_member(&member.name, &bytes, cancel);
    check_job(cancel, limit)?;
    Ok(preview)
}

/// Hold each ancestor open without delete sharing until the result is published.
fn lock_destination(path: &Path) -> Result<Vec<File>> {
    anyhow::ensure!(path.is_absolute(), "Choose an absolute destination");
    let mut ancestors = path
        .ancestors()
        .filter(|part| part.has_root())
        .collect::<Vec<_>>();
    ancestors.reverse();
    ancestors
        .into_iter()
        .map(|part| {
            let dir = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(part)
                .with_context(|| format!("Could not open {}", part.display()))?;
            let metadata = dir.metadata()?;
            anyhow::ensure!(
                metadata.is_dir() && available(&metadata),
                "Destination contains a link or an unavailable folder"
            );
            Ok(dir)
        })
        .collect()
}

#[cfg(test)]
pub(super) fn extract(
    archive: &Archive,
    member: &Member,
    password: &str,
    destination: &Path,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    extract_with_receipt(archive, member, password, destination, None, cancel).map(|(path, _)| path)
}

pub(super) fn extract_with_receipt(
    archive: &Archive,
    member: &Member,
    password: &str,
    destination: &Path,
    expected: Option<crate::file_jobs::Identity>,
    cancel: &AtomicBool,
) -> Result<(PathBuf, Option<crate::file_jobs::Receipt>)> {
    let limit = Instant::now() + Duration::from_secs(30);
    check_job(cancel, limit)?;
    anyhow::ensure!(safe_name(&member.name), "Unsafe member name");
    let basename = member.name.rsplit('/').next().unwrap();
    let _locks = lock_destination(destination)?;
    if let Some(expected) = expected {
        anyhow::ensure!(
            expected.same_object(crate::file_jobs::file_identity(destination)?),
            "The workspace destination changed. Reopen the archive from the workspace"
        );
    }
    let output = destination.join(basename);
    let mut staged =
        tempfile::NamedTempFile::new_in(destination).context("Could not stage extracted file")?;
    copy_member(
        archive,
        member,
        password,
        cancel,
        limit,
        MAX_OUTPUT,
        &mut staged,
    )
    .context("No file extracted")?;
    staged.as_file().sync_all().context("No file extracted")?;
    let receipt = crate::file_jobs::Receipt::created(output.clone(), staged.as_file()).ok();
    check_job(cancel, limit).context("No file extracted")?;
    staged
        .persist_noclobber(&output)
        .map_err(|error| error.error)
        .context("No file extracted. Existing files are left in place")?;
    Ok((output, receipt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use zip::{write::SimpleFileOptions, AesMode, CompressionMethod, ZipWriter};

    pub(crate) fn create_zip(path: &Path, name: &str, content: &[u8]) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(content).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn zip_extracts_unicode_and_keeps_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("release.zip");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        zip.add_directory("empty/", SimpleFileOptions::default())
            .unwrap();
        zip.start_file(
            "docs/café-日本語.txt",
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(b"important text").unwrap();
        zip.finish().unwrap();
        let cancel = AtomicBool::new(false);
        let archive = list(path, &cancel).unwrap();
        assert!(archive
            .members
            .iter()
            .any(|member| member.folder && member.name == "empty"));
        let member = archive
            .members
            .iter()
            .find(|member| !member.folder)
            .unwrap();
        let preview = preview(&archive, member, "", &cancel).unwrap().view();
        assert_eq!(preview.text.as_str(), "important text");
        let output = extract(&archive, member, "", temp.path(), &cancel).unwrap();
        assert_eq!(output.file_name().unwrap(), "café-日本語.txt");
        assert_eq!(fs::read(&output).unwrap(), b"important text");
        assert!(extract(&archive, member, "", temp.path(), &cancel).is_err());
        assert_eq!(fs::read(output).unwrap(), b"important text");
    }

    #[test]
    fn passwords_and_cancellation_leave_no_partial_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("locked.zip");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        zip.start_file(
            "locked.txt",
            SimpleFileOptions::default().with_aes_encryption(AesMode::Aes256, "fixture-password"),
        )
        .unwrap();
        zip.write_all(b"encrypted content").unwrap();
        zip.finish().unwrap();
        let cancel = AtomicBool::new(false);
        let archive = list(path, &cancel).unwrap();
        let member = &archive.members[0];
        assert!(member.encrypted);
        for password in ["", "incorrect"] {
            assert!(extract(&archive, member, password, temp.path(), &cancel).is_err());
            assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(extract(&archive, member, "fixture-password", temp.path(), &cancel).is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(
            preview(&archive, member, "fixture-password", &cancel)
                .unwrap()
                .view()
                .text,
            "encrypted content"
        );
    }

    #[test]
    fn a_running_copy_stops_after_cancellation() {
        struct CancelAfterWrite<'a>(&'a AtomicBool, usize);
        impl Write for CancelAfterWrite<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.1 += bytes.len();
                self.0.store(true, Ordering::Relaxed);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let cancel = AtomicBool::new(false);
        let mut output = CancelAfterWrite(&cancel, 0);
        let data = vec![0; 64 * 1024];
        let size = data.len() as u64;
        let error = copy_bounded(
            data.as_slice(),
            &mut output,
            size,
            size,
            &cancel,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "Canceled");
        assert!(output.1 > 0 && output.1 < data.len());
    }

    #[test]
    fn identical_zip_names_keep_their_entry_identity() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("duplicates.zip");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        for (name, data) in [("file-a.txt", b"first" as &[u8]), ("file-b.txt", b"second")] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        let mut bytes = fs::read(&path).unwrap();
        let count = bytes.len() - b"file-b.txt".len() + 1;
        for i in 0..count {
            if bytes[i..].starts_with(b"file-b.txt") {
                bytes[i..i + b"file-b.txt".len()].copy_from_slice(b"file-a.txt");
            }
        }
        fs::write(&path, bytes).unwrap();
        let cancel = AtomicBool::new(false);
        let archive = list(path, &cancel).unwrap();
        if archive.duplicates {
            assert!(preview(&archive, &archive.members[0], "", &cancel).is_err());
            return;
        }
        assert_eq!(archive.members.len(), 2);
        assert_eq!(archive.members[0].name, archive.members[1].name);
        for (member, expected) in archive.members.iter().zip(["first", "second"]) {
            assert_eq!(
                preview(&archive, member, "", &cancel).unwrap().view().text,
                expected
            );
        }
    }

    #[test]
    fn rejects_unsafe_names_and_a_destination_junction() {
        for name in [
            "../outside",
            "a/../../outside",
            "a/CON.txt",
            "LPT².csv",
            "file.txt:secret",
            "/absolute",
            "a/dir. /x",
            "a//b",
            "a/..",
        ] {
            assert!(!safe_name(name), "accepted {name}");
        }
        assert!(safe_name("docs/日本語.txt"));
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("actual");
        let junction = temp.path().join("alias");
        fs::create_dir(&target).unwrap();
        let status = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        let path = temp.path().join("release.zip");
        create_zip(&path, "test.txt", b"document");
        let cancel = AtomicBool::new(false);
        let archive = list(path, &cancel).unwrap();
        assert!(extract(&archive, &archive.members[0], "", &junction, &cancel).is_err());
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        fs::remove_dir(&junction).unwrap();
    }

    #[test]
    fn refreshes_archive_member_index_on_replacement_and_delete() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("release.zip");
        create_zip(&path, "docs/setup.md", b"initial");
        let cancel = AtomicBool::new(false);
        let mut index = super::super::member_index::Index::default();
        let (hits, report) = index.search(temp.path(), "setup", &cancel).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].member.name, "docs/setup.md");
        println!("{report}");
        fs::remove_file(&path).unwrap();
        create_zip(
            &path,
            "docs/installation-notes.md",
            b"replacement, with a different length",
        );
        assert!(index
            .search(temp.path(), "setup", &cancel)
            .unwrap()
            .0
            .is_empty());
        assert_eq!(
            index
                .search(temp.path(), "installation", &cancel)
                .unwrap()
                .0
                .len(),
            1
        );
        assert!(preview(&hits[0].archive, &hits[0].member, "", &cancel).is_err());
        fs::remove_file(path).unwrap();
        assert!(index
            .search(temp.path(), "installation", &cancel)
            .unwrap()
            .0
            .is_empty());
    }
}
