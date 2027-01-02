//! What search results in archives can do without a tab of their own.
use std::{
    collections::{BTreeMap, HashMap},
    io,
    path::{Path, PathBuf},
};

use crate::{
    archives::{index, unpack::{Shape, Switches}},
    commands::Action,
    WorkspaceWindow,
};

use super::{
    archive::{self, Here, Summary},
    context_menu::{Choice, Row},
    folder_name,
    model::{Location, ReadKey, TabSnapshot},
    queue::Kind,
    Browser,
};

/// Each file in an archive with the archive that holds it.
pub(crate) type Archives = HashMap<PathBuf, PathBuf>;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Way {
    Beside,
    Elsewhere,
    Copy,
}

/// Reads the archive and stands in for the pane that would show it.
fn here(archive: &Path, chosen: Vec<PathBuf>) -> io::Result<Here> {
    let first = chosen.first().ok_or(io::ErrorKind::NotFound)?;
    let (spot, _) = archive::visit(archive, first, &Switches::default())?;
    Ok(Here {
        key: ReadKey { tab: -1, pane: 0, generation: 0 },
        path: archive.to_owned(),
        inside: String::new(),
        summary: Summary { opened: spot.opened, lead: spot.lead, extracted: None },
        chosen,
    })
}

fn say(ui: &WorkspaceWindow, text: impl Into<slint::SharedString>) {
    ui.set_action_notice(text.into());
    ui.set_result_notice(true);
}

fn trouble(item: &Path, archive: &Path, error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => format!("{} is no longer in {}", folder_name(item), folder_name(archive)),
        _ => format!("Could not use {} · {error}", folder_name(item)),
    }
}

impl Browser {
    /// Opens a file as if it were not in an archive. Archives in archives open in a tab.
    pub(crate) fn open_found(&self, ui: &WorkspaceWindow, archive: PathBuf, item: PathBuf) {
        let Some(name) = index::inside(&archive, &item) else { return };
        if crate::archives::opens(&item) {
            self.add_tab(ui, TabSnapshot::at(Location::Archive { path: archive, inside: name }));
            return;
        }
        say(ui, format!("Opening {}…", folder_name(&item)));
        let task = self.services.runtime.spawn_blocking({
            let (archive, item) = (archive.clone(), item.clone());
            move || {
                let here = here(&archive, vec![item.clone()])?;
                super::handed::take(&here, &item).map(|handed| (handed, here.editable()))
            }
        });
        let (weak, this) = (slint::ComponentHandle::as_weak(ui), self.clone());
        let _ = slint::spawn_local(async move {
            let (Ok(result), Some(ui)) = (task.await, weak.upgrade()) else { return };
            match result {
                Ok((handed, editable)) => {
                    say(&ui, if editable { "" } else { "Opened a copy that can only be read" });
                    this.watch_handed(&ui, handed);
                    this.tidy_archives();
                }
                Err(error) if archive::locked(&error).is_some() => {
                    this.open_archive(&ui, archive, Some(name));
                    ui.set_action_notice("This file needs a password. Open it here to enter one".into());
                }
                Err(error) => {
                    say(&ui, trouble(&item, &archive, &error));
                    this.tidy_archives();
                }
            }
        });
    }

    /// Unpacks results. A password is asked for by the job itself.
    pub(super) fn extract_found(&self, ui: &WorkspaceWindow, files: Vec<PathBuf>, archives: &Archives, way: Way) {
        let mut groups: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        for file in files {
            if let Some(archive) = archives.get(&file) { groups.entry(archive.clone()).or_default().push(file); }
        }
        if way == Way::Copy && groups.len() > 1 {
            return say(ui, "Copy files from one archive at a time");
        }
        if way == Way::Elsewhere {
            let browser = self.clone();
            crate::folder_setup::pick(ui, "Choose where to extract", true, move |ui, result| match result {
                Ok(Some(folder)) => browser.extract_groups(ui, groups, way, Some(folder)),
                Ok(None) => {}
                Err(error) => say(ui, error),
            });
        } else {
            self.extract_groups(ui, groups, way, None);
        }
    }

