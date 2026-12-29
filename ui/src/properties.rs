//! The Properties window: everything Windows shows and more, in one place.
use std::{
    cell::RefCell,
    fs::{self, Metadata},
    io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime},
};

use slint::{ComponentHandle, Image, Model, ModelRc, SharedPixelBuffer, VecModel, Weak};
use tokio::runtime::Handle;
use velocity_core::config::SearchPlacement;
use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY};

use crate::{file_jobs, format_bytes, format_timestamp, grouped, plural, preview::shell_picture, shell_windows, window_placement, Fact, KindShare, PropertiesWindow};

mod facts;

use facts::{Count, Rows, Signature, KINDS, ONLINE};

thread_local! {
    static WINDOW: RefCell<Option<(PropertiesWindow, Desk)>> = const { RefCell::new(None) };
}

type Reveal = Rc<dyn Fn(PathBuf)>;

#[derive(Clone)]
struct Desk {
    runtime: Handle,
    state: Rc<RefCell<State>>,
}

#[derive(Default)]
struct State {
    paths: Vec<PathBuf>,
    /// Set when the window shows something else, so late answers are dropped.
    token: Arc<AtomicBool>,
    /// Pages that were read already.
    read: [bool; 4],
    reveal: Option<Reveal>,
}

fn list(rows: impl IntoIterator<Item = (String, String)>) -> ModelRc<Fact> {
    ModelRc::new(VecModel::from_iter(rows.into_iter().map(|(label, value)| Fact { label: label.into(), value: value.into() })))
}

/// "3 days ago", for times that are not in the future.
fn ago(time: SystemTime) -> Option<String> {
    let seconds = SystemTime::now().duration_since(time).ok()?.as_secs();
    let (count, unit) = match seconds {
        0..=59 => return Some("just now".into()),
        60..=3_599 => (seconds / 60, "minute"),
        3_600..=86_399 => (seconds / 3_600, "hour"),
        86_400..=2_591_999 => (seconds / 86_400, "day"),
        2_592_000..=31_535_999 => (seconds / 2_592_000, "month"),
        _ => (seconds / 31_536_000, "year"),
    };
    Some(format!("{} ago", plural(count as usize, unit)))
}

fn moment(time: io::Result<SystemTime>) -> Option<String> {
    let time = time.ok()?;
    let seconds = time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    let text = format_timestamp(seconds);
    Some(ago(time).map_or(text.clone(), |ago| format!("{text}  ·  {ago}")))
}

fn exact(bytes: u64) -> String {
    if bytes < 1024 { String::new() } else { format!("{} bytes  ·  ", grouped(&bytes.to_string())) }
}

fn sizes(count: &Count, items: bool) -> (String, String) {
    let mut note = format!("{}{} on the drive", exact(count.bytes), format_bytes(count.on_disk));
    if items {
        note += &format!("\n{}, {}", plural(count.files as usize, "file"), plural(count.folders as usize, "folder"));
    }
    if count.closed > 0 {
        note += &format!("  ·  {} could not be read", plural(count.closed as usize, "folder"));
    }
    (format_bytes(count.bytes), note)
}

fn shares(count: &Count) -> Vec<KindShare> {
    let mut kinds: Vec<_> = count.kinds.iter().copied().enumerate().filter(|(_, bytes)| *bytes > 0).collect();
    kinds.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    let mut start = 0.;
    kinds
        .into_iter()
        .map(|(kind, bytes)| {
            let part = bytes as f32 / count.bytes.max(1) as f32;
            let share = KindShare { name: KINDS[kind].into(), detail: format!("{}  ·  {:.0}%", format_bytes(bytes), part * 100.).into(), start, part, tone: kind as i32 };
            start += part;
            share
        })
        .collect()
}

fn show_count(ui: &PropertiesWindow, count: &Count, items: bool) {
    let (size, note) = sizes(count, items);
    ui.set_size(size.into());
    ui.set_size_note(note.into());
    ui.set_kinds(ModelRc::new(VecModel::from(if items { shares(count) } else { Vec::new() })));
}

fn is_drive(path: &Path) -> bool {
    path.has_root() && path.parent().is_none()
}

