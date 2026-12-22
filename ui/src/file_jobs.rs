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
    pub(crate) fn read(file: &File) -> io::Result<Self> {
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

    pub(crate) fn same_object(self, other: Self) -> bool {
        (self.volume, self.index, self.created) == (other.volume, other.index, other.created)
    }

    pub(crate) fn object_key(self) -> (u32, u64, u64) {
        (self.volume, self.index, self.created)
    }

    pub(crate) fn size(self) -> u64 {
        self.size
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

#[derive(Clone, Copy)]
pub(crate) struct TransferControl<'a> {
    pub cancel: &'a AtomicBool,
    pub pause: Option<&'a AtomicBool>,
    pub verify: bool,
    pub expected: Option<Identity>,
}

impl TransferControl<'_> {
    fn ready(&self) -> bool {
        while self
            .pause
            .is_some_and(|pause| pause.load(Ordering::Acquire))
            && !self.cancel.load(Ordering::Acquire)
        {
            std::thread::sleep(std::time::Duration::from_millis(35));
        }
        !self.cancel.load(Ordering::Acquire)
    }

    fn check(&self) -> Result<()> {
        ensure!(self.ready(), "Canceled");
        Ok(())
    }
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
    let control = unsafe { &*data.cast::<TransferControl<'_>>() };
    if control.ready() {
        PROGRESS_CONTINUE
    } else {
        PROGRESS_CANCEL
    }
}

fn copy_entry(
    source: &Path,
    target: &Path,
    control: &TransferControl<'_>,
    depth: usize,
) -> Result<()> {
    control.check()?;
    ensure!(depth < 128, "The folder tree exceeds 128 levels");
    let mut file = open_entry(source, FILE_SHARE_READ, false)?;
    if file.metadata()?.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_entry(
                &entry.path(),
                &target.join(entry.file_name()),
                control,
                depth + 1,
            )?;
        }
    } else {
        let success = unsafe {
            CopyFileExW(
                wide(source).as_ptr(),
                wide(target).as_ptr(),
                Some(copy_progress),
                (control as *const TransferControl<'_>).cast(),
                null_mut(),
                COPY_FILE_FAIL_IF_EXISTS,
            )
        };
        if success == 0 {
            let error = io::Error::last_os_error();
            control.check()?;
            return Err(error.into());
        }
        if control.verify {
            use std::io::Read;
            let mut copied = File::open(target)?;
            let mut remaining = file.metadata()?.len();
            ensure!(
                copied.metadata()?.len() == remaining,
                "Destination length differs from source"
            );
            let (mut original_bytes, mut copied_bytes) = ([0; 64 * 1024], [0; 64 * 1024]);
            while remaining > 0 {
                control.check()?;
                let length = remaining.min(original_bytes.len() as u64) as usize;
                file.read_exact(&mut original_bytes[..length])?;
                copied.read_exact(&mut copied_bytes[..length])?;
                ensure!(
                    original_bytes[..length] == copied_bytes[..length],
                    "Destination data differs from source"
                );
                remaining -= length as u64;
            }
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
    new_folder: bool,
}

#[cfg(test)]
pub(crate) fn transfer_one(
    source: &Path,
    folder: &Path,
    transfer: Transfer,
    conflict: Conflict,
    cancel: &AtomicBool,
) -> Result<Option<(PathBuf, Option<Receipt>)>> {
    transfer_with_options(
        source,
        folder,
        transfer,
        conflict,
        &TransferControl {
            cancel,
            pause: None,
            verify: false,
            expected: None,
        },
    )
}

pub(crate) fn transfer_with_options(
    source: &Path,
    folder: &Path,
    transfer: Transfer,
    conflict: Conflict,
    control: &TransferControl<'_>,
) -> Result<Option<(PathBuf, Option<Receipt>)>> {
    control.check()?;
    let name = source
        .file_name()
        .context("A whole drive cannot be transferred")?;
    let source_parent = source.parent().context("Source has no parent folder")?;
    let _source_chain = pin_folders(source_parent)?;
    let destination_chain = pin_folders(folder)?;
    let source_handle = open_entry(source, FILE_SHARE_READ, transfer == Transfer::Move)?;
    let fingerprint = Identity::read(&source_handle)?;
    ensure!(
        control
            .expected
            .is_none_or(|expected| expected == fingerprint),
        "File changed after the review"
    );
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
            copy_entry(source, &item, control, 0)?;
            control.check()?;
            let output_identity = file_identity(&item)?;
            publish(&item, &destination)?;
            output_identity
        }
        Transfer::Move => {
            let target_volume =
                Identity::read(destination_chain.last().context("Missing destination")?)?.volume;
            if fingerprint.volume != target_volume {
                ensure!(
                    !directory,
                    "Cross-volume folder moves are unavailable. Copy the folder first."
                );
                drop(source_handle);
                let verify = TransferControl {
                    verify: true,
                    ..*control
                };
                let staged = tempfile::Builder::new()
                    .prefix(".velocity-copy-")
                    .tempdir_in(folder)?;
                let item = staged.path().join("item");
                copy_entry(source, &item, &verify, 0)?;
                control.check()?;
                ensure!(
                    file_identity(source)? == fingerprint,
                    "Source changed before cross-volume move"
                );
                publish(&item, &destination)?;
                recycle_verified(source, Some(fingerprint), control.cancel).with_context(|| {
                    format!(
                        "Verified copy saved to {}. Check the source before retrying",
                        destination.display()
                    )
                })?;
                return Ok(Some((destination, None)));
            }
            control.check()?;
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
        new_folder: false,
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
    pub(crate) fn created(path: PathBuf, file: &File) -> Result<Self> {
        Ok(Self {
            fingerprint: Identity::read(file)?,
            source: path.clone(),
            destination: path,
            transfer: Transfer::Copy,
            saved: None,
            undone: false,
            new_folder: false,
        })
    }

    pub(crate) fn toggle(&mut self) -> Result<()> {
        if self.new_folder {
            return self.toggle_folder();
        }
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
        let current = Identity::read(&file)?;
        // A folder keeps its identity when files inside it change.
        ensure!(
            current == self.fingerprint
                || (file.metadata()?.is_dir() && current.same_object(self.fingerprint)),
            "The file changed after the transfer"
        );
        rename_handle(&file, to)?;
        self.undone = !self.undone;
        Ok(())
    }

    fn toggle_folder(&mut self) -> Result<()> {
        let folder = &self.destination;
        let _parents = pin_folders(folder.parent().context("Folder has no parent")?)?;
        if self.undone {
            std::fs::create_dir(folder)?;
            self.fingerprint = file_identity(folder)?;
        } else {
            ensure!(
                file_identity(folder)?.same_object(self.fingerprint),
                "The folder was replaced after it was created"
            );
            // Windows refuses to remove a folder that has gained contents.
            std::fs::remove_dir(folder).context("The new folder is no longer empty")?;
        }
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
    fn locked_destination_stays_unchanged_on_skip_and_keep_both() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        let source = root.path().join("report.txt");
        let existing = destination.join("report.txt");
        fs::write(&source, b"source contents").unwrap();
        fs::write(&existing, b"original destination").unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&existing)
            .unwrap();
        let cancel = AtomicBool::new(false);
        assert!(transfer_one(
            &source,
            &destination,
            Transfer::Copy,
            Conflict::Skip,
            &cancel
        )
        .unwrap()
        .is_none());
        let (copied, _) = transfer_one(
            &source,
            &destination,
            Transfer::Copy,
            Conflict::KeepBoth,
            &cancel,
        )
        .unwrap()
        .unwrap();
        assert_eq!(copied, destination.join("report (2).txt"));
        assert_eq!(fs::read(&copied).unwrap(), b"source contents");
        drop(locked);
        assert_eq!(fs::read(&existing).unwrap(), b"original destination");
        assert_eq!(fs::read(&source).unwrap(), b"source contents");
    }

    #[test]
    #[ignore = "requires two writable Windows fixed volumes and the Recycle Bin"]
    fn cross_volume_move_verifies_before_recycling() {
        let source_dir = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir_in(
            std::env::var_os("VELOCITY_SECOND_VOLUME_FIXTURE")
                .expect("Set a writable test directory on a second fixed volume"),
        )
        .unwrap();
        let source = source_dir.path().join(format!(
            "velocity-cross-volume-{}.txt",
            source_dir.path().file_name().unwrap().to_string_lossy()
        ));
        let expected = b"verified cross-volume data".repeat(65_536);
        fs::write(&source, &expected).unwrap();
        let _destination_handle = pin_folders(destination.path()).unwrap();
        assert_ne!(
            file_identity(&source).unwrap().volume,
            Identity::read(_destination_handle.last().unwrap())
                .unwrap()
                .volume
        );
        let cancel = AtomicBool::new(false);
        let (moved, receipt) = transfer_one(
            &source,
            destination.path(),
            Transfer::Move,
            Conflict::Skip,
            &cancel,
        )
        .unwrap()
        .unwrap();
        assert!(receipt.is_none());
        assert!(!source.exists());
        assert_eq!(fs::read(moved).unwrap(), expected);
        println!(
            "Verified {} bytes and recycled {}",
            expected.len(),
            source.display()
        );
    }

    #[test]
    fn new_folders_can_be_renamed_and_undone_without_losing_contents() {
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let (folder, mut created) = new_folder(root.path()).unwrap();
        assert!(folder.ends_with("New folder"));
        let (second, _) = new_folder(root.path()).unwrap();
        assert!(second.ends_with("New folder (2)"));

        let (named, renamed) = rename_one(&folder, "Photos", &cancel).unwrap();
        fs::write(named.join("keep.txt"), b"keep").unwrap();
        renamed.unwrap().toggle().unwrap();
        assert_eq!(fs::read(folder.join("keep.txt")).unwrap(), b"keep");
        assert!(created.toggle().is_err());
        assert_eq!(fs::read(folder.join("keep.txt")).unwrap(), b"keep");

        fs::remove_file(folder.join("keep.txt")).unwrap();
        created.toggle().unwrap();
        assert!(!folder.exists());
        created.toggle().unwrap();
        assert!(folder.is_dir());
    }

    #[test]
    #[ignore = "leaves one tiny folder in the Windows Recycle Bin"]
    fn folders_go_to_the_recycle_bin() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("velocity-recycle-check");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inside.txt"), b"inside").unwrap();
        recycle(&folder, &AtomicBool::new(false)).unwrap();
        assert!(!folder.exists());
    }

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

pub(crate) fn rename_one(
    path: &Path,
    name: &str,
    cancel: &AtomicBool,
) -> Result<(PathBuf, Option<Receipt>)> {
    rename_verified(path, name, None, cancel)
}

fn rename_verified(
    path: &Path,
    name: &str,
    expected: Option<Identity>,
    cancel: &AtomicBool,
) -> Result<(PathBuf, Option<Receipt>)> {
    check(cancel)?;
    ensure!(
        crate::archives::valid_filename(name),
        "Enter a valid Windows filename"
    );
    let folder = path.parent().context("Item has no containing folder")?;
    let _parents = pin_folders(folder)?;
    let target = folder.join(name);
    ensure!(
        target.as_os_str() != path.as_os_str(),
        "The name is already in use by this item"
    );
    let file = open_entry(path, FILE_SHARE_READ, true)?;
    let fingerprint = Identity::read(&file)?;
    ensure!(
        expected.is_none_or(|expected| expected == fingerprint),
        "File changed after the review"
    );
    rename_handle(&file, &target)?;
    let receipt = Some(Receipt {
        source: path.to_owned(),
        destination: target.clone(),
        transfer: Transfer::Move,
        fingerprint,
        saved: None,
        undone: false,
        new_folder: false,
    });
    Ok((target, receipt))
}

pub(crate) struct RenamePlan {
    files: Vec<(PathBuf, String, Identity)>,
}

impl RenamePlan {
    pub(crate) fn prepare(paths: Vec<PathBuf>, template: &str) -> Result<Self> {
        ensure!(
            (2..=100).contains(&paths.len()),
            "Mark between 2 and 100 files for a batch rename"
        );
        let mut files = Vec::new();
        let mut destinations = std::collections::HashSet::new();
        for (number, path) in paths.into_iter().enumerate() {
            let parent = path.parent().context("Source has no parent folder")?;
            let _parents = pin_folders(parent)?;
            let original = path
                .file_name()
                .and_then(OsStr::to_str)
                .context("Filename is unavailable")?;
            let name = path.file_stem().and_then(OsStr::to_str).unwrap_or(original);
            let extension = path
                .extension()
                .and_then(OsStr::to_str)
                .map(|ext| format!(".{ext}"))
                .unwrap_or_default();
            let target_name = template
                .replace("{n}", &(number + 1).to_string())
                .replace("{ext}", &extension)
                .replace("{name}", name);
            ensure!(
                crate::archives::valid_filename(&target_name),
                "Invalid proposed name for {original}"
            );
            let source = source_file(&path)?;
            let identity = Identity::read(&source)?;
            let target = parent.join(&target_name);
            ensure!(
                destinations.insert(target.to_string_lossy().to_lowercase()),
                "{} is proposed more than once",
                target.display()
            );
            match target.symlink_metadata() {
                Ok(_) => ensure!(
                    target_name.eq_ignore_ascii_case(original)
                        && file_identity(&target)?.same_object(identity),
                    "A file already occupies {}",
                    target.display()
                ),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            if target_name != original {
                files.push((path, target_name, identity));
            }
        }
        ensure!(
            !files.is_empty(),
            "The template did not change any filenames"
        );
        Ok(Self { files })
    }

    pub(crate) fn rows(&self) -> Vec<String> {
        self.files
            .iter()
            .map(|(path, replacement, _)| {
                format!(
                    "{} → {}",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    replacement
                )
            })
            .collect()
    }

    pub(crate) fn run(self, cancel: &AtomicBool) -> (Vec<Receipt>, String) {
        let mut receipts = Vec::new();
        let mut failures = Vec::new();
        let total = self.files.len();
        for (path, name, identity) in self.files {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            match rename_verified(&path, &name, Some(identity), cancel) {
                Ok((_, receipt)) => receipts.extend(receipt),
                Err(error) => failures.push(format!("{} · {error:#}", path.display())),
            }
        }
        let mut status = format!(
            "{} renamed · {} failed · {} not started",
            receipts.len(),
            failures.len(),
            total - receipts.len() - failures.len()
        );
        if !failures.is_empty() {
            status.push_str(&format!(" · {}", failures.join(" / ")));
        }
        (receipts, status)
    }
}

pub(crate) fn recycle(path: &Path, cancel: &AtomicBool) -> Result<()> {
    recycle_verified(path, None, cancel)
}

fn recycle_verified(path: &Path, expected: Option<Identity>, cancel: &AtomicBool) -> Result<()> {
    use windows::{
        core::PCWSTR,
        Win32::{
            System::Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_APARTMENTTHREADED,
            },
            UI::Shell::{
                FileOperation, IFileOperation, IFileOperationProgressSink, IShellItem,
                SHCreateItemFromParsingName, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE,
                FOF_ALLOWUNDO, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
            },
        },
    };
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_SHARE_DELETE};

    let folder = path.parent().context("Item has no containing folder")?;
    let _parents = pin_folders(folder)?;
    let root = folder
        .ancestors()
        .filter(|candidate| candidate.has_root())
        .last()
        .context("Drive root unavailable")?;
    ensure!(
        unsafe { GetDriveTypeW(wide(root).as_ptr()) } == 3,
        "Recycle Bin is available for local fixed drives"
    );
    let item = open_entry(path, FILE_SHARE_READ | FILE_SHARE_DELETE, false)?;
    ensure!(
        expected
            .is_none_or(|expected| Identity::read(&item).is_ok_and(|current| current == expected)),
        "The file changed before it could be recycled"
    );
    check(cancel)?;
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }
        let _apartment = Apartment;
        let name = wide(path);
        let source: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
        let operation: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        operation.SetOperationFlags(
            FOFX_RECYCLEONDELETE
                | FOF_ALLOWUNDO
                | FOF_NOERRORUI
                | FOF_SILENT
                | FOF_WANTNUKEWARNING
                | FOFX_EARLYFAILURE,
        )?;
        operation.DeleteItem(&source, None::<&IFileOperationProgressSink>)?;
        check(cancel)?;
        operation.PerformOperations()?;
        ensure!(
            !operation.GetAnyOperationsAborted()?.as_bool(),
            "Windows could not move the file to the Recycle Bin"
        );
    }
    Ok(())
}

