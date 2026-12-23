use std::{fs, path::Path, time::Duration};

use slint::{
    platform::{Key, WindowEvent},
    ComponentHandle, LogicalSize, Model, Weak,
};
use velocity_core::VelocityResult;

use crate::{SearchBar, WorkspaceWindow};

use super::{date_at, failure, key, on_ui, search, take_opened, ui_wait};

const SAVED_NAME: &str = "Phase seven fixture";
const INDEX_QUERY: &str = "document-20.txt";

pub(super) async fn verify(
    search_window: &Weak<SearchBar>,
    workspace: &Weak<WorkspaceWindow>,
    stage: &Path,
) -> VelocityResult<()> {
    let folder = "phase-seven-project";
    let inside = stage.join("healthy").join(folder);
    let outside = stage.join("workspace-outside").join(folder);
    fs::create_dir_all(inside.join("nested"))?;
    let nested = inside.join("nested").join("nested-proof.txt");
    fs::write(&nested, "Found in subfolders")?;
    fs::create_dir_all(&outside)?;
    for index in 0..65 {
        let file = inside.join(format!("document-{index:02}.txt"));
        fs::write(&file, "indexed")?;
        date_at(&file, index)?;
    }
    for (place, name) in (0..).zip(["document-20.txt", "workspace-boundary-unindexed-8436.txt"]) {
        fs::write(outside.join(name), "outside the index")?;
        date_at(&outside.join(name), place)?;
    }

    search(search_window, folder).await?;
    ui_wait(search_window, "the indexed workspace folder", move |ui| {
        ui.get_search_results().row_count() == 1 && ui.get_detail().name == folder
    })
    .await?;
    on_ui(search_window, |ui| {
        key(&ui, Key::UpArrow);
        key(&ui, Key::Control);
        key(&ui, Key::Shift);
        key(&ui, Key::Return);
        for modifier in [Key::Shift, Key::Control] {
            ui.window().dispatch_event(WindowEvent::KeyReleased {
                text: modifier.into(),
            });
        }
    })
    .await?;
    let inside = inside.to_string_lossy().into_owned();
    let outside = outside.to_string_lossy().into_owned();
    check_folder(workspace, &inside, 66).await?;
    if on_ui(search_window, |ui| !ui.window().is_visible() || !ui.get_browsing()).await? {
        return Err(failure(
            "Folder browsing did not take over the visible search window",
        ));
    }
    let inside_id = on_ui(workspace, |ui| {
        ui.invoke_select_row(21);
        ui.invoke_restore_scroll(612.);
        ui.get_active_tab()
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(60)).await;
    let scroll = on_ui(workspace, |ui| ui.invoke_list_scroll()).await?;
    if scroll < 100. {
        return Err(failure("Could not scroll the indexed folder"));
    }

    on_ui(workspace, |ui| {
        ui.invoke_apply_filter("nested-proof.txt".into(), false)
    })
    .await?;
    workspace_wait(workspace, "a filter limited to the open folder", |ui| {
        !ui.get_first().loading
            && ui.get_first().query == "nested-proof.txt"
            && ui.get_first().scope == "Current folder"
            && ui.get_items().row_count() == 0
    })
    .await?;
    on_ui(workspace, |ui| {
        ui.invoke_apply_filter("nested-proof.txt".into(), true)
    })
    .await?;
    workspace_wait(workspace, "one recursive match", |ui| {
        ui.get_first().recursive
            && ui.get_items().row_count() == 1
            && ui
                .get_items()
                .row_data(0)
                .is_some_and(|row| row.name == "nested-proof.txt")
    })
    .await?;
    take_opened();
    on_ui(workspace, |ui| {
        ui.invoke_select_row(0);
        ui.invoke_focus_list();
        dispatch(&ui, Key::Return);
    })
    .await?;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let opened = take_opened();
            if !opened.is_empty() {
                return if opened == [nested] {
                    Ok(())
                } else {
                    Err(failure("Opened the wrong recursive result"))
                };
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| failure("Opening the recursive result timed out"))??;
    on_ui(workspace, |ui| dispatch(&ui, Key::Escape)).await?;
    check_folder(workspace, &inside, 66).await?;
    if on_ui(workspace, |ui| ui.get_selected_row()).await? != 21 {
        return Err(failure(
            "Escape lost the selection from before the folder filter",
        ));
    }

    on_ui(workspace, |ui| shortcut(&ui, "t")).await?;
    let outside_path = outside.clone();
    let outside_id = on_ui(workspace, move |ui| {
        ui.invoke_enter_address(outside_path.into());
        ui.get_active_tab()
    })
    .await?;
    if inside_id == outside_id {
        return Err(failure("Ctrl+T did not open an independent tab"));
    }
    check_folder(workspace, &outside, 2).await?;
    on_ui(workspace, |ui| {
        ui.invoke_select_row(0);
        let parent = ui.get_crumbs().row_count() - 2;
        ui.invoke_enter_crumb(parent as i32);
    })
    .await?;
    check_folder(
        workspace,
        &stage.join("workspace-outside").to_string_lossy(),
        1,
    )
    .await?;
    on_ui(workspace, |ui| ui.invoke_go_back()).await?;
    check_folder(workspace, &outside, 2).await?;
    let selected = on_ui(workspace, |ui| ui.get_selected_row()).await?;
    if selected != 0 {
        return Err(failure("Back lost the external tab’s selected file"));
    }

    on_ui(workspace, |ui| shortcut(&ui, Key::Tab)).await?;
    check_folder(workspace, &inside, 66).await?;
    let (actual_tab, actual_row, selected, actual_scroll) = on_ui(workspace, |ui| {
        let row = ui.get_selected_row();
        let name = ui
            .get_items()
            .row_data(row as usize)
            .map(|item| item.name.to_string());
        (ui.get_active_tab(), row, name, ui.invoke_list_scroll())
    })
    .await?;
    if actual_tab != inside_id
        || actual_row != 21
        || selected.as_deref() != Some("document-20.txt")
        || (actual_scroll - scroll).abs() >= 1.
    {
        return Err(failure(&format!("Tab {inside_id} lost its state after switching: tab {actual_tab}, row {actual_row}, name {selected:?}, scroll {actual_scroll}, expected scroll {scroll}")));
    }

    let missing = stage
        .join("workspace-unavailable")
        .to_string_lossy()
        .into_owned();
    on_ui(workspace, move |ui| {
        ui.invoke_new_tab();
        ui.invoke_enter_address(missing.into());
        shortcut(&ui, "w");
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    check_folder(workspace, &outside, 2).await?;
    if !on_ui(workspace, move |ui| {
        ui.get_tabs().row_count() == 2
            && ui.get_active_tab() == outside_id
            && ui.get_problem().is_empty()
    })
    .await?
    {
        return Err(failure(
            "A closed tab’s pending read changed the active workspace",
        ));
    }

    on_ui(workspace, |ui| {
        dispatch_modifier(&ui, Key::Shift, true);
        shortcut(&ui, "t");
        dispatch_modifier(&ui, Key::Shift, false);
    })
    .await?;
    workspace_wait(workspace, "the reopened offline tab", |ui| {
        ui.get_tabs().row_count() == 3 && ui.get_problem().contains("unavailable")
    })
    .await?;
    on_ui(workspace, |ui| shortcut(&ui, "w")).await?;
    advanced_tabs(search_window, workspace, &outside).await?;
    save_split(search_window, workspace, &inside, &outside, inside_id).await?;
    on_ui(workspace, |ui| {
        shortcut(&ui, "w");
        shortcut(&ui, "w");
        shortcut(&ui, "w");
    })
    .await?;
    if on_ui(workspace, |ui| !ui.window().is_visible() || ui.get_browsing()).await? {
        return Err(failure("Closing the final tab did not restore search in the same window"));
    }
    search(search_window, "report-needle.txt").await?;
    ui_wait(
        search_window,
        "compact search still returning indexed results",
        |ui| {
            ui.window().is_visible()
                && ui.get_search_results().row_count() == 1
                && ui.get_detail().name == "report-needle.txt"
        },
    )
    .await?;
    search(search_window, "workspace-boundary-unindexed-8436.txt").await?;
    ui_wait(
        search_window,
        "compact search still available without indexing the browsed folder",
        |ui| {
            ui.window().is_visible()
                && !ui.get_searching()
                && ui.get_search_results().row_count() == 0
                && ui.get_result_summary() == "0 results"
        },
    )
    .await?;
    println!("Workspace browsed outside the index, preserved tab selection and scroll, discarded a closed tab’s read, and left compact search ready");
    Ok(())
}

async fn advanced_tabs(
    search: &Weak<SearchBar>,
    ui: &Weak<WorkspaceWindow>,
    outside: &str,
) -> VelocityResult<()> {
    on_ui(ui, |ui| ui.invoke_duplicate_tab()).await?;
    check_folder(ui, outside, 2).await?;
    let duplicated = on_ui(ui, |ui| {
        let id = ui.get_active_tab();
        ui.invoke_move_tab(true);
        if ui.get_tabs().row_data(1).is_some_and(|tab| tab.id == id) {
            ui.invoke_detach_tab();
            true
        } else {
            false
        }
    })
    .await?;
    if !duplicated {
        return Err(failure("Could not reorder the duplicate tab"));
    }
    let outside = outside.to_owned();
    workspace_wait(
        ui,
        "the detached folder in an independent window",
        move |ui| {
            let mut found = false;
            crate::workspace::for_each_detached(|window| {
                found |= window.window().is_visible()
                    && window.get_location() == outside.as_str()
                    && window.get_selected_row() == 0
                    && window.get_items().row_count() == 2;
            });
            found && ui.get_tabs().row_count() == 2
        },
    )
    .await?;
    on_ui(ui, |_| {
        crate::workspace::for_each_detached(WorkspaceWindow::invoke_return_to_search);
    })
    .await?;
    ui_wait(search, "Search reopened from the detached workspace", |ui| {
        ui.window().is_visible()
    })
    .await?;
    let search_focused = on_ui(search, |ui| {
        let query = ui.get_query_text();
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: "z".into() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: "z".into() });
        let inserted = ui.get_query_text() != query;
        ui.invoke_restore_search(query, ui.get_result_filter());
        inserted
    })
    .await?;
    if !search_focused {
        return Err(failure("Returning to Search did not focus its query"));
    }
    let detached_kept_tab = on_ui(ui, |_| {
        let mut retained = false;
        crate::workspace::for_each_detached(|window| {
            retained |= window.window().is_visible() && window.get_tabs().row_count() == 1
                && window.get_selected_row() == 0;
        });
        retained
    })
    .await?;
    if !detached_kept_tab {
        return Err(failure("Returning to Search discarded the detached workspace"));
    }
    on_ui(ui, |ui| {
        crate::workspace::for_each_detached(|window| {
            window.invoke_close_tab(window.get_active_tab())
        });
        let second = ui.get_tabs().row_data(1).unwrap().id;
        ui.invoke_activate_tab(second);
    })
    .await?;
    Ok(())
}

async fn save_split(
    search: &Weak<SearchBar>,
    ui: &Weak<WorkspaceWindow>,
    inside: &str,
    outside: &str,
    inside_id: i32,
) -> VelocityResult<()> {
    on_ui(ui, |ui| {
        ui.invoke_new_search();
        ui.invoke_apply_filter(INDEX_QUERY.into(), false);
    })
    .await?;
    workspace_wait(ui, "the third tab using the shared index", |ui| {
        ui.get_tabs().row_count() == 3
            && ui.get_first().indexed
            && ui
                .get_items()
                .row_data(0)
                .is_some_and(|row| row.name == INDEX_QUERY)
    })
    .await?;

    on_ui(search, |ui| ui.invoke_retry_requested()).await?;
    on_ui(ui, move |ui| {
        ui.invoke_activate_tab(inside_id);
        ui.invoke_cycle_tab(true);
        ui.invoke_toggle_split();
        ui.invoke_select_row(0);
        ui.invoke_show_other();
    })
    .await?;
    let path = inside.to_owned();
    workspace_wait(
        ui,
        "search source retained while revealing it in the other pane",
        move |ui| {
            ui.get_split()
                && ui.get_first().query == INDEX_QUERY
                && ui.get_first().selected == 0
                && ui.get_second().location == path.as_str()
                && ui.get_second().selected == 21
        },
    )
    .await?;
    let original = on_ui(ui, |ui| {
        let original = ui.window().size();
        ui.window().set_size(LogicalSize::new(1080., 690.).to_physical(ui.window().scale_factor()));
        original
    })
    .await?;
    workspace_wait(ui, "wide panes aligned inside the workspace", |ui| {
        !ui.get_stacked()
            && ui.get_first_pane_top().abs() < 1.
            && ui.get_second_pane_top().abs() < 1.
            && ui.get_second_pane_left() > ui.get_first_pane_width()
            && (ui.get_second_pane_left() + ui.get_second_pane_width()
                - ui.get_pane_content_width())
            .abs()
                < 1.
            && (ui.get_first_pane_height() - ui.get_pane_content_height()).abs() < 1.
    })
    .await?;
    on_ui(ui, |ui| {
        ui.window().set_size(LogicalSize::new(620., 620.).to_physical(ui.window().scale_factor()));
    })
    .await?;
    workspace_wait(ui, "independent panes stacked in a narrow window", |ui| {
        ui.get_stacked()
            && ui.get_split()
            && ui.get_first().query == INDEX_QUERY
            && ui.get_second().rows.row_count() == 66
            && ui.get_first_pane_top().abs() < 1.
            && ui.get_second_pane_top() > ui.get_first_pane_height()
            && (ui.get_second_pane_top() + ui.get_second_pane_height()
                - ui.get_pane_content_height())
            .abs()
                < 1.
    })
    .await?;
    on_ui(ui, move |ui| ui.window().set_size(original)).await?;
    let place = outside.to_owned();
    on_ui(ui, move |ui| {
        ui.invoke_focus_list();
        dispatch(&ui, Key::F6);
        ui.invoke_enter_address(place.into());
        // Name from A to Z, then reversed.
        ui.invoke_change_view(1, 0);
        ui.invoke_change_view(1, 0);
    })
    .await?;
    check_folder(ui, outside, 2).await?;
    on_ui(ui, |ui| {
        ui.invoke_select_row(1);
        ui.invoke_toggle_split();
        ui.invoke_toggle_split();
    })
    .await?;
    let place = outside.to_owned();
    workspace_wait(
        ui,
        "restored destination pane with its own sorting and selection",
        move |ui| {
            ui.get_split()
                && ui.get_second().location == place.as_str()
                && ui.get_second().descending
                && ui.get_second().selected == 1
                && ui.get_first().query == INDEX_QUERY
                && ui.get_second().view.sort == 0
                && ui.get_first().view.sort != 0
        },
    )
    .await?;
    on_ui(ui, |ui| {
        ui.invoke_activate_pane(1);
        ui.invoke_save_workspace(SAVED_NAME.into());
    })
    .await?;
    workspace_wait(ui, "the named workspace saved to disk", |ui| {
        ui.get_session_message() == "Workspace saved"
            && ui.get_saved().iter().any(|name| name == SAVED_NAME)
    })
    .await?;
    println!("Workspace checked folder filtering, subfolder search, indexed tabs, reorder, duplicate, detach, reopen and independent split panes");
    Ok(())
}

pub(super) async fn verify_restart(
    search: &Weak<SearchBar>,
    ui: &Weak<WorkspaceWindow>,
    stage: &Path,
) -> VelocityResult<()> {
    let folder = stage.join("workspace-outside").join("phase-seven-project");
    let offline = folder.with_file_name("offline-fixture");
    fs::rename(&folder, &offline)?;
    on_ui(search, |ui| ui.invoke_show_browsing_workspace()).await?;
    workspace_wait(ui, "the saved name in a new process", |ui| {
        ui.get_saved().iter().any(|name| name == SAVED_NAME)
    })
    .await?;
    on_ui(ui, |ui| ui.invoke_load_workspace(SAVED_NAME.into())).await?;
    let path = folder.to_string_lossy().into_owned();
    let expected = path.clone();
    workspace_wait(
        ui,
        "a split session with an offline but recoverable destination",
        move |ui| {
            let right = ui.get_second();
            ui.get_tabs().row_count() == 3
                && ui.get_split()
                && ui.get_active_pane() == 1
                && right.location == expected.as_str()
                && right.descending
                && right.problem.contains("unavailable")
                && ui.get_first().query == INDEX_QUERY
        },
    )
    .await?;
    on_ui(ui, |ui| ui.invoke_activate_pane(0)).await?;
    workspace_wait(
        ui,
        "indexed search usable independently after restart",
        |ui| {
            ui.get_items()
                .row_data(0)
                .is_some_and(|row| row.name == INDEX_QUERY)
        },
    )
    .await?;
    fs::rename(offline, folder)?;
    on_ui(ui, |ui| {
        ui.invoke_activate_pane(1);
        ui.invoke_refresh();
    })
    .await?;
    check_folder(ui, &path, 2).await?;
    let restored = on_ui(ui, |ui| {
        ui.get_selected_row() == 1 && ui.get_problem().is_empty()
    })
    .await?;
    if !restored {
        return Err(failure(
            "Retry did not recover the saved destination selection",
        ));
    }
    on_ui(ui, |ui| {
        let original = ui.get_tabs().row_data(0).unwrap().id;
        ui.invoke_activate_tab(original);
    })
    .await?;
    workspace_wait(
        ui,
        "the saved folder’s scroll and selection after restart",
        |ui| ui.get_selected_row() == 21 && ui.invoke_list_scroll() >= 100.,
    )
    .await?;
    println!("A fresh process restored three tabs and both panes, preserved scroll and selection, and recovered the unavailable destination");
    Ok(())
}

async fn workspace_wait(
    ui: &Weak<WorkspaceWindow>,
    description: &str,
    condition: impl Fn(WorkspaceWindow) -> bool + Send + Sync + 'static,
) -> VelocityResult<()> {
    let condition = std::sync::Arc::new(condition);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let condition = condition.clone();
            if on_ui(ui, move |ui| condition(ui)).await? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| failure(&format!("Timed out waiting for {description}")))?
}

fn dispatch(ui: &WorkspaceWindow, key: Key) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

fn dispatch_modifier(ui: &WorkspaceWindow, key: Key, press: bool) {
    let event = if press {
        WindowEvent::KeyPressed { text: key.into() }
    } else {
        WindowEvent::KeyReleased { text: key.into() }
    };
    ui.window().dispatch_event(event);
}

async fn check_folder(ui: &Weak<WorkspaceWindow>, path: &str, count: usize) -> VelocityResult<()> {
    let path = path.to_owned();
    let expected = path.clone();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let path = path.clone();
            if on_ui(ui, move |ui| {
                ui.window().is_visible()
                    && ui.get_location() == path.as_str()
                    && ui.get_items().row_count() == count
                    && ui.get_status().starts_with("Current folder")
            })
            .await?
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| {
        failure(&format!(
            "Workspace did not open {expected} with {count} items"
        ))
    })?
}

fn shortcut(ui: &WorkspaceWindow, key: impl Into<slint::SharedString>) {
    let text = key.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
}