fn online(data: &Metadata) -> bool {
    data.file_attributes() & ONLINE != 0
}

pub(crate) fn initialize(runtime: Handle) -> Result<(), slint::PlatformError> {
    let ui = PropertiesWindow::new()?;
    let desk = Desk { runtime, state: Rc::default() };
    desk.wire(&ui);
    WINDOW.with_borrow_mut(|slot| *slot = Some((ui, desk)));
    Ok(())
}

/// `reveal` shows an item in its folder.
pub(crate) fn open(paths: Vec<PathBuf>, dark: bool, reveal: impl Fn(PathBuf) + 'static) {
    if paths.is_empty() {
        return;
    }
    #[cfg(any(test, feature = "desktop-acceptance"))]
    shell_windows::ASKED.lock().unwrap().push(("properties", paths.clone()));
    WINDOW.with_borrow(|slot| {
        let Some((ui, desk)) = slot else { return };
        let foreground = window_placement::foreground_window();
        let shown = ui.window().is_visible();
        desk.state.borrow_mut().reveal = Some(Rc::new(reveal));
        desk.fill(ui, paths);
        ui.set_dark(dark);
        if ui.show().is_ok() {
            crate::options::dress(ui);
            if !shown {
                window_placement::position(ui.window(), foreground, SearchPlacement::ActiveMonitor);
            }
            window_placement::raise(ui.window());
            ui.invoke_focus_keys();
        }
    });
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) fn window() -> Option<PropertiesWindow> {
    WINDOW.with_borrow(|slot| slot.as_ref().map(|(ui, _)| ui.clone_strong()))
}

impl Desk {
    fn wire(&self, ui: &PropertiesWindow) {
        macro_rules! on {
            ($name:ident, |$desk:ident, $ui:ident $(, $argument:ident)*| $body:expr) => {
                let ($desk, weak) = (self.clone(), ui.as_weak());
                ui.$name(move |$($argument),*| {
                    let Some($ui) = weak.upgrade() else { return };
                    $body
                });
            };
        }
        on!(on_show_page, |desk, ui, page| desk.read_page(&ui, page));
        on!(on_dismiss, |desk, ui| {
            desk.state.borrow().token.store(true, Ordering::Relaxed);
            let _ = ui.hide();
        });
        let desk = self.clone();
        ui.window().on_close_requested(move || {
            desk.state.borrow().token.store(true, Ordering::Relaxed);
            slint::CloseRequestResponse::HideWindow
        });
        on!(on_copy, |_desk, ui, text| copy(&ui, text.to_string(), "Copied"));
        on!(on_copy_all, |_desk, ui| copy(&ui, everything(&ui), "Everything on this page was copied"));
        on!(on_reveal, |desk, _ui| {
            let (reveal, path) = { let state = desk.state.borrow(); (state.reveal.clone(), state.paths.first().cloned()) };
            if let (Some(reveal), Some(path)) = (reveal, path) {
                reveal(path);
            }
        });
        on!(on_windows_properties, |desk, ui| shell_windows::properties(desk.state.borrow().paths.clone(), tell(&ui)));
        on!(on_choose_app, |desk, ui| {
            let Some(path) = desk.one() else { return };
            let (desk, weak, token) = (slint::invoke_from_event_loop, ui.as_weak(), desk.state.borrow().token.clone());
            shell_windows::choose_app(path.clone(), tell(&ui), move || {
                let name = facts::opens_with(&path).unwrap_or_default();
                let _ = desk(move || {
                    if let Some(ui) = weak.upgrade().filter(|_| !token.load(Ordering::Relaxed)) {
                        ui.set_opens_with(name.into());
                    }
                });
            });
        });
        on!(on_unblock, |desk, ui| {
            let Some(path) = desk.one() else { return };
            match facts::unblock(&path) {
                Ok(()) => {
                    ui.set_blocked(false);
                    ui.set_status("Unblocked".into());
                }
                Err(error) => ui.set_status(format!("Windows did not unblock the file. {error}").into()),
            }
        });
        on!(on_set_attribute, |desk, ui, which, on| {
            let Some(path) = desk.one() else { return };
            let flag = if which == 0 { FILE_ATTRIBUTE_READONLY } else { FILE_ATTRIBUTE_HIDDEN };
            if let Err(error) = set_attribute(&path, flag, on) {
                ui.set_status(format!("Windows did not change it. {error}").into());
            }
            if let Ok(data) = fs::symlink_metadata(&path) {
                ui.set_read_only(data.file_attributes() & FILE_ATTRIBUTE_READONLY != 0);
                ui.set_hidden(data.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0);
            }
        });
        on!(on_compare, |_desk, ui, _text| compare(&ui));
    }

