//! Looks for files, and removes exactly those that were found.
use std::{
    collections::HashSet,
    fs,
    os::windows::{ffi::OsStrExt, fs::MetadataExt, io::{AsRawHandle, FromRawHandle, OwnedHandle}},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    time::SystemTime,
};

use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, FILETIME, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        CreateFileW, FileDispositionInfo, FileDispositionInfoEx, GetFileInformationByHandle, GetFinalPathNameByHandleW, SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, OPEN_EXISTING,
    },
};

use super::rules::{inside, matches, precious, Places, Rule};

/// Links and files that live in the cloud are never followed, opened or removed.
const APART: u32 = FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
/// 100 nanoseconds, from 1601 to 1970.
const EPOCH: u64 = 116_444_736_000_000_000;

#[derive(Clone, Debug)]
pub(super) struct Found {
    pub path: PathBuf,
    pub size: u64,
    folder: bool,
    created: u64,
    modified: u64,
    /// Place in the list of roots.
    root: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum State {
    Ready,
    #[default]
    Empty,
    /// With the reason.
    Skipped(String),
}

#[derive(Clone, Debug, Default)]
pub(super) struct Finding {
    pub state: State,
    pub bin: crate::workspace::recycle_bin::BinPreview,
    pub roots: Vec<PathBuf>,
    /// Deepest first, so that a folder comes after what is in it.
    pub items: Vec<Found>,
    pub files: u64,
    pub bytes: u64,
    /// Too new for this rule.
    pub recent: u64,
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64 / 100 + EPOCH
}

/// Where a folder really is, without the prefix for long names.
fn real(path: &Path) -> Option<PathBuf> {
    let path = fs::canonicalize(path).ok()?;
    path.to_str()?.strip_prefix(r"\\?\").filter(|text| !text.starts_with("UNC")).map(PathBuf::from)
}

fn same(a: &Path, b: &Path) -> bool {
    inside(a, b) && inside(b, a)
}

/// The folders that a rule may clean on this PC.
fn roots(rule: &Rule, places: &Places) -> Vec<PathBuf> {
    let mut list = Vec::new();
    for template in &rule.roots {
        let candidates = match template.split_once(r"\{profile}") {
            None => places.expand(template).into_iter().collect::<Vec<_>>(),
            Some((base, rest)) => places
                .expand(base)
                .and_then(|base| fs::read_dir(base).ok())
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.metadata().is_ok_and(|data| data.is_dir() && data.file_attributes() & APART == 0))
                .map(|entry| entry.path())
                .filter(|folder| folder.join(rule.marker).exists())
                .map(|folder| folder.join(rest.trim_start_matches('\\')))
                .collect(),
        };
        for root in candidates {
            let plain = fs::symlink_metadata(&root).is_ok_and(|data| data.is_dir() && data.file_attributes() & APART == 0);
            // A link somewhere above would lead to another folder.
            if plain && places.allows(&root) && real(&root).is_some_and(|real| same(&real, &root)) && !list.contains(&root) {
                list.push(root);
            }
        }
    }
    list
}

pub(super) fn look(rule: &Rule, places: &Places, running: &HashSet<String>, admin: bool, cancel: &AtomicBool) -> Finding {
    let mut finding = Finding::default();
    if rule.bin {
        if places.recycle_bin {
            match crate::workspace::recycle_bin::preview_bin(cancel) {
                Ok(bin) => {
                    (finding.files, finding.bytes) = bin.totals();
                    finding.bin = bin;
                    finding.state = if finding.files > 0 { State::Ready } else { State::Empty };
                }
                Err(_) => finding.state = State::Skipped("Could not verify the Recycle Bin. Scan again.".into()),
            }
        }
        return finding;
    }
    finding.roots = roots(rule, places);
    if finding.roots.is_empty() {
        return finding;
    }
    if rule.admin && !admin {
        finding.state = State::Skipped("Only an administrator can clean this".into());
        return finding;
    }
    let limit = now().saturating_sub(rule.hours * 3600 * 10_000_000);
    for index in 0..finding.roots.len() {
        let root = finding.roots[index].clone();
        walk(rule, &root, index, 1, if rule.hours == 0 { u64::MAX } else { limit }, &mut finding, cancel);
    }
    finding.state = if finding.files == 0 {
        State::Empty
    } else if rule.apps.iter().any(|app| running.contains(*app)) {
        State::Skipped(format!("Close {} to clean this", rule.app))
    } else {
        State::Ready
    };
    finding
}

/// True when something in the folder stays, so the folder stays too.
fn walk(rule: &Rule, folder: &Path, root: usize, depth: usize, limit: u64, finding: &mut Finding, cancel: &AtomicBool) -> bool {
    let Ok(entries) = fs::read_dir(folder) else { return true };
    let mut stays = false;
    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let Ok(entry) = entry else {
            stays = true;
            continue;
        };
        // From the listing itself, so nothing is opened.
        let (Ok(data), name) = (entry.metadata(), entry.file_name().to_string_lossy().to_lowercase()) else {
            stays = true;
            continue;
        };
        if data.file_attributes() & APART != 0 || precious(&name) || rule.skip.iter().any(|pattern| matches(pattern, &name)) {
            stays = true;
            continue;
        }
        let found = Found { path: entry.path(), size: data.file_size(), folder: data.is_dir(), created: data.creation_time(), modified: data.last_write_time(), root };
        if found.folder {
            if rule.depth.is_some_and(|most| depth >= most) {
                stays = true;
            } else if walk(rule, &found.path, root, depth + 1, limit, finding, cancel) || found.created > limit || !rule.only.is_empty() {
                stays = true;
            } else {
                finding.items.push(Found { size: 0, ..found });
            }
        } else if !rule.only.is_empty() && !rule.only.iter().any(|pattern| matches(pattern, &name)) {
            stays = true;
        } else if found.created.max(found.modified) > limit {
            finding.recent += 1;
            stays = true;
        } else {
            finding.files += 1;
            finding.bytes += found.size;
            finding.items.push(found);
        }
    }
    stays
}

