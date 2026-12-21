use super::{convert, paint_pane, Action, Browser, Target, WorkspaceWindow};
use crate::ExplorerCommand;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone, Copy)]
enum Choice {
    Options,
    Convert(convert::Format),
    Copy,
    Rename,
    Properties,
    Recycle,
    Open,
    Command(Action),
}

impl Browser {
    pub(super) fn wire_context_menu(&self, ui: &WorkspaceWindow) {
        let pending = Rc::new(RefCell::new(None));
        let request = pending.clone();
        let (browser, weak) = (self.clone(), ui.as_weak());
        ui.on_prepare_context(move |index| {
            request.borrow_mut().take();
            let Some(ui) = weak.upgrade() else { return };
            ui.set_explorer_commands(ModelRc::default());
            let (path, shell, folder) = {
                let mut state = browser.state.lock().unwrap();
                let Some(tab) = state.active_mut() else {
                    return;
                };
                if !tab.active_mut().select_for_menu(index as usize) {
                    return;
                }
                let pane = tab.active();
                let item = &pane.entries[index as usize];
                let target = (
                    item.path.clone(),
                    item.shell,
                    item.row.folder
                        || pane.entries.iter().any(|entry| {
                            entry.row.folder && pane.view().marks.contains(&entry.path)
                        }),
                );
                paint_pane(&ui, pane, tab.active, true);
                browser.dock.update(&ui, &state, &browser.services.runtime);
                target
            };
            ui.set_confirm_recycle(false);
            let files = browser.selected_files();
            let local = !shell && !files.is_empty();
            let one = local && files.len() == 1;
            let editable = local && !ui.get_transfer_busy();
            let mut rows = vec![
                (Choice::Copy, "Copy", local),
                (Choice::Rename, "Rename", editable && one),
                (Choice::Properties, "Details", editable && one),
                (Choice::Recycle, "Recycle", editable),
                (Choice::Open, "Open", one || shell),
                (
                    Choice::Command(Action::Preview),
                    if ui.get_preview_shown() {
                        "Hide preview"
                    } else {
                        "Preview"
                    },
                    one && ui.get_preview_enabled(),
                ),
                (
                    Choice::Command(Action::OpenContaining),
                    "Open containing folder",
                    one && path.parent().is_some(),
                ),
                (Choice::Command(Action::AddToShelf), "Add to Shelf", local),
                (Choice::Command(Action::CopyPath), "Copy path", local),
                (Choice::Command(Action::CopyName), "Copy filename", local),
                (Choice::Options, "Convert & compress", editable && !folder),
            ];
            if editable && !folder {
                rows.extend(
                    convert::Format::options(&files)
                        .into_iter()
                        .map(|(format, label)| (Choice::Convert(format), label, true)),
                );
            }
            let items = rows
                .iter()
                .map(|&(choice, label, enabled)| ExplorerCommand {
                    label: label.into(),
                    shortcut: match choice {
                        Choice::Open => "Enter".into(),
                        Choice::Options => "›".into(),
                        Choice::Command(action) => browser.commands.shortcut_label(action),
                        _ => Default::default(),
                    },
                    enabled,
                })
                .collect::<Vec<_>>();
            *request.borrow_mut() =
                Some((ui.get_active_tab(), ui.get_active_pane(), path, files, rows));
            ui.set_explorer_commands(ModelRc::new(VecModel::from(items)));
        });

        let (browser, weak) = (self.clone(), ui.as_weak());
        ui.on_run_context(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let Some((tab, slot, path, files, rows)) = pending.borrow_mut().take() else {
                return;
            };
            let Some(&(choice, _, true)) = rows.get(index as usize) else {
                return;
            };
            // A refresh or tab switch can replace the row under an open menu.
            let current = {
                let state = browser.state.lock().unwrap();
                state.active().is_some_and(|tab| {
                    let pane = tab.active();
                    pane.selected()
                        .is_some_and(|i| pane.entries[i].path == path)
                })
            };
            if !current
                || !ui.get_browsing()
                || ui.get_active_tab() != tab
                || ui.get_active_pane() != slot
                || browser.selected_files() != files
            {
                ui.set_action_notice("Selection changed. Open the menu again.".into());
                return;
            }
            match choice {
                Choice::Convert(format) if !ui.get_transfer_busy() => {
                    let panel = ui.get_transfer_panel();
                    browser.single_job(&ui, "Creating a copy…", move |cancel| {
                        Ok((convert::run(&files, format, cancel)?, None))
                    });
                    ui.set_transfer_panel(panel);
                }
                Choice::Open => ui.invoke_open_row(ui.get_selected_row()),
                Choice::Command(action) => browser.run_command(&ui, Target::Action(action)),
                Choice::Copy => ui.invoke_copy_files(),
                Choice::Properties if !ui.get_transfer_busy() => ui.invoke_inspect_file(0),
                Choice::Rename | Choice::Recycle if !ui.get_transfer_busy() => {
                    ui.set_transfer_panel(true);
                    ui.set_edit_filename(matches!(choice, Choice::Rename));
                    ui.set_confirm_recycle(matches!(choice, Choice::Recycle));
                }
                _ => {}
            }
        });
    }
}