    fn one(&self) -> Option<PathBuf> {
        match self.state.borrow().paths.as_slice() {
            [path] => Some(path.clone()),
            _ => None,
        }
    }

    /// Runs off the window's thread. The answer is dropped when the window shows something else by then.
    fn work<T: Send + 'static>(&self, ui: &PropertiesWindow, ask: impl FnOnce(&AtomicBool, &Later) -> T + Send + 'static, show: impl FnOnce(&PropertiesWindow, T) + Send + 'static) {
        let token = self.state.borrow().token.clone();
        let later = Later { ui: ui.as_weak(), token: token.clone() };
        self.runtime.spawn_blocking(move || {
            let _apartment = shell_windows::Apartment::enter();
            let answer = ask(&token, &later);
            later.show(move |ui| show(ui, answer));
        });
    }

    fn fill(&self, ui: &PropertiesWindow, paths: Vec<PathBuf>) {
        let mut state = self.state.borrow_mut();
        state.token.store(true, Ordering::Relaxed);
        state.token = Arc::default();
        state.read = [true, false, false, false];
        state.paths = paths.clone();
        drop(state);
        for set in [PropertiesWindow::set_about, PropertiesWindow::set_dates, PropertiesWindow::set_details, PropertiesWindow::set_sums, PropertiesWindow::set_access] {
            set(ui, ModelRc::default());
        }
        for set in [PropertiesWindow::set_blocked, PropertiesWindow::set_can_choose_app, PropertiesWindow::set_can_change, PropertiesWindow::set_has_picture, PropertiesWindow::set_loading, PropertiesWindow::set_counting, PropertiesWindow::set_signable] {
            set(ui, false);
        }
        for set in [PropertiesWindow::set_status, PropertiesWindow::set_size_note, PropertiesWindow::set_owner, PropertiesWindow::set_match_note, PropertiesWindow::set_expected, PropertiesWindow::set_details_note, PropertiesWindow::set_access_note] {
            set(ui, "".into());
        }
        ui.set_kinds(ModelRc::default());
        ui.set_match(0);
        ui.set_page(0);
        ui.set_size("…".into());
        match paths.as_slice() {
            [path] if is_drive(path) => self.fill_drive(ui, path.clone()),
            [path] => self.fill_one(ui, path.clone()),
            _ => self.fill_many(ui, paths),
        }
    }

    fn fill_one(&self, ui: &PropertiesWindow, path: PathBuf) {
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        ui.set_name(name.into());
        let data = match fs::symlink_metadata(&path) {
            Ok(data) => data,
            Err(error) => {
                ui.set_kind(0);
                ui.set_summary("This item is not there any more".into());
                ui.set_size("—".into());
                ui.set_status(error.to_string().into());
                return;
            }
        };
        let folder = data.is_dir();
        ui.set_kind(folder.into());
        ui.set_folder(folder);
        ui.set_category(if folder { "Folders" } else { "Documents" }.into());
        ui.set_summary(if folder { "Folder" } else { "File" }.into());
        ui.set_can_change(true);
        ui.set_can_choose_app(!folder);
        ui.set_read_only(data.file_attributes() & FILE_ATTRIBUTE_READONLY != 0);
        ui.set_hidden(data.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0);
        let dates = [("Created", data.created()), ("Modified", data.modified()), ("Opened", data.accessed())];
        ui.set_dates(list(dates.into_iter().filter_map(|(label, time)| Some((label.to_owned(), moment(time)?)))));
        if !folder {
            ui.set_size(format_bytes(data.len()).into());
        }
        let extension = path.extension().map(|end| end.to_string_lossy().to_lowercase()).unwrap_or_default();
        ui.set_signable(matches!(extension.as_str(), "exe" | "dll" | "sys" | "msi" | "msix" | "appx" | "cat" | "ps1" | "ocx" | "scr"));
        let place = path.clone();
        self.work(
            ui,
            move |_, _| {
                let kind = facts::type_name(&path, data.file_attributes());
                let ending = path.extension().map(|end| format!(" (.{})", end.to_string_lossy())).filter(|_| !folder).unwrap_or_default();
                let mut about = vec![("Type".to_owned(), format!("{kind}{ending}"))];
                if !folder {
                    if let Some(format) = crate::preview::detected_format(&path) {
                        about.push(("Detected format".into(), format.into()));
                    }
                }
                about.push(("Location".into(), path.parent().unwrap_or(&path).to_string_lossy().into_owned()));
                if let Some(target) = facts::link_target(&path) {
                    about.push(("Links to".into(), target.to_string_lossy().into_owned()));
                }
                if extension == "lnk" {
                    about.extend(facts::shortcut_target(&path).map(|target| ("Opens".into(), target)));
                }
                if online(&data) {
                    about.push(("Stored".into(), "Online only. Opening it downloads it".into()));
                }
                let special = [(0x800, "Compressed by Windows"), (0x4000, "Encrypted for your account"), (0x4, "Part of Windows")];
                let special: Vec<_> = special.iter().filter(|(flag, _)| data.file_attributes() & flag != 0).map(|(_, text)| *text).collect();
                if !special.is_empty() {
                    about.push(("Also".into(), special.join(", ")));
                }
                let on_disk = (!folder).then(|| file_jobs::allocation(&path).map(|(_, _, bytes)| bytes).ok()).flatten();
                let picture = shell_picture::icon(&path, 96);
                let site = (!folder).then(|| facts::downloaded_from(&path)).flatten();
                (kind, about, on_disk, picture, site, facts::opens_with(&path), data.len())
            },
            move |ui, (kind, about, on_disk, picture, site, app, bytes)| {
                ui.set_summary(if folder { kind.into() } else { format!("{kind}  ·  {}", format_bytes(bytes)).into() });
                ui.set_about(list(about));
                if !folder {
                    let on_disk = on_disk.map(|size| format!("{} on the drive", format_bytes(size))).unwrap_or_default();
                    ui.set_size_note(format!("{}{on_disk}", exact(bytes)).trim_end_matches("  ·  ").into());
                }
                if let Some(picture) = picture {
                    ui.set_picture(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(picture.as_raw(), picture.width(), picture.height())));
                    ui.set_has_picture(true);
                }
                ui.set_opens_with(app.unwrap_or_default().into());
                if let Some(site) = site {
                    ui.set_blocked_note(if site.is_empty() { "Windows may warn before opening it. Unblock it if you trust it.".into() } else { format!("Downloaded from {site}. Unblock it if you trust it.").into() });
                    ui.set_blocked(true);
                }
            },
        );
        if folder {
            self.count(ui, vec![place]);
        }
    }

    fn fill_drive(&self, ui: &PropertiesWindow, path: PathBuf) {
        ui.set_kind(2);
        ui.set_folder(true);
        ui.set_category("Folders".into());
        ui.set_name(path.to_string_lossy().trim_end_matches('\\').into());
        ui.set_summary("Drive".into());
        self.work(
            ui,
            move |_, _| {
                let details = facts::details(&path, false).unwrap_or_default();
                (file_jobs::room(&path), shell_picture::icon(&path, 96), details)
            },
            |ui, (room, picture, details)| {
                match room {
                    Some((free, total)) => {
                        let used = total.saturating_sub(free);
                        ui.set_used(used as f32 / total.max(1) as f32);
                        ui.set_size(format!("{} free", format_bytes(free)).into());
                        ui.set_size_note(format!("{} used of {}", format_bytes(used), format_bytes(total)).into());
                    }
                    None => ui.set_size("No disk inside".into()),
                }
                if let Some(picture) = picture {
                    ui.set_picture(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(picture.as_raw(), picture.width(), picture.height())));
                    ui.set_has_picture(true);
                }
                ui.set_about(list(details.into_iter().filter(|(_, value)| !value.is_empty())));
            },
        );
    }

    fn fill_many(&self, ui: &PropertiesWindow, paths: Vec<PathBuf>) {
        ui.set_kind(3);
        ui.set_folder(false);
        ui.set_category("Documents".into());
        ui.set_name(plural(paths.len(), "item").into());
        let parent = paths[0].parent();
        let place = match parent.filter(|_| paths.iter().all(|path| path.parent() == parent)) {
            Some(folder) => folder.to_string_lossy().into_owned(),
            None => "Different folders".into(),
        };
        ui.set_summary("Counted together".into());
        ui.set_about(list([("Location".to_owned(), place)]));
        self.count(ui, paths);
    }

    fn count(&self, ui: &PropertiesWindow, paths: Vec<PathBuf>) {
        let single = paths.len() == 1;
        ui.set_counting(true);
        self.work(
            ui,
            move |cancel, later| {
                let mut count = Count::default();
                let mut last = Instant::now();
                for path in &paths {
                    let Ok(data) = fs::symlink_metadata(path) else { continue };
                    if data.is_dir() {
                        count.folders += u64::from(!single);
                        facts::count_folder(path, &mut count, cancel, |count| {
                            if last.elapsed() > Duration::from_millis(120) {
                                last = Instant::now();
                                let count = count.clone();
                                later.show(move |ui| show_count(ui, &count, true));
                            }
                        });
                    } else {
                        let on_disk = file_jobs::allocation(path).map_or(data.len(), |(_, _, bytes)| bytes);
                        count.add_file(&path.to_string_lossy(), data.len(), on_disk);
                    }
                }
                count
            },
            |ui, count| {
                show_count(ui, &count, true);
                ui.set_counting(false);
            },
        );
    }

    fn read_page(&self, ui: &PropertiesWindow, page: i32) {
        let Some(path) = self.one() else { return };
        let page = page.clamp(0, 3) as usize;
        if std::mem::replace(&mut self.state.borrow_mut().read[page], true) {
            return;
        }
        ui.set_loading(true);
        match page {
            1 => self.work(
                ui,
                move |_, _| facts::details(&path, fs::symlink_metadata(&path).is_ok_and(|data| online(&data))),
                |ui, details| {
                    ui.set_loading(false);
                    match details {
                        Ok(rows) => ui.set_details(list(rows)),
                        Err(error) => ui.set_details_note(format!("Windows has no details for this item. {error}").into()),
                    }
                },
            ),
            2 => self.read_sums(ui, path),
            _ => self.work(
                ui,
                move |_, _| facts::access(&path),
                |ui, access| {
                    ui.set_loading(false);
                    match access {
                        Ok((owner, rows)) => {
                            ui.set_owner(owner.into());
                            ui.set_access(list(rows));
                            ui.set_access_note("To change permissions, open Windows properties and choose Security.".into());
                        }
                        Err(error) => ui.set_access_note(format!("Windows did not show who has access. {error}").into()),
                    }
                },
            ),
        }
    }

    fn read_sums(&self, ui: &PropertiesWindow, path: PathBuf) {
        ui.set_sums_done(0.);
        if fs::symlink_metadata(&path).is_ok_and(|data| online(&data)) {
            ui.set_loading(false);
            ui.set_signable(false);
            ui.set_sums_note("This file is online only. Download it first to check it.".into());
            return;
        }
        ui.set_sums_note("Reading the file…".into());
        if ui.get_signable() {
            ui.set_signature("Checking the signature…".into());
            ui.set_signature_note("".into());
            ui.set_signature_mood(0);
            let path = path.clone();
            self.work(
                ui,
                move |_, _| facts::signature(&path),
                |ui, signature| {
                    let (title, note, mood) = match signature {
                        Signature::Valid(signer) => (if signer.is_empty() { "Signed".into() } else { format!("Signed by {signer}") }, "Nobody changed it since it was signed.".into(), 1),
                        Signature::Missing => ("No signature inside".into(), "That is common for small apps and for parts of Windows. It does not say who made it.".into(), 0),
                        Signature::Bad(reason) => ("The signature is not valid".into(), reason, 2),
                    };
                    ui.set_signature(title.into());
                    ui.set_signature_note(note.into());
                    ui.set_signature_mood(mood);
                },
            );
        }
        self.work(
            ui,
            move |cancel, later| {
                let mut last = Instant::now();
                facts::checksums(&path, cancel, |done| {
                    if last.elapsed() > Duration::from_millis(60) {
                        last = Instant::now();
                        later.show(move |ui| ui.set_sums_done(done));
                    }
                })
            },
            |ui, sums| {
                ui.set_loading(false);
                match sums {
                    Ok(sums) => {
                        ui.set_sums(list(sums.unwrap_or_default()));
                        compare(ui);
                    }
                    Err(error) => ui.set_sums_note(format!("The file could not be read. {error}").into()),
                }
            },
        );
    }
}

