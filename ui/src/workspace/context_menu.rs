use super::{
    clipboard, convert, paint_marks, paint_pane, Action, Browser, Target, WorkspaceWindow,
};
use super::queue::Kind;
use crate::{archives::{unpack::Shape, Secret}, ExplorerCommand, FileCommand};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::RefCell, path::{Path, PathBuf}, rc::Rc};

#[derive(Clone, Copy)]
pub(super) enum Choice {
    FolderIcon(bool),
    Options,
    Convert(convert::Format),
    Extract(Shape),
    ExtractTo,
    TestArchive,
    Compress,
    CompressWith,
    File(FileCommand),
    /// 0 restore, 1 delete permanently, 2 empty the Recycle Bin.
    Bin(i32),
    /// In an archive: 0 extract, 1 extract to a folder, 2 test, 3 add files.
    Inside(i32),
    /// From a phone: 0 copy to a folder.
    Phone(i32),
    ForgetMissing,
    Properties,
    Refresh,
    Open,
    Command(Action),
}

// Choice, label, icon, enabled, and whether a divider goes above.
pub(super) type Row = (Choice, &'static str, &'static str, bool, bool);

fn favorite_label(path: &Path) -> &'static str {
    if crate::quick_access::favorites().iter().any(|item| item.path == path) {
        "Remove from favorites"
    } else {
        "Add to favorites"
    }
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
            if index < 0 {
                browser.change_selection(&ui, |pane| pane.clear_selection());
                let rows = browser.folder_menu(&ui);
                browser.show_menu(&ui, &rows, 0, -1, rows.len());
                *request.borrow_mut() = Some((
                    ui.get_active_tab(),
                    ui.get_active_pane(),
                    None,
                    Vec::new(),
                    rows,
                ));
                return;
            }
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
                paint_pane(&ui, pane, tab.active, false);
                paint_marks(&ui, pane, tab.active);
                browser.dock.update(&ui, &state, &browser.services.runtime);
                target
            };
            ui.set_confirm_recycle(false);
            if browser.in_bin() {
                let rows = vec![
                    (Choice::Bin(0), "Restore", "undo", true, false),
                    (Choice::Bin(1), "Delete permanently", "delete", true, false),
                ];
                browser.show_menu(&ui, &rows, 0, -1, rows.len());
                let files = browser.selected_files();
                *request.borrow_mut() =
                    Some((ui.get_active_tab(), ui.get_active_pane(), Some(path), files, rows));
                return;
            }
            if browser.in_archive() {
                let rows = browser.archive_rows(&ui, folder);
                browser.show_menu(&ui, &rows, 0, -1, rows.len());
                *request.borrow_mut() = Some((ui.get_active_tab(), ui.get_active_pane(), Some(path), vec![], rows));
                return;
            }
            if browser.phone_here().is_some() {
                let rows = browser.phone_rows(&ui, folder);
                browser.show_menu(&ui, &rows, 0, -1, rows.len());
                *request.borrow_mut() = Some((ui.get_active_tab(), ui.get_active_pane(), Some(path), vec![], rows));
                return;
            }
            let files = browser.selected_files();
            let (rows, submenu, main) = browser.file_rows(
                &ui,
                &files,
                shell,
                folder,
                (ui.get_preview_shown(), ui.get_preview_enabled()),
                path.parent().is_some(),
            );
            browser.show_menu(&ui, &rows, 4, submenu, main);
            *request.borrow_mut() = Some((
                ui.get_active_tab(),
                ui.get_active_pane(),
                Some(path),
                files,
                rows,
            ));
        });

        let (browser, weak) = (self.clone(), ui.as_weak());
        ui.on_run_context(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let Some((tab, slot, path, files, rows)) = pending.borrow_mut().take() else {
                return;
            };
            let Some(&(choice, _, _, true, _)) = rows.get(index as usize) else {
                return;
            };
            // A refresh or tab switch can replace the row under an open menu.
            let current = {
                let state = browser.state.lock().unwrap();
                state.active().is_some_and(|tab| {
                    let pane = tab.active();
                    pane.selected().map(|i| &pane.entries[i].path) == path.as_ref()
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
                    browser.single_job(&ui, "Creating a copy…", move |cancel| {
                        Ok((convert::run(&files, format, cancel)?, None))
                    });
                }
                Choice::Extract(shape) => browser.unpack(&ui, files, Kind::Extract(shape), Secret::default()),
                Choice::ExtractTo => browser.unpack_elsewhere(&ui, files),
                Choice::TestArchive => browser.unpack(&ui, files, Kind::Test, Secret::default()),
                Choice::Compress => browser.compress(&ui, files),
                Choice::CompressWith => browser.open_packing(&ui, files),
                Choice::FolderIcon(reset) => {
                    if let Some(path) = files.into_iter().next() {
                        browser.change_folder_icon(&ui, path, reset);
                    }
                }
                Choice::Open => ui.invoke_open_row(ui.get_selected_row()),
                Choice::Command(action) => browser.run_command(&ui, Target::Action(action)),
                Choice::File(command) => ui.invoke_file_command(command),
                Choice::Refresh => ui.invoke_refresh(),
                Choice::Bin(action) => browser.bin_action(&ui, action),
                Choice::Inside(action) => browser.run_inside(&ui, action),
                Choice::Phone(action) => browser.phone_action(&ui, action),
                Choice::ForgetMissing => browser.forget_missing(&ui),
                Choice::Properties => browser.show_properties(&ui),
                _ => {}
            }
        });
    }

    /// The menu for files: four icon actions, the list, then the convert choices.
    pub(super) fn file_rows(
        &self,
        ui: &WorkspaceWindow,
        files: &[PathBuf],
        shell: bool,
        folder: bool,
        preview: (bool, bool),
        reveal: bool,
    ) -> (Vec<Row>, i32, usize) {
        let local = !shell && !files.is_empty();
        let one = local && files.len() == 1;
        let editable = local && !ui.get_transfer_busy();
        let source = self.active_folder().as_deref().map(super::devices::Access::folder);
        let mut rows: Vec<Row> = vec![
            (Choice::File(FileCommand::Cut), "Cut", "cut", local, false),
            (
                Choice::File(FileCommand::Copy),
                "Copy",
                "copy",
                local,
                false,
            ),
            (
                Choice::File(FileCommand::Rename),
                "Rename",
                "rename",
                editable,
                false,
            ),
            (
                Choice::File(FileCommand::Delete),
                "Delete",
                "delete",
                editable,
                false,
            ),
            (Choice::Open, "Open", "open", one || shell, true),
            (
                Choice::Command(Action::Preview),
                if preview.0 { "Hide preview" } else { "Preview" },
                "preview",
                one && preview.1,
                false,
            ),
            (
                Choice::Command(Action::OpenContaining),
                "Open containing folder",
                "reveal",
                one && reveal,
                false,
            ),
            (
                Choice::Command(Action::CopyPath),
                "Copy path",
                "link",
                local,
                true,
            ),
            (
                Choice::Command(Action::CopyName),
                "Copy filename",
                "text",
                local,
                false,
            ),
            (
                Choice::Command(Action::AddToShelf),
                "Add to Shelf",
                "shelf",
                local,
                false,
            ),
            (Choice::Command(Action::Tags), "Tags…", "tag", local, false),
            (
                Choice::Options,
                if folder { "Compress" } else { "Convert & compress" },
                if folder { "archive" } else { "convert" },
                local,
                false,
            ),
            (
                Choice::Properties,
                "Properties",
                "properties",
                local,
                true,
            ),
        ];
        let single = files.first().filter(|_| one);
        if local && files.iter().all(|file| file.parent().is_some()) {
            rows.insert(9, (Choice::Command(Action::CreateShortcut), "Create shortcut", "shortcut", editable, false));
        }
        if local && !folder && crate::default_explorer::picker_enabled() {
            if let Some(index) = rows.iter().position(|row| matches!(row.0, Choice::Command(Action::CopyPath))) {
                rows.insert(index + 1, (Choice::Command(Action::CopyPickerPaths), "Copy for upload", "link", true, false));
            }
        }
        if one && folder {
            rows.push((Choice::FolderIcon(false), "Choose folder icon…", "picture", true, false));
            if super::decorations::icon(&files[0]).is_some() {
                rows.push((Choice::FolderIcon(true), "Reset folder icon", "folder", true, false));
            }
        }
        if local {
            if source.as_ref().is_some_and(|access| access.recycle) && crate::options::recycle_shot_enabled() {
                rows.push((Choice::Command(Action::RecycleShot), "Recycle Shot…", "delete", true, false));
            }
            if source.as_ref().is_some_and(|access| access.send) && !folder {
                rows.push((Choice::Command(Action::SendToDevice), "Send to paired device…", "phone", true, false));
            }
            rows.push((Choice::Command(Action::PinHome), super::home::pin_label(files), "favorite", true, false));
            rows.push((Choice::Command(Action::WindowsMenu), "More options…", "more", true, false));
        }
        if let ([path], true) = (files, folder && local) {
            let label = favorite_label(path);
            let place = rows.iter().position(|row| matches!(row.0, Choice::Options)).unwrap_or(rows.len());
            rows.insert(place, (Choice::Command(Action::Favorite), label, "favorite", true, false));
        }
        if one && !folder {
            rows.insert(5, (Choice::Command(Action::OpenWith), "Open with…", "open", true, false));
        }
        if single.is_some_and(|file| !folder && crate::shell_windows::can_run_as_admin(file)) {
            rows.insert(5, (Choice::Command(Action::RunAsAdmin), "Run as administrator", "shield", true, false));
        }
        if single.is_some_and(|drive| super::devices::Access::folder(drive).eject) {
            rows.insert(5, (Choice::Command(Action::Eject), "Eject", "eject", editable, false));
        }
        // One file without a known name is recognised by its content. A network file could take too long.
        let archives = local
            && !folder
            && (files.iter().all(|file| crate::archives::supports(file))
                || matches!(files, [file] if !file.as_os_str().to_string_lossy().starts_with(r"\\") && crate::archives::recognises(file)));
        if archives {
            rows.insert(5, (Choice::Extract(Shape::Smart), "Extract", "extract", true, false));
            if let Some(row) = rows.iter_mut().find(|row| matches!(row.0, Choice::Options)) {
                (row.1, row.2) = ("Archive options", "archive");
            }
        }
        let submenu = rows.iter().position(|row| matches!(row.0, Choice::Options)).unwrap_or(0) as i32;
        let main = rows.len();
        if archives {
            rows.extend([
                (Choice::Extract(Shape::Here), "Extract here", "extract", true, false),
                (Choice::Extract(Shape::Folder), "Extract to a new folder", "new-folder", true, false),
                (Choice::ExtractTo, "Extract to…", "reveal", true, false),
                (Choice::TestArchive, "Test archive", "check", true, false),
            ]);
        }
        if local {
            rows.extend([
                (Choice::Compress, "Compress to ZIP", "archive", true, archives),
                (Choice::CompressWith, "Compress with options…", "options", true, false),
            ]);
        }
        if editable && !folder {
            rows.extend(
                convert::Format::options(files)
                    .into_iter()
                    .map(|(format, label)| {
                        (Choice::Convert(format), label, "convert", true, false)
                    }),
            );
        }
        (rows, submenu, main)
    }

    /// The menu for the empty space around the files.
    fn folder_menu(&self, ui: &WorkspaceWindow) -> Vec<Row> {
        if self.in_archive() {
            return self.archive_folder_menu();
        }
        if self.phone_here().is_some() {
            return self.phone_folder_menu();
        }
        if self.in_bin() {
            return vec![
                (Choice::Bin(2), "Empty Recycle Bin", "delete", true, false),
                (Choice::File(FileCommand::SelectAll), "Select all", "select", true, true),
                (Choice::Refresh, "Refresh", "refresh", true, false),
            ];
        }
        let location = self.state.lock().unwrap().active().map(|tab| tab.active().view().location.clone());
        if location.is_some_and(|location| location.is_tag()) {
            return vec![
                (Choice::Command(Action::Tags), "Edit tags…", "tag", true, false),
                (Choice::ForgetMissing, "Remove tags of missing items", "delete", true, false),
                (Choice::File(FileCommand::SelectAll), "Select all", "select", true, true),
                (Choice::Refresh, "Refresh", "refresh", true, false),
            ];
        }
        let open = self.active_folder();
        let folder = open.as_deref().is_some_and(|path| super::devices::Access::folder(path).write_destination);
        let ready = folder && !ui.get_transfer_busy();
        ui.invoke_refresh_transfer_state();
        vec![
            (
                Choice::File(FileCommand::NewFolder),
                "New folder",
                "new-folder",
                ready,
                false,
            ),
            (Choice::Command(Action::NewTextFile), "New text file", "text", ready, false),
            (
                Choice::File(FileCommand::Paste),
                "Paste",
                "paste",
                ready && clipboard::has_files(),
                false,
            ),
            (
                Choice::File(FileCommand::Undo),
                "Undo",
                "undo",
                ui.get_can_undo_transfer() && !ui.get_transfer_busy(),
                false,
            ),
            (
                Choice::File(FileCommand::SelectAll),
                "Select all",
                "select",
                true,
                true,
            ),
            (Choice::Command(Action::InvertSelection), "Invert selection", "invert", true, false),
            (Choice::Refresh, "Refresh", "refresh", true, false),
            (
                Choice::Command(Action::Terminal),
                "Open in Terminal",
                "terminal",
                folder,
                true,
            ),
            (Choice::Command(Action::FindCopies), "Find identical files", "copy", ready, false),
            (
                Choice::Command(Action::Favorite),
                open.as_deref().map_or("Add to favorites", favorite_label),
                "favorite",
                folder,
                false,
            ),
            (Choice::Properties, "Properties", "properties", folder, true),
        ]
    }

    pub(super) fn show_menu(
        &self,
        ui: &WorkspaceWindow,
        rows: &[Row],
        tools: i32,
        submenu: i32,
        main: usize,
    ) {
        let mut gaps = 0;
        let items = rows
            .iter()
            .map(|&(choice, label, icon, enabled, gap)| {
                gaps += i32::from(gap);
                ExplorerCommand {
                    label: label.into(),
                    icon: icon.into(),
                    gaps,
                    line: gap,
                    shortcut: match choice {
                        Choice::Open => "Enter".into(),
                        Choice::Options => "›".into(),
                        Choice::Refresh => self.commands.shortcut_label(Action::Refresh),
                        Choice::File(FileCommand::NewFolder) => self.commands.shortcut_label(Action::NewFolder),
                        Choice::File(FileCommand::Paste) => self.commands.shortcut_label(Action::Paste),
                        Choice::File(FileCommand::Copy) => self.commands.shortcut_label(Action::Copy),
                        Choice::File(FileCommand::Rename) => self.commands.shortcut_label(Action::Rename),
                        Choice::File(FileCommand::Delete) => self.commands.shortcut_label(Action::Delete),
                        Choice::File(FileCommand::Undo) => self.commands.shortcut_label(Action::Undo),
                        Choice::File(FileCommand::SelectAll) => self.commands.shortcut_label(Action::SelectAll),
                        Choice::Properties => self.commands.shortcut_label(Action::Properties),
                        Choice::Command(action) => self.commands.shortcut_label(action),
                        _ => Default::default(),
                    },
                    enabled,
                }
            })
            .collect::<Vec<_>>();
        ui.set_explorer_tools(tools);
        ui.set_explorer_submenu(submenu);
        ui.set_explorer_main(main as i32);
        ui.set_explorer_commands(ModelRc::new(VecModel::from(items)));
    }
}
