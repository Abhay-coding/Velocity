#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant, UNIX_EPOCH},
};
use tokio::task::JoinHandle;
use tracing::{debug, error, info};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    ClickType, TrayIconBuilder, TrayIconEvent,
};
use velocity_core::{
    config::{Config, SearchBackend, SearchPlacement},
    error::{VelocityError, VelocityResult},
    index_provider::{IndexProvider, NameSpan, SearchCompletion, SearchKind, SearchQuery, SearchResults},
};
#[cfg(feature = "everything")]
use velocity_everything::EverythingCliAdapter;
use velocity_native::{FolderProvider, NativeStatus, RootCoverage, RootState};

mod app_icon;
mod archives;
mod assist;
mod calendar;
mod cleanup;
mod commands;
mod default_explorer;
mod config_recovery;
mod content_index;
mod desktop_appearance;
mod discovery;
mod disk_usage;
mod downloads;
mod explorer_menu;
mod file_jobs;
mod folder_key;
mod folder_setup;
mod file_picker;
mod file_requests;
mod reveal;
#[cfg(feature = "desktop-acceptance")]
mod workspace_picker;
mod settings_write;
mod frame;
mod git_status;
mod glass;
mod hotkey;
mod integration;
mod launcher;
mod libraries;
mod launcher_catalog;
mod locations;
mod models;
mod options;
mod tour;
mod update;
mod phones;
mod plain_search;
mod preview;
mod quick_look;
mod project_search;
mod properties;
mod query_help;
mod quick_access;
mod result_icons;
mod shelf;
mod bookmarks;
mod shell_windows;
mod settled;
mod window_placement;
mod words;
mod windows_menu;
mod workspace;

#[cfg(feature = "desktop-acceptance")]
mod desktop_acceptance;

use velocity_screens::*;
type WorkspaceWindow = SearchBar;

const SEARCH_DELAY: Duration = Duration::from_millis(30);

#[derive(Default)]
struct SearchState {
    pending: Option<JoinHandle<()>>,
    pending_open: Option<bool>,
    page: Vec<SearchResultItem>,
    highlights: Vec<Vec<NameSpan>>,
    paths: Vec<PathBuf>,
    /// The archive of each path that lies in one.
    archives: HashMap<PathBuf, PathBuf>,
    marks: commands::Marks,
    total: Option<usize>,
    query: Option<SearchQuery>,
    snapshot_revision: Option<u64>,
    /// Finished renames and deletes that a search on its way may not know yet.
    settled: Vec<Vec<settled::Change>>,
    /// Rows of this snapshot that left the list. The next page still counts them.
    removed: usize,
}

impl SearchState {
    fn clear_rows(&mut self) {
        self.page.clear();
        self.highlights.clear();
        self.paths.clear();
        self.archives.clear();
    }

    /// The folder that a row stands for: itself, or the one that holds the file or its archive.
    fn folder(&self, id: i32) -> Option<PathBuf> {
        let (row, path) = self.page.get(id as usize).zip(self.paths.get(id as usize))?;
        if row.is_directory { return Some(path.clone()); }
        self.archives.get(path).unwrap_or(path).parent().map(Path::to_owned)
    }
}

/// How a file in an archive is listed, such as `photos.zip › `. The name of the file needs the room more.
fn archive_label(archive: &Path) -> String {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let count = name.chars().count();
    if count <= 18 { return format!("{name} › "); }
    let end: String = name.chars().skip(count - 7).collect();
    format!("{}…{end} › ", name.chars().take(10).collect::<String>().trim_end())
}

fn file_icon_category(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "ico" | "tif" | "tiff" | "avif") => "image",
        Some("pdf") => "pdf",
        Some("doc" | "docx" | "odt") => "document",
        Some("xlsx" | "xls" | "csv") => "sheet",
        Some("zip" | "rar" | "7z" | "gz" | "tar") => "archive",
        Some("mp3" | "wav" | "flac" | "ogg" | "m4a") => "audio",
        Some("mp4" | "mkv" | "mov" | "webm" | "avi") => "media",
        Some("ppt" | "pptx" | "odp") => "slides",
        Some("exe" | "msi" | "lnk" | "scr" | "appref-ms") => "app",
        Some("html" | "css" | "js" | "ts" | "tsx" | "jsx" | "py" | "rs" | "c" | "h" | "cpp" | "cs" | "java" | "go" | "json" | "xml" | "toml" | "yaml" | "yml" | "sql" | "sh" | "ps1" | "bat" | "cmd") => "code",
        _ => "",
    }
}

fn plural(count: usize, one: &str) -> String {
    format!("{} {one}{}", grouped(&count.to_string()), if count == 1 { "" } else { "s" })
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{:.1} {}", size, UNITS[unit])
    }
}

/// The short date and time as chosen in Windows, like File Explorer shows them.
fn format_timestamp(unix_secs: u64) -> String {
    use chrono::{DateTime, Local};
    static PATTERN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        let ask = |what| {
            let mut text = [0u16; 80];
            let length = unsafe {
                windows_sys::Win32::Globalization::GetLocaleInfoEx(std::ptr::null(), what, text.as_mut_ptr(), text.len() as i32)
            };
            String::from_utf16_lossy(&text[..(length.max(1) - 1) as usize])
        };
        use windows_sys::Win32::Globalization::{LOCALE_SSHORTDATE, LOCALE_SSHORTTIME};
        date_pattern(&ask(LOCALE_SSHORTDATE))
            .zip(date_pattern(&ask(LOCALE_SSHORTTIME)))
            .map_or_else(|| "%Y-%m-%d %H:%M".into(), |(date, time)| format!("{date} {time}"))
    });
    DateTime::from_timestamp(unix_secs as i64, 0)
        .map(|dt| dt.with_timezone(&Local).format(pattern).to_string())
        .unwrap_or_default()
}

/// Turns a Windows pattern such as `dd-MM-yyyy` or `h:mm tt` into one for chrono.
fn date_pattern(windows: &str) -> Option<String> {
    let mut made = String::new();
    let mut quoted = false;
    let letters: Vec<char> = windows.chars().collect();
    let mut at = 0;
    while at < letters.len() {
        let letter = letters[at];
        let count = if letter == '\'' { 1 } else { letters[at..].iter().take_while(|next| **next == letter).count() };
        at += count;
        if letter == '\'' {
            quoted = !quoted;
            continue;
        }
        if quoted || !letter.is_ascii_alphabetic() {
            made.extend(std::iter::repeat_n(if letter == '%' { "%%".to_owned() } else { letter.to_string() }, count));
            continue;
        }
        made.push_str(match (letter, count) {
            ('d', 1) => "%-d",
            ('d', 2) => "%d",
            ('d', 3) => "%a",
            ('d', _) => "%A",
            ('M', 1) => "%-m",
            ('M', 2) => "%m",
            ('M', 3) => "%b",
            ('M', _) => "%B",
            ('y', 1 | 2) => "%y",
            ('y', _) => "%Y",
            ('H', 1) => "%-H",
            ('H', _) => "%H",
            ('h', 1) => "%-I",
            ('h', _) => "%I",
            ('m', 1) => "%-M",
            ('m', _) => "%M",
            ('s', _) => "%S",
            ('t', _) => "%p",
            _ => return None,
        });
    }
    (!made.is_empty()).then_some(made)
}

#[test]
fn dates_follow_the_windows_pattern() {
    let shown = |date: &str| date_pattern(date).unwrap();
    assert_eq!(shown("dd-MM-yyyy"), "%d-%m-%Y");
    assert_eq!(shown("M/d/yy"), "%-m/%-d/%y");
    assert_eq!(shown("d 'de' MMM yyyy"), "%-d de %b %Y");
    assert_eq!(shown("h:mm tt"), "%-I:%M %p");
    assert!(date_pattern("").is_none() && date_pattern("gg yyyy").is_none());
    assert!(!format_timestamp(1_700_000_000).contains('%') && format_timestamp(1_700_000_000).contains("23"));
}

fn depends_on_details(query: &SearchQuery) -> bool {
    query.rank != velocity_core::index_provider::Ranking::Name
        || ["modified:", "size:", "sort:"].iter().any(|filter| query.text.to_ascii_lowercase().contains(filter))
}

fn show_result_count(ui: &SearchBar, state: &SearchState) {
    let shown = state.page.len();
    let suggestions = !state.highlights.is_empty();
    let summary = match state.total {
        _ if suggestions && shown == 1 => "1 suggestion".into(),
        _ if suggestions => format!("{shown} suggestions"),
        Some(total) if total > shown => format!("{shown} of {total} results"),
        None => format!("{shown} shown"),
        _ if shown == 1 => "1 result".into(),
        _ => format!("{shown} results"),
    };
    ui.set_result_summary(summary.into());
    if !ui.get_native_backend() {
        let state = if state.total.is_some() { "Connected" } else { "Connected · Result count unavailable" };
        ui.set_coverage(format!("{} · {state}", ui.get_backend_name()).into());
    }
    ui.set_position_total(
        if suggestions { Some(shown) } else { state.total }.map(|total| total.to_string()).unwrap_or_default().into(),
    );
}

fn show_page(ui: &SearchBar, state: &SearchState, selection: Option<usize>) {
    show_result_count(ui, state);
    ui.set_page_selection(selection.map_or(-1, |index| index as i32));
    ui.set_suggestion_highlights(ModelRc::new(VecModel::from(
        state.highlights.iter().map(|spans| SuggestionHighlights {
            spans: ModelRc::new(VecModel::from(spans.iter().map(|span| HighlightedText {
                text: span.text.as_str().into(),
                matched: span.matched,
            }).collect::<Vec<_>>())),
        }).collect::<Vec<_>>(),
    )));
    ui.set_search_results(ModelRc::new(VecModel::from(state.page.clone())));
    commands::paint_search_marks(ui, state);
}

