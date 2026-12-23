use std::{fs, path::Path, time::Duration};

use slint::{
    platform::{Key, WindowEvent},
    ComponentHandle, LogicalSize, Model, SharedString, Weak,
};
use velocity_core::VelocityResult;

use super::{failure, on_ui, search, ui_wait};
use crate::{commands::TEST_CLIPBOARD, CommandState, PreviewKind, SearchBar, WorkspaceWindow};

pub(super) async fn verify(
    search_window: &Weak<SearchBar>,
    workspace: &Weak<WorkspaceWindow>,
    stage: &Path,
) -> VelocityResult<()> {
    verify_compact(search_window, stage).await?;
    verify_workspace(search_window, workspace, stage).await?;
    Ok(())
}

async fn verify_compact(search_window: &Weak<SearchBar>, stage: &Path) -> VelocityResult<()> {
    let healthy = stage.join("healthy");
    for name in [
        "palette data é.txt",
        "palette data 日本語.txt",
        "palette data Ω.txt",
    ] {
        fs::write(healthy.join(name), "clipboard fixture")?;
    }
    let size = on_ui(search_window, |ui| {
        let original = ui.window().size();
        ui.window().set_size(LogicalSize::new(590., 470.).to_physical(ui.window().scale_factor()));
        original
    })
    .await?;
    search(search_window, "palette data").await?;
    ui_wait(
        search_window,
        "three Unicode filenames searched with a space",
        |ui| {
            ui.get_search_results().row_count() == 3
                && ui.get_query_focused()
                && ui.get_query_text() == "palette data"
        },
    )
    .await?;
    on_ui(search_window, |ui| shortcut(&ui, "k", &[Key::Control])).await?;
    ui_wait(search_window, "compact command palette open", |ui| {
        ui.global::<CommandState>().get_open()
    })
    .await?;
    on_ui(search_window, |ui| press(&ui, Key::Escape)).await?;
    ui_wait(
        search_window,
        "search editor focus after palette closes",
        |ui| ui.get_query_focused(),
    )
    .await?;
    let expected = on_ui(search_window, |ui| {
        press(&ui, Key::UpArrow);
        press(&ui, Key::DownArrow);
        press(&ui, Key::DownArrow);
        shortcut(&ui, Key::Space, &[Key::Control]);
        press(&ui, Key::UpArrow);
        press(&ui, Key::UpArrow);
        shortcut(&ui, Key::Space, &[Key::Control]);
        press(&ui, Key::DownArrow);
        shortcut(&ui, Key::Space, &[Key::Control]);
        [2, 0, 1]
            .map(|index| {
                ui.get_search_results()
                    .row_data(index)
                    .unwrap()
                    .path
                    .to_string()
            })
            .join("\r\n")
    })
    .await?;
    ui_wait(search_window, "three compact results marked", |ui| {
        ui.get_marked_count() == 3
    })
    .await?;
    TEST_CLIPBOARD.lock().unwrap().clear();
    on_ui(search_window, |ui| shortcut(&ui, Key::F10, &[Key::Shift])).await?;
    ui_wait(search_window, "file actions through Shift+F10", |ui| {
        ui.get_preview_blocked()
            && ui.get_explorer_commands().iter().any(|row| row.label == "Copy path" && row.enabled)
    })
    .await?;
    on_ui(search_window, |ui| {
        // The menu starts on the first row below its icons.
        let index = ui.get_explorer_commands().iter().position(|row| row.label == "Copy path").unwrap();
        for _ in ui.get_explorer_tools() as usize..index {
            press(&ui, Key::DownArrow);
        }
        press(&ui, Key::Return);
    })
    .await?;
    ui_wait(
        search_window,
        "three Unicode paths copied in the order marked",
        move |ui| {
            ui.get_result_focused()
                && ui.get_detail().id == 1
                && ui.get_action_notice() == "3 paths copied"
                && *TEST_CLIPBOARD.lock().unwrap() == expected
        },
    )
    .await?;
    on_ui(search_window, move |ui| ui.window().set_size(size)).await?;
    println!("Command palette preserved compact search spaces and focus and copied three Unicode paths in selection order");
    Ok(())
}