pub(crate) fn new_folder(parent: &Path) -> Result<(PathBuf, Receipt)> {
    let _parents = pin_folders(parent)?;
    let target = available_output(parent, OsStr::new("New folder"))?;
    std::fs::create_dir(&target)?;
    let receipt = Receipt {
        source: target.clone(),
        destination: target.clone(),
        transfer: Transfer::Copy,
        fingerprint: file_identity(&target)?,
        saved: None,
        undone: false,
        new_folder: true,
    };
    Ok((target, receipt))
}

pub(crate) fn paste_text(folder: &Path, cancel: &AtomicBool) -> Result<(PathBuf, Receipt)> {
    use std::io::Write;

    let _parents = pin_folders(folder)?;
    let text = arboard::Clipboard::new()?.get_text()?;
    ensure!(
        text.len() <= 8 * 1024 * 1024,
        "Clipboard text exceeds 8 MiB"
    );
    let mut staged = tempfile::NamedTempFile::new_in(folder)?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    check(cancel)?;
    let target = available_output(folder, OsStr::new("Clipboard.txt"))?;
    let fingerprint = Identity::read(staged.as_file())?;
    staged
        .persist_noclobber(&target)
        .map_err(|error| error.error)?;
    let receipt = Receipt {
        source: target.clone(),
        destination: target.clone(),
        transfer: Transfer::Copy,
        fingerprint,
        saved: None,
        undone: false,
        new_folder: false,
    };
    Ok((target, receipt))
}

