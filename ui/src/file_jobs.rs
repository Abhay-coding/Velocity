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
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
};

use anyhow::{ensure, Context, Result};
use windows_sys::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{
        CopyFileExW, FileBasicInfo, FileRenameInfo, GetFileInformationByHandle, MoveFileExW,
        SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, COPY_FILE_FAIL_IF_EXISTS, DELETE,
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ,
        FILE_SHARE_DELETE, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, PROGRESS_CANCEL, PROGRESS_CONTINUE,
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

pub(crate) fn recycle_identity(path: &Path) -> Result<Identity> {
    Ok(Identity::read(&open_entry(path, FILE_SHARE_READ | FILE_SHARE_DELETE, false)?)?)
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

pub(crate) fn pin_reviewed_folder(folder: &Path, expected: Identity) -> Result<Vec<File>> {
    let handles = pin_folders(folder)?;
    let handle = handles.last().context("Choose a destination folder")?;
    ensure!(Identity::read(handle)?.same_object(expected), "The destination folder was replaced after review");
    Ok(handles)
}

fn wide(path: &Path) -> Vec<u16> {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    let slash = u16::from(b'\\');
    let verbatim = units.starts_with(&[slash, slash, u16::from(b'?'), slash]);
    let mut name = Vec::with_capacity(units.len() + 9);
    // Windows limits plain paths to 260 characters.
    if units.len() >= 248 && path.is_absolute() && !verbatim {
        let network = units.starts_with(&[slash, slash]);
        name.extend(if network { r"\\?\UNC" } else { r"\\?\" }.encode_utf16());
        let rest = if network { &units[1..] } else { &units[..] };
        name.extend(rest.iter().map(|&unit| if unit == u16::from(b'/') { slash } else { unit }));
    } else {
        name.extend(units);
    }
    name.push(0);
    name
}

pub(crate) fn publish(source: &Path, target: &Path) -> io::Result<()> {
    if unsafe { MoveFileExW(wide(source).as_ptr(), wide(target).as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The same for files that were just written. A virus scanner can hold those for a moment.
pub(crate) fn publish_fresh(source: &Path, target: &Path) -> io::Result<()> {
    let patience = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while let Err(error) = publish(source, target) {
        let busy = matches!(error.raw_os_error(), Some(5 | 32)) && target.symlink_metadata().is_err();
        if !busy || std::time::Instant::now() > patience {
            return Err(error);
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    Ok(())
}

fn rename_handle(file: &File, target: &Path) -> io::Result<()> {
    let before = Identity::read(file)?;
    rename_open_file(file, target)?;
    // Windows gives a name that was free for only seconds the creation date of its previous owner.
    if Identity::read(file).is_ok_and(|after| after.created != before.created) {
        if let Err(error) = restore_creation(target, before) {
            tracing::warn!(%error, "Could not keep the creation date of a renamed file");
        }
    }
    Ok(())
}

fn restore_creation(path: &Path, wanted: Identity) -> io::Result<()> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let now = Identity::read(&file)?;
    if (now.volume, now.index) != (wanted.volume, wanted.index) {
        return Err(io::Error::other("Another file has this name now"));
    }
    // Zero leaves the other dates and the attributes as they are.
    let info = FILE_BASIC_INFO { CreationTime: wanted.created as i64, ..Default::default() };
    let size = std::mem::size_of::<FILE_BASIC_INFO>() as u32;
    let done = unsafe {
        SetFileInformationByHandle(file.as_raw_handle(), FileBasicInfo, std::ptr::addr_of!(info).cast(), size)
    };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn rename_open_file(file: &File, target: &Path) -> io::Result<()> {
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

/// Counts that a running transfer shares with the window.
#[derive(Default)]
pub(crate) struct Progress {
    pub copied: AtomicU64,
    pub checked: AtomicU64,
    pub files: AtomicU64,
    pub current: Mutex<String>,
    pub question: Mutex<Question>,
    /// The answer to a question about a password. An empty one leaves locked files out.
    pub answer: Mutex<Option<crate::archives::Secret>>,
}

/// Something a running job needs to know before it goes on.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum Question {
    #[default]
    None,
    /// An archive unpacks to this many bytes or more, which is far more than its own size.
    Huge(u64),
    Accepted,
    Password { archive: String, wrong: bool },
}

/// Something that could not be transferred, and where it was meant to go.
#[derive(Clone, Debug)]
pub(crate) struct Problem {
    pub source: PathBuf,
    pub folder: PathBuf,
    pub reason: String,
    pub retry: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct TransferControl<'a> {
    pub cancel: &'a AtomicBool,
    pub pause: Option<&'a AtomicBool>,
    pub verify: bool,
    pub expected: Option<Identity>,
    pub reviewed_conflicts: Option<&'a Reviewed>,
    pub output_name: Option<&'a str>,
    /// Completed steps of an operation that can change more than one item.
    pub extra_receipts: Option<&'a Mutex<Vec<Receipt>>>,
    pub inside_merge: bool,
    pub progress: Option<&'a Progress>,
    /// Collects items inside a folder that could not be copied. Without it the whole folder fails.
    pub problems: Option<&'a Mutex<Vec<Problem>>>,
    /// Moves a file out of the way before another one takes its name.
    pub set_aside: fn(&Path, Identity, &AtomicBool) -> Result<()>,
    /// Lets the files of one job share their working folder. Making one for each of thousands is slow.
    pub staging: Option<&'a Staging>,
}

/// The working folder of a job, with the folder it lies in.
#[derive(Default)]
pub(crate) struct Staging(Mutex<Option<(PathBuf, tempfile::TempDir)>>);

impl Staging {
    fn take(&self, folder: &Path) -> Option<tempfile::TempDir> {
        let (place, staging) = self.0.lock().unwrap().take()?;
        (place == folder).then_some(staging)
    }
}

/// Working folders for undone files, one in each folder.
type Parking = std::collections::HashMap<PathBuf, std::sync::Arc<tempfile::TempDir>>;

impl<'a> TransferControl<'a> {
    pub(crate) fn new(cancel: &'a AtomicBool) -> Self {
        Self {
            cancel,
            pause: None,
            verify: false,
            expected: None,
            reviewed_conflicts: None,
            output_name: None,
            extra_receipts: None,
            inside_merge: false,
            progress: None,
            problems: None,
            set_aside: |path, identity, cancel| recycle_verified(path, Some(identity), cancel),
            staging: None,
        }
    }

    fn report(&self, source: &Path, folder: &Path, reason: String, retry: bool) {
        if let Some(problems) = self.problems {
            problems.lock().unwrap().push(Problem {
                source: source.to_owned(),
                folder: folder.to_owned(),
                reason,
                retry,
            });
        }
    }
}

/// True when the drive or connection is gone, or full, so every remaining item would fail too.
pub(crate) fn drive_lost(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .and_then(io::Error::raw_os_error)
            .is_some_and(|code| {
                matches!(code, 21 | 39 | 51 | 53 | 55 | 59 | 64 | 112 | 433 | 1117 | 1167 | 1231)
            })
    })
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

    /// Waits while paused. True once the job was canceled.
    pub(crate) fn stopped(&self) -> bool {
        !self.ready()
    }

    fn check(&self) -> Result<()> {
        ensure!(self.ready(), "Canceled");
        Ok(())
    }
}

struct Copying<'a> {
    control: &'a TransferControl<'a>,
    seen: AtomicU64,
}

impl Copying<'_> {
    fn reached(&self, bytes: u64) {
        let before = self.seen.swap(bytes, Ordering::Relaxed);
        if let Some(progress) = self.control.progress {
            progress.copied.fetch_add(bytes.saturating_sub(before), Ordering::Relaxed);
        }
    }
}

unsafe extern "system" fn copy_progress(
    _: i64,
    copied: i64,
    _: i64,
    _: i64,
    _: u32,
    _: u32,
    _: HANDLE,
    _: HANDLE,
    data: *const c_void,
) -> u32 {
    let copying = unsafe { &*data.cast::<Copying<'_>>() };
    copying.reached(copied.max(0) as u64);
    if copying.control.ready() {
        PROGRESS_CONTINUE
    } else {
        PROGRESS_CANCEL
    }
}

/// Every source item that was copied, so a move can prove nothing changed before it removes them.
type Manifest = Vec<(PathBuf, Identity)>;

/// Copies one item. `place` is the folder that the copy will finally live in.
fn copy_entry(
    source: &Path,
    target: &Path,
    place: &Path,
    control: &TransferControl<'_>,
    mut manifest: Option<&mut Manifest>,
    depth: usize,
    pinned: Option<&mut File>,
) -> Result<()> {
    control.check()?;
    ensure!(depth < 128, "The folder tree exceeds 128 levels");
    let mut opened;
    let file = match pinned {
        Some(file) => file,
        None => {
            opened = open_entry(source, FILE_SHARE_READ, false)?;
            &mut opened
        }
    };
    let metadata = file.metadata()?;
    if let Some(manifest) = manifest.as_mut() {
        manifest.push((source.to_owned(), Identity::read(file)?));
    }
    if metadata.is_dir() {
        fs::create_dir(target)?;
        let inside = place.join(source.file_name().unwrap_or_default());
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            let copy = target.join(entry.file_name());
            if let Err(error) = copy_entry(&entry.path(), &copy, &inside, control, manifest.as_deref_mut(), depth + 1, None) {
                if control.problems.is_none() || !control.ready() || drive_lost(&error) {
                    return Err(error);
                }
                control.report(&entry.path(), &inside, format!("{error:#}"), true);
            }
        }
        return Ok(());
    }
    if let Some(progress) = control.progress {
        *progress.current.lock().unwrap() =
            source.file_name().unwrap_or_default().to_string_lossy().into_owned();
    }
    let copying = Copying { control, seen: AtomicU64::new(0) };
    let success = unsafe {
        CopyFileExW(
            wide(source).as_ptr(),
            wide(target).as_ptr(),
            Some(copy_progress),
            (&copying as *const Copying<'_>).cast(),
            null_mut(),
            COPY_FILE_FAIL_IF_EXISTS,
        )
    };
    if success == 0 {
        let error = io::Error::last_os_error();
        control.check()?;
        return Err(error).with_context(|| format!("Could not copy {}", source.display()));
    }
    copying.reached(metadata.len());
    if control.verify {
        if let Err(error) = verify_copy(file, target, metadata.len(), control) {
            let _ = fs::remove_file(target);
            return Err(error);
        }
    }
    if let Some(progress) = control.progress {
        progress.files.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

fn verify_copy(file: &mut File, target: &Path, mut remaining: u64, control: &TransferControl<'_>) -> Result<()> {
    use std::io::Read;
    let mut copied = File::open(target)?;
    ensure!(
        copied.metadata()?.len() == remaining,
        "Destination length differs from source"
    );
    let chunk = remaining.min(256 * 1024) as usize;
    let (mut original_bytes, mut copied_bytes) = (vec![0; chunk], vec![0; chunk]);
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
        if let Some(progress) = control.progress {
            progress.checked.fetch_add(length as u64, Ordering::Relaxed);
        }
    }
    Ok(())
}

/// Files and bytes below these items. Links are not followed.
pub(crate) fn measure(paths: &[PathBuf], control: &TransferControl<'_>) -> Result<(u64, u64)> {
    let (mut files, mut bytes) = (0, 0);
    let mut pending = Vec::new();
    for path in paths {
        control.check()?;
        let Ok(metadata) = path.symlink_metadata() else { continue };
        if metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            pending.push(path.clone());
        } else {
            files += 1;
            bytes += metadata.len();
        }
    }
    while let Some(folder) = pending.pop() {
        let Ok(children) = fs::read_dir(&folder) else { continue };
        for child in children.flatten() {
            control.check()?;
            let Ok(metadata) = child.metadata() else { continue };
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
            if metadata.is_dir() {
                pending.push(child.path());
            } else {
                files += 1;
                bytes += metadata.len();
            }
        }
    }
    Ok((files, bytes))
}

pub(crate) fn free_space(folder: &Path) -> Option<u64> {
    room(folder).map(|(free, _)| free)
}

/// Free and total bytes.
pub(crate) fn room(folder: &Path) -> Option<(u64, u64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let (mut free, mut total) = (0, 0);
    (unsafe { GetDiskFreeSpaceExW(wide(folder).as_ptr(), &mut free, &mut total, null_mut()) } != 0)
        .then_some((free, total))
}

fn drive_root(path: &Path) -> Option<&Path> {
    path.ancestors().filter(|part| part.has_root()).last()
}

/// Windows keeps deleted files only for local fixed drives.
pub(crate) fn has_recycle_bin(path: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    drive_root(path).is_some_and(|root| unsafe { GetDriveTypeW(wide(root).as_ptr()) } == 3)
}

pub(crate) fn volume_of(folder: &Path) -> Option<u32> {
    let file = open_entry(folder, FILE_SHARE_READ | FILE_SHARE_WRITE, false).ok()?;
    Identity::read(&file).ok().map(|identity| identity.volume)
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
    /// Sends an existing file to the Recycle Bin first, and merges folders.
    Replace,
}

pub(crate) struct Receipt {
    source: PathBuf,
    destination: PathBuf,
    transfer: Transfer,
    fingerprint: Identity,
    saved: Option<std::sync::Arc<tempfile::TempDir>>,
    /// Where a deleted item lies in the Recycle Bin.
    bin: Option<PathBuf>,
    replacement: bool,
    undone: bool,
    new_folder: bool,
    /// What a new folder held when it was made. It is only removed while that is still true.
    contents: Option<u64>,
}

/// Names, sizes and dates below a folder as one number, the same in any order.
fn contents_of(folder: &Path) -> io::Result<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut total = 0u64;
    let mut pending = vec![folder.to_owned()];
    while let Some(place) = pending.pop() {
        for entry in fs::read_dir(&place)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            let path = entry.path();
            let mut hash = DefaultHasher::new();
            path.strip_prefix(folder).unwrap_or(&path).hash(&mut hash);
            metadata.is_dir().hash(&mut hash);
            if metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                pending.push(path);
            } else {
                (metadata.len(), metadata.last_write_time()).hash(&mut hash);
            }
            total = total.wrapping_add(hash.finish());
        }
    }
    Ok(total)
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
        &TransferControl::new(cancel),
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
    let mut source_handle = open_entry(source, FILE_SHARE_READ, transfer == Transfer::Move)?;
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
    let mut existing = None;
    let destination = if let Some(name) = control.output_name {
        ensure!(crate::archives::valid_filename(name), "Enter a valid Windows filename");
        find_destination(folder, OsStr::new(name), Conflict::Skip)?
            .context("That name is already in use")?
    } else if conflict == Conflict::Replace {
        let target = folder.join(name);
        match target.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => {
                let current = file_identity(&target)?;
                ensure!(control.reviewed_conflicts.is_none_or(|review| review.get(&target) == Some(&current)),
                    "The destination changed after conflict review. Review it again.");
                ensure!(
                    !current.same_object(fingerprint),
                    "The source and the destination are the same item"
                );
                let folders = target.is_dir();
                ensure!(
                    folders == directory,
                    "A {} with this name is already there",
                    if folders { "folder" } else { "file" }
                );
                if directory {
                    drop(source_handle);
                    return merge(source, &target, fingerprint, current, transfer, control).map(|()| Some((target, None)));
                }
                ensure!(
                    has_recycle_bin(&target) || cfg!(test),
                    "This drive has no Recycle Bin, so the existing file was left in place"
                );
                existing = Some(current);
            }
        }
        target
    } else {
        match find_destination(folder, name, conflict)? {
            Some(target) => target,
            None => return Ok(None),
        }
    };
    let fingerprint = match transfer {
        Transfer::Copy => {
            let staging = match control.staging.and_then(|shared| shared.take(folder)) {
                Some(staging) => staging,
                None => tempfile::Builder::new().prefix(".velocity-copy-").tempdir_in(folder)?,
            };
            let item = staging.path().join("item");
            copy_entry(source, &item, folder, control, None, 0, Some(&mut source_handle))?;
            control.check()?;
            let output = open_entry(&item, FILE_SHARE_READ, true)?;
            publish_transfer(&output, source, &destination, existing, control)?;
            let output_identity = Identity::read(&output)?;
            // Only an empty folder goes to the next file. After an error it is removed with its content.
            if let Some(shared) = control.staging {
                *shared.0.lock().unwrap() = Some((folder.to_owned(), staging));
            }
            output_identity
        }
        Transfer::Move => {
            let target_volume =
                Identity::read(destination_chain.last().context("Missing destination")?)?.volume;
            if fingerprint.volume != target_volume {
                drop(source_handle);
                let skipped = Mutex::new(Vec::new());
                let verify = TransferControl {
                    verify: true,
                    problems: control.problems.is_some().then_some(&skipped),
                    ..*control
                };
                let staged = tempfile::Builder::new()
                    .prefix(".velocity-copy-")
                    .tempdir_in(folder)?;
                let item = staged.path().join("item");
                let mut manifest = Manifest::new();
                copy_entry(source, &item, folder, &verify, Some(&mut manifest), 0, None)?;
                control.check()?;
                ensure!(
                    manifest.iter().all(|(path, identity)| {
                        file_identity(path).is_ok_and(|current| current == *identity)
                    }),
                    "Source changed before cross-volume move"
                );
                let output = open_entry(&item, FILE_SHARE_READ, true)?;
                publish_transfer(&output, source, &destination, existing, control)?;
                let new_identity = Identity::read(&output)?;
                drop(output);
                let skipped = skipped.into_inner().unwrap();
                let incomplete = !skipped.is_empty();
                if let Some(problems) = control.problems {
                    problems.lock().unwrap().extend(skipped);
                }
                // The original goes only when a complete, checked copy exists and it can be restored.
                let started = std::time::SystemTime::now();
                let kept = if incomplete {
                    Some("some items inside could not be copied".to_owned())
                } else if !has_recycle_bin(source) {
                    Some("its drive has no Recycle Bin".to_owned())
                } else {
                    (control.set_aside)(source, fingerprint, control.cancel)
                        .err()
                        .map(|error| format!("it could not be recycled ({error:#})"))
                };
                if let Some(reason) = &kept {
                    let note = format!("Copied and checked. The original stays because {reason}");
                    ensure!(control.problems.is_some(), "{note}. The copy is {}", destination.display());
                    control.report(source, folder, note, false);
                } else {
                    crate::workspace::moved(source, &destination);
                }
                if existing.is_some() {
                    let output = Receipt {
                        source: source.to_owned(), destination: destination.clone(), transfer: Transfer::Copy,
                        fingerprint: new_identity, saved: None, bin: None, replacement: false,
                        undone: false, new_folder: false, contents: None,
                    };
                    if let Some(receipts) = control.extra_receipts {
                        receipts.lock().unwrap().push(output);
                        if kept.is_none() {
                            match replacement_receipt(source, fingerprint, started) {
                                Ok(receipt) => receipts.lock().unwrap().push(receipt),
                                Err(_) => control.report(source, folder, "Undo cannot restore the original from its drive. Check the Windows Recycle Bin.".into(), false),
                            }
                        }
                    }
                }
                return Ok(Some((destination, None)));
            }
            control.check()?;
            publish_transfer(&source_handle, source, &destination, existing, control)?;
            crate::workspace::moved(source, &destination);
            Identity::read(&source_handle)?
        }
    };
    // Undoing a copied folder would discard later edits inside it. Moving it back is harmless.
    let contents = (directory && transfer == Transfer::Copy && control.inside_merge)
        .then(|| contents_of(&destination).ok()).flatten();
    let receipt = (!directory || transfer == Transfer::Move || contents.is_some()).then(|| Receipt {
        source: source.to_owned(),
        destination: destination.clone(),
        transfer,
        fingerprint,
        saved: None,
        bin: None,
        replacement: false,
        undone: false,
        new_folder: false,
        contents,
    });
    Ok(Some((destination, receipt)))
}

/// Puts the contents of one folder into another that has the same name.
fn merge(source: &Path, target: &Path, before: Identity, existing: Identity, transfer: Transfer, control: &TransferControl<'_>) -> Result<()> {
    let source_pin = pin_reviewed_folder(source, before)?;
    let _target_pin = pin_reviewed_folder(target, existing)?;
    let children = fs::read_dir(source)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    let control = TransferControl { expected: None, inside_merge: true, ..*control };
    for child in children {
        let result = transfer_with_options(&child, target, transfer, Conflict::Replace, &control);
        match result {
            Ok(Some((_, receipt))) => {
                if let Some(receipts) = control.extra_receipts {
                    receipts.lock().unwrap().extend(receipt);
                }
            }
            Ok(None) => {}
            Err(error) => {
                if control.problems.is_none() || !control.ready() || drive_lost(&error) {
                    return Err(error);
                }
                control.report(&child, target, format!("{error:#}"), true);
            }
        }
    }
    if transfer == Transfer::Move {
        // Windows refuses this while anything is left inside.
        drop(source_pin);
        if file_identity(source).is_ok_and(|now| now.same_object(before)) && fs::remove_dir(source).is_ok() {
            if let Some(receipts) = control.extra_receipts {
                let mut receipt = Receipt::empty_folder(source.to_owned(), before);
                receipt.undone = true;
                receipts.lock().unwrap().push(receipt);
            }
            crate::workspace::moved(source, target);
        }
    }
    Ok(())
}

/// Snapshot the conflicting tree before showing the question. New or unreadable
/// destinations are absent from the snapshot and cannot be replaced later.
pub(crate) fn review_collisions(source: &Path, target: &Path, control: &TransferControl<'_>, reviewed: &mut Reviewed) {
    let mut pending = vec![(source.to_owned(), target.to_owned())];
    while let Some((source, target)) = pending.pop() {
        if control.stopped() { return; }
        let Ok(identity) = file_identity(&target) else { continue };
        reviewed.insert(target.clone(), identity);
        let directory = |path: &Path| path.symlink_metadata().is_ok_and(|data| {
            data.is_dir() && data.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
        });
        if directory(&source) && directory(&target) {
            if let Ok(children) = fs::read_dir(&source) {
                pending.extend(children.flatten().map(|child| (child.path(), target.join(child.file_name()))));
            }
        }
    }
}

fn publish_transfer(incoming: &File, source: &Path, destination: &Path, existing: Option<Identity>, control: &TransferControl<'_>) -> Result<()> {
    let Some(identity) = existing else { return Ok(rename_handle(incoming, destination)?); };
    let original = open_entry(destination, FILE_SHARE_READ | FILE_SHARE_DELETE, true)?;
    ensure!(Identity::read(&original)? == identity, "The destination changed after conflict review. Review it again.");
    let started = std::time::SystemTime::now();
    let result = (control.set_aside)(destination, identity, control.cancel)
        .context("The existing file could not be moved to the Recycle Bin")
        .and_then(|()| Ok(rename_handle(incoming, destination)?));
    if let Err(error) = result {
        if destination.symlink_metadata().is_err_and(|err| err.kind() == io::ErrorKind::NotFound) {
            // Prefer a normal restore so Windows' Bin metadata is removed as well.
            if let Ok(mut receipt) = replacement_receipt(destination, identity, started) {
                drop(original);
                receipt.leave_bin().context("The replacement failed and the original could not be restored. Check the Recycle Bin.")?;
            } else {
                rename_handle(&original, destination).context("The replacement failed and the original could not be restored. Check the Recycle Bin.")?;
            }
        } else if let Ok(receipt) = replacement_receipt(destination, identity, started) {
            if let Some(receipts) = control.extra_receipts {
                receipts.lock().unwrap().push(receipt);
            }
            return Err(error).context("The destination is occupied. The original remains in the Recycle Bin.");
        }
        return Err(error);
    }
    drop(original);
    if let Some(receipts) = control.extra_receipts {
        match replacement_receipt(destination, identity, started) {
            Ok(receipt) => receipts.lock().unwrap().push(receipt),
            Err(_) => control.report(source, destination.parent().unwrap_or(destination),
                "The replacement completed, but Undo could not verify the old file. Check the Windows Recycle Bin.".into(), false),
        }
    }
    Ok(())
}

fn replacement_receipt(path: &Path, expected: Identity, started: std::time::SystemTime) -> Result<Receipt> {
    let mut receipt = crate::workspace::in_bin_since(&[(path.to_owned(), expected)].into(), started).into_iter()
        .find_map(|(original, item)| Receipt::binned(original, item).ok().filter(|receipt| receipt.fingerprint == expected))
        .context("The existing file was recycled, but its undo record could not be verified. Check the Recycle Bin.")?;
    receipt.replacement = true;
    Ok(receipt)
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

/// Moves an item back into a folder on its own drive. It gets another name when its own is taken.
pub(crate) fn put_back(item: &Path, folder: &Path, name: &OsStr) -> Result<PathBuf> {
    let _parents = pin_folders(folder)?;
    for _ in 0..10 {
        let target = available_output(folder, name)?;
        match publish(item, &target) {
            Ok(()) => return Ok(target),
            // Someone else took the name after the check.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("Could not restore this item"),
        }
    }
    anyhow::bail!("Could not find an unused name")
}

pub(crate) fn available_output(folder: &Path, name: &OsStr) -> io::Result<PathBuf> {
    find_destination(folder, name, Conflict::KeepBoth)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "No unused destination"))
}

impl Receipt {
    /// What the undo history says: the kind (see UndoStep in folder-tools.slint), the name, and where it was or what it was called.
    pub(crate) fn history_step(&self) -> (i32, String, String) {
        let name = |path: &Path| path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let renamed = self.source != self.destination && self.source.parent() == self.destination.parent();
        let kind = if self.replacement { 4 } else if self.bin.is_some() { 2 } else if self.new_folder { 3 }
            else if self.transfer == Transfer::Copy { 0 } else if renamed { 5 } else { 1 };
        let folder = |path: &Path| path.parent().unwrap_or(path).display().to_string();
        let detail = match kind {
            5 => format!("{} → {}", name(&self.source), name(&self.destination)),
            1 => format!("{} → {}", folder(&self.source), folder(&self.destination)),
            _ => folder(&self.destination),
        };
        (kind, name(&self.destination), detail)
    }
    fn empty_folder(path: PathBuf, fingerprint: Identity) -> Self {
        Self {
            source: path.clone(), destination: path, transfer: Transfer::Move, fingerprint,
            saved: None, bin: None, replacement: false, undone: false, new_folder: true, contents: None,
        }
    }
    /// Gives a finished file or folder its final name. Fails when the name is taken.
    pub(crate) fn publish_new(source: &Path, target: &Path) -> Result<Self> {
        let folder = source.symlink_metadata()?.is_dir();
        let contents = if folder { Some(contents_of(source)?) } else { None };
        publish_fresh(source, target)?;
        Self::with_contents(target, contents)
    }

    /// For a folder that was just made and filled. Undo removes it while nothing in it has changed.
    pub(crate) fn adopt(folder: &Path) -> Result<Self> {
        Self::with_contents(folder, Some(contents_of(folder)?))
    }

    fn with_contents(target: &Path, contents: Option<u64>) -> Result<Self> {
        Ok(Self {
            source: target.to_owned(),
            destination: target.to_owned(),
            transfer: Transfer::Copy,
            fingerprint: file_identity(target)?,
            saved: None,
            bin: None,
            replacement: false,
            undone: false,
            new_folder: false,
            contents,
        })
    }

    /// For an item that Windows moved from `original` to `item` in the Recycle Bin.
    fn binned(original: PathBuf, item: PathBuf) -> Result<Self> {
        Ok(Self {
            fingerprint: recycle_identity(&item)?,
            source: original.clone(),
            destination: original,
            transfer: Transfer::Move,
            saved: None,
            bin: Some(item),
            replacement: false,
            undone: false,
            new_folder: false,
            contents: None,
        })
    }

    /// Where a deleted item is back again.
    pub(crate) fn restored(&self) -> Option<&Path> {
        (self.bin.is_some() && self.undone).then_some(self.destination.as_path())
    }

    /// The Recycle Bin was emptied, so trying again would never help.
    pub(crate) fn is_hopeless(&self) -> bool {
        !self.undone && self.bin.as_ref().is_some_and(|item| item.symlink_metadata().is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
    }

    /// Deletes restored items once more. Finding all of them in the Recycle Bin takes one look.
    pub(crate) fn delete_again(receipts: Vec<Self>, cancel: &AtomicBool) -> (Vec<Self>, Vec<Self>, Vec<String>, usize) {
        let (ready, mut kept): (Vec<_>, Vec<_>) = receipts.into_iter().partition(|receipt| {
            receipt.undone && file_identity(&receipt.destination).is_ok_and(|now| now == receipt.fingerprint)
        });
        let mut problems: Vec<_> = kept.iter().map(|receipt| format!("{} was edited, moved or replaced", receipt.destination.display())).collect();
        let paths: Vec<_> = ready.iter().map(|receipt| receipt.destination.clone()).collect();
        let mut gone = std::collections::HashSet::new();
        let reviewed: Reviewed = ready.iter().map(|r| (r.destination.clone(), r.fingerprint)).collect();
        let done = recycle_checked(&paths, Some(&reviewed), &TransferControl::new(cancel), |path, result| match result {
            Ok(()) => { gone.insert(path.to_owned()); }
            Err(error) => problems.push(format!("{error:#}")),
        });
        kept.extend(ready.into_iter().filter(|receipt| !gone.contains(&receipt.destination)));
        (done, kept, problems, gone.len())
    }

    pub(crate) fn is_deletion(&self) -> bool {
        self.bin.is_some() && !self.replacement
    }

    fn leave_bin(&mut self) -> Result<()> {
        let item = self.bin.as_ref().context("This item was not deleted")?;
        let name = || self.source.file_name().unwrap_or_default().to_string_lossy();
        let now = file_identity(item).map_err(|_| anyhow::anyhow!("{} is no longer in the Recycle Bin", name()))?;
        ensure!(now.same_object(self.fingerprint), "{} is no longer in the Recycle Bin", name());
        let back = if self.replacement {
            crate::workspace::undelete_exact(item, &self.source)?
        } else {
            crate::workspace::undelete(item)?
        };
        // Windows notes the long name of the folder, but the list may show it by another one.
        self.destination = match (self.source.parent(), back.parent(), back.file_name()) {
            (Some(folder), Some(there), Some(name)) if folder != there && long_name(folder) == long_name(there) => folder.join(name),
            _ => back,
        };
        self.fingerprint = file_identity(&self.destination)?;
        self.undone = true;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn toggle(&mut self) -> Result<()> {
        self.toggle_with(&mut Parking::new())
    }

    /// Items that are undone together share the folders in `parking`.
    pub(crate) fn toggle_with(&mut self, parking: &mut Parking) -> Result<()> {
        if self.new_folder {
            return self.toggle_folder();
        }
        if self.bin.is_some() {
            if self.replacement && self.undone {
                let started = std::time::SystemTime::now();
                recycle_verified(&self.destination, Some(self.fingerprint), &AtomicBool::new(false))?;
                *self = replacement_receipt(&self.destination, self.fingerprint, started)?;
                return Ok(());
            }
            ensure!(!self.undone, "This item was already restored");
            return self.leave_bin();
        }
        let parked;
        let (from, to) = match (self.transfer, self.undone) {
            (Transfer::Move, false) => (&self.destination, &self.source),
            (Transfer::Move, true) => (&self.source, &self.destination),
            (Transfer::Copy, undone) => {
                let folder = self.destination.parent().context("Destination has no parent")?;
                let place = match (&self.saved, parking.get(folder)) {
                    (Some(place), _) | (None, Some(place)) => place.clone(),
                    (None, None) => {
                        let place = std::sync::Arc::new(tempfile::Builder::new().prefix(".velocity-undo-").tempdir_in(folder)?);
                        parking.insert(folder.to_owned(), place.clone());
                        place
                    }
                };
                parked = place.path().join(self.destination.file_name().context("The file has no name")?);
                self.saved = Some(place);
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
        if let (Some(contents), false) = (self.contents, self.undone) {
            ensure!(
                contents_of(from)? == contents,
                "Files in {} changed after they were extracted, so the folder stays",
                from.display()
            );
        }
        rename_handle(&file, to)?;
        self.fingerprint = Identity::read(&file)?;
        if matches!(self.transfer, Transfer::Move) {
            crate::workspace::moved(from, to);
        }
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
    fn verification_rejects_changed_bytes_after_a_matching_chunk() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.txt");
        let target = root.path().join("copy.txt");
        let chunk = 256 * 1024;
        let mut bytes = vec![b'a'; chunk + 1];
        fs::write(&source, &bytes).unwrap();
        bytes[chunk] = b'b';
        fs::write(&target, &bytes).unwrap();

        let cancel = AtomicBool::new(false);
        let progress = Progress::default();
        let control = TransferControl {
            progress: Some(&progress),
            ..TransferControl::new(&cancel)
        };
        let mut file = File::open(&source).unwrap();
        let error = verify_copy(&mut file, &target, bytes.len() as u64, &control).unwrap_err();
        assert_eq!(error.to_string(), "Destination data differs from source");
        assert_eq!(progress.checked.load(Ordering::Relaxed), chunk as u64);
    }

    #[test]
    fn shortcuts_lie_beside_the_item_and_can_be_undone() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("report पत्र.txt");
        fs::write(&file, "made up").unwrap();
        let (first, mut receipt) = create_shortcut(&file).unwrap();
        let (second, _) = create_shortcut(&file).unwrap();
        assert_eq!(first.file_name().unwrap(), "report पत्र.txt - Shortcut.lnk");
        assert!(first != second && fs::metadata(&second).unwrap().len() > 0);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);
        receipt.toggle().unwrap();
        assert!(!first.exists() && second.exists());
        receipt.toggle().unwrap();
        assert!(first.exists());
        assert!(create_shortcut(&root.path().join("gone.txt")).is_err());
    }

    #[test]
    fn redo_keeps_an_edited_restore_and_cancel_keeps_the_receipt() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("edited.txt");
        fs::write(&file, "original").unwrap();
        let cancel = AtomicBool::new(false);
        let mut receipts = recycle_many(std::slice::from_ref(&file), &TransferControl::new(&cancel), |_, r| r.unwrap());
        receipts[0].toggle().unwrap();
        let (done, kept, _, sent) = Receipt::delete_again(receipts, &AtomicBool::new(true));
        assert!(done.is_empty() && kept.len() == 1 && sent == 0);
        fs::write(&file, "new unsaved work").unwrap();
        let (done, kept, errors, sent) = Receipt::delete_again(kept, &cancel);
        assert!(done.is_empty() && kept.len() == 1 && !errors.is_empty() && sent == 0);
        assert_eq!(fs::read(file).unwrap(), b"new unsaved work");
    }

    #[test]
    fn deleted_items_come_back_and_go_again() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("album");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inside.txt"), "inside").unwrap();
        let files = ["one.txt", "two.txt"].map(|name| root.path().join(name));
        files.iter().for_each(|file| fs::write(file, file.file_name().unwrap().to_str().unwrap()).unwrap());
        let paths = vec![files[0].clone(), folder.clone(), files[1].clone()];
        let cancel = AtomicBool::new(false);
        let mut receipts = recycle_many(&paths, &TransferControl::new(&cancel), |_, result| result.unwrap());
        assert_eq!(receipts.len(), 3);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        // Someone took one of the names in the meantime.
        fs::write(&files[0], "new").unwrap();
        for receipt in &mut receipts {
            assert!(receipt.is_deletion() && !receipt.is_hopeless() && receipt.restored().is_none());
            receipt.toggle().unwrap();
        }
        assert_eq!(fs::read(&files[0]).unwrap(), b"new");
        assert_eq!(fs::read(root.path().join("one (2).txt")).unwrap(), b"one.txt");
        assert_eq!(fs::read(folder.join("inside.txt")).unwrap(), b"inside");
        assert_eq!(receipts.iter().filter(|receipt| receipt.restored().is_some_and(Path::exists)).count(), 3);

        // Redo deletes the same items, but not one that was replaced since.
        fs::remove_file(&files[1]).unwrap();
        fs::write(&files[1], "another").unwrap();
        let (mut done, kept, problems, sent) = Receipt::delete_again(receipts, &cancel);
        assert_eq!(sent, 2);
        assert_eq!((done.len(), kept.len(), problems.len()), (2, 1, 1), "{problems:?}");
        assert_eq!(fs::read(&files[1]).unwrap(), b"another");
        assert!(!folder.exists());
        // What left the bin cannot come back, and says so.
        let item = done.iter().position(|receipt| receipt.source.ends_with("one (2).txt")).unwrap();
        let gone = done[item].bin.clone().unwrap();
        fs::remove_file(gone.with_file_name(gone.file_name().unwrap().to_str().unwrap().replacen("$R", "$I", 1))).unwrap();
        fs::remove_file(&gone).unwrap();
        let error = done[item].toggle().unwrap_err().to_string();
        assert!(error.contains("no longer in the Recycle Bin") && done[item].is_hopeless(), "{error}");
        done.remove(item);
        done[0].toggle().unwrap();
        assert!(folder.join("inside.txt").exists());
    }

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
    #[ignore = "requires two writable Windows fixed volumes and the real Recycle Bin"]
    fn cross_volume_replacement_round_trips_both_versions() {
        assert!(std::env::var_os("VELOCITY_REAL_WINDOWS").is_some());
        let from = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir_in(std::env::var_os("VELOCITY_SECOND_VOLUME_FIXTURE").unwrap()).unwrap();
        assert_ne!(volume_of(from.path()), volume_of(to.path()));
        let source = from.path().join("report.txt");
        let target = to.path().join("report.txt");
        fs::write(&source, b"new").unwrap();
        fs::write(&target, b"old").unwrap();
        let cancel = AtomicBool::new(false);
        let receipts = Mutex::new(Vec::new());
        let problems = Mutex::new(Vec::new());
        let control = TransferControl {
            extra_receipts: Some(&receipts),
            problems: Some(&problems),
            ..TransferControl::new(&cancel)
        };
        transfer_with_options(&source, to.path(), Transfer::Move, Conflict::Replace, &control).unwrap().unwrap();
        assert!(problems.into_inner().unwrap().is_empty());
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        let mut receipts = receipts.into_inner().unwrap();
        assert_eq!(receipts.len(), 3);
        let undo = |receipts: &mut [Receipt]| {
            let mut parking = Parking::new();
            for receipt in receipts.iter_mut().rev() {
                receipt.toggle_with(&mut parking).unwrap();
            }
        };
        undo(&mut receipts);
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert_eq!(fs::read(&target).unwrap(), b"old");
        let mut parking = Parking::new();
        for receipt in &mut receipts {
            receipt.toggle_with(&mut parking).unwrap();
        }
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        undo(&mut receipts);
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert_eq!(fs::read(&target).unwrap(), b"old");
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
        recycle_verified(&folder, None, &AtomicBool::new(false)).unwrap();
        assert!(!folder.exists());
    }

    #[test]
    fn checked_copy_preserves_empty_and_multibuffer_files() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let destination = root.path().join("destination");
        fs::create_dir_all(source.join("inside")).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(source.join("empty.txt"), []).unwrap();
        let bytes = vec![0x5a; 256 * 1024 + 23];
        fs::write(source.join("inside/data.bin"), &bytes).unwrap();
        let cancel = AtomicBool::new(false);
        let progress = Progress::default();
        let control = TransferControl { verify: true, progress: Some(&progress), ..TransferControl::new(&cancel) };
        transfer_with_options(&source, &destination, Transfer::Copy, Conflict::Skip, &control).unwrap().unwrap();
        assert!(fs::read(destination.join("source/empty.txt")).unwrap().is_empty());
        assert_eq!(fs::read(destination.join("source/inside/data.bin")).unwrap(), bytes);
        assert_eq!(progress.checked.load(Ordering::Relaxed), bytes.len() as u64);
        assert_eq!(progress.files.load(Ordering::Relaxed), 2);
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
    crate::workspace::moved(path, &target);
    let receipt = Some(Receipt {
        source: path.to_owned(),
        destination: target.clone(),
        transfer: Transfer::Move,
        fingerprint,
        saved: None,
        bin: None,
        replacement: false,
        undone: false,
        new_folder: false,
        contents: None,
    });
    Ok((target, receipt))
}

/// Renames an item only if it is still the one that was reviewed.
pub(crate) fn rename_checked(path: &Path, name: &str, expected: Identity) -> Result<Receipt> {
    let (_, receipt) = rename_verified(path, name, Some(expected), &AtomicBool::new(false))?;
    receipt.context("The rename left no record")
}

fn recycle_verified(path: &Path, expected: Option<Identity>, cancel: &AtomicBool) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;

    let folder = path.parent().context("Item has no containing folder")?;
    let _parents = pin_folders(folder)?;
    ensure!(
        has_recycle_bin(folder),
        "Recycle Bin is available for local fixed drives"
    );
    let item = open_entry(path, FILE_SHARE_READ | FILE_SHARE_DELETE, false)?;
    if let Some(expected) = expected {
        if Identity::read(&item)? != expected {
            return Err(RecycleReviewRequired("This item changed. Select it again.").into());
        }
    }
    check(cancel)?;
    ensure!(
        !send_to_bin(&[path])?,
        "Windows could not move the file to the Recycle Bin"
    );
    Ok(())
}

