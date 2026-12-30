use std::{
    fs, io,
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{
    platform::{Key, WindowEvent},
    ComponentHandle as _, Model as _, Weak,
};
use tokio::{
    runtime::Runtime,
    task::JoinHandle,
    time::{sleep, timeout},
};
use tray_icon::menu::{ContextMenu, Menu};
use velocity_core::VelocityResult;
use velocity_native::FolderProvider;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            GetKeyboardLayout, GetKeyboardLayoutList, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT,
            MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT,
        },
        WindowsAndMessaging::{
            EnumThreadWindows, GetClassNameW, GetMenuItemID, PostMessageW, WM_CLOSE, WM_COMMAND, WM_INPUTLANGCHANGEREQUEST,
        },
    },
};

use super::{failure, key, on_ui};
use crate::{SearchBar, SettingsDesk, WorkspaceWindow};

#[path = "selection_preview.rs"]
pub(super) mod selection_preview;
#[path = "preview_tour.rs"]
mod preview_tour;
#[path = "baseline.rs"]
mod baseline;
#[path = "search_tour.rs"]
mod search_tour;
#[path = "files_tour.rs"]
mod files_tour;
#[path = "workspace_browsing.rs"]
mod workspace_browsing;
#[path = "command_palette.rs"]
mod command_palette;
#[path = "folder_views.rs"]
pub(super) mod folder_views;
#[path = "folder_drag.rs"]
mod folder_drag;
#[path = "folder_key.rs"]
mod folder_key;
#[path = "tab_clicks.rs"]
mod tab_clicks;
#[path = "recycle_shot.rs"]
mod recycle_shot;
#[path = "archive_browsing.rs"]
mod archive_browsing;
#[path = "file_operations.rs"]
mod file_operations;
#[path = "content_discovery.rs"]
mod content_discovery;

static OPENED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static LAUNCHED: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub(crate) fn record_launcher(title: &str) {
    LAUNCHED.lock().unwrap().push(title.to_owned());
}

pub(crate) fn record_open(path: &Path) {
    if std::env::var_os("VELOCITY_CONTROLS_ACCEPTANCE").is_some()
        || std::env::var_os("VELOCITY_TYPING_COMPARE_DEBOUNCE").is_some()
        || std::env::var_os("VELOCITY_SEARCH_TOUR").is_some()
    {
        OPENED.lock().unwrap().push(path.to_path_buf());
    }
}

/// Search results and folders show the newest files first. Dates a second apart fix the order.
pub(super) fn date_at(path: &Path, place: u64) -> io::Result<()> {
    let time = std::time::SystemTime::now() - Duration::from_secs(60 + place);
    fs::OpenOptions::new().write(true).open(path)?.set_times(fs::FileTimes::new().set_modified(time))
}

pub(super) fn take_opened() -> Vec<PathBuf> {
    std::mem::take(&mut *OPENED.lock().unwrap())
}

pub(crate) fn start_controls(
    ui: &SearchBar,
    workspace: &WorkspaceWindow,
    runtime: &Runtime,
    native: Option<&Arc<FolderProvider>>,
    menu: &Menu,
    hotkey: Option<&crate::hotkey::Registration>,
) -> VelocityResult<Option<JoinHandle<VelocityResult<()>>>> {
    if let Some(files) = std::env::var_os("VELOCITY_FILES_ACCEPTANCE") {
        let ui = ui.as_weak();
        return Ok(Some(runtime.spawn(async move {
            let result = files_tour::verify(&ui, Path::new(&files)).await;
            if let Err(error) = &result { println!("FAILED {error}"); }
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
            result
        })));
    }
    if let Some(files) = std::env::var_os("VELOCITY_PREVIEW_ACCEPTANCE") {
        let ui = ui.as_weak();
        return Ok(Some(runtime.spawn(async move {
            let result = preview_tour::verify(&ui, Path::new(&files)).await;
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
            result
        })));
    }
    if let Some(fixture) = std::env::var_os("VELOCITY_BASELINE") {
        let ui = ui.as_weak();
        return Ok(Some(runtime.spawn(async move {
            let result = baseline::verify(&ui, Path::new(&fixture)).await;
            if let Err(error) = &result { println!("FAILED {error}"); }
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
            result
        })));
    }
    if std::env::var_os("VELOCITY_SEARCH_TOUR").is_some() {
        let ui = ui.as_weak();
        return Ok(Some(runtime.spawn(async move {
            let result = search_tour::verify(&ui).await;
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
            result
        })));
    }
    let Some(stage) = std::env::var_os("VELOCITY_CONTROLS_ACCEPTANCE") else {
        return Ok(None);
    };
    if std::env::var_os("VELOCITY_INTEGRATIONS_ACCEPTANCE").is_some() {
        let (ui, stage) = (ui.as_weak(), PathBuf::from(stage));
        return Ok(Some(runtime.spawn(async move {
            let result = async {
                ui_wait(&ui, "ready native folder", |ui| ui.get_coverage().contains("ready")).await?;
                search(&ui, "report-同名").await?;
                ui_wait(&ui, "both matching paths", |ui| {
                    !ui.get_searching() && ui.get_search_results().row_count() == 2
                }).await?;
                verify_external_search(&ui, &stage).await?;
                let rtl = stage.join("healthy/مشروع-בדיקה.txt");
                fs::write(&rtl, "RTL filename")?;
                search(&ui, "مشروع").await?;
                ui_wait(&ui, "RTL filename", |ui| ui.get_result_summary() == "1 result").await?;
                expect_selection(&ui, &rtl).await?;
                take_opened();
                press(&ui, Key::Return).await?;
                expect_opened(&rtl).await?;
                println!("Arabic and Hebrew filename selected and opened correctly");
                Ok(())
            }.await;
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
            result
        })));
    }
    if std::env::var_os("VELOCITY_DISCOVERY_ACCEPTANCE").is_some() {
        let (search, stage) = (ui.as_weak(), PathBuf::from(stage));
        return Ok(Some(runtime.spawn(async move {
            let result = content_discovery::verify(&search, &stage).await;
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
            result
        })));
    }
    if std::env::var_os("VELOCITY_ARCHIVE_ACCEPTANCE").is_some() {
        let (search, stage) = (ui.as_weak(), PathBuf::from(stage));
        return Ok(Some(runtime.spawn(async move {
            let result = archive_browsing::verify(&search, &stage).await;
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
            result
        })));
    }
    if std::env::var_os("VELOCITY_WORKSPACE_RESTART").is_some() {
        let (search, workspace, stage) = (ui.as_weak(), workspace.as_weak(), PathBuf::from(stage));
        return Ok(Some(runtime.spawn(async move {
            let result = workspace_browsing::verify_restart(&search, &workspace, &stage).await;
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
            result
        })));
    }
    if std::env::var_os("VELOCITY_WORKSPACE_VIEWS_ONLY").is_some() {
        let (search, workspace, stage) = (ui.as_weak(), workspace.as_weak(), PathBuf::from(stage));
        return Ok(Some(runtime.spawn(async move {
            let result = async {
                ui_wait(&search, "a ready indexed folder for workspace views", |ui| {
                    ui.get_coverage().contains("Folder index") && ui.get_coverage().contains("ready")
                }).await?;
                folder_views::verify(&search, &workspace, &stage).await?;
                recycle_shot::verify(&search, &workspace, &stage).await?;
                folder_drag::verify(&search, &workspace, &stage).await?;
                folder_key::verify(&search, &workspace).await?;
                // Windows+E left the window in front, so the mouse can reach it.
                tab_clicks::verify(&workspace, &stage).await
            }.await;
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
            result
        })));
    }
    let native = native
        .cloned()
        .ok_or_else(|| failure("Desktop controls need the native provider"))?;
    let tray = TrayCommands::new(menu)?;
    let trigger = hotkey
        .ok_or_else(|| failure("Windows did not register the acceptance shortcut"))?
        .post_test_event();
    let weak = ui.as_weak();
    let workspace = workspace.as_weak();
    let stage = PathBuf::from(stage);
    Ok(Some(runtime.spawn(async move {
        let result = verify(&weak, &workspace, &native, &stage, tray, trigger).await;
        if result.is_err() {
            let _ = slint::invoke_from_event_loop(|| {
                let _ = slint::quit_event_loop();
            });
        }
        result
    })))
}