pub(crate) fn allocation(path: &Path) -> Result<((u32, u64), bool, u64)> {
    use windows_sys::Win32::Storage::FileSystem::{
        FileStandardInfo, GetFileInformationByHandleEx, FILE_STANDARD_INFO,
    };
    let file = open_entry(path, FILE_SHARE_READ | FILE_SHARE_WRITE, false)?;
    let id = Identity::read(&file)?;
    if file.metadata()?.is_dir() {
        return Ok(((id.volume, id.index), true, 0));
    }
    let mut info = FILE_STANDARD_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&mut info as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok((
        (id.volume, id.index),
        false,
        info.AllocationSize.max(0) as u64,
    ))
}

pub(crate) fn open_for_replacement(path: &Path) -> Result<(File, Identity)> {
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
    let file = open_entry(path, FILE_SHARE_READ | FILE_SHARE_DELETE, false)?;
    ensure!(file.metadata()?.is_file(), "Choose a regular file");
    let identity = Identity::read(&file)?;
    Ok((file, identity))
}

pub(crate) fn replace_with_backup(
    target: &Path,
    stage: &Path,
    backup: &Path,
    expected: Identity,
) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{ReplaceFileW, REPLACE_FILE_FLAGS};
    ensure!(
        file_identity(target)? == expected,
        "The archive changed during the edit"
    );
    ensure!(
        !backup.symlink_metadata().is_ok(),
        "The proposed backup name is already in use"
    );
    if unsafe {
        ReplaceFileW(
            wide(target).as_ptr(),
            wide(stage).as_ptr(),
            wide(backup).as_ptr(),
            0 as REPLACE_FILE_FLAGS,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context(format!(
            "Could not replace the archive. Check the original path and {}",
            backup.display()
        ));
    }
    Ok(())
}

