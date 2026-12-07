use std::{fs, path::Path, time::Duration};

use slint::{
    platform::{Key, WindowEvent},
    ComponentHandle, Model, Weak,
};
use velocity_core::VelocityResult;

use crate::{SearchBar, WorkspaceWindow};

use super::{failure, key, on_ui, search, ui_wait};

pub(super) async fn verify(
    search_window: &Weak<SearchBar>,
    workspace: &Weak<WorkspaceWindow>,
    stage: &Path,
) -> VelocityResult<()> {
    let folder = "phase-seven-project";
    let inside = stage.join("healthy").join(folder);
    let outside = stage.join("workspace-outside").join(folder);
    fs::create_dir_all(inside.join("nested"))?;
    fs::create_dir_all(&outside)?;
    for index in 0..65 {
        fs::write(inside.join(format!("document-{index:02}.txt")), "indexed")?;
    }
    fs::write(outside.join("document-20.txt"), "outside the index")?;
    fs::write(
        outside.join("workspace-boundary-unindexed-8436.txt"),
        "outside the index",
    )?;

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
        ui.invoke_go_up();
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
        shortcut(&ui, "w");
        shortcut(&ui, "w");
    })
    .await?;
    if on_ui(workspace, |ui| ui.window().is_visible()).await? {
        return Err(failure("Closing the final tab did not hide the workspace"));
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