#[test]
fn reviewed_delete_rejects_a_replacement_at_the_same_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selection.txt");
    std::fs::write(&path, "before").unwrap();
    let expected = std::collections::HashMap::from([(path.clone(), file_identity(&path).unwrap())]);
    std::fs::rename(&path, dir.path().join("old")).unwrap();
    std::fs::write(&path, "replacement").unwrap();
    let mut rejected = false;
    recycle_checked(std::slice::from_ref(&path), Some(&expected), &TransferControl::new(&AtomicBool::new(false)), |_, result| rejected = result.is_err());
    assert!(rejected);
    assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
}

#[test]
fn undo_recycle_matches_the_selected_version_even_with_a_recent_older_entry() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("report.txt");
    fs::write(&path, b"old contents").unwrap();
    crate::workspace::pretend_bin::take(&[&path]).unwrap();
    fs::write(&path, b"new contents").unwrap();
    let cancel = AtomicBool::new(false);
    let mut receipts = recycle_checked(&[path.clone()], None, &TransferControl::new(&cancel), |_, result| result.unwrap());
    assert_eq!(receipts.len(), 1);
    receipts[0].toggle().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"new contents");
}

#[test]
fn failed_replacement_restores_the_original_without_a_bin_record() {
    let folder = tempfile::tempdir().unwrap();
    let destination = folder.path().join("report.txt");
    let incoming = folder.path().join("incoming.txt");
    fs::write(&destination, b"original").unwrap();
    fs::write(&incoming, b"new").unwrap();
    let original = file_identity(&destination).unwrap();
    // A handle without DELETE access cannot publish the staged file.
    let input = source_file(&incoming).unwrap();
    let cancel = AtomicBool::new(false);
    let control = TransferControl {
        set_aside: |path, _, _| Ok(fs::rename(path, path.with_extension("parked"))?),
        ..TransferControl::new(&cancel)
    };
    assert!(publish_transfer(&input, &incoming, &destination, Some(original), &control).is_err());
    assert_eq!(file_identity(&destination).unwrap(), original);
    assert_eq!(fs::read(&destination).unwrap(), b"original");
    assert!(!destination.with_extension("parked").exists());
}