async fn verify(
    ui: &Weak<SearchBar>,
    workspace: &Weak<WorkspaceWindow>,
    native: &Arc<FolderProvider>,
    stage: &Path,
    tray: TrayCommands,
    trigger: impl Fn() -> io::Result<()>,
) -> VelocityResult<()> {
    verify_monitor_placement(ui).await?;
    // A forced Slint scale can differ from the native monitor DPI. Establish the
    // normal logical size before individual cases save and restore window bounds.
    if std::env::var_os("SLINT_SCALE_FACTOR").is_some() {
        on_ui(ui, |ui| {
            ui.window().set_size(slint::LogicalSize::new(984., 640.).to_physical(ui.window().scale_factor()));
        }).await?;
        on_ui(workspace, |ui| {
            ui.window().set_size(slint::LogicalSize::new(1080., 690.).to_physical(ui.window().scale_factor()));
        }).await?;
    }
    ui_wait(ui, "a ready folder and an unavailable root", |ui| {
        ui.get_index_needs_retry()
            && ui.get_coverage().contains("Folder index")
            && ui.get_coverage().contains("unavailable")
    })
    .await?;
    for expected in [true, false] {
        on_ui(ui, |ui| ui.invoke_toggle_low_impact()).await?;
        let shown = on_ui(ui, |ui| ui.get_low_impact_indexing()).await?;
        let saved = crate::folder_setup::load(&stage.join("search-folder.toml"))?;
        if shown != expected || native.low_impact() != expected || saved.low_impact != Some(expected) {
            return Err(failure("Low-impact indexing did not update the app and saved setting"));
        }
    }
    println!("Low-impact indexing toggled and saved from Manage folders");
    selection_preview::verify(ui, &stage.join("healthy")).await?;
    workspace_browsing::verify(ui, workspace, stage).await?;
    command_palette::verify(ui, workspace, stage).await?;
    folder_views::verify(ui, workspace, stage).await?;
    file_operations::verify(ui, workspace, stage).await?;
    search(ui, "recovered-root").await?;
    ui_wait(ui, "a targeted retry for an offline folder", |ui| {
        ui.get_empty_action() == "Retry unavailable folder" && ui.get_empty_scope().contains("unavailable")
    }).await?;
    let missing = stage.join("missing");
    fs::create_dir(&missing)?;
    fs::write(missing.join("recovered-root.txt"), "Retry fixture")?;
    press(ui, Key::Return).await?;
    ui_wait(ui, "the root to recover through Retry", |ui| {
        !ui.get_index_needs_retry() && !ui.get_index_command_pending()
    })
    .await?;
    search(ui, "recovered-root").await?;
    ui_wait(ui, "recovered root results", |ui| {
        !ui.get_searching() && ui.get_search_results().row_count() == 1
    })
    .await?;
    println!("Retry recovered an unavailable root");

    search(ui, "excluded-empty-proof").await?;
    ui_wait(ui, "the excluded folder explanation", |ui| {
        ui.get_empty_action() == "Manage folders" && ui.get_empty_scope().contains("phase-three-excluded")
    }).await?;
    let excluded = on_ui(ui, |ui| ui.get_folder_roots().iter().position(|root| root.path.ends_with("phase-three-excluded")))
        .await?.ok_or_else(|| failure("The excluded folder was missing from the folder list"))?;
    on_ui(ui, move |ui| ui.invoke_change_folder(excluded as i32)).await?;
    ui_wait(ui, "a genuine miss after removing the excluded root", |ui| {
        ui.get_empty_action() == "Edit search" && !ui.get_empty_scope().contains("phase-three-excluded")
    }).await?;
    search(ui, "report-needle").await?;
    on_ui(ui, |ui| ui.invoke_filter_requested(2)).await?;
    ui_wait(ui, "the clear type-filter action", |ui| ui.get_empty_action() == "Clear type filter").await?;
    press(ui, Key::Return).await?;
    ui_wait(ui, "the result after clearing a filter", |ui| ui.get_result_summary() == "1 result").await?;
    println!("Empty-result recovery distinguished an offline folder, an excluded folder, a true miss, and a type filter");
    verify_suggestions(ui, &stage.join("healthy")).await?;
    verify_query_syntax(ui).await?;
    verify_filter_controls(ui).await?;
    verify_plain_filters(ui).await?;
    verify_quick_access(ui, stage, &trigger).await?;
    verify_launcher(ui).await?;

    let target = missing.to_string_lossy().into_owned();
    let folder = on_ui(ui, move |ui| ui.get_folder_roots().iter().position(|root| root.path == target.as_str())).await?
        .ok_or_else(|| failure("The recovered folder did not appear in Manage folders"))? as i32;
    on_ui(ui, move |ui| ui.invoke_root_action(folder, true)).await?;
    ui_wait(ui, "the selected root paused with a last update", move |ui| {
        ui.get_folder_roots().row_data(folder as usize).is_some_and(|row| row.paused && row.status.contains(" · Updated "))
    }).await?;
    fs::write(missing.join("after-folder-resume.txt"), "Per-root resume fixture")?;
    search(ui, "after-folder-resume").await?;
    ui_wait(ui, "the paused root excluding later changes", |ui| ui.get_result_summary() == "0 results").await?;
    on_ui(ui, move |ui| ui.invoke_root_action(folder, true)).await?;
    ui_wait(ui, "the selected root catching up", |ui| ui.get_result_summary() == "1 result").await?;
    println!("Per-folder pause and resume updated only the chosen root");

    search(ui, "report-同名").await?;
    ui_wait(ui, "the two Unicode rows", |ui| {
        !ui.get_searching() && ui.get_search_results().row_count() == 2
    })
    .await?;
    verify_external_search(ui, stage).await?;
    let first = stage.join("healthy/alpha/report-同名.txt");
    let second = stage.join("healthy/beta/report-同名.txt");
    expect_selection(ui, &first).await?;
    on_ui(ui, |ui| {
        ui.invoke_scope_requested(ui.get_detail().id);
    }).await?;
    ui_wait(ui, "the selected project scope and query focus", |ui| {
        ui.get_project_scope().ends_with("alpha") && ui.get_query_focused()
            && ui.get_result_summary() == "1 result"
    }).await?;
    expect_selection(ui, &first).await?;
    on_ui(ui, |ui| ui.invoke_save_search("report-同名".into())).await?;
    ui_wait(ui, "the saved project search", |ui| ui.get_saved_searches().row_count() == 1).await?;
    on_ui(ui, |ui| {
        key(&ui, Key::Control);
        key(&ui, Key::Shift);
        key(&ui, "l");
        for modifier in [Key::Shift, Key::Control] {
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: modifier.into() });
        }
    }).await?;
    ui_wait(ui, "one shortcut widening the search", |ui| {
        ui.get_project_scope().is_empty() && ui.get_result_summary() == "2 results"
    }).await?;
    press(ui, Key::DownArrow).await?;
    on_ui(ui, |ui| ui.invoke_scope_requested(ui.get_detail().id)).await?;
    ui_wait(ui, "the second project scope", |ui| {
        ui.get_project_scope().ends_with("beta") && ui.get_result_summary() == "1 result"
    }).await?;
    expect_selection(ui, &second).await?;
    on_ui(ui, |ui| ui.invoke_load_search(0)).await?;
    ui_wait(ui, "the saved query restoring the original scope", |ui| {
        ui.get_project_scope().ends_with("alpha") && ui.get_query_focused()
            && ui.get_result_summary() == "1 result"
    }).await?;
    on_ui(ui, |ui| ui.invoke_scope_requested(-1)).await?;
    ui_wait(ui, "both projects visible again", |ui| ui.get_result_summary() == "2 results").await?;
    println!("Project search switched between identical filenames, widened by keyboard, and restored a saved search");
    press(ui, Key::DownArrow).await?;
    expect_selection(ui, &second).await?;
    press(ui, Key::UpArrow).await?;
    expect_selection(ui, &first).await?;
    press(ui, Key::DownArrow).await?;
    press(ui, Key::Return).await?;
    expect_opened(&second).await?;
    on_ui(ui, |ui| {
        key(&ui, Key::Control);
        key(&ui, Key::Return);
        ui.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
    })
    .await?;
    expect_opened(second.parent().unwrap()).await?;
    if std::env::var_os("VELOCITY_ACCESSIBILITY_ACCEPTANCE").is_some() {
        verify_accessible_search(ui, &stage.join("healthy")).await?;
    } else {
        verify_distinct_locations(ui, &stage.join("healthy")).await?;
    }

    search(ui, "report").await?;
    ui_wait(ui, "the broad result page", |ui| {
        !ui.get_searching() && ui.get_search_results().row_count() >= 10
    })
    .await?;
    let initial = on_ui(ui, |ui| ui.get_detail().id).await?;
    press(ui, Key::PageDown).await?;
    if on_ui(ui, |ui| ui.get_detail().id).await? <= initial {
        return Err(failure("Page Down did not advance the selection"));
    }
    press(ui, Key::PageUp).await?;
    if on_ui(ui, |ui| ui.get_detail().id).await? != initial {
        return Err(failure("Page Up did not restore the starting selection"));
    }
    search(ui, "dispatch").await?;
    ui_wait(ui, "the unfiltered first page without the final folder", |ui| {
        let rows = ui.get_search_results();
        rows.row_count() == 100
            && rows.iter().all(|row| !row.is_directory)
            && ui.get_result_summary() == "100 of 106 results"
    })
    .await?;
    let original_page = on_ui(ui, |ui| {
        ui.get_search_results()
            .iter()
            .map(|row| row.path)
            .collect::<Vec<_>>()
    })
    .await?;
    on_ui(ui, |ui| ui.invoke_filter_requested(1)).await?;
    ui_wait(ui, "the full-index Files filter", |ui| {
        let rows = ui.get_search_results();
        rows.row_count() == 100
            && rows.iter().all(|row| !row.is_directory)
            && ui.get_result_summary() == "100 of 105 results"
    })
    .await?;
    on_ui(ui, |ui| ui.invoke_filter_requested(2)).await?;
    ui_wait(ui, "the folder beyond the first unfiltered page", |ui| {
        let rows = ui.get_search_results();
        rows.row_count() == 1
            && rows.iter().all(|row| row.is_directory)
            && ui.get_result_summary() == "1 result"
    })
    .await?;
    press(ui, Key::Return).await?;
    expect_folder(ui, &stage.join("healthy/dispatch-z-archive")).await?;
    on_ui(ui, |ui| ui.invoke_filter_requested(0)).await?;
    ui_wait(ui, "the original order and count after selecting All", move |ui| {
        ui.get_result_summary() == "100 of 106 results"
            && ui.get_search_results()
                .iter()
                .map(|row| row.path)
                .eq(original_page.iter().cloned())
    })
    .await?;

    search(ui, "file: dispatch").await?;
    on_ui(ui, |ui| ui.invoke_filter_requested(2)).await?;
    ui_wait(ui, "the typed and button filter conflict", |ui| {
        ui.get_failed() && ui.get_status_text().contains("Select All or edit the query")
    })
    .await?;
    on_ui(ui, |ui| ui.invoke_filter_requested(0)).await?;
    ui_wait(ui, "the typed file filter after clearing the button", |ui| {
        !ui.get_failed() && ui.get_result_summary() == "100 of 105 results"
    })
    .await?;
    verify_paging(ui, native, &stage.join("healthy")).await?;
    verify_live_selection(ui, &stage.join("healthy")).await?;
    search(ui, "report").await?;
    sleep(Duration::from_millis(35)).await;
    on_ui(ui, |ui| {
        for ch in "-needle".chars() {
            key(&ui, ch);
        }
    })
    .await?;
    ui_wait(ui, "only the latest rapid query", |ui| {
        let rows = ui.get_search_results();
        !ui.get_searching()
            && rows.row_count() == 1
            && rows
                .row_data(0)
                .is_some_and(|row| row.name == "report-needle.txt")
    })
    .await?;
    sleep(Duration::from_millis(200)).await;
    expect_selection(ui, &stage.join("healthy/report-needle.txt")).await?;
    println!(
        "Unicode selection, keyboard navigation, full-index filters, shell opens and rapid typing passed"
    );

    on_ui(ui, |ui| ui.invoke_pause_requested()).await?;
    ui_wait(ui, "the paused index", |ui| {
        ui.get_index_paused() && ui.get_coverage().contains("Showing last index")
    })
    .await?;
    fs::rename(
        stage.join("healthy/report-needle.txt"),
        stage.join("healthy/report-after-pause.txt"),
    )?;
    search(ui, "report-needle").await?;
    ui_wait(ui, "the published result while paused", |ui| {
        !ui.get_searching() && ui.get_search_results().row_count() == 1
    })
    .await?;
    on_ui(ui, |ui| ui.invoke_pause_requested()).await?;
    ui_wait(ui, "the active query to refresh after Resume", |ui| {
        !ui.get_index_paused()
            && !ui.get_index_scanning()
            && !ui.get_searching()
            && ui.get_result_summary() == "0 results"
    })
    .await?;
    search(ui, "report-after-pause").await?;
    ui_wait(ui, "the renamed file after Resume", |ui| {
        !ui.get_searching() && ui.get_result_summary() == "1 result"
    })
    .await?;
    let revision = native.status().revision;
    on_ui(ui, |ui| ui.invoke_retry_requested()).await?;
    timeout(Duration::from_secs(10), async {
        while native.status().revision == revision {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| failure("Reindex did not publish a new revision"))?;
    println!("Pause preserved the prior index, Resume caught up, and Reindex published");

    // Escape leads back to open folder tabs. Without any, it hides the window.
    if on_ui(ui, |ui| ui.get_tabs().row_count() > 0).await? {
        press(ui, Key::Escape).await?;
        ui_wait(ui, "Escape returning to the open tabs", |ui| ui.get_browsing() && ui.window().is_visible()).await?;
        on_ui(ui, |ui| {
            for tab in ui.get_tabs().iter().collect::<Vec<_>>() {
                ui.invoke_close_tab(tab.id);
            }
        }).await?;
        ui_wait(ui, "search after the last tab closed", |ui| !ui.get_browsing() && ui.get_tabs().row_count() == 0).await?;
    }
    press(ui, Key::Escape).await?;
    ui_wait(ui, "Escape hiding the window", |ui| {
        !ui.window().is_visible()
    })
    .await?;
    let shortcut = on_ui(ui, |ui| ui.get_hotkey_hint().to_string()).await?;
    if std::env::var_os("VELOCITY_CONTROLS_PHYSICAL_HOTKEY").is_some() {
        trigger_hotkey(&shortcut)?;
    } else {
        trigger()?;
    }
    ui_wait(ui, "the registered Windows hotkey showing search", |ui| {
        ui.window().is_visible()
    })
    .await?;
    let physical = std::env::var_os("VELOCITY_CONTROLS_PHYSICAL_HOTKEY").is_some();
    for visible in [false, true] {
        sleep(Duration::from_millis(200)).await;
        if physical { trigger_hotkey(&shortcut)?; } else { trigger()?; }
        ui_wait(ui, "the registered Windows hotkey toggling search", move |ui| ui.window().is_visible() == visible).await?;
    }
    verify_hotkey_layout_change(ui, || if physical { trigger_hotkey(&shortcut) } else { trigger() }).await?;
    on_ui(ui, |ui| {
        let handle = ui.window().window_handle();
        let Ok(handle) = handle.window_handle() else {
            return false;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return false;
        };
        unsafe { PostMessageW(handle.hwnd.get() as HWND, WM_CLOSE, 0, 0) != 0 }
    })
    .await?
    .then_some(())
    .ok_or_else(|| failure("Could not send a window close request"))?;
    ui_wait(ui, "the close button hiding the window", |ui| {
        !ui.window().is_visible()
    })
    .await?;
    tray.post(0)?;
    ui_wait(ui, "Show search from the tray", |ui| {
        ui.window().is_visible()
    })
    .await?;
    tray.post(2)?;
    ui_wait(ui, "Settings from the tray", |ui| ui.global::<SettingsDesk>().get_open()).await?;
    on_ui(ui, |ui| ui.global::<SettingsDesk>().set_open(false)).await?;
    println!("Escape, window close, {shortcut}, and the Windows tray menu passed");

    ui_wait(ui, "a settled index before the shutdown trial", |ui| {
        !ui.get_index_scanning() && !ui.get_index_command_pending()
    })
    .await?;
    fs::rename(
        stage.join("reservoir"),
        stage.join("healthy/rebuild-corpus"),
    )?;
    on_ui(ui, |ui| ui.invoke_retry_requested()).await?;
    timeout(Duration::from_secs(10), async {
        while !native.status().scanning {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .map_err(|_| failure("The rebuild did not start before the quit command"))?;
    println!("Quitting from the tray while the provider is indexing");
    tray.post(3)?;
    Ok(())
}

async fn verify_external_search(ui: &Weak<SearchBar>, stage: &Path) -> VelocityResult<()> {
    let executable = std::env::current_exe()?;
    let folder = stage.join("healthy/alpha");
    for scoped in [false, true] {
        if scoped {
            let output = tokio::process::Command::new(&executable)
                .arg("--search-folder").arg(&folder).output().await?;
            if !output.status.success() {
                return Err(failure(&String::from_utf8_lossy(&output.stderr)));
            }
            ui_wait(ui, "Explorer folder scope", |ui| {
                ui.get_project_scope().ends_with("alpha") && ui.get_query_text().is_empty()
            }).await?;
            search(ui, "report-同名").await?;
            ui_wait(ui, "one scoped Unicode result", |ui| {
                !ui.get_searching() && ui.get_search_results().row_count() == 1
            }).await?;
        }
        let mut command = tokio::process::Command::new(&executable);
        command.args(["search", "--json", "report-同名"]);
        if scoped {
            command.arg("--in").arg(&folder);
        }
        let output = command.output().await?;
        if !output.status.success() {
            return Err(failure(&String::from_utf8_lossy(&output.stderr)));
        }
        let page: crate::SearchResults = serde_json::from_slice(&output.stdout)
            .map_err(|e| failure(&format!("CLI response: {e}")))?;
        let paths = on_ui(ui, |ui| ui.get_search_results().iter()
            .map(|row| PathBuf::from(row.path.as_str())).collect::<Vec<_>>()).await?;
        if !page.results.iter().map(|row| &row.path).eq(paths.iter()) {
            return Err(failure("CLI and desktop paths differ"));
        }
    }
    on_ui(ui, |ui| ui.invoke_scope_requested(-1)).await?;
    ui_wait(ui, "restore all projects", |ui| {
        ui.get_project_scope().is_empty() && ui.get_result_summary() == "2 results"
    }).await?;
    println!("CLI order matched desktop before and after Explorer scope");
    Ok(())
}

async fn verify_accessible_search(ui: &Weak<SearchBar>, folder: &Path) -> VelocityResult<()> {
    let theme_ok = on_ui(ui, |ui| {
        let theme = ui.global::<crate::Theme>();
        theme.get_high_contrast() && theme.get_reduce_motion() && theme.get_text_scale() == 1.5
            && ui.window().scale_factor() == 2.0
    }).await?;
    if !theme_ok { return Err(failure("Accessibility acceptance settings were not applied")); }
    search(ui, "report-同名").await?;
    ui_wait(ui, "an accessible scope and completed query", |ui| {
        ui.get_result_summary() == "2 results" && ui.get_scope_announcement().contains("ready")
    }).await?;
    press(ui, Key::DownArrow).await?;
    ui_wait(ui, "the announced keyboard selection", |ui| {
        ui.get_selection_announcement().contains("Result 2 of 2") && ui.get_selection_announcement().contains("beta")
    }).await?;
    on_ui(ui, |ui| {
        key(&ui, Key::Control);
        key(&ui, "l");
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    }).await?;
    let path = folder.join("beta/report-同名.txt");
    let revealed = on_ui(ui, |ui| ui.get_revealed_path().to_string()).await?;
    if Path::new(&revealed) != path {
        return Err(failure(&format!("Expected the full selected path at 200% scaling, got {revealed:?}")));
    }
    on_ui(ui, |ui| key(&ui, Key::Escape)).await?;
    ui_wait(ui, "keyboard focus returning from the path field", |ui| ui.get_query_focused()).await?;
    take_opened();
    press(ui, Key::Return).await?;
    expect_opened(&path).await?;
    println!("Keyboard search, scope, selection and full path passed with high contrast, reduced motion, large text and 200% scaling");
    Ok(())
}

async fn verify_monitor_placement(ui: &Weak<SearchBar>) -> VelocityResult<()> {
    use velocity_core::config::SearchPlacement;
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONULL},
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, WS_POPUP},
    };
    unsafe extern "system" fn record(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        unsafe { (*(data as *mut Vec<HMONITOR>)).push(monitor) };
        1
    }
    let outcome = on_ui(ui, |ui| {
        let hwnd = crate::window_placement::window_handle(ui.window()).ok_or_else(|| failure("No native search window"))?;
        let mut monitors = Vec::<HMONITOR>::new();
        unsafe { EnumDisplayMonitors(null_mut(), std::ptr::null(), Some(record), (&mut monitors as *mut Vec<HMONITOR>) as LPARAM) };
        let original = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
        let Some(destination) = monitors.into_iter().find(|monitor| *monitor != original) else { return Ok(None) };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(destination, &mut info) } == 0 { return Err(failure("Could not read the alternate monitor")); }
        let target = unsafe {
            CreateWindowExW(0, windows_sys::w!("STATIC"), windows_sys::w!("Velocity placement fixture"), WS_POPUP,
                info.rcWork.left + 24, info.rcWork.top + 24, 100, 100, null_mut(), null_mut(), null_mut(), std::ptr::null())
        };
        if target.is_null() { return Err(failure("Could not create the placement fixture")); }
        crate::show_window_at(ui.clone_strong(), target as usize, SearchPlacement::ActiveMonitor);
        let moved = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) == destination };
        unsafe { SetWindowPos(hwnd, null_mut(), -30000, -30000, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER) };
        crate::show_window_at(ui.clone_strong(), target as usize, SearchPlacement::LastPosition);
        let recovered = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) == destination };
        if !moved || !recovered || !ui.get_query_focused() {
            unsafe { DestroyWindow(target) };
            return Err(failure("Monitor placement did not recover the search window and focus"));
        }
        Ok(Some((hwnd as usize, target as usize, destination as usize)))
    }).await??;
    if let Some((hwnd, target, monitor)) = outcome {
        sleep(Duration::from_millis(200)).await;
        let correct = on_ui(ui, move |ui| {
            unsafe { DestroyWindow(target as HWND) };
            let actual = unsafe { MonitorFromWindow(hwnd as HWND, MONITOR_DEFAULTTONULL) };
            actual as usize == monitor && ui.get_query_focused()
        }).await?;
        if !correct { return Err(failure("Placement or focus changed after the window settled")); }
        println!("Active-monitor placement, off-screen recovery and query focus passed on two displays");
    } else { println!("A second display was unavailable for the window placement check"); }
    Ok(())
}