fn update_page(
    ui: &SearchBar,
    state: &mut SearchState,
    results: SearchResults,
    offset: usize,
    selection: Option<usize>,
) {
    state.snapshot_revision = results.snapshot_revision;
    state.total = results.total_count;
    ui.set_event_coverage(results.observed.iter().map(|window| {
        format!("{} observed {} to {}", window.root.display(), format_timestamp(window.from), format_timestamp(window.through))
    }).collect::<Vec<_>>().join("\n").into());
    ui.set_can_load_more(
        results.partial && results.snapshot_revision.is_some() && !results.results.is_empty(),
    );
    if offset == 0 {
        state.clear_rows();
        state.removed = 0;
    }
    // A row may have left the list while this page was on its way.
    let first = state.page.len();
    for (index, result) in results.results.into_iter().enumerate() {
        let suggested = !result.suggested_name.is_empty();
        let label = result.archive.as_deref().map(archive_label).unwrap_or_default();
        if suggested {
            let label = (!label.is_empty()).then(|| NameSpan { text: label.clone(), matched: false });
            state.highlights.push(label.into_iter().chain(result.suggested_name).collect());
        }
        state.page.push(SearchResultItem {
            id: (first + index) as i32,
            category: file_icon_category(&result.path).into(),
            name: (label + &result.name).into(),
            archived: result.archive.is_some(),
            suggested,
            match_note: result.event.map(|event| {
                let action = match event.kind {
                    velocity_core::index_provider::FileEventKind::Appeared => "Appeared",
                    velocity_core::index_provider::FileEventKind::Renamed => "Renamed",
                };
                format!("{action} · {}", format_timestamp(event.at))
            }).or_else(|| result.previous_name.map(|name| format!("Previously named {name}"))).unwrap_or_default().into(),
            path: result.path.to_string_lossy().into_owned().into(),
            location: result
                .path
                .parent()
                .unwrap_or(&result.path)
                .to_string_lossy()
                .into_owned()
                .into(),
            place: "".into(),
            size: if result.is_directory {
                "".into()
            } else {
                result.size.map(format_bytes).unwrap_or_else(|| "Unknown size".into()).into()
            },
            modified: result
                .modified
                .map(format_timestamp)
                .unwrap_or_else(|| "Unknown".into())
                .into(),
            is_directory: result.is_directory,
        });
        if let Some(archive) = result.archive { state.archives.insert(result.path.clone(), archive); }
        state.paths.push(result.path);
    }
    locations::label_locations(&mut state.page, &state.paths);
    state.keep_shown_marks();
    show_page(ui, state, selection);
}

/// Add the line that matched to rows found by their contents.
async fn show_excerpts(
    (weak, state): (slint::Weak<SearchBar>, Arc<Mutex<SearchState>>),
    generation: i32,
    phrases: Vec<String>,
    paths: Vec<(PathBuf, Option<PathBuf>)>,
    start: usize,
    close: bool,
) {
    let Some(phrase) = phrases.into_iter().next() else { return };
    let found = content_index::excerpts(paths, phrase, close).await;
    let _ = weak.upgrade_in_event_loop(move |ui| {
        if ui.get_search_generation() != generation { return; }
        let mut state = state.lock().unwrap();
        let rows = ui.get_search_results();
        for (index, path, excerpt) in found {
            // Rows that left the list move the ones after them.
            let expected = Some(start + index).filter(|index| state.paths.get(*index) == Some(&path));
            let Some(index) = expected.or_else(|| state.paths.iter().position(|item| *item == path)) else { continue };
            let Some(row) = state.page.get_mut(index) else { continue };
            row.match_note = excerpt.into();
            rows.set_row_data(index, row.clone());
        }
    });
}

fn receive_page(
    ui: &SearchBar,
    state: &mut SearchState,
    results: VelocityResult<SearchResults>,
    refresh_limit: Option<usize>,
) {
    ui.set_searching(false);
    ui.set_refreshing(false);
    match results {
        Ok(mut results) => {
            let gone = state.catch_up(&mut results);
            let is_suggestion = results.results.first().is_some_and(|row| !row.suggested_name.is_empty());
            let mut selection = (!is_suggestion).then_some(0);
            if let Some(limit) = refresh_limit {
                // Resolve against the selection at delivery. The user can navigate while refreshing.
                if !is_suggestion || !state.highlights.is_empty() {
                    if let Some(path) = state.paths.get(ui.get_detail().id as usize) {
                        selection = results.results.iter().position(|item| item.path == *path);
                    } else if ui.get_selection_lost() {
                        selection = None;
                    }
                }
                ui.set_selection_lost(selection.is_none());
                // Newer files can push a chosen row past the old end of the list.
                let marked = if state.marks.count() == 0 { None } else {
                    results.results.iter().rposition(|item| state.marks.contains(&item.path))
                };
                let retain = limit.max(selection.max(marked).map_or(0, |index| index + 1));
                results.results.truncate(retain);
                results.partial |= results.total_count.is_some_and(|total| total > retain);
            }
            ui.set_page_refreshed(refresh_limit.is_some());
            update_page(ui, state, results, 0, selection);
            state.removed = settled::before(&gone, state.page.len());
            ui.set_page_refreshed(false);
        }
        Err(err) if refresh_limit.is_some() && !state.page.is_empty() && ui.get_event_coverage().is_empty() => {
            error!("Could not refresh search results: {err}");
            ui.set_status_text(format!("Could not refresh results: {err}").into());
        }
        Err(err) => {
            if !ui.get_event_coverage().is_empty() {
                ui.set_event_coverage("".into());
                state.clear_rows();
                state.total = None;
                state.snapshot_revision = None;
                ui.set_can_load_more(false);
                show_page(ui, state, None);
            }
            error!("Search failed: {err}");
            ui.set_failed(true);
            let invalid_query = matches!(err, VelocityError::InvalidQuery(_));
            ui.set_search_retry(
                !invalid_query && (!ui.get_native_backend() || ui.get_index_needs_retry()),
            );
            ui.set_status_text(
                if let VelocityError::InvalidQuery(message) = &err {
                    message.clone()
                } else {
                    format!("{} · {err}", ui.get_backend_name())
                }
                .into(),
            );
        }
    }
}