pub(crate) struct OrganizePlan {
    destination: PathBuf,
    files: Vec<(PathBuf, Identity)>,
}

impl OrganizePlan {
    pub(crate) fn prepare(
        paths: Vec<PathBuf>,
        destination: PathBuf,
        kind: i32,
        value: &str,
    ) -> Result<Self> {
        let text = value.trim().to_lowercase();
        ensure!(!text.is_empty(), "Enter a value for the organizer rule");
        let threshold = match kind {
            3 => text
                .parse::<u64>()?
                .checked_mul(1024 * 1024)
                .context("Size is too large")?,
            4 => text
                .parse::<u64>()?
                .checked_mul(86400)
                .context("Age is too large")?,
            _ => 0,
        };
        if kind == 2 {
            ensure!(
                matches!(text.as_str(), "image" | "media" | "document" | "archive"),
                "Enter image, media, document, or archive"
            );
        }
        let directories = pin_folders(&destination)?;
        let volume =
            Identity::read(directories.last().context("Missing destination folder")?)?.volume;
        let mut files = Vec::new();
        let mut output_names = std::collections::HashSet::new();
        for path in paths.into_iter().take(10_000) {
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            let extension = path
                .extension()
                .and_then(OsStr::to_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let known_match = match kind {
                0 => name.to_lowercase().contains(&text),
                1 => extension == text.trim_start_matches('.'),
                2 => match text.as_str() {
                    "document" => matches!(
                        extension.as_str(),
                        "pdf" | "docx" | "doc" | "pptx" | "xlsx" | "txt" | "md" | "csv" | "odt"
                    ),
                    "archive" => crate::archives::supports(&path),
                    _ => crate::file_icon_category(&path) == text,
                },
                3 | 4 => true,
                _ => false,
            };
            if !known_match {
                continue;
            }
            let _parents = pin_folders(path.parent().context("Missing source folder")?)?;
            let file = source_file(&path)?;
            let metadata = file.metadata()?;
            let matched = match kind {
                3 => metadata.len() >= threshold,
                4 => metadata
                    .modified()?
                    .elapsed()
                    .is_ok_and(|age| age.as_secs() >= threshold),
                _ => true,
            };
            if !matched {
                continue;
            }
            let identity = Identity::read(&file)?;
            ensure!(
                identity.volume == volume,
                "Choose a destination on the same volume for reversible organizing"
            );
            ensure!(
                output_names.insert(name.to_lowercase()),
                "More than one source has the name {name}"
            );
            ensure!(
                destination
                    .join(name)
                    .symlink_metadata()
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
                "A file already occupies {}",
                destination.join(name).display()
            );
            files.push((path, identity));
            ensure!(files.len() <= 100, "Narrow the rule to at most 100 files");
        }
        ensure!(!files.is_empty(), "No displayed files match this rule");
        Ok(Self { destination, files })
    }

    pub(crate) fn rows(&self) -> Vec<String> {
        self.files
            .iter()
            .map(|(path, _)| {
                format!(
                    "{} → {}",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    self.destination.display()
                )
            })
            .collect()
    }

    pub(crate) fn run(self, cancel: &AtomicBool) -> (Vec<Receipt>, String) {
        let mut receipts = Vec::new();
        let mut errors = Vec::new();
        let total = self.files.len();
        for (path, identity) in self.files {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let control = TransferControl {
                cancel,
                pause: None,
                verify: false,
                expected: Some(identity),
            };
            match transfer_with_options(
                &path,
                &self.destination,
                Transfer::Move,
                Conflict::Skip,
                &control,
            ) {
                Ok(Some((_, Some(receipt)))) => receipts.push(receipt),
                Ok(_) => errors.push(format!("{} · destination changed", path.display())),
                Err(error) => errors.push(format!("{} · {error:#}", path.display())),
            }
        }
        let mut status = format!(
            "{} moved · {} failed · {} not started",
            receipts.len(),
            errors.len(),
            total - receipts.len() - errors.len()
        );
        if !errors.is_empty() {
            status.push_str(&format!(" · {}", errors.join(" / ")));
        }
        (receipts, status)
    }
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    #[test]
    fn organizer_reviews_then_moves_matching_files_and_can_undo() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("report.pdf");
        let unrelated = root.path().join("notes.txt");
        let destination = root.path().join("destination");
        fs::write(&source, b"pdf fixture").unwrap();
        fs::write(&unrelated, b"notes").unwrap();
        fs::create_dir(&destination).unwrap();
        let cancel = AtomicBool::new(false);
        let plan = OrganizePlan::prepare(
            vec![source.clone(), unrelated.clone()],
            destination.clone(),
            1,
            "pdf",
        )
        .unwrap();
        assert_eq!(plan.rows().len(), 1);
        assert!(source.exists() && unrelated.exists());
        let (mut receipts, _) = plan.run(&cancel);
        assert_eq!(receipts.len(), 1);
        assert!(!source.exists() && unrelated.exists() && destination.join("report.pdf").exists());
        receipts[0].toggle().unwrap();
        assert!(source.exists() && !destination.join("report.pdf").exists());
    }

    #[test]
    fn batch_rename_rejects_collisions_and_skips_replaced_sources() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("alpha.txt");
        let second = root.path().join("beta.txt");
        fs::write(&first, b"original A").unwrap();
        fs::write(&second, b"original B").unwrap();
        let cancel = AtomicBool::new(false);
        assert!(RenamePlan::prepare(vec![first.clone(), second.clone()], "same.txt").is_err());
        let plan =
            RenamePlan::prepare(vec![first.clone(), second.clone()], "renamed-{n}{ext}").unwrap();
        fs::write(&first, b"changed after review").unwrap();
        let (mut receipts, result) = plan.run(&cancel);
        assert_eq!(receipts.len(), 1);
        assert!(result.contains("File changed after the review"));
        assert_eq!(fs::read(&first).unwrap(), b"changed after review");
        assert!(root.path().join("renamed-2.txt").exists());
        receipts[0].toggle().unwrap();
        assert_eq!(fs::read(&second).unwrap(), b"original B");
    }
}