async fn verify_hotkey_layout_change(ui: &Weak<SearchBar>, trigger: impl Fn() -> io::Result<()>) -> VelocityResult<()> {
    let change = on_ui(ui, |ui| {
        let original = unsafe { GetKeyboardLayout(0) };
        let count = unsafe { GetKeyboardLayoutList(0, null_mut()) };
        if count < 2 { return None; }
        let mut layouts = vec![null_mut(); count as usize];
        let count = unsafe { GetKeyboardLayoutList(count, layouts.as_mut_ptr()) };
        let alternate = layouts[..count as usize].iter().find(|&&layout| layout != original).copied()?;
        let window = ui.window().window_handle();
        let RawWindowHandle::Win32(window) = window.window_handle().ok()?.as_raw() else { return None };
        let hwnd = window.hwnd.get() as HWND;
        (unsafe { PostMessageW(hwnd, WM_INPUTLANGCHANGEREQUEST, 0, alternate as isize) } != 0)
            .then_some((hwnd as usize, original as usize, alternate as usize))
    }).await?;
    let Some((hwnd, original, alternate)) = change else {
        println!("A second keyboard layout was unavailable for the shortcut test");
        return Ok(());
    };
    let result = async {
        ui_wait(ui, "the alternate keyboard layout", move |_| unsafe { GetKeyboardLayout(0) as usize == alternate }).await?;
        trigger()?;
        ui_wait(ui, "the shortcut hiding search on the alternate layout", |ui| !ui.window().is_visible()).await?;
        sleep(Duration::from_millis(200)).await;
        trigger()?;
        ui_wait(ui, "the shortcut showing search on the alternate layout", |ui| ui.window().is_visible()).await?;
        println!("Shortcut hide and show passed after changing the test window keyboard layout");
        Ok(())
    }.await;
    unsafe { PostMessageW(hwnd as HWND, WM_INPUTLANGCHANGEREQUEST, 0, original as LPARAM) };
    result
}