pub(crate) type Reviewed = std::collections::HashMap<PathBuf, Identity>;

#[derive(Debug)]
pub(crate) struct RecycleReviewRequired(&'static str);

impl std::fmt::Display for RecycleReviewRequired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for RecycleReviewRequired {}

pub(crate) fn recycle_problem(error: &anyhow::Error) -> (String, bool) {
    if error.downcast_ref::<RecycleReviewRequired>().is_some() {
        return (crate::words::say(&error.to_string(), &[]), false);
    }
    let locked = error.chain().any(|cause| {
        cause.downcast_ref::<io::Error>().is_some_and(|e| matches!(e.raw_os_error(), Some(32 | 33)))
            || cause.downcast_ref::<windows::core::Error>().is_some_and(|e| {
                matches!(e.code().0 as u32, 0x80270027 | 0x80070020 | 0x80070021)
            })
    });
    if locked {
        return (crate::words::say("This item is in use. Close its preview or the app using it, then try again.", &[]), true);
    }
    (format!("{error:#}"), true)
}

pub(crate) fn recycle_many(paths: &[PathBuf], control: &TransferControl<'_>, done: impl FnMut(&Path, Result<()>)) -> Vec<Receipt> {
    recycle_checked(paths, None, control, done)
}

/// Check reviewed identities again after any queue delay, including retries.
pub(crate) fn recycle_checked(paths: &[PathBuf], expected: Option<&Reviewed>, control: &TransferControl<'_>, done: impl FnMut(&Path, Result<()>)) -> Vec<Receipt> {
    recycle_checked_by(paths, expected, control, send_to_bin, done)
}

fn recycle_checked_by(
    paths: &[PathBuf],
    expected: Option<&Reviewed>,
    control: &TransferControl<'_>,
    batch: impl Fn(&[&Path]) -> Result<bool>,
    mut done: impl FnMut(&Path, Result<()>),
) -> Vec<Receipt> {
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
    let started = std::time::SystemTime::now();
    let mut sent = Reviewed::new();
    let mut pending = Vec::new();
    for group in paths.chunks(100) {
        if !control.ready() {
            break;
        }
        let mut parents = std::collections::HashMap::new();
        let mut ready = Vec::new();
        for path in group {
            let opened = path.parent().context("Item has no containing folder").and_then(|folder| {
                if !has_recycle_bin(folder) {
                    return Err(RecycleReviewRequired("Recycle Bin is available for local fixed drives").into());
                }
                let reviewed = expected.map(|review| {
                    review.get(path).ok_or(RecycleReviewRequired("Could not verify this item. Select it again."))
                }).transpose()?;
                if !parents.contains_key(folder) {
                    parents.insert(folder, pin_folders(folder)?);
                }
                let file = open_entry(path, FILE_SHARE_READ | FILE_SHARE_DELETE, false).map_err(|error| {
                    if reviewed.is_some() && error.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == io::ErrorKind::NotFound) {
                        RecycleReviewRequired("This item is no longer at the reviewed path. Select it again.").into()
                    } else {
                        error
                    }
                })?;
                let identity = Identity::read(&file)?;
                if reviewed.is_some_and(|original| *original != identity) {
                    return Err(RecycleReviewRequired("This item changed. Select it again.").into());
                }
                Ok((identity, file))
            });
            match opened {
                Ok((identity, file)) => ready.push((path.as_path(), identity, file)),
                Err(error) => done(path, Err(error)),
            }
        }
        let names: Vec<_> = ready.iter().map(|(path, _, _)| *path).collect();
        // One refused item can stop the rest of a group, so what remains is tried on its own.
        let _ = batch(&names);
        let identities: Vec<_> = ready.into_iter().map(|(path, identity, _)| (path, identity)).collect();
        for (path, identity) in identities {
            let gone = path.symlink_metadata().is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
            let result = if gone { Ok(()) } else { recycle_verified(path, Some(identity), control.cancel) };
            if result.is_ok() {
                sent.insert(path.to_owned(), identity);
            }
            if let Some(progress) = control.progress {
                progress.files.fetch_add(1, Ordering::Relaxed);
            }
            pending.push((path, result));
        }
    }
    let found = crate::workspace::in_bin_since(&sent, started);
    // Preserve selection order so multi-item undo remains predictable.
    let found: std::collections::HashMap<_, _> = found.into_iter().collect();
    let receipts: Vec<_> = paths.iter().filter_map(|path| {
        let receipt = Receipt::binned(path.clone(), found.get(path)?.clone()).ok()?;
        (sent.get(path) == Some(&receipt.fingerprint)).then_some(receipt)
    }).collect();
    let confirmed: std::collections::HashSet<_> = receipts.iter().map(|receipt| receipt.source.as_path()).collect();
    for (path, result) in pending {
        done(path, result.and_then(|()| {
            if confirmed.contains(path) {
                Ok(())
            } else {
                Err(RecycleReviewRequired("Windows did not confirm this item in the Recycle Bin. Check the Bin before selecting it again.").into())
            }
        }));
    }
    receipts
}