    fn extract_groups(&self, ui: &WorkspaceWindow, groups: BTreeMap<PathBuf, Vec<PathBuf>>, way: Way, folder: Option<PathBuf>) {
        say(ui, "Reading the archive…");
        let task = self.services.runtime.spawn_blocking(move || {
            groups.into_iter().map(|(archive, items)| {
                let first = items[0].clone();
                here(&archive, items).map_err(|error| trouble(&first, &archive, &error))
            }).collect::<Vec<_>>()
        });
        let (weak, this) = (slint::ComponentHandle::as_weak(ui), self.clone());
        let _ = slint::spawn_local(async move {
            let (Ok(found), Some(ui)) = (task.await, weak.upgrade()) else { return };
            let mut notice = match way {
                Way::Beside => "Extracting beside the archive…".to_owned(),
                Way::Elsewhere => "Extracting…".to_owned(),
                Way::Copy => "Getting the files ready to paste…".to_owned(),
            };
            for found in found {
                match (found, way) {
                    (Ok(here), Way::Copy) => this.copy_ready(&ui, here),
                    (Ok(here), Way::Beside) => this.enqueue(&ui, here.request(Kind::Extract(Shape::Smart), here.path.parent().map(Path::to_owned))),
                    (Ok(here), Way::Elsewhere) => this.enqueue(&ui, here.request(Kind::Extract(Shape::Here), folder.clone())),
                    (Err(error), _) => notice = error,
                }
            }
            say(&ui, notice);
            this.tidy_archives();
        });
    }

    /// The menu when a result in an archive is chosen. Other files in the choice leave only what suits both.
    pub(super) fn found_rows(&self, ui: &WorkspaceWindow, files: &[PathBuf], archives: &Archives) -> Vec<Row> {
        let one = files.len() == 1;
        let mut rows: Vec<Row> = Vec::new();
        if files.iter().all(|file| archives.contains_key(file)) {
            rows.extend([
                (Choice::Open, "Open", "open", one, false),
                (Choice::Command(Action::Preview), if ui.get_preview_open() { "Hide preview" } else { "Preview" }, "preview", one && ui.get_preview_enabled(), false),
                (Choice::Command(Action::OpenContaining), "Show in the archive", "archive", one, false),
                (Choice::Inside(0), "Extract", "extract", true, true),
                (Choice::Inside(1), "Extract to…", "reveal", true, false),
                (Choice::File(crate::FileCommand::Copy), "Copy", "copy", true, false),
                (Choice::Command(Action::AddToShelf), "Add to Shelf", "shelf", one, false),
            ]);
        }
        let gap = !rows.is_empty();
        rows.push((Choice::Command(Action::CopyPath), "Copy path", "link", true, gap));
        rows.push((Choice::Command(Action::CopyName), "Copy filename", "text", true, false));
        rows
    }

    /// Runs a command on results when it means something else in an archive. False leaves it to the usual code.
    pub(crate) fn found_command(&self, ui: &WorkspaceWindow, action: Action, files: &[PathBuf], cursor: Option<&Path>, archives: &Archives) -> bool {
        let member = |file: &Path| Some((archives.get(file)?.clone(), index::inside(archives.get(file)?, file)?));
        match action {
            Action::CopyName | Action::CopyPath => return false,
            Action::CopyPickerPaths => {
                say(ui, "Extract the files before copying a path for upload.");
                return true;
            }
            Action::OpenContaining => {
                let Some((archive, name)) = cursor.or(files.first().map(PathBuf::as_path)).and_then(member) else { return false };
                self.open_archive(ui, archive, Some(name));
            }
            _ if !files.iter().any(|file| archives.contains_key(file)) => return false,
            Action::AddToShelf => match files {
                [file] => {
                    if let Some((archive, name)) = member(file) {
                        crate::shelf::add(vec![archive], Some(name));
                        crate::shelf::show(ui.get_dark());
                    }
                }
                _ => say(ui, "Files in archives go on the Shelf one at a time"),
            },
            _ => say(ui, "Extract the files first to do this"),
        }
        true
    }
}