async fn verify_distinct_locations(ui: &Weak<SearchBar>, root: &Path) -> VelocityResult<()> {
    let original = on_ui(ui, |ui| ui.window().size()).await?;
    let cases = [
        ("wide", 984., r"Orion\2026", "Orion/2026"),
        ("compact", 650., r"Acme\2026", "Acme/2026"),
    ];
    for (layout, width, label, folder) in cases {
        on_ui(ui, move |ui| ui.window().set_size(slint::LogicalSize::new(width, 620.).to_physical(ui.window().scale_factor()))).await?;
        ui_wait(ui, "the requested results layout", move |ui| {
            let window = ui.window();
            (window.size().to_logical(window.scale_factor()).width < 780.) == (layout == "compact")
        }).await?;
        take_opened();
        let started = Instant::now();
        search(ui, "client-summary").await?;
        ui_wait(ui, "three shortest parent labels", |ui| {
            ui.get_search_results().iter().map(|row| row.location.to_string()).eq(
                [r"Acme\2026", "2025", r"Orion\2026"].map(str::to_owned),
            )
        }).await?;
        let selected = root.join(folder).join("client-summary.txt");
        on_ui(ui, move |ui| {
            for _ in 0..ui.get_search_results().row_count() {
                if ui.get_detail().location == label {
                    break;
                }
                key(&ui, Key::DownArrow);
            }
            key(&ui, Key::Control);
            key(&ui, "l");
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        }).await?;
        let shown = on_ui(ui, |ui| ui.get_revealed_path().to_string()).await?;
        if Path::new(&shown) != selected {
            return Err(failure(&format!("Full path was unavailable by keyboard in {layout} layout: {shown}")));
        }
        on_ui(ui, |ui| { key(&ui, Key::Escape); key(&ui, Key::Return); }).await?;
        expect_opened(&selected).await?;
        if take_opened() != [selected] {
            return Err(failure("Keyboard navigation opened an unexpected same-named file"));
        }
        println!("Same-name {layout} layout opened the intended file in {} ms", started.elapsed().as_millis());
    }
    on_ui(ui, move |ui| ui.window().set_size(original)).await?;
    Ok(())
}