async fn verify_workspace(
    search_window: &Weak<SearchBar>,
    ui: &Weak<WorkspaceWindow>,
    stage: &Path,
) -> VelocityResult<()> {
    let target = stage.join("command-target");
    fs::create_dir_all(&target)?;
    fs::write(
        target.join("command-preview.txt"),
        "Keyboard preview content",
    )?;
    let target = target.to_string_lossy().into_owned();
    on_ui(search_window, |ui| ui.invoke_show_browsing_workspace()).await?;
    let path = target.clone();
    on_ui(ui, move |ui| {
        ui.window().set_size(LogicalSize::new(1080., 690.).to_physical(ui.window().scale_factor()));
        ui.invoke_enter_address(path.into());
        for _ in 0..11 {
            ui.invoke_new_search();
        }
    })
    .await?;
    wait(ui, "twelve workspace tabs", |ui| {
        ui.get_tabs().row_count() == 12
    })
    .await?;
    on_ui(ui, |ui| shortcut(&ui, "p", &[Key::Control])).await?;
    wait(ui, "the tab finder", |ui| {
        ui.global::<CommandState>().get_title() == "Find tab"
    })
    .await?;
    on_ui(ui, |ui| {
        type_text(&ui, "command-target");
        press(&ui, Key::Return);
    })
    .await?;
    let path = target.clone();
    wait(ui, "the named tab opened via the finder", move |ui| {
        ui.get_location() == path.as_str() && ui.get_items().row_count() == 1
    })
    .await?;
    on_ui(ui, |ui| {
        ui.invoke_toggle_split();
        shortcut(&ui, Key::F6, &[]);
    })
    .await?;
    wait(ui, "keyboard focus in the other pane", |ui| {
        ui.get_active_pane() == 1 && ui.get_items().row_count() == 1
    })
    .await?;
    on_ui(ui, |ui| {
        press(&ui, Key::DownArrow);
        shortcut(&ui, "p", &[Key::Alt]);
    })
    .await?;
    wait(ui, "workspace preview opened by Alt+P", |ui| {
        ui.get_preview_shown()
            && ui.get_preview_ready()
            && ui.get_preview_data().kind == PreviewKind::Text
            && ui
                .get_preview_data()
                .text
                .contains("Keyboard preview content")
    })
    .await?;
    on_ui(ui, |ui| shortcut(&ui, "p", &[Key::Alt])).await?;
    wait(ui, "workspace preview closed", |ui| !ui.get_preview_shown()).await?;
    on_ui(ui, |ui| shortcut(&ui, "p", &[Key::Alt])).await?;
    wait(ui, "workspace preview reopened by keyboard", |ui| {
        ui.get_preview_shown() && ui.get_preview_ready()
    })
    .await?;
    on_ui(ui, |ui| shortcut(&ui, "p", &[Key::Control, Key::Shift])).await?;
    wait(ui, "visited-folder picker", |ui| {
        ui.global::<CommandState>().get_title() == "Visited folders"
            && ui
                .global::<CommandState>()
                .get_rows()
                .iter()
                .any(|row| row.label == "command-target")
    })
    .await?;
    on_ui(ui, |ui| {
        type_text(&ui, "command-target");
        press(&ui, Key::Return);
    })
    .await?;
    wait(
        ui,
        "visited folder chooser dismissed after navigation",
        |ui| !ui.global::<CommandState>().get_open() && ui.get_items().row_count() == 1,
    )
    .await?;

    on_ui(ui, |ui| shortcut(&ui, "k", &[Key::Control])).await?;
    wait(ui, "workspace commands", |ui| {
        ui.global::<CommandState>().get_title() == "Commands"
    })
    .await?;
    on_ui(ui, |ui| {
        type_text(&ui, "keyboard shortcuts");
        press(&ui, Key::Return);
    })
    .await?;
    wait(ui, "shortcut settings", |ui| {
        ui.global::<CommandState>().get_title() == "Keyboard shortcuts"
    })
    .await?;
    on_ui(ui, |ui| {
        type_text(&ui, "switch pane");
        press(&ui, Key::Return);
    })
    .await?;
    wait(ui, "shortcut capture for switch pane", |ui| {
        ui.global::<CommandState>().get_capture()
    })
    .await?;
    on_ui(ui, |ui| shortcut(&ui, "p", &[Key::Alt])).await?;
    wait(ui, "a conflicting shortcut rejected", |ui| {
        ui.global::<CommandState>()
            .get_message()
            .contains("Toggle preview")
    })
    .await?;
    on_ui(ui, |ui| press(&ui, Key::F8)).await?;
    wait(ui, "shortcut saved", |ui| {
        !ui.global::<CommandState>().get_open()
    })
    .await?;
    on_ui(ui, |ui| press(&ui, Key::F6)).await?;
    if on_ui(ui, |ui| ui.get_active_pane()).await? != 1 {
        return Err(failure(
            "The old pane shortcut remained active after remapping",
        ));
    }
    on_ui(ui, |ui| press(&ui, Key::F8)).await?;
    wait(ui, "the remapped shortcut switched panes", |ui| {
        ui.get_active_pane() == 0
    })
    .await?;
    let preferences = fs::read_to_string(stage.join("command-shortcuts.toml"))?;
    if !preferences.contains("switch_pane = \"F8\"") {
        return Err(failure("The remapped shortcut was not persisted"));
    }
    on_ui(ui, |ui| {
        while let Some(tab) = ui.get_tabs().row_data(0) {
            let final_tab = ui.get_tabs().row_count() == 1;
            ui.invoke_close_tab(tab.id);
            if final_tab {
                break;
            }
        }
    })
    .await?;
    println!("Twelve-tab finder, visited folders, pane switching, preview reopen and persisted conflict-checked remapping passed");
    Ok(())
}

pub(super) async fn wait(
    ui: &Weak<WorkspaceWindow>,
    what: &str,
    test: impl Fn(&WorkspaceWindow) -> bool + Send + Sync + 'static,
) -> VelocityResult<()> {
    let test = std::sync::Arc::new(test);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let test = test.clone();
            if on_ui(ui, move |ui| test(&ui)).await? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| failure(&format!("Timed out waiting for {what}")))?
}

fn press(ui: &impl ComponentHandle, key: impl Into<SharedString>) {
    let text = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn shortcut(ui: &impl ComponentHandle, key: impl Into<SharedString>, modifiers: &[Key]) {
    for &modifier in modifiers {
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: modifier.into(),
        });
    }
    press(ui, key);
    for &modifier in modifiers.iter().rev() {
        ui.window().dispatch_event(WindowEvent::KeyReleased {
            text: modifier.into(),
        });
    }
}

fn type_text(ui: &impl ComponentHandle, text: &str) {
    for ch in text.chars() {
        press(ui, ch);
    }
}