/// Adds thousands separators to a string of digits.
fn grouped(digits: &str) -> String {
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// What the window asks for besides the rows of its folder list.
const ADD_FOLDER: i32 = -1;
const LEAVE_OUT: i32 = -2;
const SEARCH_DRIVES: i32 = -3;

fn coverage_text(status: &NativeStatus) -> String {
    if status.roots.is_empty() {
        return String::new();
    }
    let mut text = format!(
        "Native search · {} indexed",
        grouped(&status.indexed_entries.to_string())
    );
    if status.paused {
        text.push_str(if status.searchable {
            " · Paused · Showing last index"
        } else {
            " · Paused"
        });
    } else if status.background_delayed && status.searchable {
        text.push_str(" · Low-impact indexing · Showing last index");
    } else if status.scanning && status.searchable {
        text.push_str(" · Updating · Showing last index");
    }
    for root in &status.roots {
        let label = root_label(root);
        text.push_str(&format!("\n{} · {label}", root.root.display()));
        if root.ntfs.is_some() {
            text.push_str(" · NTFS snapshot");
        } else if root.state == RootState::Ready && root.detail.is_some() {
            text.push_str(" · Folder fallback");
        } else if root.state == RootState::Ready {
            text.push_str(" · Folder index");
        } else if let Some(detail) = &root.detail {
            text.push_str(&format!(" · {detail}"));
        }
        if root.skipped > 0 {
            text.push_str(&format!(" · {} skipped", root.skipped));
            if let Some((path, reason)) = root.examples.first() {
                text.push_str(&format!(" · {} ({reason})", path.display()));
            }
        }
    }
    text
}

fn root_label(root: &RootCoverage) -> String {
    let status = match root.state {
        RootState::Scanning => format!("scanning ({} entries)", root.entries),
        RootState::Ready => format!("ready ({} entries)", root.entries),
        RootState::AccessDenied => "access denied".into(),
        RootState::Unavailable => "unavailable".into(),
        RootState::Skipped => "excluded, nested or a reparse point".into(),
    };
    if root.paused { format!("Paused · {status}") } else { status }
}

fn empty_search_scope(status: &NativeStatus) -> String {
    use std::fmt::Write;
    let mut scope = String::new();
    for root in &status.roots {
        if !scope.is_empty() { scope.push('\n'); }
        let _ = write!(scope, "{} · {}", root.root.display(), root_label(root));
    }
    scope
}

#[derive(Debug)]
enum OpenError {
    Missing,
    Other(String),
}

fn open_path(path: &Path) -> Result<(), OpenError> {
    if !path.is_absolute() {
        return Err(OpenError::Other("Result has no absolute path".into()));
    }
    // The search walk-through checks what would open without starting other programs.
    #[cfg(feature = "desktop-acceptance")]
    if std::env::var_os("VELOCITY_SEARCH_TOUR").is_some() { return Ok(()); }
    shell_open(path.as_os_str())
}

fn shell_open(target: &std::ffi::OsStr) -> Result<(), OpenError> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }
    let wide: Vec<u16> = target.encode_wide().chain(Some(0)).collect();
    let status = unsafe {
        ShellExecuteW(
            0,
            std::ptr::null(),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if status > 32 {
        Ok(())
    } else if matches!(status, 2 | 3) {
        Err(OpenError::Missing)
    } else {
        Err(OpenError::Other(format!("Could not open item (Windows error {status})")))
    }
}

/// Closes Velocity, unless files are still being copied. Those are shown first.
fn quit(ui: SearchBar) {
    if ui.global::<FileDesk>().invoke_may_quit() {
        let _ = slint::quit_event_loop();
    } else {
        tour::close(&ui);
        show_window(ui);
    }
}

fn main() -> VelocityResult<()> {
    libraries::from_windows_only();
    #[cfg(feature = "desktop-acceptance")]
    if workspace_picker::native_host() { return Ok(()); }
    if file_requests::guard() { return Ok(()); }
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--preview-worker")) {
        return preview::run_worker(args).map_err(|error| VelocityError::Config(error.to_string()));
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(windows_menu::START)) {
        windows_menu::run();
    }
    if explorer_menu::dispatch().map_err(|error| VelocityError::Config(error.to_string()))? {
        return Ok(());
    }
    #[cfg(feature = "desktop-acceptance")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--picker-enabled")) {
        workspace_picker::report_mode();
        return Ok(());
    }
    let startup = integration::dispatch().map_err(|e| VelocityError::Config(e.to_string()))?;
    if matches!(startup, integration::Startup::Handled) {
        return Ok(());
    }
    // Velopack calls these hooks synchronously and continues once we exit.
    // Launching Velocity never checks, downloads or applies a package.
    let hook = std::env::args_os().nth(1);
    if hook.as_deref() == Some(std::ffi::OsStr::new("--veloapp-uninstall")) {
        explorer_menu::uninstall();
        options::uninstall();
        app_icon::uninstall();
        default_explorer::uninstall();
    }
    if matches!(
        hook.as_deref().and_then(std::ffi::OsStr::to_str),
        Some("--veloapp-install" | "--veloapp-obsolete" | "--veloapp-updated" | "--veloapp-uninstall")
    ) {
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| if cfg!(debug_assertions) {
                    "velocity=debug,info".into()
                } else {
                    "warn".into()
                }),
        )
        .init();

    if update::begin().unwrap_or_else(|error| {
        tracing::warn!(%error, "Could not look for another Velocity");
        false
    }) {
        return Ok(());
    }

    // Child processes launched through the shell can inherit our working directory.
    // Keep installed launches outside the directory the updater replaces.
    let temporary_folder = config_recovery::temporary_folder();
    let temporary = temporary_folder.is_some();
    #[cfg(feature = "desktop-acceptance")]
    workspace_picker::init(temporary_folder.as_deref());
    #[cfg(feature = "desktop-acceptance")]
    let trial_folder = temporary_folder.clone();
    let portable = if temporary {
        false
    } else {
        let settings_directory = Config::settings_directory()?;
        let portable = std::env::current_exe()?.parent() == Some(settings_directory.as_path());
        if !portable {
            std::env::set_current_dir(settings_directory)?;
        }
        portable
    };
    let config = if let Some(folder) = temporary_folder {
        let mut config = Config::default();
        config.search.roots.push(folder);
        config
    } else {
        match Config::load() {
            Ok(config) => config,
            Err(err) => return config_recovery::show(err),
        }
    };
    if config.ui.software_renderer && std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("software".into())
            .select()?;
    }
    let max_results = config.ui.max_results;
    let folder_settings;
    let client_label;
    let mut setup_message = String::new();
    let (provider, native): (Arc<dyn IndexProvider>, _) = match config.search.backend {
        SearchBackend::Everything => {
            #[cfg(feature = "everything")]
            {
                folder_settings = None;
                let adapter = EverythingCliAdapter::new(std::env::var_os("VELOCITY_ES_PATH").map(PathBuf::from));
                client_label = Some(format!("Everything CLI · {}", adapter.client_path().display()));
                (
                    Arc::new(adapter),
                    None,
                )
            }
            #[cfg(not(feature = "everything"))]
            return Err(VelocityError::Config(
                "Everything comparison requires a build with --features everything".into(),
            ));
        }
        SearchBackend::Native => {
            client_label = None;
            let mut roots = config.search.roots;
            if config.drives.enabled {
                roots.extend(
                    config
                        .drives
                        .drives
                        .iter()
                        .map(|drive| PathBuf::from(format!("{drive}\\"))),
                );
            }
            let settings = (!temporary).then(|| folder_setup::settings_path("search-folder.toml")).transpose()?;
            let saved = settings.as_deref().map(folder_setup::load).transpose().unwrap_or_else(|err| {
                tracing::warn!(%err, "Could not load the saved search folders");
                setup_message = "The list of folders to leave out could not be read. Every folder is searched.".into();
                Default::default()
            }).unwrap_or_default();
            // A test may only look at its own files.
            let automatic = !temporary && !config.search.only_roots && !cfg!(feature = "desktop-acceptance");
            let drives = if automatic { workspace::devices::built_in_drives() } else { Vec::new() };
            let plan = saved.plan(&roots, &drives);
            let low_impact = saved.low_impact.unwrap_or(config.indexing.low_impact);
            folder_settings = Some((settings, roots, drives, saved));
            let native = FolderProvider::new(
                plan.roots,
                if config.excludes.enabled {
                    &config.excludes.patterns
                } else {
                    &[]
                },
            )?.with_automatic_scope(&plan.scope).with_low_impact(low_impact);
            let native = match std::env::var_os("LOCALAPPDATA").filter(|_| !temporary) {
                Some(local) => native.with_saved_lists(PathBuf::from(local).join("Velocity").join("folders")),
                None => native,
            };
            let native = Arc::new(if config.search.ntfs_snapshots && !temporary {
                let preferred = quick_access::QuickAccess::preferred_startup_path(&folder_setup::settings_path("history.toml")?);
                let native = native.with_ntfs_snapshots(velocity_native::ntfs::DEFAULT_BATCH_BYTES)
                    .with_preferred_startup_path(preferred);
                if let Some(local_data) = std::env::var_os("LOCALAPPDATA") {
                    native.with_snapshot_cache(
                        PathBuf::from(local_data).join("Velocity").join("index"),
                    )
                } else {
                    native
                }
            } else {
                native
            });
            (native.clone(), Some(native))
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let ui = SearchBar::new()?;
    if !temporary {
        runtime.spawn_blocking(archives::tree::sweep);
    }
    let shelf_settings = (!temporary)
        .then(|| folder_setup::settings_path("shelf.toml"))
        .transpose()?;
    shelf::initialize(runtime.handle().clone(), shelf_settings)
        .map_err(|error| VelocityError::Config(error.to_string()))?;
    bookmarks::configure((!temporary).then(|| folder_setup::settings_path("web-bookmarks.toml")).transpose()?);
    let download_settings = (!temporary)
        .then(|| folder_setup::settings_path("download-reminders.toml"))
        .transpose()?;
    downloads::initialize(runtime.handle().clone(), download_settings)
        .map_err(|error| VelocityError::Config(error.to_string()))?;
    disk_usage::initialize(runtime.handle().clone())?;
    properties::initialize(runtime.handle().clone())?;
    let discovery_settings = (!temporary)
        .then(|| folder_setup::settings_path("discovery.toml"))
        .transpose()?;
    discovery::initialize(runtime.handle().clone(), discovery_settings)
        .map_err(|error| VelocityError::Config(error.to_string()))?;
    let find = ui.as_weak();
    ui.on_find_in_files(move || {
        if let Some(ui) = find.upgrade() {
            discovery::open(ui.get_dark());
        }
    });
    let command_settings = (!temporary).then(|| folder_setup::settings_path("command-shortcuts.toml")).transpose()?;
    let commands = commands::Commands::new(command_settings);
    let command_hotkey = commands.clone();
    ui.on_command_hotkey_changed(move |key| command_hotkey.global_shortcut(key.as_str()));
    preview::layout::open((!temporary).then(|| folder_setup::settings_path("preview-layout.toml")).transpose()?);
    let workspace_settings = (!temporary).then(|| folder_setup::settings_path("workspaces.toml")).transpose()?;
    workspace::folder_tools::configure((!temporary).then(|| folder_setup::settings_path("folder-views-and-filters.toml")).transpose()?);
    // The files tour starts twice to check that settings come back.
    #[cfg(feature = "desktop-acceptance")]
    let workspace_settings = workspace_settings.or_else(|| {
        std::env::var_os("VELOCITY_WORKSPACE_FILE").filter(|_| !temporary).map(PathBuf::from)
    });
    ui.on_auto_document(|path| preview::auto_document(Path::new(path.as_str())));
    let browser = workspace::Browser::new(&ui, runtime.handle().clone(), provider.clone(), workspace_settings, commands.clone(), (config.ui.preview_enabled, config.ui.preview_max_size_mb));
    let indexed_workspace = browser.clone();
    let weak = ui.as_weak();
    options::start(&ui, (!temporary).then(|| folder_setup::settings_path("appearance.toml")).transpose()?, &config.ui.theme);
    let _appearance = desktop_appearance::watch(move |appearance| {
        options::windows_changed(appearance.dark);
        if let Some(ui) = weak.upgrade() { appearance.apply(&ui.global::<Theme>()); }
        bookmarks::refresh_theme();
        workspace::for_each_detached(|ui| appearance.apply(&ui.global::<Theme>()));
        workspace::quick::apply_appearance(appearance);
    });
    ui.on_workspace_theme_changed(move |dark| {
        workspace::for_each_detached(|window| window.set_dark(dark));
    });
    let backend = client_label.unwrap_or_else(|| provider.capabilities().name);
    ui.set_hotkey_hint(config.hotkey.hotkey_hint().into());
    ui.set_backend_name(backend.clone().into());
    ui.set_native_backend(native.is_some());
    query_help::wire(&ui);
    calendar::wire(&ui);
    let assist = assist::Assist::wire(
        &ui,
        native.clone(),
        (!temporary && native.is_some()).then(|| folder_setup::settings_path("search-preferences.toml")).transpose()?,
    );
    let store = |name: &str| std::env::var_os("LOCALAPPDATA").filter(|_| !temporary)
        .map(|local| PathBuf::from(local).join("Velocity").join(name));
    let archived = native.clone().map(|native| {
        let settings = (!temporary).then(|| folder_setup::settings_path("archive-projects.toml")).transpose()?;
        Ok::<_, VelocityError>(archives::index::ArchiveIndex::open(native, settings, store("archives")))
    }).transpose()?;
    archives::index::wire(&ui, archived.clone());
    let content = native.clone().map(|native| {
        let settings = (!temporary).then(|| folder_setup::settings_path("content-search.toml")).transpose()?;
        Ok::<_, VelocityError>(content_index::ContentIndex::open(native, settings, store("content"), archived.clone()))
    }).transpose()?;
    content_index::wire(&ui, content.clone());
    query_help::update(&ui, "", &assist, None);
    if temporary {
        ui.set_index_message("Temporary search session · Folder changes apply until you quit".into());
    }
    ui.set_next_page_label(format!("Show next {max_results}").into());
    let needs_folder = native.as_ref().is_some_and(|native| native.status().roots.is_empty());
    ui.set_needs_folder(needs_folder);
    ui.set_setup_message(setup_message.into());
    if !needs_folder {
        ui.set_coverage(format!("{backend} · Starting").into());
    }
    let state = Arc::new(Mutex::new(SearchState::default()));
    // Home, the index and folder tabs use one native window and one command palette.
    let home = ui.as_weak();
    ui.on_home_requested(move || {
        if let Some(ui) = home.upgrade() {
            ui.invoke_show_home();
        }
    });
    let home_browser = browser.clone();
    let weak = ui.as_weak();
    ui.on_open_home_folder(move |name| {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(path) = workspace::home_folder(name.as_str()) {
            ui.set_quick_message("".into());
            home_browser.open_tab(&ui, path, ui.get_dark());
        } else {
            ui.set_quick_message(format!("Could not open {name}. Check the folder location and permissions.").into());
        }
    });
    browser.wire_search_menu(&ui, state.clone());
    commands::wire_search(&ui, commands.clone(), state.clone(), runtime.handle().clone(), browser.clone());
    let session_browser = browser.clone();
    let weak = ui.as_weak();
    ui.on_show_browsing_workspace(move || {
        if let Some(ui) = weak.upgrade() {
            session_browser.show_sessions(&ui, ui.get_dark(), ui.get_query_text().as_str());
        }
    });
    let weak = ui.as_weak();
    ui.on_return_to_search(move || {
        if let Some(ui) = weak.upgrade() {
            if ui.window().is_visible() {
                ui.invoke_focus_search();
            } else {
                show_window(ui);
            }
        }
    });
    let weak = ui.as_weak();
    let full_size = std::cell::Cell::new(None);
    ui.on_toggle_compact(move || {
        let Some(ui) = weak.upgrade() else { return };
        let window = ui.window();
        if let Some((size, maximized)) = full_size.take() {
            ui.set_compact_mode(false);
            window.set_size(size);
            window.set_maximized(maximized);
        } else {
            full_size.set(Some((window.size(), window.is_maximized())));
            window.set_maximized(false);
            ui.set_compact_mode(true);
            ui.invoke_focus_search();
            window.set_size(slint::LogicalSize::new(640., 420.));
        }
    });
    let browser_state = state.clone();
    let weak = ui.as_weak();
    let result_browser = browser.clone();
    ui.on_browse_result(move |id| {
        let path = {
            let state = browser_state.lock().unwrap();
            let index = id as usize;
            state.page.get(index).filter(|row| row.is_directory)
                .and_then(|_| state.paths.get(index)).cloned()
        };
        if let (Some(path), Some(ui)) = (path, weak.upgrade()) {
            result_browser.open_tab(&ui, path, ui.get_dark());
        }
    });
    ui.set_preview_enabled(config.ui.preview_enabled);
    let preview_timing = if config.ui.preview_enabled {
        let preview_state = state.clone();
        Some(preview::connect(&ui, &runtime, config.ui.preview_max_size_mb, move |id| {
            let state = preview_state.lock().unwrap();
            state.paths.get(id as usize).map(|path| (path.clone(), state.archives.get(path).cloned()))
        }))
    } else { None };

    let project_scope = project_search::wire(
        &ui,
        state.clone(),
        (!temporary && native.is_some()).then(|| folder_setup::settings_path("saved-searches.toml")).transpose()?,
        assist.clone(),
    );
    let weak = ui.as_weak();
    let folder_scope = project_scope.clone();
    ui.on_open_folder_scope(move || {
        let Some(ui) = weak.upgrade() else { return };
        project_search::set_scope(&ui, &folder_scope, Some(PathBuf::from(ui.get_open_folder().as_str())));
        ui.invoke_refresh_search();
    });
    let external_scope = project_scope.clone();
    let quick = native.as_ref().map(|provider| {
        let path = (!temporary).then(|| folder_setup::settings_path("history.toml")).transpose()?;
        Ok::<_, VelocityError>(quick_access::QuickAccess::wire(&ui, provider.clone(), state.clone(), runtime.handle().clone(), path))
    }).transpose()?;
    let launcher = quick.as_ref().map(|quick| launcher::Launcher::wire(&ui, quick.clone(), runtime.handle().clone()));

    let monitor = Rc::new(RefCell::new(None));
    if let Some(native) = &native {
        if !needs_folder {
            let _runtime = runtime.enter();
            *monitor.borrow_mut() = Some(native.start_monitor());
        }
    } else {
        let init_provider = provider.clone();
        let weak = ui.as_weak();
        runtime.spawn(async move {
            let result = init_provider.initialize().await;
            let _ = weak.upgrade_in_event_loop(move |ui| match result {
                Ok(()) => ui.set_coverage(format!("{} · Connected", ui.get_backend_name()).into()),
                Err(err) => {
                    error!("Search initialization failed: {err}");
                    ui.set_failed(true);
                    ui.set_search_retry(true);
                    ui.set_coverage(format!("{} · Unavailable", ui.get_backend_name()).into());
                    ui.set_status_text(err.to_string().into());
                }
            });
        });
    }
    let mut left_out: Option<Box<dyn Fn() -> Vec<PathBuf>>> = None;
    if let (Some(native), Some((settings, configured, drives, saved))) = (native.as_ref(), folder_settings) {
        let weak = ui.as_weak();
        let native = native.clone();
        let monitor = monitor.clone();
        let handle = runtime.handle().clone();
        let saved = Rc::new(RefCell::new(saved));
        ui.set_searches_drives(!drives.is_empty());
        let (listed, listed_drives) = (saved.clone(), drives.clone());
        left_out = Some(Box::new(move || listed.borrow().left_out(&listed_drives)));
        ui.set_low_impact_indexing(native.low_impact());
        let (mode_ui, mode_native, mode_settings, mode_saved) =
            (weak.clone(), native.clone(), settings.clone(), saved.clone());
        ui.on_toggle_low_impact(move || {
            let Some(ui) = mode_ui.upgrade() else { return };
            if ui.get_choosing_folder() { return; }
            let enabled = !mode_native.low_impact();
            let mut next = mode_saved.borrow().clone();
            next.low_impact = Some(enabled);
            let persisted = mode_settings.as_deref().map(|path| folder_setup::save(path, &next)).transpose();
            *mode_saved.borrow_mut() = next;
            mode_native.set_low_impact(enabled);
            ui.set_low_impact_indexing(enabled);
            if persisted.is_err() {
                ui.set_index_message("Low-impact indexing applies to this session. Velocity could not save the setting.".into());
            } else {
                ui.set_index_message("".into());
            }
        });
        ui.on_change_folder(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_choosing_folder() || ui.get_index_command_pending() || ui.get_pause_command_pending() {
                return;
            }
            ui.set_choosing_folder(true);
            let (weak, native, monitor, handle, settings) = (
                weak.clone(), native.clone(), monitor.clone(), handle.clone(), settings.clone(),
            );
            let configured = configured.clone();
            let saved = saved.clone();
            let drives = drives.clone();
            // The rows below the searched folders are the ones that are left out.
            let roots = native.status().roots;
            let removed = usize::try_from(index).ok().and_then(|index| roots.get(index)).map(|root| root.root.clone());
            let restored = usize::try_from(index).ok().and_then(|index| index.checked_sub(roots.len()))
                .and_then(|index| saved.borrow().left_out(&drives).into_iter().nth(index));
            slint::Timer::single_shot(Duration::ZERO, move || {
                let Some(ui) = weak.upgrade() else { return };
                let everything = index == SEARCH_DRIVES;
                let direct = if everything { Some(PathBuf::new()) } else { removed.or_else(|| restored.clone()) };
                let apply = move |ui: &SearchBar, outcome: Result<Option<PathBuf>, String>| {
                    let selected = match outcome {
                        Ok(selected) => selected,
                        Err(err) => {
                            ui.set_setup_message(format!("Could not open the folder picker: {err}").into());
                            None
                        }
                    };
                    let Some(folder) = selected else {
                        ui.set_choosing_folder(false);
                        ui.invoke_focus_search();
                        return;
                    };
                    let mut next = saved.borrow().clone();
                    if everything {
                        drives.iter().for_each(|drive| next.restore(drive));
                    } else if let Some(folder) = restored {
                        next.restore(&folder);
                    } else {
                        next.edit(folder, index == ADD_FOLDER);
                    }
                    let plan = next.plan(&configured, &drives);
                    if let Some(previous) = monitor.take() {
                        previous.abort();
                    }
                    // The provider serializes this change with an in-progress index publication.
                    let task = {
                        let native = native.clone();
                        handle.spawn(async move { native.replace_scope(plan.roots, Some(&plan.scope)).await })
                    };
                    let ui = ui.clone_strong();
                    let _ = slint::spawn_local(async move {
                        let result = task.await.map_err(|err| err.to_string()).and_then(|result| result.map_err(|err| err.to_string()));
                        ui.set_choosing_folder(false);
                        ui.set_setup_message("".into());
                        if let Err(err) = result {
                            ui.set_setup_message(err.into());
                        } else {
                            let persisted = settings.as_deref().map(|path| folder_setup::save(path, &next)).transpose();
                            *saved.borrow_mut() = next;
                            if persisted.is_err() {
                                ui.set_setup_message("The change applies to this session. Velocity could not save the folder settings.".into());
                            }
                            ui.set_needs_folder(native.status().roots.is_empty());
                            ui.invoke_refresh_search();
                        }
                        ui.set_coverage(coverage_text(&native.status()).into());
                        let _runtime = handle.enter();
                        *monitor.borrow_mut() = Some(native.start_monitor());
                        ui.invoke_focus_search();
                    });
                };
                match index {
                    SEARCH_DRIVES => apply(&ui, Ok(direct)),
                    LEAVE_OUT => folder_setup::pick(&ui, "Choose a folder to leave out of the search", true, apply),
                    ..=-1 => folder_setup::pick(&ui, "Choose a folder to search", true, apply),
                    _ => apply(&ui, Ok(direct)),
                }
            });
        });
    }

    let callback_state = state.clone();
    let weak = ui.as_weak();
    let handle = runtime.handle().clone();
    let search_provider = provider.clone();
    let first_paint = Arc::new(Mutex::new(None::<(i32, Instant)>));
    let render_time = first_paint.clone();
    #[cfg(feature = "desktop-acceptance")]
    let acceptance = desktop_acceptance::Run::from_env(native.as_ref())?;
    #[cfg(feature = "desktop-acceptance")]
    let paint_observer = acceptance.clone();
    let paint_window = ui.as_weak();
    let rendering_notifier = ui.window().set_rendering_notifier(move |state, _| {
        if matches!(state, slint::RenderingState::AfterRendering) {
            reveal::drawn();
            file_requests::step("frame");
            if let Some((generation, edited)) = render_time.lock().unwrap().take() {
                debug!(
                    generation,
                    elapsed_us = edited.elapsed().as_micros(),
                    "First search page painted"
                );
            }
            if let Some(ui) = paint_window.upgrade() {
                if let Some(timing) = &preview_timing { timing.after_rendering(&ui); }
                #[cfg(feature = "desktop-acceptance")]
                {
                    if ui.get_browsing() { desktop_acceptance::record_workspace_frame(); }
                    if let Some(observer) = &paint_observer { observer.after_rendering(&ui); }
                    if ui.get_preview_open() { desktop_acceptance::record_preview_frame(&ui); }
                }
            }
        }
    });
    let paint_supported = rendering_notifier.is_ok();
    if let Err(err) = rendering_notifier {
        #[cfg(feature = "desktop-acceptance")]
        if acceptance.is_some() {
            return Err(VelocityError::Config(format!(
                "Desktop acceptance requires a renderer with paint notifications: {err:?}"
            )));
        }
        debug!(?err, "First-paint timing unavailable with this renderer");
    } else {
        glass::can_draw();
        options::repaint();
    }
    let refresh_paint = first_paint.clone();
    #[cfg(feature = "desktop-acceptance")]
    let typing_run = acceptance.clone();
    let (settled, settled_assist, settled_scope) = (ui.as_weak(), assist.clone(), project_scope.clone());
    ui.on_filters_settled(move || {
        let Some(ui) = settled.upgrade() else { return };
        let here = settled_scope.borrow().clone()
            .or_else(|| Some(PathBuf::from(ui.get_open_folder().as_str())).filter(|path| path.is_absolute()));
        query_help::settle(&ui, &settled_assist, here.as_deref());
    });
    let search_assist = assist.clone();
    let search_content = content.clone();
    ui.on_search_requested(move |text, refresh| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_latest_pdf(false);
        let launcher_text = launcher.as_ref().and_then(|_| text.trim_start().strip_prefix('>'));
        let here = project_scope.borrow().clone()
            .or_else(|| Some(PathBuf::from(ui.get_open_folder().as_str())).filter(|path| path.is_absolute()));
        if !refresh {
            query_help::update(&ui, if launcher_text.is_some() { "" } else { text.as_str() }, &search_assist, here.as_deref());
        }
        let edited = Instant::now();
        let generation = ui.get_search_generation().wrapping_add(1);
        ui.set_search_generation(generation);
        *first_paint.lock().unwrap() = None;
        let mut state = callback_state.lock().unwrap();
        if let Some(job) = state.pending.take() {
            job.abort();
        }
        state.pending_open = None;
        state.settled.clear();
        let refresh_limit = refresh.then(|| state.page.len().max(max_results));
        if !refresh {
            state.clear_rows();
            state.marks = commands::Marks::default();
            commands::paint_search_marks(&ui, &state);
            state.total = None;
            state.query = None;
            state.snapshot_revision = None;
            ui.set_search_results(ModelRc::default());
            ui.set_suggestion_highlights(ModelRc::default());
            ui.set_result_summary("".into());
            ui.set_event_coverage("".into());
            ui.set_can_load_more(false);
            ui.set_loading_next_page(false);
            ui.set_selection_lost(false);
        }
        ui.set_failed(false);
        ui.set_search_retry(false);
        ui.set_launcher_view(launcher_text.is_some());
        if let Some((launcher, query)) = launcher.as_ref().zip(launcher_text) {
            ui.set_refreshing(false);
            ui.set_status_text("".into());
            launcher.search(&ui, query, generation);
            return;
        }
        let latest_pdf = ui.get_native_backend() && project_scope.borrow().is_none()
            && ui.get_visual_filters().is_empty() && ui.get_result_filter() != 2
            && plain_search::latest_pdf_request(text.as_str());
        ui.set_latest_pdf(latest_pdf);
        if ui.get_needs_folder() && !latest_pdf {
            ui.set_searching(false);
            ui.set_refreshing(false);
            ui.set_status_text("".into());
            return;
        }
        let text = text.trim();
        let scope = project_scope.borrow().clone();
        let understood = ui.get_native_backend()
            .then(|| assist::understand(text, here.as_deref(), search_assist.exact(text)).query);
        let text = understood.as_deref().unwrap_or(text);
        let effective_query = query_help::combine(text, &ui.get_visual_filters());
        if effective_query.chars().count() < 2 && (scope.is_none() || !effective_query.is_empty()) {
            ui.set_status_text(
                if text.is_empty() {
                    ""
                } else {
                    "Type at least two characters"
                }
                .into(),
            );
            ui.set_searching(false);
            ui.set_refreshing(false);
            if text.is_empty() { ui.invoke_refresh_quick(); }
            return;
        }
        ui.set_searching(!refresh);
        ui.set_refreshing(refresh);
        if !refresh {
            ui.set_status_text("Searching…".into());
        }
        let query = SearchQuery {
            scope,
            text: effective_query,
            max_results,
            offset: 0,
            roots: search_assist.roots(),
            rank: search_assist.rank(),
            only: None,
            close: 0,
            inside: true,
            kind: match ui.get_result_filter() {
                1 => SearchKind::Files,
                2 => SearchKind::Folders,
                _ => SearchKind::All,
            },
        };
        state.query = Some(query.clone());
        let mut query = query;
        if let Some(limit) = refresh_limit {
            // A selected row near the page boundary can move down as new matches arrive.
            query.max_results = limit.saturating_add(max_results);
        }
        let provider = search_provider.clone();
        let weak = weak.clone();
        let content = search_content.clone();

        let result_state = callback_state.clone();
        let first_paint = first_paint.clone();
        #[cfg(feature = "desktop-acceptance")]
        let delay = typing_run
            .as_ref()
            .map_or(SEARCH_DELAY, |run| run.search_delay());
        #[cfg(not(feature = "desktop-acceptance"))]
        let delay = SEARCH_DELAY;
        #[cfg(feature = "desktop-acceptance")]
        let progressive = typing_run.as_ref().is_none_or(|run| run.progressive_search());
        #[cfg(not(feature = "desktop-acceptance"))]
        let progressive = true;
        state.pending = Some(handle.spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let phrases = content_index::phrases(&query.text);
            if let Some(content) = content.filter(|_| !phrases.is_empty()) {
                if let Some(found) = content.find(phrases.clone()).await {
                    query.only = Some(found.files);
                    query.close = found.close;
                }
                // Later pages use the same files.
                if let Some(shown) = result_state.lock().unwrap().query.as_mut().filter(|shown| shown.text == query.text) {
                    shown.only = query.only.clone();
                    shown.close = query.close;
                }
            }
            let close = query.close > 0;
            let excerpts = (weak.clone(), result_state.clone());
            let count_target = (weak.clone(), result_state.clone());
            let deliver_page = move |outcome, complete| {
                let (weak, result_state, first_paint) = (weak.clone(), result_state.clone(), first_paint.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    // Aborting the task cannot retract a completion already queued on the UI thread.
                    if ui.get_search_generation() != generation {
                        return;
                    }
                    ui.set_status_text("".into());
                    let open = {
                        let mut state = result_state.lock().unwrap();
                        if complete { state.pending = None; }
                        let open = state.pending_open.take();
                        receive_page(&ui, &mut state, outcome, refresh_limit);
                        // Paging can start as soon as the exact count arrives.
                        if !complete { ui.set_can_load_more(false); }
                        open
                    };
                    if let Some(first) = ui.get_search_results().row_data(0) {
                        if paint_supported && ui.window().is_visible() {
                            *first_paint.lock().unwrap() = Some((generation, edited));
                        }
                        debug!(
                            generation,
                            elapsed_us = edited.elapsed().as_micros(),
                            "First search page delivered to UI"
                        );
                        if let Some(parent) = open.filter(|_| !first.suggested && ui.window().is_visible()) {
                            if parent {
                                ui.invoke_result_opened_folder(first.id);
                            } else {
                                ui.invoke_result_opened(first.id);
                            }
                        }
                    }
                });
            };
            let outcome = if latest_pdf {
                tokio::task::spawn_blocking(plain_search::latest_downloaded_pdf)
                    .await
                    .map_err(|err| VelocityError::IndexProvider(err.to_string()))
                    .and_then(|page| page)
                    .map(SearchCompletion::Page)
            } else if progressive && refresh_limit.is_none() {
                let first = deliver_page.clone();
                provider.search_progressive(query, Box::new(move |page| first(Ok(page), false))).await
            } else {
                provider.search(query).await.map(SearchCompletion::Page)
            };
            match outcome {
                Ok(SearchCompletion::Page(page)) => {
                    let paths = page.results.iter().map(|row| (row.path.clone(), row.archive.clone())).collect();
                    deliver_page(Ok(page), true);
                    show_excerpts(excerpts, generation, phrases, paths, 0, close).await;
                }
                Err(error) => deliver_page(Err(error), true),
                Ok(SearchCompletion::Count { revision, total }) => {
                    let (weak, result_state) = count_target;
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = weak.upgrade() else { return };
                        if ui.get_search_generation() != generation { return; }
                        let mut state = result_state.lock().unwrap();
                        if state.snapshot_revision != Some(revision) { return; }
                        state.pending = None;
                        let total = total.saturating_sub(state.removed);
                        state.total = Some(total);
                        show_result_count(&ui, &state);
                        ui.set_can_load_more(total > state.page.len());
                        debug!(generation, elapsed_us = edited.elapsed().as_micros(), total, "Exact search count delivered to UI");
                    });
                }
            }
        }));
    });
    let pending_open = state.clone();
    ui.on_open_when_ready(move |parent| {
        pending_open.lock().unwrap().pending_open = Some(parent);
    });

    let weak = ui.as_weak();
    let page_state = state.clone();
    let page_provider = provider.clone();
    let handle = runtime.handle().clone();
    ui.on_next_page_requested(move || {
        let Some(ui) = weak.upgrade() else { return };
        if !ui.get_can_load_more()
            || ui.get_loading_next_page()
            || ui.get_searching()
            || ui.get_refreshing()
        {
            return;
        }
        let mut state = page_state.lock().unwrap();
        let (Some(mut query), Some(revision)) = (state.query.clone(), state.snapshot_revision) else {
            return;
        };
        state.settled.clear();
        let offset = state.page.len() + state.removed;
        query.offset = offset;
        let phrases = content_index::phrases(&query.text);
        let generation = ui.get_search_generation();
        ui.set_loading_next_page(true);
        ui.set_status_text("".into());

        let (provider, weak, page_state) = (page_provider.clone(), weak.clone(), page_state.clone());
        let close = query.close > 0;
        state.pending = Some(handle.spawn(async move {
            let outcome = match provider.search(query.clone()).await {
                Ok(page) if page.snapshot_revision != Some(revision) => {
                    // Offset paging is only valid against the displayed snapshot.
                    query.offset = 0;
                    query.max_results = offset.saturating_add(query.max_results);
                    provider.search(query).await.map(|page| (page, 0))
                }
                result => result.map(|page| (page, offset)),
            };
            let paths = outcome.as_ref().map(|(page, _)| page.results.iter().map(|row| (row.path.clone(), row.archive.clone())).collect()).unwrap_or_default();
            let start = outcome.as_ref().map_or(0, |(_, start)| *start);
            let excerpts = (weak.clone(), page_state.clone());
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if ui.get_search_generation() != generation || !ui.get_loading_next_page() {
                    return;
                }
                let mut state = page_state.lock().unwrap();
                state.pending = None;
                ui.set_loading_next_page(false);
                match outcome {
                    Ok((mut page, start)) => {
                        let gone = state.catch_up(&mut page);
                        let first_new = state.page.len();
                        update_page(&ui, &mut state, page, start, Some(first_new));
                        state.removed += gone.len();
                    }
                    Err(err) => {
                        ui.set_status_text(format!("Could not load more results: {err}").into());
                    }
                }
            });
            show_excerpts(excerpts, generation, phrases, paths, start, close).await;
        }));
    });

    let _coverage_timer = native.as_ref().map(|native| {
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        let workspace = ui.as_weak();
        let native = native.clone();
        let displayed_state = state.clone();
        let revision = std::cell::Cell::new(0);
        let seen_details = std::cell::Cell::new((0, 0));
        let detail_refresh = std::cell::Cell::new(Instant::now());
        let assist = assist.clone();
        let content = content.clone();
        let archived = archived.clone();
        let folder_browser = browser.clone();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(200),
            move || {
                let Some(ui) = weak.upgrade() else { return };
                let status = native.status();
                if let Some(window) = workspace.upgrade() {
                    indexed_workspace.index_published(&window, status.revision, status.scanning, status.searchable);
                }
                let roots = status.roots.iter().map(|root| {
                    let skipped = root.state == RootState::Skipped;
                    let mut label = if skipped {
                        "Skipped · Already covered, excluded, or a folder link".to_owned()
                    } else {
                        root_label(root)
                    };
                    if let Some(updated) = root.last_successful_update {
                        label.push_str(" · Updated ");
                        label.push_str(&format_timestamp(updated));
                    }
                    FolderItem {
                        path: root.root.to_string_lossy().into_owned().into(),
                        status: label.into(),
                        paused: root.paused,
                        skipped,
                        scanning: root.state == RootState::Scanning,
                        needs_retry: matches!(root.state, RootState::AccessDenied | RootState::Unavailable),
                        left_out: false,
                    }
                }).chain(left_out.iter().flat_map(|left_out| left_out()).map(|folder| FolderItem {
                    path: folder.to_string_lossy().into_owned().into(),
                    status: "Left out of the search".into(),
                    left_out: true,
                    ..Default::default()
                })).collect::<Vec<_>>();
                let rows = ui.get_folder_roots();
                if rows.iter().map(|row| row.path).eq(roots.iter().map(|row| row.path.clone())) {
                    for (index, (current, next)) in rows.iter().zip(roots).enumerate() {
                        if current != next { rows.set_row_data(index, next); }
                    }
                } else {
                    ui.set_folder_roots(ModelRc::new(VecModel::from(roots)));
                }
                let coverage = coverage_text(&status);
                if ui.get_coverage() != coverage.as_str() {
                    ui.set_coverage_summary(coverage.lines().next().unwrap_or_default().into());
                    ui.set_coverage(coverage.into());
                }
                if ui.get_index_paused() != status.paused {
                    ui.set_index_paused(status.paused);
                    ui.set_pause_command_pending(false);
                }
                ui.set_index_scanning(status.scanning);
                let scope = empty_search_scope(&status);
                if ui.get_empty_scope() != scope.as_str() { ui.set_empty_scope(scope.into()); }
                let mut announcement = String::from("Search scope.");
                for root in &status.roots {
                    let state = if root.paused { "paused" } else { match root.state {
                        RootState::Ready => "ready", RootState::Scanning => "indexing", RootState::Skipped => "skipped", RootState::Unavailable => "unavailable", RootState::AccessDenied => "access denied",
                    }};
                    announcement.push_str(&format!(" {}. {state}.", root.root.display()));
                }
                if ui.get_scope_announcement() != announcement.as_str() { ui.set_scope_announcement(announcement.into()); }
                ui.set_empty_retry_root(status.roots.iter().position(|root| {
                    !root.paused && matches!(root.state, RootState::AccessDenied | RootState::Unavailable)
                }).map_or(-1, |index| index as i32));
                ui.set_empty_skipped_root(status.roots.iter().any(|root| root.state == RootState::Skipped));
                ui.set_empty_paused_root(status.paused || status.roots.iter().any(|root| root.paused));
                ui.set_index_needs_retry(status.roots.iter().any(|root| {
                    !root.paused && matches!(root.state, RootState::AccessDenied | RootState::Unavailable)
                }));
                // Give the user's query a chance to paint before refreshing it for a new snapshot.
                let awaiting_paint = ui.window().is_visible()
                    && refresh_paint
                        .lock()
                        .unwrap()
                        .is_some_and(|(_, edited)| edited.elapsed() < Duration::from_secs(1));
                assist.show_locations(&ui, &status.roots.iter().filter(|root| root.state != RootState::Skipped).map(|root| root.root.clone()).collect::<Vec<_>>());
                let open_folder = folder_browser.active_folder().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
                if ui.get_open_folder() != open_folder.as_str() { ui.set_open_folder(open_folder.into()); }
                if let Some(archived) = &archived { archives::index::show(&ui, archived); }
                let content_files = content.as_ref().map_or(0, |content| content_index::show(&ui, content));
                // New dates, sizes or contents only matter to searches that depend on them.
                let details = (status.metadata_revision, content_files);
                let details_changed = seen_details.get() != details && detail_refresh.get().elapsed() >= Duration::from_secs(3)
                    && ui.window().is_visible()
                    && displayed_state.lock().unwrap().query.as_ref().is_some_and(|query| {
                        (seen_details.get().0 != details.0 && depends_on_details(query))
                            || (seen_details.get().1 != details.1 && !content_index::phrases(&query.text).is_empty())
                    });
                if (revision.get() != status.revision || details_changed)
                    && !ui.get_searching()
                    && !ui.get_refreshing()
                    && !ui.get_loading_next_page()
                    && !awaiting_paint
                {
                    revision.set(status.revision);
                    seen_details.set(details);
                    detail_refresh.set(Instant::now());
                    let displayed_revision = displayed_state.lock().unwrap().snapshot_revision;
                    if details_changed || displayed_revision != Some(status.revision) {
                        ui.invoke_refresh_live_results();
                    }
                }
            },
        );
        timer
    });
    if let Some(native) = native.as_ref() {
        let native = native.clone();
        let weak = ui.as_weak();
        let handle = runtime.handle().clone();
        ui.on_root_action(move |index, toggle_pause| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_choosing_folder() { return; }
            let Some(root) = native.status().roots.into_iter().nth(index as usize) else { return };
            if root.state == RootState::Skipped || (!toggle_pause && (root.state == RootState::Scanning || root.paused)) {
                return;
            }
            if toggle_pause && !root.paused {
                if let Err(err) = native.set_root_paused(&root.root, true) {
                    ui.set_index_message(err.to_string().into());
                }
                return;
            }
            if ui.get_index_paused() || ui.get_index_command_pending() { return; }
            if toggle_pause {
                if let Err(err) = native.set_root_paused(&root.root, false) {
                    ui.set_index_message(err.to_string().into());
                    return;
                }
            }
            ui.set_index_command_pending(true);
            ui.set_index_message("".into());
            let (native, weak) = (native.clone(), weak.clone());
            handle.spawn(async move {
                let result = native.retry_root(&root.root).await;
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_index_command_pending(false);
                    if let Err(err) = result { ui.set_index_message(err.to_string().into()); }
                });
            });
        });
    }
    let weak = ui.as_weak();
    let handle = runtime.handle().clone();
    let retry_provider = provider.clone();
    let retry_native = native.clone();
    ui.on_retry_requested(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_index_paused() || ui.get_index_scanning() || ui.get_index_command_pending() || ui.get_choosing_folder() {
            return;
        }
        let retry = ui.get_index_needs_retry();
        let (provider, native, weak) = (retry_provider.clone(), retry_native.clone(), weak.clone());
        ui.set_index_command_pending(true);
        ui.set_index_message("".into());
        handle.spawn(async move {
            let result = match &native {
                Some(native) if retry => native.retry_unavailable().await,
                Some(_) => provider.reindex().await,
                None => provider.initialize().await,
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_index_command_pending(false);
                match result {
                    Err(error) => {
                        error!(%error, "Index action failed");
                        ui.set_index_message(format!("{} · {error}", ui.get_backend_name()).into());
                    }
                    Ok(()) if native.is_none() => {
                        ui.set_coverage(format!("{} · Connected", ui.get_backend_name()).into());
                        ui.set_failed(false);
                        ui.set_search_retry(false);
                        ui.set_status_text("".into());
                        ui.invoke_refresh_search();
                    }
                    Ok(()) => {}
                }
            });
        });
    });
    let weak = ui.as_weak();
    let handle = runtime.handle().clone();
    let pause_provider = provider.clone();
    ui.on_pause_requested(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_pause_command_pending() || ui.get_choosing_folder() {
            return;
        }
        let was_paused = ui.get_index_paused();
        let (provider, weak) = (pause_provider.clone(), weak.clone());
        ui.set_pause_command_pending(true);
        ui.set_index_message("".into());
        handle.spawn(async move {
            let result = if was_paused {
                provider.resume_indexing().await
            } else {
                provider.pause_indexing().await
            };
            if let Err(err) = result {
                error!(%err, "Could not change indexing state");
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_pause_command_pending(false);
                    ui.set_index_message(format!("{} · {err}", ui.get_backend_name()).into());
                });
            }
        });
    });

    let weak = ui.as_weak();
    ui.on_filter_requested(move |filter| {
        if let Some(ui) = weak.upgrade().filter(|ui| ui.get_result_filter() != filter) {
            ui.set_result_filter(filter);
            ui.invoke_refresh_search();
        }
    });
    for parent in [false, true] {
        let folder_browser = browser.clone();
        let weak = ui.as_weak();
        let state = state.clone();
        let quick = quick.clone();
        let assist = assist.clone();
        let open = move |id: i32| {
            let result = {
                let state = state.lock().unwrap();
                state.paths.get(id as usize).zip(state.page.get(id as usize))
                    .map(|(path, row)| (path.clone(), row.is_directory, state.archives.get(path).cloned()))
            };
            if let (Some(ui), Some((path, directory, archive))) = (weak.upgrade(), result) {
                if let Some(archive) = archive {
                    if !parent && !directory && file_requests::refuses() { return; }
                    assist.remember(&ui, &query_help::combine(&ui.get_query_text(), &ui.get_visual_filters()));
                    if parent {
                        folder_browser.found_command(&ui, commands::Action::OpenContaining, &[], Some(&path), &HashMap::from([(path.clone(), archive)]));
                    } else {
                        folder_browser.open_found(&ui, archive, path);
                    }
                    return;
                }
                if std::fs::symlink_metadata(&path)
                    .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
                {
                    ui.invoke_clear_selection();
                    return;
                }
                assist.remember(&ui, &query_help::combine(&ui.get_query_text(), &ui.get_visual_filters()));
                if directory && !parent {
                    folder_browser.open_tab(&ui, path, ui.get_dark());
                    return;
                }
                if !parent && !directory && file_requests::choose(&path) { return; }
                #[cfg(feature = "desktop-acceptance")]
                if !parent && !directory && workspace_picker::choose(&ui, &path) { return; }
                if !parent && !directory && archives::opens(&path) {
                    archives::open(path, None);
                    return;
                }
                let target = if parent {
                    path.parent().unwrap_or(&path)
                } else {
                    &path
                };
                match open_path(target) {
                    Ok(()) => {
                        if let Some(quick) = quick.as_ref().filter(|_| !parent && !directory) {
                            quick.record(&ui, target);
                        }
                        debug!(path = %target.display(), "Opened search result");
                        #[cfg(feature = "desktop-acceptance")]
                        desktop_acceptance::record_open(target);
                    }
                    Err(OpenError::Missing) => ui.invoke_clear_selection(),
                    Err(OpenError::Other(err)) => ui.set_status_text(err.into()),
                }
            }
        };
        if parent {
            ui.on_result_opened_folder(open);
        } else {
            ui.on_result_opened(open);
        }
    }
    let weak = ui.as_weak();
    let handle = runtime.handle().clone();
    let icon_state = state.clone();
    result_icons::wire(&ui, handle.clone(), move |id| {
        let state = icon_state.lock().unwrap();
        state.paths.get(id).filter(|path| !state.archives.contains_key(*path)).cloned()
    });
    let details_state = state.clone();
    ui.on_details_requested(move |id| {
        let id = id as usize;
        let Some(ui) = weak.upgrade() else { return };
        let path = {
            let state = details_state.lock().unwrap();
            // The index knows all there is about files in archives.
            state.paths.get(id).filter(|path| !state.archives.contains_key(*path)).cloned()
        };
        let Some(path) = path else { return };
        let generation = ui.get_search_generation();
        let (weak, state) = (weak.clone(), details_state.clone());
        handle.spawn(async move {
            let metadata = tokio::fs::metadata(&path).await;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if generation != ui.get_search_generation() {
                    return;
                }
                let mut state = state.lock().unwrap();
                let Some(row) = state.page.get_mut(id) else {
                    return;
                };
                match metadata {
                    Ok(metadata) => {
                        if !row.is_directory {
                            row.size = format_bytes(metadata.len()).into();
                        }
                        if let Some(modified) = metadata
                            .modified()
                            .ok()
                            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                        {
                            row.modified = format_timestamp(modified.as_secs()).into();
                        }
                        use slint::Model;
                        let model = ui.get_search_results();
                        if let Some(position) = model.iter().position(|shown| shown.id == row.id) {
                            model.set_row_data(position, row.clone());
                        }
                    }
                    Err(err) => {
                        ui.set_status_text(format!("File details unavailable: {err}").into())
                    }
                }
            });
        });
    });
    let weak = ui.as_weak();
    let pending_open = state.clone();
    ui.on_escape_pressed(move || {
        pending_open.lock().unwrap().pending_open = None;
        if let Some(ui) = weak.upgrade() {
            ui.invoke_dismiss_previews();
            let _ = ui.hide();
        }
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() { ui.invoke_dismiss_previews(); }
        state.lock().unwrap().pending_open = None;
        slint::CloseRequestResponse::HideWindow
    });

    file_requests::wire(&ui, &browser);
    options::follow_file_requests();
    let menu = Menu::new();
    let show = MenuItem::new("Show search", true, None);
    let quit = MenuItem::new("Quit Velocity Search", true, None);
    let downloads = MenuItem::new("Downloads reminders", true, None);
    let settings = MenuItem::new("Settings", true, None);
    downloads::bind_tray(downloads.clone());
    for item in [&show, &downloads, &settings, &quit] {
        menu.append(item)
            .map_err(|err| VelocityError::Config(err.to_string()))?;
    }
    let tray_mark = image::load_from_memory_with_format(
        include_bytes!("../assets/velocity.png"),
        image::ImageFormat::Png,
    )
    .map_err(|err| VelocityError::Config(err.to_string()))?
    .into_rgba8();
    let (width, height) = tray_mark.dimensions();
    let icon = tray_icon::Icon::from_rgba(tray_mark.into_raw(), width, height)
        .map_err(|err| VelocityError::Config(err.to_string()))?;
    let _tray = TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip("Velocity Search")
        .with_menu(Box::new(menu.clone()))
        .build()
        .map_err(|err| VelocityError::Config(err.to_string()))?;

    let weak = ui.as_weak();
    let (show_id, quit_id) = (show.id().clone(), quit.id().clone());
    let downloads_id = downloads.id().clone();
    let settings_id = settings.id().clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if event.id == quit_id {
            let _ = weak.upgrade_in_event_loop(crate::quit);
        } else if event.id == show_id {
            let _ = weak.upgrade_in_event_loop(show_window);
        } else if event.id == downloads_id {
            let _ = weak.upgrade_in_event_loop(|ui| downloads::show(ui.get_dark()));
        } else if event.id == settings_id {
            let _ = weak.upgrade_in_event_loop(|ui| {
                tour::close(&ui);
                show_window(ui.clone_strong());
                ui.global::<SettingsDesk>().invoke_show();
            });
        }
    }));
    let weak = ui.as_weak();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if matches!(event.click_type, ClickType::Left | ClickType::Double) {
            let _ = weak.upgrade_in_event_loop(show_window);
        }
    }));
    let hotkey = configure_shortcut(&ui, config.hotkey.hotkey_hint(), temporary, config.ui.placement)?;
    commands.global_shortcut(ui.get_hotkey_hint().as_str());

    info!("Starting Velocity Search");
    if !temporary {
        explorer_menu::repair();
        options::repair();
        if hook.as_deref() == Some(std::ffi::OsStr::new(update::SEPARATE)) {
            options::set_separate();
        }
        app_icon::begin(portable);
        default_explorer::repair();
        browser.take_orders(&ui);
        let (weak, browser) = (ui.as_weak(), browser.clone());
        default_explorer::answer_key(move || {
            let Some(ui) = weak.upgrade() else { return };
            // Before the window asks for the keyboard, or the tour would take it along.
            tour::close(&ui);
            show_window(ui.clone_strong());
            browser.browse(&ui, None);
        });
    }
    let opened_folder = matches!(startup, integration::Startup::Folder(_));
    let opened_archive = match &startup {
        integration::Startup::Archive(path) => Some(path.clone()),
        _ => None,
    };
    let asked = match &startup {
        integration::Startup::Browse(folder) => Some(folder.clone()),
        _ => None,
    };
    let background = matches!(startup, integration::Startup::Background);
    let first = (!temporary && !background && !opened_folder && opened_archive.is_none() && asked.is_none())
        .then(default_explorer::first_start);
    if let Some(first) = &first {
        tour::make_room(&ui, first);
    }
    if !background {
        ui.show()?;
        ui.global::<FileDesk>().invoke_window_shown();
        glass::dress(&ui);
        frame::install(&ui);
    }
    if let Some(engine) = native.as_ref().filter(|_| !temporary) {
        integration::listen(&runtime, engine.clone(), max_results, &ui, external_scope.clone(), { let browser = browser.clone(); move |ui, target| browser.handoff(ui, target) });
        if let integration::Startup::Folder(folder) = startup {
            integration::show_folder(&ui, &external_scope, folder);
        }
    } else if matches!(startup, integration::Startup::Folder(_)) {
        return Err(VelocityError::Config("Folder search requires the native index".into()));
    }
    if temporary || native.is_none() {
        integration::release();
    }
    browser.resume(&ui, !opened_folder);
    if !background {
        window_placement::position(ui.window(), window_placement::foreground_window(), SearchPlacement::LastPosition);
    }
    if let Some(first) = first {
        default_explorer::welcome(&ui, first);
    }
    if let Some(archive) = opened_archive {
        archives::open(archive, None);
    }
    if let Some(folder) = asked {
        browser.handoff(&ui, folder);
    }
    #[cfg(feature = "desktop-acceptance")]
    let _picker = workspace_picker::start(&ui, &browser);
    #[cfg(feature = "desktop-acceptance")]
    let _trial = file_requests::trial::start(&ui, trial_folder);
    #[cfg(feature = "desktop-acceptance")]
    let acceptance_job = acceptance
        .map(|run| run.start(&ui, &runtime))
        .or_else(|| desktop_acceptance::start_ntfs(&ui, &runtime));
    #[cfg(feature = "desktop-acceptance")]
    let acceptance_job = match acceptance_job {
        Some(job) => Some(job),
        None => desktop_acceptance::start_controls(
            &ui,
            &ui,
            &runtime,
            native.as_ref(),
            &menu,
            hotkey.borrow().as_ref(),
        )?,
    };
    slint::run_event_loop_until_quit()?;
    default_explorer::stop();
    browser.finish(&ui);
    settings_write::flush();
    runtime.block_on(provider.shutdown())?;
    hotkey.take();
    if let Some(mut monitor) = monitor.take() {
        runtime.block_on(async {
            if tokio::time::timeout(Duration::from_millis(750), &mut monitor)
                .await
                .is_err()
            {
                monitor.abort();
            }
        });
    }
    #[cfg(feature = "desktop-acceptance")]
    if let Some(job) = acceptance_job {
        runtime
            .block_on(job)
            .map_err(|err| VelocityError::IndexProvider(err.to_string()))??;
    }
    runtime.shutdown_background();
    Ok(())
}