#[test]
fn a_file_moved_elsewhere_does_not_count_as_recycled() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("report.txt");
    let moved = folder.path().join("moved.txt");
    fs::write(&path, b"outside the bin").unwrap();
    let cancel = AtomicBool::new(false);
    let mut result = None;
    let receipts = recycle_checked_by(
        std::slice::from_ref(&path), None, &TransferControl::new(&cancel),
        |_| {
            fs::rename(&path, &moved)?;
            Ok(true)
        },
        |_, outcome| result = Some(outcome),
    );
    assert!(receipts.is_empty());
    let error = result.unwrap().unwrap_err();
    assert!(!recycle_problem(&error).1);
    assert_eq!(fs::read(moved).unwrap(), b"outside the bin");
}

/// Returns true when Windows stopped before the end.
fn send_to_bin(paths: &[&Path]) -> Result<bool> {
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
    if paths.is_empty() {
        return Ok(false);
    }
    #[cfg(any(test, feature = "desktop-acceptance"))]
    if crate::workspace::pretend_bin::take(paths)? {
        return Ok(false);
    }
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }
        let _apartment = Apartment;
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
        for path in paths {
            let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let source: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
            operation.DeleteItem(&source, None::<&IFileOperationProgressSink>)?;
        }
        operation.PerformOperations()?;
        Ok(operation.GetAnyOperationsAborted()?.as_bool())
    }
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
        bin: None,
        replacement: false,
        undone: false,
        new_folder: true,
        contents: None,
    };
    Ok((target, receipt))
}