#[derive(Debug, Default)]
pub(super) struct Swept {
    pub files: u64,
    pub bytes: u64,
    pub busy: u64,
    pub changed: u64,
    pub gone: u64,
    pub failed: u64,
}

#[derive(Debug, Eq, PartialEq)]
enum Kept {
    Busy,
    Changed,
    Failed,
    Gone,
}

pub(super) struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
}

pub(super) fn sweep(finding: &Finding, places: &Places, cancel: &AtomicBool, progress: &Progress) -> Swept {
    let mut swept = Swept::default();
    // Read once more: nothing may have changed since the look.
    let safe = finding.roots.iter().map(|root| places.allows(root) && real(root).is_some_and(|real| same(&real, root))).collect::<Vec<_>>();
    for item in &finding.items {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let result = if safe[item.root] { remove(item, &finding.roots[item.root]) } else { Err(Kept::Changed) };
        if item.folder {
            continue;
        }
        progress.files.fetch_add(1, Ordering::Relaxed);
        match result {
            Ok(()) => {
                swept.files += 1;
                swept.bytes += item.size;
                progress.bytes.fetch_add(item.size, Ordering::Relaxed);
            }
            Err(Kept::Busy) => swept.busy += 1,
            Err(Kept::Changed) => swept.changed += 1,
            Err(Kept::Gone) => swept.gone += 1,
            Err(Kept::Failed) => swept.failed += 1,
        }
    }
    swept
}