fn configure_shortcut(
    ui: &SearchBar,
    configured: &str,
    temporary: bool,
    placement: SearchPlacement,
) -> VelocityResult<Rc<RefCell<Option<hotkey::Registration>>>> {
    #[cfg(feature = "desktop-acceptance")]
    if workspace_picker::active() || file_requests::trial::wanted() { return Ok(Rc::new(RefCell::new(None))); }
    let settings = (!temporary).then(|| folder_setup::settings_path("shortcut.toml")).transpose()?;
    let chosen = match settings.as_deref().map(hotkey::load_saved).transpose() {
        Ok(saved) => saved.flatten().unwrap_or_else(|| configured.to_owned()),
        Err(err) => {
            tracing::warn!(%err, "Cannot load the saved shortcut");
            configured.to_owned()
        }
    };
    ui.set_shortcut_value(chosen.clone().into());
    let registration = match register_shortcut(ui, &chosen, placement) {
        Ok(registration) => {
            ui.set_hotkey_hint(chosen.into());
            Some(registration)
        }
        Err(err) => {
            tracing::warn!(shortcut = %chosen, %err, "Could not register the preferred shortcut");
            let fallback = [configured, "Alt+Space", "Ctrl+Shift+Space"]
                .into_iter()
                .filter(|candidate| !candidate.eq_ignore_ascii_case(&chosen))
                .find_map(|key| register_shortcut(ui, key, placement).ok().map(|registration| (key, registration)));
            if let Some((key, registration)) = fallback {
                ui.set_shortcut_value(key.into());
                ui.set_hotkey_hint(key.into());
                ui.set_shortcut_status(format!("Using {key}. Choose another shortcut here if you prefer.").into());
                Some(registration)
            } else {
                ui.set_hotkey_hint("".into());
                ui.set_shortcut_status(shortcut_error(&err).into());
                ui.set_shortcut_failed(true);
                None
            }
        }
    };
    let active = Rc::new(RefCell::new(registration));
    let stored = active.clone();
    let weak = ui.as_weak();
    ui.on_save_shortcut(move |value| {
        let Some(ui) = weak.upgrade() else { return };
        let key = value.trim().to_owned();
        let same = stored.borrow().is_some()
            && hotkey::parse(&key).ok() == hotkey::parse(&ui.get_hotkey_hint()).ok();
        let result = (|| -> Result<(), String> {
            let replacement = if same {
                None
            } else {
                Some(register_shortcut(&ui, &key, placement).map_err(|err| shortcut_error(&err))?)
            };
            if let Some(path) = &settings {
                folder_setup::save(path, &hotkey::SavedShortcut { key: key.clone() })
                    .map_err(|err| format!("Could not save the shortcut: {err}"))?;
            }
            if replacement.is_some() {
                *stored.borrow_mut() = replacement;
            }
            ui.set_shortcut_value(key.clone().into());
            ui.set_hotkey_hint(key.into());
            Ok(())
        })();
        ui.set_shortcut_failed(result.is_err());
        ui.set_shortcut_status(result.err().unwrap_or_else(|| {
            if temporary { "Shortcut accepted for this session" } else { "Shortcut accepted and saved" }.into()
        }).into());
    });
    Ok(active)
}

