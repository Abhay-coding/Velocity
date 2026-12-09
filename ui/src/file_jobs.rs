use std::{
    ffi::{c_void, OsStr},
    fs::{self, File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{ensure, Context, Result};
use windows_sys::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{
        CopyFileExW, FileRenameInfo, GetFileInformationByHandle, MoveFileExW,
        SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, COPY_FILE_FAIL_IF_EXISTS, DELETE,
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ,
        FILE_SHARE_WRITE, PROGRESS_CANCEL, PROGRESS_CONTINUE,
    },
};

const UNAVAILABLE: u32 = FILE_ATTRIBUTE_OFFLINE
    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    | FILE_ATTRIBUTE_RECALL_ON_OPEN
    | FILE_ATTRIBUTE_REPARSE_POINT;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Identity {
    volume: u32,
    index: u64,
    created: u64,
    modified: u64,
    size: u64,
}

impl Identity {
    fn read(file: &File) -> io::Result<Self> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let join = |hi: u32, lo: u32| (u64::from(hi) << 32) | u64::from(lo);
        let index = join(info.nFileIndexHigh, info.nFileIndexLow);
        if index == 0 {
            return Err(io::Error::other(
                "Windows did not return a stable file identity",
            ));
        }
        Ok(Self {
            volume: info.dwVolumeSerialNumber,
            index,
            created: join(
                info.ftCreationTime.dwHighDateTime,
                info.ftCreationTime.dwLowDateTime,
            ),
            modified: join(
                info.ftLastWriteTime.dwHighDateTime,
                info.ftLastWriteTime.dwLowDateTime,
            ),
            size: join(info.nFileSizeHigh, info.nFileSizeLow),
        })
    }

    fn same_object(self, other: Self) -> bool {
        (self.volume, self.index, self.created) == (other.volume, other.index, other.created)
    }
}

fn open_entry(path: &Path, sharing: u32, rename: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    if rename {
        options.access_mode(DELETE | FILE_READ_ATTRIBUTES);
    } else {
        options.read(true);
    }
    let file = options
        .share_mode(sharing)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .with_context(|| format!("Could not open {}", path.display()))?;
    ensure!(
        file.metadata()?.file_attributes() & UNAVAILABLE == 0,
        "Links and offline items are skipped ({})",
        path.display()
    );
    Ok(file)
}

pub(crate) fn file_identity(path: &Path) -> Result<Identity> {
    Ok(Identity::read(&open_entry(path, FILE_SHARE_READ, false)?)?)
}

pub(crate) fn source_file(path: &Path) -> Result<File> {
    let file = open_entry(path, FILE_SHARE_READ, false)?;
    ensure!(file.metadata()?.is_file(), "Choose a regular file");
    Ok(file)
}