pub(crate) fn new_text_file(parent: &Path) -> Result<(PathBuf, Receipt)> {
    let _parents = pin_folders(parent)?;
    let target = available_output(parent, OsStr::new("New text file.txt"))?;
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&target)?;
    let receipt = Receipt {
        source: target.clone(),
        destination: target.clone(),
        transfer: Transfer::Copy,
        fingerprint: Identity::read(&file)?,
        saved: None,
        bin: None,
        replacement: false,
        undone: false,
        new_folder: false,
        contents: None,
    };
    Ok((target, receipt))
}

/// Folder names like ABHAYK~1 written out, because that is how the Recycle Bin notes them.
pub(crate) fn long_name(folder: &Path) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let name: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut long = vec![0u16; 1024];
    let length = unsafe { windows_sys::Win32::Storage::FileSystem::GetLongPathNameW(name.as_ptr(), long.as_mut_ptr(), long.len() as u32) } as usize;
    if length == 0 || length > long.len() { folder.to_owned() } else { std::ffi::OsString::from_wide(&long[..length]).into() }
}

/// Makes a shortcut beside the item, as File Explorer does. An existing one stays.
pub(crate) fn create_shortcut(item: &Path) -> Result<(PathBuf, Receipt)> {
    use windows::{
        core::{Interface, HSTRING},
        Win32::{
            System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER},
            UI::Shell::{IShellLinkW, ShellLink},
        },
    };
    let folder = item.parent().context("A drive has no folder for its shortcut")?;
    item.symlink_metadata().with_context(|| format!("Could not open {}", item.display()))?;
    let _parents = pin_folders(folder)?;
    let _apartment = crate::shell_windows::Apartment::enter()?;
    // It is written aside first, so a full drive leaves nothing half done.
    let staging = tempfile::Builder::new().prefix(".velocity-shortcut-").tempdir_in(folder)?;
    let staged = staging.path().join("new.lnk");
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(item.as_os_str())).context("Windows cannot make a shortcut to this item")?;
        if item.is_file() {
            link.SetWorkingDirectory(&HSTRING::from(folder.as_os_str()))?;
        }
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(staged.as_os_str()), true)?;
    }
    let mut name = item.file_name().context("The item has no name")?.to_owned();
    name.push(" - Shortcut.lnk");
    let target = available_output(folder, &name)?;
    let receipt = Receipt::publish_new(&staged, &target)?;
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
        bin: None,
        replacement: false,
        undone: false,
        new_folder: false,
        contents: None,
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
        for path in paths {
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
                    "media" => matches!(crate::file_icon_category(&path), "media" | "audio"),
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
                expected: Some(identity),
                ..TransferControl::new(cancel)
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

    /// Stands in for the Recycle Bin, so tests leave the real one alone.
    fn aside(path: &Path, _: Identity, _: &AtomicBool) -> Result<()> {
        let mut name = path.file_name().unwrap().to_owned();
        name.push(".recycled");
        Ok(fs::rename(path, path.with_file_name(name))?)
    }

    #[test]
    fn replacing_merges_folders_and_keeps_every_old_file() {
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("from/album"), root.path().join("to"));
        for (path, text) in [
            (from.join("day/one.txt"), "new one"),
            (from.join("two.txt"), "new two"),
            (to.join("album/day/one.txt"), "old one"),
            (to.join("album/kept.txt"), "kept"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let control = TransferControl { set_aside: aside, ..TransferControl::new(&cancel) };
        transfer_with_options(&from, &to, Transfer::Copy, Conflict::Replace, &control).unwrap();
        let read = |name: &str| fs::read_to_string(to.join("album").join(name)).unwrap();
        assert_eq!(read("day/one.txt"), "new one");
        assert_eq!(read("day/one.txt.recycled"), "old one");
        assert_eq!((read("two.txt"), read("kept.txt")), ("new two".into(), "kept".into()));
        // A folder never takes the place of a file.
        fs::write(root.path().join("from/kept.txt"), "x").unwrap();
        fs::create_dir(to.join("kept.txt")).unwrap();
        let wrong = root.path().join("from/kept.txt");
        assert!(transfer_with_options(&wrong, &to, Transfer::Copy, Conflict::Replace, &control).is_err());
        // Replacing an item with itself is refused.
        assert!(transfer_with_options(&from, from.parent().unwrap(), Transfer::Copy, Conflict::Replace, &control).is_err());
        // A move merges too, and the emptied source folder goes away.
        transfer_with_options(&from, &to, Transfer::Move, Conflict::Replace, &control).unwrap();
        assert!(!from.exists());
        assert_eq!(read("two.txt.recycled"), "new two");
    }

    #[test]
    fn a_folder_moves_between_drives_only_when_everything_was_copied() {
        use std::os::windows::fs::OpenOptionsExt;
        let here = tempfile::tempdir().unwrap();
        let there = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        if volume_of(here.path()) == volume_of(there.path()) {
            println!("Skipped. This test needs two drives");
            return;
        }
        let source = here.path().join("album");
        fs::create_dir_all(source.join("day")).unwrap();
        fs::write(source.join("day/one.bin"), vec![3; 600_000]).unwrap();
        fs::write(source.join("two.bin"), "two").unwrap();
        let cancel = AtomicBool::new(false);
        let (progress, problems) = (Progress::default(), Mutex::new(Vec::new()));
        let control = TransferControl {
            set_aside: aside,
            progress: Some(&progress),
            problems: Some(&problems),
            ..TransferControl::new(&cancel)
        };
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(source.join("two.bin")).unwrap();
        transfer_with_options(&source, there.path(), Transfer::Move, Conflict::Skip, &control).unwrap();
        assert!(source.join("two.bin").exists(), "An incomplete copy must keep the source");
        assert_eq!(problems.lock().unwrap().len(), 2);
        assert_eq!(fs::read(there.path().join("album/day/one.bin")).unwrap(), vec![3; 600_000]);
        drop(lock);
        problems.lock().unwrap().clear();
        transfer_with_options(&source, there.path(), Transfer::Move, Conflict::KeepBoth, &control).unwrap();
        assert!(problems.lock().unwrap().is_empty());
        assert!(!source.exists() && here.path().join("album.recycled").exists());
        assert_eq!(fs::read(there.path().join("album (2)/two.bin")).unwrap(), b"two");
        assert_eq!(progress.copied.load(Ordering::Relaxed), 1_200_003);
    }

    #[test]
    fn long_paths_copy_and_links_are_reported_instead_of_followed() {
        let root = tempfile::tempdir().unwrap();
        let mut deep = PathBuf::from(format!(r"\\?\{}", root.path().display()));
        deep.push("from");
        for _ in 0..12 {
            deep.push("a folder with quite a long name");
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("deep.txt"), "deep").unwrap();
        let (from, to) = (root.path().join("from"), root.path().join("to"));
        fs::create_dir(&to).unwrap();
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("private.txt"), "private").unwrap();
        let linked = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(from.join("link"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(linked.status.success());
        let cancel = AtomicBool::new(false);
        let problems = Mutex::new(Vec::new());
        let control = TransferControl { problems: Some(&problems), ..TransferControl::new(&cancel) };
        transfer_with_options(&from, &to, Transfer::Copy, Conflict::Skip, &control).unwrap();
        let problems = problems.lock().unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].source.ends_with("link"));
        assert!(!to.join("from/link").exists());
        let copied = deep.strip_prefix(format!(r"\\?\{}", root.path().display())).unwrap();
        assert_eq!(fs::read(PathBuf::from(format!(r"\\?\{}", to.display())).join(copied).join("deep.txt")).unwrap(), b"deep");
    }

    #[test]
    fn files_of_one_job_share_working_folders() {
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("from"), root.path().join("to"));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        for name in ["a.txt", "b.txt", "locked.txt", "c.txt"] {
            fs::write(from.join(name), name).unwrap();
        }
        let hidden = || fs::read_dir(&to).unwrap().flatten().filter(|item| item.file_name().to_string_lossy().starts_with(".velocity-")).count();
        let cancel = AtomicBool::new(false);
        let staging = Staging::default();
        let control = TransferControl { staging: Some(&staging), ..TransferControl::new(&cancel) };
        let lock = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new().read(true).share_mode(0).open(from.join("locked.txt")).unwrap()
        };
        let mut receipts = Vec::new();
        for name in ["a.txt", "b.txt", "locked.txt", "c.txt"] {
            match transfer_with_options(&from.join(name), &to, Transfer::Copy, Conflict::Skip, &control) {
                Ok(done) => receipts.push(done.unwrap().1.unwrap()),
                Err(_) => assert_eq!(name, "locked.txt"),
            }
            assert!(hidden() <= 1);
        }
        drop((staging, lock));
        assert_eq!((receipts.len(), hidden()), (3, 0));

        let mut parking = Parking::new();
        receipts.iter_mut().for_each(|receipt| receipt.toggle_with(&mut parking).unwrap());
        assert_eq!((hidden(), fs::read_dir(&to).unwrap().count()), (1, 1));
        receipts.iter_mut().for_each(|receipt| receipt.toggle().unwrap());
        assert_eq!(fs::read(to.join("b.txt")).unwrap(), b"b.txt");
        drop((receipts, parking));
        assert_eq!((hidden(), fs::read_dir(&to).unwrap().count()), (0, 3));
    }

    /// Runs a Windows tool that a test depends on.
    fn tool(name: &str, args: &[&OsStr]) -> bool {
        std::process::Command::new(name).args(args).output().is_ok_and(|output| output.status.success())
    }

    #[test]
    fn a_folder_without_access_is_reported_and_stays() {
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("from"), root.path().join("to"));
        fs::create_dir_all(from.join("locked")).unwrap();
        fs::create_dir(&to).unwrap();
        fs::write(from.join("open.txt"), "open").unwrap();
        fs::write(from.join("locked/secret.txt"), "secret").unwrap();
        let locked = from.join("locked");
        assert!(tool("icacls", &[locked.as_os_str(), "/deny".as_ref(), "*S-1-1-0:(RD)".as_ref()]));
        let cancel = AtomicBool::new(false);
        let problems = Mutex::new(Vec::new());
        let control = TransferControl { set_aside: aside, problems: Some(&problems), ..TransferControl::new(&cancel) };
        let result = transfer_with_options(&from, &to, Transfer::Copy, Conflict::Skip, &control);
        assert!(tool("icacls", &[locked.as_os_str(), "/remove:d".as_ref(), "*S-1-1-0".as_ref()]));
        result.unwrap();
        let problems = problems.lock().unwrap();
        assert!(problems.iter().any(|problem| problem.source.ends_with("locked")), "{problems:?}");
        assert_eq!(fs::read(to.join("from/open.txt")).unwrap(), b"open");
        assert_eq!(fs::read(from.join("locked/secret.txt")).unwrap(), b"secret");
    }

    #[test]
    fn a_drive_that_goes_away_loses_nothing() {
        let root = tempfile::tempdir().unwrap();
        let (disk, here) = (root.path().join("disk"), root.path().join("here"));
        fs::create_dir_all(disk.join("album")).unwrap();
        fs::create_dir(&here).unwrap();
        fs::write(disk.join("album/one.txt"), "one").unwrap();
        fs::write(here.join("mine.txt"), "mine").unwrap();
        let letter = (b'G'..=b'Y').rev().map(|letter| format!("{}:", char::from(letter))).find(|drive| !Path::new(&format!("{drive}\\")).exists());
        let Some(drive) = letter.filter(|drive| tool("subst", &[drive.as_ref(), disk.as_os_str()])) else {
            println!("Skipped. No drive letter is free");
            return;
        };
        let away = PathBuf::from(format!("{drive}\\"));
        let cancel = AtomicBool::new(false);
        let control = TransferControl { set_aside: aside, ..TransferControl::new(&cancel) };
        let copied = transfer_with_options(&away.join("album"), &here, Transfer::Copy, Conflict::Skip, &control).is_ok();
        assert!(tool("subst", &[drive.as_ref(), "/D".as_ref()]));
        let from_lost = transfer_with_options(&away.join("album"), &here, Transfer::Move, Conflict::KeepBoth, &control);
        let to_lost = transfer_with_options(&here.join("mine.txt"), &away, Transfer::Move, Conflict::Skip, &control);
        assert!(copied && from_lost.is_err() && to_lost.is_err());
        assert_eq!(fs::read(disk.join("album/one.txt")).unwrap(), b"one");
        assert_eq!(fs::read(here.join("mine.txt")).unwrap(), b"mine");
        // Neither attempt leaves a half-finished copy behind.
        let mut names: Vec<_> = fs::read_dir(&here).unwrap().map(|item| item.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["album", "mine.txt"]);
    }
}