struct Later {
    ui: Weak<PropertiesWindow>,
    token: Arc<AtomicBool>,
}

impl Later {
    fn show(&self, show: impl FnOnce(&PropertiesWindow) + Send + 'static) {
        let token = self.token.clone();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            if !token.load(Ordering::Relaxed) {
                show(&ui);
            }
        });
    }
}

fn tell(ui: &PropertiesWindow) -> impl FnOnce(String) + Send + 'static {
    let weak = ui.as_weak();
    move |message| {
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_status(message.into()));
    }
}

fn copy(ui: &PropertiesWindow, text: String, done: &str) {
    let copied = arboard::Clipboard::new().and_then(|mut board| board.set_text(text));
    ui.set_status(copied.map_or_else(|error| format!("Not copied. {error}"), |()| done.into()).into());
}

fn everything(ui: &PropertiesWindow) -> String {
    let mut lines = vec![ui.get_name().to_string()];
    let mut add = |rows: ModelRc<Fact>| lines.extend(rows.iter().map(|row| if row.value.is_empty() { format!("\r\n{}", row.label) } else { format!("{}: {}", row.label, row.value) }));
    match ui.get_page() {
        0 => {
            add(list([("Size".to_owned(), format!("{} ({})", ui.get_size(), ui.get_size_note().replace('\n', "  ·  ")))]));
            add(ui.get_about());
            add(ui.get_dates());
        }
        1 => add(ui.get_details()),
        2 => add(ui.get_sums()),
        _ => {
            add(list([("Owner".to_owned(), ui.get_owner().to_string())]));
            add(ui.get_access());
        }
    }
    lines.join("\r\n")
}