async fn verify_paging(
    ui: &Weak<SearchBar>,
    native: &Arc<FolderProvider>,
    root: &Path,
) -> VelocityResult<()> {
    search(ui, "dispatch").await?;
    ui_wait(ui, "a pageable first page", |ui| {
        ui.get_can_load_more() && ui.get_result_summary() == "100 of 106 results"
    })
    .await?;
    for _ in 0..100 {
        if on_ui(ui, |ui| ui.get_detail().id == 99).await? {
            break;
        }
        press(ui, Key::PageDown).await?;
    }
    ui_wait(ui, "keyboard movement to the last loaded row", |ui| {
        ui.get_detail().id == 99
    })
    .await?;
    press(ui, Key::PageDown).await?;
    ui_wait(ui, "the first new row after Page Down", |ui| {
        ui.get_result_summary() == "106 results"
            && ui.get_result_position() == "Result 101 of 106"
            && !ui.get_can_load_more()
    })
    .await?;
    for _ in 0..5 {
        press(ui, Key::DownArrow).await?;
    }
    let position = on_ui(ui, |ui| ui.get_result_position()).await?;
    if position != "Result 106 of 106" {
        return Err(failure(&format!(
            "Expected Result 106 of 106 after five Down presses, got {position}"
        )));
    }
    let folder = root.join("dispatch-z-archive");
    expect_selection(ui, &folder).await?;
    take_opened();
    press(ui, Key::Return).await?;
    expect_folder(ui, &folder).await?;
    for _ in 0..7 {
        press(ui, Key::UpArrow).await?;
    }
    expect_selection(ui, &root.join("dispatch-099.txt")).await?;

    search(ui, "dispatch").await?;
    ui_wait(ui, "page one before renaming a file", |ui| ui.get_can_load_more()).await?;
    let native = native.clone();
    let root = root.to_owned();
    on_ui(ui, move |ui| {
        let revision = native.status().revision;
        let late = root.join("dispatch-y-late.txt");
        fs::rename(root.join("dispatch-001.txt"), &late)?;
        // A date after the last file moves the row from the first page to the second.
        let time = fs::metadata(root.join("dispatch-105.txt"))?.modified()? - Duration::from_secs(5);
        fs::OpenOptions::new().write(true).open(&late)?.set_times(fs::FileTimes::new().set_modified(time))?;
        // Keep the UI timer from refreshing page one before the next-page request.
        let deadline = Instant::now() + Duration::from_secs(3);
        while native.status().revision == revision {
            if Instant::now() >= deadline {
                return Err(failure("The rename did not publish a new index revision"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        ui.invoke_next_page_requested();
        Ok(())
    })
    .await??;
    let expected: Vec<_> = (2..=105)
        .map(|number| format!("dispatch-{number:03}.txt"))
        .chain(["dispatch-y-late.txt".into(), "dispatch-z-archive".into()])
        .collect();
    ui_wait(
        ui,
        "all refreshed results in order without skipped or duplicate rows",
        move |ui| {
            let rows = ui.get_search_results();
            rows.row_count() == expected.len()
                && rows.iter().zip(&expected).all(|(row, name)| row.name == name.as_str())
        },
    )
    .await?;

    search(ui, "dispatch").await?;
    ui_wait(ui, "page one before changing the query", |ui| ui.get_can_load_more()).await?;
    on_ui(ui, |ui| {
        ui.invoke_next_page_requested();
        enter_query(&ui, "report-needle");
    })
    .await?;
    ui_wait(ui, "the new query after canceling paging", |ui| {
        ui.get_result_summary() == "1 result" && ui.get_detail().name == "report-needle.txt"
    })
    .await?;
    sleep(Duration::from_millis(200)).await;
    if on_ui(ui, |ui| ui.get_search_results().row_count()).await? != 1 {
        return Err(failure("A page from the old query changed the new results"));
    }
    println!("Keyboard paging, row 106 open, return to row 99, rename and query changes passed");
    Ok(())
}

async fn verify_live_selection(ui: &Weak<SearchBar>, root: &Path) -> VelocityResult<()> {
    let first = root.join("stable-a");
    let selected = root.join("stable-b");
    let last = root.join("stable-c");
    // The newest folder comes first.
    fs::create_dir(&last)?;
    sleep(Duration::from_millis(1100)).await;
    fs::create_dir(&selected)?;
    // Both must be indexed first, because a row that arrives later does not take the selection.
    for name in ["stable-c", "stable-b"] {
        search(ui, name).await?;
        ui_wait(ui, "each live selection folder", move |ui| {
            ui.get_result_summary() == "1 result" && ui.get_detail().name == name
        }).await?;
    }
    search(ui, "stable-").await?;
    ui_wait(ui, "the live selection fixture", |ui| ui.get_result_summary() == "2 results").await?;
    expect_selection(ui, &selected).await?;

    take_opened();
    on_ui(ui, move |ui| {
        fs::create_dir(first)?;
        key(&ui, Key::Return);
        Ok::<(), io::Error>(())
    })
    .await??;
    expect_folder(ui, &selected).await?;
    ui_wait(ui, "the existing selection after a new row above it", |ui| {
        ui.get_result_position() == "Result 2 of 3" && ui.get_detail().name == "stable-b"
    })
    .await?;
    take_opened();
    press(ui, Key::Return).await?;
    expect_folder(ui, &selected).await?;

    take_opened();
    on_ui(ui, move |ui| {
        fs::remove_dir(selected)?;
        key(&ui, Key::Return);
        Ok::<(), io::Error>(())
    })
    .await??;
    ui_wait(ui, "the cleared selection after removal and refresh", |ui| {
        ui.get_selection_lost() && ui.get_detail().id == -1 && ui.get_result_summary() == "2 results"
    })
    .await?;
    press(ui, Key::Return).await?;
    if !take_opened().is_empty() {
        return Err(failure("Enter opened a different row after the selection vanished"));
    }
    press(ui, Key::DownArrow).await?;
    expect_selection(ui, &root.join("stable-a")).await?;
    if on_ui(ui, |ui| ui.get_selection_lost()).await? {
        return Err(failure("Selecting an available result did not clear recovery"));
    }

    fs::remove_dir(root.join("stable-a"))?;
    ui_wait(ui, "selection cleared on automatic refresh before Enter", |ui| {
        ui.get_result_summary() == "1 result" && ui.get_selection_lost() && ui.get_detail().id == -1
    })
    .await?;
    press(ui, Key::Return).await?;
    if !take_opened().is_empty() {
        return Err(failure("Enter replaced a removed selection with the only remaining row"));
    }
    println!("Live updates kept the selected path, and Enter stopped when it disappeared");
    Ok(())
}

async fn ui_wait(
    ui: &Weak<SearchBar>,
    what: &str,
    condition: impl Fn(&SearchBar) -> bool + Send + Sync + 'static,
) -> VelocityResult<()> {
    let condition = Arc::new(condition);
    timeout(Duration::from_secs(8), async {
        loop {
            let condition = condition.clone();
            if on_ui(ui, move |ui| condition(&ui)).await? {
                return Ok(());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| failure(&format!("Timed out waiting for {what}")))?
}

async fn search(ui: &Weak<SearchBar>, text: &'static str) -> VelocityResult<()> {
    on_ui(ui, move |ui| enter_query(&ui, text)).await
}

pub(super) fn enter_query(ui: &SearchBar, text: &str) {
    // Chips from the search before stay until someone removes them.
    ui.set_visual_filters("".into());
    ui.invoke_focus_search();
    key(ui, Key::Control);
    key(ui, "a");
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    if text.is_empty() { key(ui, Key::Backspace); }
    for ch in text.chars() {
        key(ui, ch);
    }
}

async fn press(ui: &Weak<SearchBar>, value: impl Into<slint::SharedString>) -> VelocityResult<()> {
    let value = value.into();
    on_ui(ui, move |ui| {
        ui.invoke_focus_search();
        key(&ui, value);
    })
    .await
}

async fn verify_launcher(ui: &Weak<SearchBar>) -> VelocityResult<()> {
    search(ui, "> board").await?;
    ui_wait(ui, "the launcher off by default", |ui| {
        !ui.get_launcher_enabled() && ui.get_launcher_items().row_count() == 0
    }).await?;
    on_ui(ui, |ui| ui.invoke_launcher_setting(true)).await?;
    ui_wait(ui, "the two fixture bookmarks", |ui| {
        ui.get_launcher_items().row_count() == 2
            && ui.get_launcher_items().row_data(0).is_some_and(|row| row.title == "Board Alpha")
    }).await?;
    search(ui, "").await?;
    on_ui(ui, |ui| ui.invoke_recent_action(true)).await?;
    search(ui, "> board").await?;
    ui_wait(ui, "the two bookmarks before learning", |ui| ui.get_launcher_items().row_count() == 2).await?;
    press(ui, Key::Return).await?;
    if !LAUNCHED.lock().unwrap().is_empty() {
        return Err(failure("The launcher opened an item without a selection"));
    }
    press(ui, Key::DownArrow).await?;
    press(ui, Key::DownArrow).await?;
    press(ui, Key::Return).await?;
    ui_wait(ui, "a repeated query ranking the selected bookmark first", |ui| {
        ui.get_launcher_items().row_data(0).is_some_and(|row| row.title == "Board Beta")
    }).await?;
    if std::mem::take(&mut *LAUNCHED.lock().unwrap()) != ["Board Beta"] {
        return Err(failure("The launcher did not route the selected bookmark"));
    }
    search(ui, "> boa").await?;
    ui_wait(ui, "launch frequency affecting another matching query", |ui| {
        ui.get_launcher_items().row_data(0).is_some_and(|row| row.title == "Board Beta")
    }).await?;
    on_ui(ui, |ui| ui.invoke_launcher_setting(false)).await?;
    ui_wait(ui, "default launcher order returning after reset", |ui| {
        ui.get_launcher_items().row_data(0).is_some_and(|row| row.title == "Board Alpha")
    }).await?;
    search(ui, "> display").await?;
    ui_wait(ui, "a Windows Settings entry", |ui| {
        ui.get_launcher_items().row_data(0).is_some_and(|row| row.title == "Display settings")
    }).await?;
    search(ui, "> fixture app").await?;
    ui_wait(ui, "an installed shortcut entry", |ui| {
        ui.get_launcher_items().row_data(0).is_some_and(|row| row.title == "Fixture App")
    }).await?;
    press(ui, Key::DownArrow).await?;
    press(ui, Key::Return).await?;
    if std::mem::take(&mut *LAUNCHED.lock().unwrap()) != ["Fixture App"] {
        return Err(failure("Windows Shell did not open the fixture app shortcut"));
    }
    search(ui, "report-needle").await?;
    on_ui(ui, |ui| ui.invoke_filter_requested(1)).await?;
    ui_wait(ui, "the file-only search remaining separate from the launcher", |ui| {
        !ui.get_launcher_view() && ui.get_result_summary() == "1 result" && ui.get_detail().name == "report-needle.txt"
    }).await?;
    on_ui(ui, |ui| {
        ui.invoke_filter_requested(0);
        ui.invoke_recent_action(true);
        ui.invoke_launcher_setting(true);
    }).await?;
    println!("Launcher found apps, Settings and web bookmarks, learned an explicit selection, and reset ranking");
    Ok(())
}

async fn verify_quick_access(ui: &Weak<SearchBar>, stage: &Path, trigger: &impl Fn() -> io::Result<()>) -> VelocityResult<()> {
    let directory = stage.join("healthy/quick-notes");
    let path = directory.join("frequent note.txt");
    on_ui(ui, |ui| ui.invoke_recent_action(true)).await?;
    on_ui(ui, |ui| { let _ = ui.hide(); }).await?;
    take_opened();
    let start = Instant::now();
    trigger()?;
    ui_wait(ui, "the window reopening for a recurring search", |ui| ui.window().is_visible()).await?;
    search(ui, "frequent note").await?;
    ui_wait(ui, "the recurring file", |ui| ui.get_detail().name == "frequent note.txt").await?;
    on_ui(ui, |ui| ui.invoke_pin_selected(ui.get_detail().id)).await?;
    press(ui, Key::Return).await?;
    expect_opened(&path).await?;
    let regular = start.elapsed().as_millis();
    search(ui, "").await?;
    ui_wait(ui, "the pinned folder and recent file", |ui| ui.get_quick_items().row_count() == 2).await?;
    on_ui(ui, |ui| { let _ = ui.hide(); }).await?;
    take_opened();
    let start = Instant::now();
    trigger()?;
    ui_wait(ui, "the window reopening with recents", |ui| ui.window().is_visible() && ui.get_quick_items().row_count() == 2).await?;
    press(ui, Key::DownArrow).await?;
    press(ui, Key::DownArrow).await?;
    press(ui, Key::Return).await?;
    expect_opened(&path).await?;
    println!("Recurring file opened in {regular} ms through search and {} ms through recents", start.elapsed().as_millis());

    let trustee = format!("*{}", std::env::var("VELOCITY_FIXTURE_SID").map_err(|error| failure(&error.to_string()))?);
    let permission = std::process::Command::new("icacls.exe").arg(&path).arg("/deny").arg(format!("{trustee}:(R)")).output()?;
    if !permission.status.success() { return Err(failure("Could not deny read access on the fixture")); }
    on_ui(ui, |ui| ui.invoke_refresh_quick()).await?;
    let restricted = ui_wait(ui, "a restricted file leaving recents", |ui| {
        ui.get_quick_items().row_count() == 1 && ui.get_quick_items().row_data(0).is_some_and(|row| row.pinned)
    }).await;
    let restore = std::process::Command::new("icacls.exe").arg(&path).arg("/remove:d").arg(&trustee).output()?;
    if !restore.status.success() { return Err(failure("Could not restore fixture read access")); }
    restricted?;
    fs::remove_file(&path)?;
    on_ui(ui, |ui| ui.invoke_refresh_quick()).await?;
    ui_wait(ui, "a deleted file leaving recents", |ui| {
        ui.get_quick_items().row_count() == 1 && ui.get_quick_items().row_data(0).is_some_and(|row| row.pinned)
    }).await?;
    let moved = stage.join("offline-quick-notes");
    fs::rename(&directory, &moved)?;
    ui_wait(ui, "a folder becoming unavailable", |ui| ui.get_quick_items().row_count() == 0).await?;
    fs::rename(moved, directory)?;
    ui_wait(ui, "the pin returning when its folder is available", |ui| ui.get_quick_items().row_count() == 1).await?;
    on_ui(ui, |ui| {
        ui.invoke_quick_action(0, true);
        ui.invoke_recent_action(false);
        ui.invoke_recent_action(true);
    }).await?;
    ui_wait(ui, "recents cleared and disabled", |ui| !ui.get_recent_enabled() && ui.get_quick_items().row_count() == 0).await?;
    println!("Quick access hid restricted, deleted, and unavailable entries");
    Ok(())
}

async fn verify_filter_controls(ui: &Weak<SearchBar>) -> VelocityResult<()> {
    search(ui, "plan").await?;
    on_ui(ui, |ui| {
        ui.invoke_submit_filter("in".into(), "alpha".into());
        ui.invoke_submit_filter("ext".into(), "txt".into());
        ui.invoke_submit_filter("ext".into(), ".pdf, docx".into());
        ui.invoke_submit_filter("exclude".into(), "draft".into());
    }).await?;
    ui_wait(ui, "the visual filters selecting the intended PDF", |ui| {
        ui.get_result_summary() == "1 result" && ui.get_detail().name == "plan.pdf"
            && ui.get_visual_filter_actions().row_count() == 3 && ui.get_query_text() == "plan"
    }).await?;
    on_ui(ui, |ui| {
        ui.invoke_submit_filter("modified".into(), "01/12/2026".into());
    }).await?;
    ui_wait(ui, "an invalid date keeping the current search", |ui| {
        ui.get_filter_error().contains("Enter a date") && ui.get_visual_filter_actions().row_count() == 3
    }).await?;
    on_ui(ui, |ui| ui.invoke_restore_filters("".into())).await?;
    println!("Built-in filters kept the filename text, applied folder, format and exclusion, and rejected an ambiguous date");
    Ok(())
}

async fn verify_plain_filters(ui: &Weak<SearchBar>) -> VelocityResult<()> {
    use chrono::{Datelike, Days, Local};
    let today = Local::now().date_naive();
    let monday = today.checked_sub_days(Days::new(today.weekday().num_days_from_monday().into())).unwrap();
    let from = monday.checked_sub_days(Days::new(7)).unwrap();
    let through = monday.pred_opt().unwrap();
    let manual = format!("ext:pdf in:\"Downloads\" modified:{from}..{through}");
    let natural = Instant::now();
    search(ui, "PDFs in Downloads modified last week").await?;
    ui_wait(ui, "the plain query applying all three filters", |ui| {
        ui.get_result_summary() == "1 result" && ui.get_detail().name == "last-week.pdf"
            && ui.get_reworded() && ui.get_query_filters().iter().map(|chip| chip.label.to_string())
                .eq(["PDFs", "In Downloads", "Modified last week"].map(str::to_owned))
    }).await?;
    let natural_ms = natural.elapsed().as_millis();
    let manual_start = Instant::now();
    on_ui(ui, move |ui| {
        ui.invoke_restore_filters("".into());
        enter_query(&ui, &manual);
    }).await?;
    ui_wait(ui, "the manual filters finding the same file", |ui| {
        ui.get_result_summary() == "1 result" && ui.get_detail().name == "last-week.pdf"
    }).await?;
    println!("Local date filter matched the same file in {natural_ms} ms through plain language and {} ms through manual syntax", manual_start.elapsed().as_millis());
    search(ui, "PDFs in Downloads modified 01/12/2026").await?;
    ui_wait(ui, "ambiguous dates getting an unambiguous format hint", |ui| {
        ui.get_query_note().contains("YYYY-MM-DD")
    }).await?;
    search(ui, "Videos in Downloads modified yesterday").await?;
    ui_wait(ui, "other kinds of files being understood too", |ui| {
        ui.get_query_note().is_empty() && ui.get_query_filters().row_count() == 3 && ui.get_result_summary() == "0 results"
    }).await?;
    on_ui(ui, |ui| ui.invoke_exact_requested()).await?;
    ui_wait(ui, "the exact words being searched instead", |ui| {
        !ui.get_reworded() && ui.get_query_filters().row_count() == 0
    }).await?;
    Ok(())
}

/// Filters never stay in the search box, however they get there.
async fn verify_chips(ui: &Weak<SearchBar>) -> VelocityResult<()> {
    fn shows(ui: &SearchBar, words: &str, chips: &[&str]) -> bool {
        ui.get_query_text() == words
            && ui.get_visual_filter_actions().iter().map(|chip| chip.label.to_string()).eq(chips.iter().map(|chip| (*chip).to_owned()))
    }
    search(ui, "ext:pd").await?;
    ui_wait(ui, "an unfinished filter staying in the box", |ui| shows(ui, "ext:pd", &[])).await?;
    search(ui, "ext:pdf plan").await?;
    ui_wait(ui, "a finished filter leaving only the words", |ui| shows(ui, "plan", &["Format pdf"]) && ui.get_result_summary() != "").await?;
    // Undo after the text changed on its own must not break the box.
    on_ui(ui, |ui| {
        for letter in ["z", "z", "y"] {
            key(&ui, Key::Control);
            key(&ui, letter);
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        }
    }).await?;
    search(ui, "plan exclude:draft").await?;
    ui_wait(ui, "results before leaving the box", |ui| {
        shows(ui, "plan exclude:draft", &[]) && !ui.get_searching() && !ui.get_detail().path.is_empty()
    }).await?;
    on_ui(ui, |ui| key(&ui, Key::DownArrow)).await?;
    ui_wait(ui, "the last filter leaving the box with the focus", |ui| {
        shows(ui, "plan", &["Exclude draft"]) && !ui.get_query_focused() && !ui.get_detail().path.is_empty()
    }).await?;
    search(ui, "size:<1mb \"plan\" in:\"alpha\"").await?;
    ui_wait(ui, "a closing quote finishing a filter", |ui| shows(ui, "\"plan\" ", &["Smaller than 1 MB", "In alpha"])).await?;
    search(ui, "ext:pdf in:alpha ").await?;
    ui_wait(ui, "two chips and an empty box", |ui| shows(ui, "", &["Format pdf", "In alpha"])).await?;
    on_ui(ui, |ui| key(&ui, Key::Backspace)).await?;
    ui_wait(ui, "Backspace removing the last chip", |ui| shows(ui, "", &["Format pdf"]) && ui.get_result_summary() != "").await?;
    on_ui(ui, |ui| ui.invoke_restore_search("PDFs in alpha".into(), 0)).await?;
    ui_wait(ui, "plain words staying as they were typed", |ui| ui.get_query_text() == "PDFs in alpha").await?;
    on_ui(ui, |ui| ui.invoke_restore_filters("".into())).await?;
    println!("Finished filters became chips and left only the words in the search box");
    Ok(())
}

async fn verify_query_syntax(ui: &Weak<SearchBar>) -> VelocityResult<()> {
    search(ui, "ext:").await?;
    ui_wait(ui, "inline extension help", |ui| ui.get_syntax_hint().contains("ext:pdf")).await?;
    let start = Instant::now();
    search(ui, "in:alpha exclude:draft exr:pdf").await?;
    ui_wait(ui, "a repair for the mistyped extension operator", |ui| {
        ui.get_operator_suggestions().row_data(0).is_some_and(|action| action.label == "ext:")
    }).await?;
    on_ui(ui, |ui| {
        let action = ui.get_operator_suggestions().row_data(0).unwrap();
        ui.invoke_restore_search(action.expression, ui.get_result_filter());
    }).await?;
    let corrected = ui_wait(ui, "only the PDF in the project without drafts", |ui| {
        ui.get_result_summary() == "1 result" && ui.get_detail().name == "plan.pdf"
            && ui.get_visual_filter_actions().row_count() == 3 && ui.get_query_text().is_empty() && ui.get_query_focused()
    }).await;
    if corrected.is_err() {
        let details = on_ui(ui, |ui| format!(
            "summary = {}, selected = {}, filters = {}, focus = {}, status = {}",
            ui.get_result_summary(), ui.get_detail().name, ui.get_visual_filter_actions().row_count(),
            ui.get_query_focused(), ui.get_status_text()
        )).await?;
        return Err(failure(&format!("The corrected filter did not settle. {details}")));
    }
    println!("Recovered from a mistyped search operator in {} ms", start.elapsed().as_millis());
    on_ui(ui, |ui| {
        let action = ui.get_visual_filter_actions().iter().find(|action| action.label == "Exclude draft").unwrap();
        ui.invoke_restore_filters(action.expression);
    }).await?;
    ui_wait(ui, "removing only the exclusion filter", |ui| {
        ui.get_result_summary() == "2 results" && ui.get_visual_filter_actions().row_count() == 2
    }).await?;
    verify_chips(ui).await?;
    Ok(())
}

async fn verify_suggestions(ui: &Weak<SearchBar>, root: &Path) -> VelocityResult<()> {
    search(ui, "qxz").await?;
    ui_wait(ui, "a short miss without guesses", |ui| ui.get_result_summary() == "0 results").await?;
    for (text, filename, suggested) in [
        ("quaterly budg", "quarterly budget.txt", true),
        ("résmué", "résumé.txt", true),
        ("quarterly budget.txt", "quarterly budget.txt", false),
        ("qxy", "qxy.txt", false),
    ] {
        take_opened();
        let start = Instant::now();
        on_ui(ui, move |ui| {
            enter_query(&ui, text);
            if suggested { key(&ui, Key::Return); }
        }).await?;
        ui_wait(ui, "the intended file in the first five rows", move |ui| {
            !ui.get_searching() && ui.get_search_results().iter().take(5).enumerate().any(|(index, row)| {
                row.name == filename && row.suggested == suggested && (!suggested
                    || ui.get_suggestion_highlights().row_data(index).is_some_and(|name| {
                        name.spans.iter().any(|span| span.matched)
                    }))
            })
        }).await?;
        if suggested {
            press(ui, Key::Return).await?;
            let (selected, position) = on_ui(ui, move |ui| {
                (ui.get_detail().id, ui.get_search_results().iter().position(|row| row.name == filename))
            }).await?;
            if selected != -1 || !take_opened().is_empty() {
                return Err(failure("A suggestion opened without an explicit selection"));
            }
            for _ in 0..=position.unwrap() {
                press(ui, Key::DownArrow).await?;
            }
        }
        let path = root.join(filename);
        expect_selection(ui, &path).await?;
        press(ui, Key::Return).await?;
        expect_opened(&path).await?;
        if take_opened() != [path] {
            return Err(failure("The search opened a different file from the intended result"));
        }
        println!("Filename search {text:?}: opened intended first-five result in {} ms", start.elapsed().as_millis());
    }
    Ok(())
}

async fn expect_selection(ui: &Weak<SearchBar>, path: &Path) -> VelocityResult<()> {
    let expected = path.to_path_buf();
    let shown = on_ui(ui, |ui| ui.get_detail().path.to_string()).await?;
    if Path::new(&shown) != expected {
        return Err(failure(&format!(
            "Expected selected path {}, got {shown}",
            expected.display()
        )));
    }
    Ok(())
}

async fn expect_opened(path: &Path) -> VelocityResult<()> {
    timeout(Duration::from_secs(5), async {
        while OPENED
            .lock()
            .unwrap()
            .last()
            .is_none_or(|opened| opened != path)
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| failure(&format!("Windows Shell did not open {}", path.display())))
}

/// Folders open in a tab of the same window, and the results stay behind it.
async fn expect_folder(ui: &Weak<SearchBar>, path: &Path) -> VelocityResult<()> {
    let folder = path.to_path_buf();
    ui_wait(ui, &format!("a tab with {}", path.display()), move |ui| {
        ui.get_browsing() && Path::new(ui.get_location().as_str()) == folder
    }).await?;
    on_ui(ui, |ui| {
        ui.invoke_close_tab(ui.get_active_tab());
        ui.invoke_return_to_search();
    }).await?;
    ui_wait(ui, "the results behind the folder", |ui| !ui.get_browsing()).await
}

#[derive(Clone, Copy)]
struct TrayCommands {
    window: usize,
    commands: [u32; 4],
}

impl TrayCommands {
    fn new(menu: &Menu) -> VelocityResult<Self> {
        let mut window = null_mut::<std::ffi::c_void>();
        unsafe extern "system" fn find_tray(hwnd: HWND, context: LPARAM) -> i32 {
            let mut class = [0u16; 64];
            let length = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
            if length > 0 && String::from_utf16_lossy(&class[..length as usize]) == "tray_icon_app"
            {
                unsafe { *(context as *mut HWND) = hwnd };
                return 0;
            }
            1
        }
        // The tray crate creates its menu owner on the application's UI thread.
        unsafe {
            EnumThreadWindows(
                GetCurrentThreadId(),
                Some(find_tray),
                (&mut window as *mut HWND) as LPARAM,
            )
        };
        let commands = std::array::from_fn(|index| unsafe {
            GetMenuItemID(menu.hpopupmenu() as _, index as i32)
        });
        if window.is_null() || commands.contains(&u32::MAX) {
            return Err(failure("The Windows tray menu was not created"));
        }
        Ok(Self {
            window: window as usize,
            commands,
        })
    }

    fn post(self, index: usize) -> io::Result<()> {
        // Feed the same menu notification Windows sends to this tray owner.
        if unsafe {
            PostMessageW(
                self.window as HWND,
                WM_COMMAND,
                self.commands[index] as usize,
                0,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn trigger_hotkey(shortcut: &str) -> io::Result<()> {
    let (modifiers, key) = crate::hotkey::parse(shortcut)?;
    let keys: Vec<_> = [
        (MOD_ALT, VK_MENU),
        (MOD_CONTROL, VK_CONTROL),
        (MOD_SHIFT, VK_SHIFT),
        (MOD_WIN, VK_LWIN),
    ]
    .into_iter()
    .filter_map(|(flag, vk)| (modifiers & flag != 0).then_some(vk))
    .chain([key as u16])
    .collect();
    let input = |vk, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs: Vec<_> = keys
        .iter()
        .map(|&vk| input(vk, 0))
        .chain(keys.iter().rev().map(|&vk| input(vk, KEYEVENTF_KEYUP)))
        .collect();
    if unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    } != inputs.len() as u32
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