pub(crate) fn pin_folders(folder: &Path) -> Result<Vec<File>> {
    ensure!(folder.is_absolute(), "Choose an absolute folder path");
    let mut chain: Vec<_> = folder.ancestors().filter(|path| path.has_root()).collect();
    chain.reverse();
    chain
        .into_iter()
        .map(|path| {
            let file = open_entry(path, FILE_SHARE_READ | FILE_SHARE_WRITE, false)?;
            ensure!(
                file.metadata()?.is_dir(),
                "{} is not a folder",
                path.display()
            );
            Ok(file)
        })
        .collect()
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

pub(crate) fn publish(source: &Path, target: &Path) -> io::Result<()> {
    if unsafe { MoveFileExW(wide(source).as_ptr(), wide(target).as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn rename_handle(file: &File, target: &Path) -> io::Result<()> {
    let name = wide(target);
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = (offset + name.len() * 2).max(std::mem::size_of::<FILE_RENAME_INFO>());
    let mut buffer = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
    // Storage is aligned for FILE_RENAME_INFO and includes the complete trailing UTF-16 name.
    unsafe {
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        (*info).FileNameLength = ((name.len() - 1) * 2) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast(),
            name.len(),
        );
        if SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            size as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "Canceled");
    Ok(())
}

unsafe extern "system" fn copy_progress(
    _: i64,
    _: i64,
    _: i64,
    _: i64,
    _: u32,
    _: u32,
    _: HANDLE,
    _: HANDLE,
    data: *const c_void,
) -> u32 {
    let cancel = unsafe { &*data.cast::<AtomicBool>() };
    if cancel.load(Ordering::Relaxed) {
        PROGRESS_CANCEL
    } else {
        PROGRESS_CONTINUE
    }
}

fn copy_entry(source: &Path, target: &Path, cancel: &AtomicBool, depth: usize) -> Result<()> {
    check(cancel)?;
    ensure!(depth < 128, "The folder tree exceeds 128 levels");
    let file = open_entry(source, FILE_SHARE_READ, false)?;
    if file.metadata()?.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_entry(
                &entry.path(),
                &target.join(entry.file_name()),
                cancel,
                depth + 1,
            )?;
        }
    } else {
        let success = unsafe {
            CopyFileExW(
                wide(source).as_ptr(),
                wide(target).as_ptr(),
                Some(copy_progress),
                (cancel as *const AtomicBool).cast(),
                null_mut(),
                COPY_FILE_FAIL_IF_EXISTS,
            )
        };
        if success == 0 {
            let error = io::Error::last_os_error();
            check(cancel)?;
            return Err(error.into());
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transfer {
    Copy,
    Move,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Conflict {
    Skip,
    KeepBoth,
}

pub(crate) struct Receipt {
    source: PathBuf,
    destination: PathBuf,
    transfer: Transfer,
    fingerprint: Identity,
    saved: Option<tempfile::TempDir>,
    undone: bool,
}

pub(crate) fn transfer_one(
    source: &Path,
    folder: &Path,
    transfer: Transfer,
    conflict: Conflict,
    cancel: &AtomicBool,
) -> Result<Option<(PathBuf, Option<Receipt>)>> {
    check(cancel)?;
    let name = source
        .file_name()
        .context("A whole drive cannot be transferred")?;
    let source_parent = source.parent().context("Source has no parent folder")?;
    let _source_chain = pin_folders(source_parent)?;
    let destination_chain = pin_folders(folder)?;
    let source_handle = open_entry(source, FILE_SHARE_READ, transfer == Transfer::Move)?;
    let fingerprint = Identity::read(&source_handle)?;
    let directory = source_handle.metadata()?.is_dir();
    if directory {
        for ancestor in destination_chain.iter() {
            ensure!(
                !fingerprint.same_object(Identity::read(ancestor)?),
                "A folder cannot be copied into itself"
            );
        }
    }
    let Some(destination) = find_destination(folder, name, conflict)? else {
        return Ok(None);
    };
    let fingerprint = match transfer {
        Transfer::Copy => {
            let staging = tempfile::Builder::new()
                .prefix(".velocity-copy-")
                .tempdir_in(folder)?;
            let item = staging.path().join("item");
            copy_entry(source, &item, cancel, 0)?;
            check(cancel)?;
            let output_identity = file_identity(&item)?;
            publish(&item, &destination)?;
            output_identity
        }
        Transfer::Move => {
            let target_volume =
                Identity::read(destination_chain.last().context("Missing destination")?)?.volume;
            ensure!(
                fingerprint.volume == target_volume,
                "Use Copy for transfers between volumes"
            );
            check(cancel)?;
            rename_handle(&source_handle, &destination)?;
            fingerprint
        }
    };
    // Moving or reverting an entire directory needs a receipt for every descendant.
    let receipt = (!directory).then(|| Receipt {
        source: source.to_owned(),
        destination: destination.clone(),
        transfer,
        fingerprint,
        saved: None,
        undone: false,
    });
    Ok(Some((destination, receipt)))
}

fn find_destination(
    folder: &Path,
    name: &OsStr,
    conflict: Conflict,
) -> io::Result<Option<PathBuf>> {
    let target = folder.join(name);
    let present = |path: &Path| match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    };
    if !present(&target)? {
        return Ok(Some(target));
    }
    if conflict == Conflict::Skip {
        return Ok(None);
    }
    let stem = Path::new(name).file_stem().unwrap_or(name);
    let ext = Path::new(name).extension();
    for number in 2..=1000 {
        let mut basename = stem.to_os_string();
        basename.push(format!(" ({number})"));
        if let Some(ext) = ext {
            basename.push(".");
            basename.push(ext);
        }
        let candidate = folder.join(basename);
        if !present(&candidate)? {
            return Ok(Some(candidate));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Could not find an unused copy name",
    ))
}

pub(crate) fn available_output(folder: &Path, name: &OsStr) -> io::Result<PathBuf> {
    find_destination(folder, name, Conflict::KeepBoth)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "No unused destination"))
}

impl Receipt {
    pub(crate) fn toggle(&mut self) -> Result<()> {
        let parked;
        let (from, to) = match (self.transfer, self.undone) {
            (Transfer::Move, false) => (&self.destination, &self.source),
            (Transfer::Move, true) => (&self.source, &self.destination),
            (Transfer::Copy, undone) => {
                if self.saved.is_none() {
                    self.saved = Some(
                        tempfile::Builder::new()
                            .prefix(".velocity-undo-")
                            .tempdir_in(
                                self.destination
                                    .parent()
                                    .context("Destination has no parent")?,
                            )?,
                    );
                }
                parked = self.saved.as_ref().unwrap().path().join("item");
                if undone {
                    (&parked, &self.destination)
                } else {
                    (&self.destination, &parked)
                }
            }
        };
        let _source = pin_folders(from.parent().context("Missing source folder")?)?;
        let _target = pin_folders(to.parent().context("Missing destination folder")?)?;
        let file = open_entry(from, FILE_SHARE_READ, true)?;
        ensure!(
            Identity::read(&file)? == self.fingerprint,
            "The file changed after the transfer"
        );
        rename_handle(&file, to)?;
        self.undone = !self.undone;
        Ok(())
    }
}

pub(crate) fn inspect(path: &Path, kind: i32, cancel: &AtomicBool) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::{
        io::Read,
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FileStandardInfo, GetFileInformationByHandleEx, FILE_STANDARD_INFO,
    };

    let containing = path.parent().context("Item has no containing folder")?;
    let _parents = pin_folders(containing)?;
    match kind {
        0 => {
            let file = open_entry(path, FILE_SHARE_READ, false)?;
            let metadata = file.metadata()?;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|time| crate::format_timestamp(time.as_secs()))
                .unwrap_or_default();
            let mut info = FILE_STANDARD_INFO::default();
            let has_size = unsafe {
                GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileStandardInfo,
                    (&mut info as *mut FILE_STANDARD_INFO).cast(),
                    std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
                )
            } != 0;
            let size = if metadata.is_dir() {
                "Folder".into()
            } else if has_size {
                format!(
                    "{} · {} allocated · {} links",
                    crate::format_bytes(metadata.len()),
                    crate::format_bytes(info.AllocationSize.max(0) as u64),
                    info.NumberOfLinks
                )
            } else {
                crate::format_bytes(metadata.len())
            };
            Ok(format!("{name} · {size} · Modified {modified}"))
        }
        1 => {
            let mut input = source_file(path)?;
            let mut digest = Sha256::new();
            let mut buffer = [0; 64 * 1024];
            loop {
                check(cancel)?;
                let count = input.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                digest.update(&buffer[..count]);
            }
            let checksum: String = digest
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            arboard::Clipboard::new()?.set_text(checksum.clone())?;
            Ok(format!("SHA-256 copied · {checksum}"))
        }
        2 => {
            check(cancel)?;
            let git = std::env::var_os("PATH")
                .into_iter()
                .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
                .map(|dir| dir.join("git.exe"))
                .find(|path| path.is_absolute() && path.is_file())
                .context("Git is unavailable")?;
            let name = path.file_name().context("Item has no name")?;
            let output = Command::new(git)
                .current_dir(containing)
                .env("GIT_OPTIONAL_LOCKS", "0")
                .args([
                    "--no-pager",
                    "--literal-pathspecs",
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--",
                ])
                .arg(name)
                .stdin(Stdio::null())
                .creation_flags(0x08000000)
                .output()?;
            ensure!(
                output.status.success(),
                "Could not read Git status for this path"
            );
            let report = String::from_utf8_lossy(&output.stdout)
                .split('\0')
                .filter(|line| !line.is_empty())
                .take(12)
                .collect::<Vec<_>>()
                .join(" · ");
            Ok(if report.is_empty() {
                "No Git changes reported for this path".into()
            } else {
                report
            })
        }
        _ => anyhow::bail!("Unknown file tool"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_move_undo_and_redo_preserve_bytes_and_refuse_edited_targets() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("résumé.txt");
        let target = root.path().join("destination");
        fs::create_dir(&target).unwrap();
        fs::write(&source, b"expected bytes").unwrap();
        let cancel = AtomicBool::new(false);
        let (copied, receipt) =
            transfer_one(&source, &target, Transfer::Copy, Conflict::Skip, &cancel)
                .unwrap()
                .unwrap();
        let mut receipt = receipt.unwrap();
        assert_eq!(fs::read(&copied).unwrap(), b"expected bytes");
        assert!(
            transfer_one(&source, &target, Transfer::Copy, Conflict::Skip, &cancel)
                .unwrap()
                .is_none()
        );
        receipt.toggle().unwrap();
        assert!(!copied.exists() && source.exists());
        receipt.toggle().unwrap();
        fs::write(&copied, b"edited outside Velocity").unwrap();
        assert!(receipt.toggle().is_err());
        assert_eq!(fs::read(&copied).unwrap(), b"edited outside Velocity");
        let (moved, receipt) = transfer_one(
            &source,
            &target,
            Transfer::Move,
            Conflict::KeepBoth,
            &cancel,
        )
        .unwrap()
        .unwrap();
        let mut receipt = receipt.unwrap();
        assert!(!source.exists());
        assert_eq!(moved.file_name().unwrap(), "résumé (2).txt");
        receipt.toggle().unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"expected bytes");
        receipt.toggle().unwrap();
        assert_eq!(fs::read(&moved).unwrap(), b"expected bytes");
    }

    #[test]
    fn rejects_own_subtree_and_does_not_publish_canceled_copy() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("source");
        let destination = folder.join("child");
        fs::create_dir_all(&destination).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(transfer_one(
            &folder,
            &destination,
            Transfer::Copy,
            Conflict::Skip,
            &cancel
        )
        .is_err());
        cancel.store(true, Ordering::Relaxed);
        assert!(transfer_one(
            &folder,
            root.path(),
            Transfer::Copy,
            Conflict::KeepBoth,
            &cancel
        )
        .is_err());
        assert!(!root.path().join("source (2)").exists());
    }
}