fn shortcut_error(err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::InvalidInput {
        return "Use a modifier followed by a key, for example Alt+Space or Ctrl+Shift+F9.".into();
    }
    match err.raw_os_error() {
        Some(1409) => "That shortcut is already in use. Choose another combination.".into(),
        _ => format!("Windows could not register the shortcut. {err}"),
    }
}

fn register_shortcut(ui: &SearchBar, key: &str, placement: SearchPlacement) -> std::io::Result<hotkey::Registration> {
    let weak = ui.as_weak();
    hotkey::Registration::register(key, move || {
        let foreground = window_placement::foreground_window();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let own_window = window_placement::window_handle(ui.window()).is_some_and(|window| window as usize == foreground);
            if ui.window().is_visible() && !ui.get_browsing() && (placement == SearchPlacement::LastPosition || own_window) {
                ui.invoke_escape_pressed();
            } else {
                show_window_at(ui, foreground, placement);
            }
        });
    })
}

/// Windows can refuse the front to a program that did not get the last key. A key without a meaning makes it so.
fn bring_forward(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    unsafe { SetForegroundWindow(hwnd) };
    if window_placement::foreground_window() != hwnd as usize {
        folder_key::tap_nothing();
        unsafe { SetForegroundWindow(hwnd) };
    }
}