fn compare(ui: &PropertiesWindow) {
    let sums: Rows = ui.get_sums().iter().map(|row| (row.label.to_string(), row.value.to_string())).collect();
    let (state, note) = judge(&ui.get_expected(), &sums);
    ui.set_match(state);
    ui.set_match_note(note.into());
}

/// What a pasted checksum says about the file.
fn judge(expected: &str, sums: &[(String, String)]) -> (i32, String) {
    let wanted: String = expected.to_ascii_lowercase().split_whitespace().find(|word| word.len() >= 8 && word.chars().all(|letter| letter.is_ascii_hexdigit())).unwrap_or_default().into();
    if expected.trim().is_empty() {
        return (0, String::new());
    }
    let Some((name, value)) = sums.iter().find(|(_, value)| value.len() == wanted.len()) else {
        return (0, if sums.is_empty() { "Compared as soon as the file is read".into() } else { "This does not look like a whole checksum".into() });
    };
    if *value == wanted { (1, format!("The same {name}. This is the right file.")) } else { (2, format!("A different {name}. This is not the same file.")) }
}

fn set_attribute(path: &Path, flag: u32, on: bool) -> io::Result<()> {
    // Only these may be written back. The others describe how the file is stored.
    const WRITABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x100 | 0x1000 | 0x2000;
    let now = fs::symlink_metadata(path)?.file_attributes() & WRITABLE;
    let next = if on { now | flag } else { now & !flag };
    let next = if next == 0 { FILE_ATTRIBUTE_NORMAL } else { next };
    if unsafe { SetFileAttributesW(facts::wide(path).as_ptr(), next) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_counted_with_its_kinds_and_without_what_links_point_to() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("Project");
        let outside = folder.path().join("Outside");
        fs::create_dir_all(root.join("Deep/Deeper")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("big.bin"), vec![1; 100_000]).unwrap();
        fs::write(root.join("photo.JPG"), vec![1; 5_000]).unwrap();
        for index in 0..700 {
            fs::write(root.join(format!("Deep/a rather long name for a small note {index}.txt")), "note").unwrap();
        }
        fs::write(root.join("Deep/Deeper/clip.mp4"), vec![1; 9_000]).unwrap();
        let link = root.join("Link");
        assert!(std::process::Command::new("cmd").args(["/d", "/c", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap().status.success());
        let mut count = Count::default();
        assert!(facts::count_folder(&root, &mut count, &AtomicBool::new(false), |_| {}));
        fs::remove_dir(&link).unwrap();
        assert_eq!((count.files, count.folders, count.bytes, count.closed), (702, 3, 5_000 + 9_000 + 2_800, 0));
        assert_eq!((count.kinds[0], count.kinds[1], count.kinds[3]), (5_000, 9_000, 2_800));
        assert!(count.on_disk >= 14_000);
        let kinds = shares(&count);
        assert_eq!(kinds[0].name, "Videos");
        assert!((kinds.iter().map(|kind| kind.part).sum::<f32>() - 1.).abs() < 0.001);
        assert!(!facts::count_folder(&root, &mut count, &AtomicBool::new(true), |_| {}));
    }

    #[test]
    fn checksums_are_right_and_compared() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("abc.txt");
        fs::write(&file, "abc").unwrap();
        let sums = facts::checksums(&file, &AtomicBool::new(false), |_| {}).unwrap().unwrap();
        let values: Vec<_> = sums.iter().map(|(_, value)| value.as_str()).collect();
        assert_eq!(values, ["ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "a9993e364706816aba3e25717850c26c9cd0d89d", "900150983cd24fb0d6963f7d28e17f72", "352441c2"]);
        assert_eq!(judge("", &sums).0, 0);
        assert_eq!(judge("  900150983CD24FB0D6963F7D28E17F72  abc.txt", &sums), (1, "The same MD5. This is the right file.".into()));
        assert_eq!(judge("900150983cd24fb0d6963f7d28e17f73", &sums).0, 2);
        assert_eq!(judge("900150", &sums).0, 0);
    }

    #[test]
    fn marks_attributes_and_access_are_read_and_changed() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("setup.txt");
        fs::write(&file, "text").unwrap();
        assert_eq!(facts::downloaded_from(&file), None);
        fs::write(folder.path().join("setup.txt:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://downloads.example.com/setup.txt?key=1\r\n").unwrap();
        assert_eq!(facts::downloaded_from(&file).as_deref(), Some("downloads.example.com"));
        facts::unblock(&file).unwrap();
        assert_eq!(facts::downloaded_from(&file), None);
        assert_eq!(fs::read(&file).unwrap(), b"text");
        set_attribute(&file, FILE_ATTRIBUTE_READONLY, true).unwrap();
        set_attribute(&file, FILE_ATTRIBUTE_HIDDEN, true).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().file_attributes() & 3, 3);
        set_attribute(&file, FILE_ATTRIBUTE_READONLY, false).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().file_attributes() & 3, 2);
        let (owner, rows) = facts::access(&file).unwrap();
        assert!(!owner.is_empty() && !rows.is_empty());
        assert!(!facts::type_name(&file, 0x80).is_empty());
    }

    #[test]
    fn an_unsigned_app_is_not_called_signed() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("tool.exe");
        fs::copy(std::env::current_exe().unwrap(), &file).unwrap();
        assert_eq!(facts::signature(&file), Signature::Missing);
        assert_eq!(ago(SystemTime::now() - Duration::from_secs(2 * 86_400 + 5)).as_deref(), Some("2 days ago"));
    }
}