fn ticks(time: FILETIME) -> u64 {
    (time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64
}

/// Checks and removes through one handle, so the file cannot be exchanged in between.
fn remove(item: &Found, root: &Path) -> Result<(), Kept> {
    let failed = || match unsafe { GetLastError() } {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Kept::Gone,
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => Kept::Busy,
        _ => Kept::Failed,
    };
    let long: Vec<u16> = r"\\?\".encode_utf16().chain(item.path.as_os_str().encode_wide()).chain([0]).collect();
    let open = |access| {
        let handle = unsafe {
            CreateFileW(
                long.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        (handle != INVALID_HANDLE_VALUE).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
    };
    let few = DELETE | FILE_READ_ATTRIBUTES;
    let file = match open(few | FILE_WRITE_ATTRIBUTES) {
        Some(file) => file,
        None if unsafe { GetLastError() } == ERROR_ACCESS_DENIED => open(few).ok_or_else(failed)?,
        None => return Err(failed()),
    };
    let handle = file.as_raw_handle() as HANDLE;
    let mut data: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &mut data) } == 0 {
        return Err(Kept::Failed);
    }
    let folder = data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    let size = (data.nFileSizeHigh as u64) << 32 | data.nFileSizeLow as u64;
    let unchanged = folder == item.folder
        && data.dwFileAttributes & APART == 0
        && ticks(data.ftCreationTime) == item.created
        // The time of a folder changes with what is in it.
        && (folder || (size == item.size && ticks(data.ftLastWriteTime) == item.modified));
    if !unchanged || !place_of(handle).is_some_and(|path| inside(&path, root) && !same(&path, root)) {
        return Err(Kept::Changed);
    }
    let flags = FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE;
    let wish = FILE_DISPOSITION_INFO_EX { Flags: flags };
    // Only an empty folder can be removed this way.
    if unsafe { SetFileInformationByHandle(handle, FileDispositionInfoEx, (&raw const wish).cast(), size_of_val(&wish) as u32) } != 0 {
        return Ok(());
    }
    let wish = FILE_DISPOSITION_INFO { DeleteFile: true };
    match unsafe { SetFileInformationByHandle(handle, FileDispositionInfo, (&raw const wish).cast(), size_of_val(&wish) as u32) } {
        0 => Err(failed()),
        _ => Ok(()),
    }
}

fn place_of(handle: HANDLE) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 1024];
    loop {
        let length = unsafe { GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), buffer.len() as u32, 0) } as usize;
        if length == 0 {
            return None;
        }
        if length < buffer.len() {
            let text = String::from_utf16(&buffer[..length]).ok()?;
            return text.strip_prefix(r"\\?\").filter(|text| !text.starts_with("UNC")).map(PathBuf::from);
        }
        buffer.resize(length + 1, 0);
    }
}

/// The names of all programs that run now.
pub(super) fn running() -> HashSet<String> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    let mut names = HashSet::new();
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if list == INVALID_HANDLE_VALUE {
            return names;
        }
        let list = OwnedHandle::from_raw_handle(list);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(list.as_raw_handle(), &mut entry);
        while more != 0 {
            let end = entry.szExeFile.iter().position(|&unit| unit == 0).unwrap_or(0);
            names.insert(String::from_utf16_lossy(&entry.szExeFile[..end]).to_lowercase());
            more = Process32NextW(list.as_raw_handle(), &mut entry);
        }
    }
    names
}