fn show_window(ui: SearchBar) {
    show_window_at(ui, window_placement::foreground_window(), SearchPlacement::LastPosition);
}

fn show_window_at(ui: SearchBar, foreground: usize, placement: SearchPlacement) {
    reveal::cover(&ui);
    set_up_window(&ui, foreground, placement);
    take_keyboard(&ui, foreground, placement);
    ui.invoke_focus_search();
    reveal::await_picture(&ui);
}

/// Everything but the keyboard, which stays with the app in front.
fn set_up_window(ui: &SearchBar, foreground: usize, placement: SearchPlacement) {
    ui.invoke_collapse_folder_tray();
    if let Err(err) = ui.show() {
        error!("Could not show window: {err}");
    }
    file_requests::step("show");
    ui.global::<FileDesk>().invoke_window_shown();
    glass::dress(ui);
    frame::install(ui);
    file_requests::step("dressed");
    ui.invoke_refresh_quick();
    file_requests::step("quick");
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, ShowWindow, SW_RESTORE,
    };
    if let Some(hwnd) = window_placement::window_handle(ui.window()) {
        unsafe {
            if IsIconic(hwnd) != 0 { ShowWindow(hwnd, SW_RESTORE); }
        }
        window_placement::position(ui.window(), foreground, placement);
    }
}

fn take_keyboard(ui: &SearchBar, foreground: usize, placement: SearchPlacement) {
    if let Some(hwnd) = window_placement::window_handle(ui.window()) {
        bring_forward(hwnd);
        // The destination monitor can change the physical window size after the move.
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(75), move || {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.window().is_visible()) {
                window_placement::position(ui.window(), foreground, placement);
                // The window that was in front, such as an overlay, can take its place back once.
                if window_placement::foreground_window() == foreground && foreground != hwnd as usize {
                    bring_forward(hwnd);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::grouped;

    #[test]
    fn groups_digits_in_threes() {
        for (digits, expected) in [
            ("0", "0"),
            ("999", "999"),
            ("1000", "1,000"),
            ("631112", "631,112"),
            ("1234567", "1,234,567"),
        ] {
            assert_eq!(grouped(digits), expected);
        }
    }
}