/// Looks with a few threads, because most of the time is waiting for the drive.
pub(super) fn look_everywhere(rules: &[Rule], places: &Places, admin: bool, cancel: &AtomicBool, told: impl Fn(usize) + Sync) -> Vec<Finding> {
    let running = running();
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let mut results = std::thread::scope(|scope| {
        let workers = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(rule) = rules.get(index) else { return mine };
                        mine.push((index, look(rule, places, &running, admin, cancel)));
                        told(done.fetch_add(1, Ordering::Relaxed) + 1);
                    }
                })
            })
            .collect::<Vec<_>>();
        workers.into_iter().flat_map(|worker| worker.join().unwrap_or_default()).collect::<Vec<_>>()
    });
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, finding)| finding).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::FileTimes, time::Duration};

    struct Pc(#[allow(dead_code)] tempfile::TempDir, Places);

    impl Pc {
        fn new() -> Self {
            let folder = tempfile::tempdir().unwrap();
            let base = real(folder.path()).unwrap();
            let profile = base.join(r"Users\Sam");
            let places = Places {
                local: profile.join(r"AppData\Local"),
                roaming: profile.join(r"AppData\Roaming"),
                low: profile.join(r"AppData\LocalLow"),
                windows: base.join("Windows"),
                program_data: base.join("ProgramData"),
                system: vec![base.join("Program Files")],
                personal: vec![profile.join("Documents"), profile.join("Downloads")],
                profile,
                recycle_bin: false,
            };
            Self(folder, places)
        }

        fn file(&self, path: &Path, hours: u64) -> PathBuf {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "0123456789").unwrap();
            age(path, hours);
            path.into()
        }
    }

    fn age(path: &Path, hours: u64) {
        use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
        let time = SystemTime::now() - Duration::from_secs(hours * 3600);
        let file = fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).unwrap();
        file.set_times(FileTimes::new().set_created(time).set_modified(time)).unwrap();
    }

    fn rule(id: &str) -> Rule {
        super::super::rules::rules().into_iter().find(|rule| rule.id == id).unwrap()
    }

    fn go(finding: &Finding, places: &Places) -> Swept {
        sweep(finding, places, &AtomicBool::new(false), &Progress { files: 0.into(), bytes: 0.into() })
    }

    fn see(id: &str, pc: &Pc, running: &[&str]) -> Finding {
        look(&rule(id), &pc.1, &running.iter().map(|name| name.to_string()).collect(), false, &AtomicBool::new(false))
    }

    #[test]
    fn only_old_temporary_files_go_and_looking_changes_nothing() {
        let pc = Pc::new();
        let temp = pc.1.local.join("Temp");
        let old = pc.file(&temp.join(r"setup\part\old.tmp"), 50);
        let readonly = pc.file(&temp.join("readonly.tmp"), 50);
        let mut rights = fs::metadata(&readonly).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(&readonly, rights).unwrap();
        let new = pc.file(&temp.join(r"session\new.tmp"), 1);
        let key = pc.file(&temp.join(r"export\passwords.kdbx"), 500);
        for folder in ["setup/part", "setup", "session", "export"] {
            age(&temp.join(folder), 50);
        }
        let finding = see("temp", &pc, &[]);
        assert_eq!((finding.state.clone(), finding.files, finding.bytes, finding.recent), (State::Ready, 2, 20, 1));
        assert!([&old, &readonly, &new, &key].iter().all(|path| path.exists()));
        let swept = go(&finding, &pc.1);
        assert_eq!((swept.files, swept.bytes, swept.busy, swept.changed), (2, 20, 0, 0));
        assert!(!temp.join("setup").exists() && !readonly.exists());
        assert!(new.exists() && key.exists() && temp.is_dir(), "The folder itself, new files and keys stay");
    }

    #[test]
    fn cancellation_and_disappearing_files_do_not_inflate_totals() {
        let pc = Pc::new();
        let temp = pc.1.local.join("Temp");
        let gone = pc.file(&temp.join("gone.tmp"), 50);
        let keep = pc.file(&temp.join("keep.tmp"), 50);
        let finding = see("temp", &pc, &[]);
        let progress = Progress { files: 0.into(), bytes: 0.into() };
        let stopped = sweep(&finding, &pc.1, &AtomicBool::new(true), &progress);
        assert_eq!(stopped.files, 0);
        assert!(gone.exists() && keep.exists());
        fs::remove_file(gone).unwrap();
        let result = sweep(&finding, &pc.1, &AtomicBool::new(false), &progress);
        assert_eq!((result.files, result.bytes, result.gone), (1, 10, 1));
        assert_eq!(progress.bytes.load(Ordering::Relaxed), 10);
    }

    #[test]
    fn links_open_files_and_changed_files_are_left_alone() {
        let pc = Pc::new();
        let temp = pc.1.local.join("Temp");
        let letter = pc.file(&pc.1.personal[0].join("letter.txt"), 900);
        fs::create_dir_all(&temp).unwrap();
        let link = temp.join("link");
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&pc.1.personal[0]).output().unwrap().status.success());
        let busy = pc.file(&temp.join("busy.tmp"), 50);
        let changed = pc.file(&temp.join("changed.tmp"), 50);
        let swapped = pc.file(&temp.join(r"box\swapped.tmp"), 50);
        let finding = see("temp", &pc, &[]);
        assert_eq!(finding.files, 3);
        let _open = { use std::os::windows::fs::OpenOptionsExt; fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&busy).unwrap() };
        fs::write(&changed, "somebody still needs this").unwrap();
        // The folder of a found file becomes a link to a personal folder.
        fs::remove_dir_all(temp.join("box")).unwrap();
        fs::copy(&letter, pc.1.personal[0].join("swapped.tmp")).unwrap();
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(temp.join("box")).arg(&pc.1.personal[0]).output().unwrap().status.success());
        let swept = go(&finding, &pc.1);
        assert_eq!((swept.files, swept.busy, swept.changed), (0, 1, 2));
        assert!(letter.exists() && busy.exists() && changed.exists() && swapped.exists() && link.exists());
    }

    #[test]
    fn browsers_must_be_closed_and_keep_what_they_remember() {
        let pc = Pc::new();
        let data = pc.1.local.join(r"Google\Chrome\User Data");
        let cache = pc.file(&data.join(r"Default\Cache\Cache_Data\f_0001"), 0);
        pc.file(&data.join(r"Default\Preferences"), 0);
        let login = pc.file(&data.join(r"Default\Login Data"), 0);
        let other = pc.file(&data.join(r"Not a profile\Cache\f_0002"), 0);
        assert_eq!(see("chrome", &pc, &["chrome.exe"]).state, State::Skipped("Close Google Chrome to clean this".into()));
        let finding = see("chrome", &pc, &[]);
        assert_eq!((finding.files, finding.state.clone()), (1, State::Ready));
        assert_eq!(go(&finding, &pc.1).files, 1);
        assert!(!cache.exists() && login.exists() && other.exists());
        assert_eq!(see("brave", &pc, &[]).state, State::Empty);
    }

    #[test]
    fn thumbnails_and_system_folders_keep_their_limits() {
        let pc = Pc::new();
        let explorer = pc.1.local.join(r"Microsoft\Windows\Explorer");
        let thumbs = pc.file(&explorer.join("thumbcache_256.db"), 0);
        let icons = pc.file(&explorer.join("iconcache_256.db"), 0);
        let deep = pc.file(&explorer.join(r"more\thumbcache_96.db"), 0);
        assert_eq!(go(&see("thumbnails", &pc, &[]), &pc.1).files, 1);
        assert!(!thumbs.exists() && icons.exists() && deep.exists());
        pc.file(&pc.1.windows.join(r"Temp\old.log"), 90);
        assert!(matches!(see("windows-temp", &pc, &[]).state, State::Skipped(_)));
    }

    #[test]
    fn no_rule_reaches_a_folder_that_matters() {
        let pc = Pc::new();
        let places = &pc.1;
        for rule in super::super::rules::rules() {
            assert!(rule.bin || !rule.roots.is_empty());
            assert!(!rule.roots.iter().any(|root| root.contains("{profile}")) || !rule.marker.is_empty());
            assert!(rule.apps.is_empty() || !rule.app.is_empty());
            for root in &rule.roots {
                let root = places.expand(&root.replace(r"\{profile}", r"\Default")).unwrap();
                assert!(places.allows(&root), "{} at {root:?}", rule.id);
            }
        }
        let base = places.windows.parent().unwrap();
        let bad = [
            PathBuf::from(r"C:\"), PathBuf::from(r"C:\Data"), PathBuf::from(r"\\server\share\a\b"), base.into(), places.windows.clone(), places.windows.join("System32"),
            places.profile.clone(), places.local.clone(), places.roaming.clone(), places.local.join("Microsoft"), places.local.join("Packages"), places.program_data.join("App"),
            places.personal[0].clone(), places.personal[1].join("Temp"), places.profile.join(".ssh"), places.profile.join(r".cargo\bin"), places.profile.join(".cargo"),
            places.roaming.join(r"Code\User\workspaceStorage"), places.roaming.join("Code"), places.system[0].join(r"App\Cache"), places.local.join(r"Temp\..\Velocity"),
        ];
        for root in bad {
            assert!(!places.allows(&root), "{root:?}");
        }
        assert!(places.expand(r"{Nowhere}\Temp").is_none() && places.expand("{Local}").is_none() && places.expand(r"{Local}\").is_none());
        assert!(["Key4.db", "id_rsa.pub", "disk.VHDX", "Login Data"].iter().all(|name| precious(name)) && !precious("keyboard.log"));
    }
}
