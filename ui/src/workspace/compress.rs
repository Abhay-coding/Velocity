//! Makes archives of the chosen files, with one click or with the dialog.
use std::path::{Path, PathBuf};

use slint::ComponentHandle;

use super::{
    queue::{Kind, Request, Task},
    Browser,
};
use crate::{
    archives::{
        pack::{Container, Effort, Recipe},
        Secret,
    },
    PackDialog, WorkspaceWindow,
};

const MB: u64 = 1 << 20;
/// The sizes in the dialog. The last choice takes its size from the field.
const PARTS: [Option<u64>; 5] = [None, Some(25 * MB), Some(100 * MB), Some(1024 * MB), Some(4095 * MB)];

/// One item gives its name, several take the name of their folder.
fn name_for(paths: &[PathBuf]) -> String {
    let name = match paths {
        [path] if path.is_dir() => path.file_name(),
        [path] => path.file_stem(),
        _ => paths.first().and_then(|path| path.parent()).and_then(Path::file_name),
    };
    name.map_or_else(|| "Archive".into(), |name| name.to_string_lossy().into_owned())
}

fn part(choice: i32, other: &str) -> Result<Option<u64>, &'static str> {
    if let Some(&size) = PARTS.get(choice as usize) {
        return Ok(size);
    }
    let size = other.trim().replace(',', ".").parse::<f64>().ok().filter(|size| size.is_finite() && *size >= 0.1);
    size.map(|size| Some((size * MB as f64) as u64)).ok_or("Enter the size of one part in MB")
}

impl Browser {
    pub(super) fn wire_packing(&self, ui: &WorkspaceWindow) {
        let dialog = ui.global::<PackDialog>();
        let (this, weak) = (self.clone(), ui.as_weak());
        dialog.on_start(move || {
            if let Some(ui) = weak.upgrade() {
                let files = this.selected_files();
                this.open_packing(&ui, files);
            }
        });
        let (this, weak) = (self.clone(), ui.as_weak());
        dialog.on_choose_place(move || {
            let Some(ui) = weak.upgrade() else { return };
            let this = this.clone();
            crate::folder_setup::pick(&ui, "Choose where to save the archive", true, move |ui, result| match result {
                Ok(Some(folder)) => {
                    ui.global::<PackDialog>().set_place(folder.display().to_string().into());
                    this.dialogs.packing.lock().unwrap().1 = folder;
                }
                Ok(None) => {}
                Err(error) => ui.global::<PackDialog>().set_problem(error.into()),
            });
        });
        let (this, weak) = (self.clone(), ui.as_weak());
        dialog.on_create(move || weak.upgrade().is_some_and(|ui| this.start_packing(&ui)));
        let (this, weak) = (self.clone(), ui.as_weak());
        dialog.on_dismissed(move || {
            *this.dialogs.packing.lock().unwrap() = Default::default();
            if let Some(ui) = weak.upgrade() {
                forget(&ui.global::<PackDialog>());
            }
        });
    }

    /// A ZIP beside the files, without any question.
    pub(super) fn compress(&self, ui: &WorkspaceWindow, paths: Vec<PathBuf>) {
        match zipping(paths) {
            Some(request) => self.enqueue(ui, request),
            None => ui.set_action_notice("Select files or folders to compress".into()),
        }
    }

    pub(super) fn open_packing(&self, ui: &WorkspaceWindow, paths: Vec<PathBuf>) {
        let Some(folder) = place_for(&paths) else {
            ui.set_action_notice("Select files or folders to compress".into());
            return;
        };
        ask(&ui.global::<PackDialog>(), &paths, &folder);
        *self.dialogs.packing.lock().unwrap() = (paths, folder);
    }

    /// False keeps the dialog open, with the reason.
    fn start_packing(&self, ui: &WorkspaceWindow) -> bool {
        let Some(recipe) = recipe(&ui.global::<PackDialog>()) else { return false };
        let (paths, folder) = std::mem::take(&mut *self.dialogs.packing.lock().unwrap());
        self.enqueue(ui, packing(paths, folder, recipe));
        true
    }
}

pub(super) fn place_for(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.first().and_then(|path| path.parent()).map(PathBuf::from)
}

pub(super) fn packing(paths: Vec<PathBuf>, folder: PathBuf, recipe: Recipe) -> Request {
    Request { task: Some(Task::Pack(recipe)), ..Request::new(Kind::Pack, paths, Some(folder)) }
}

pub(super) fn zipping(paths: Vec<PathBuf>) -> Option<Request> {
    let recipe = Recipe { name: name_for(&paths), ..Recipe::default() };
    place_for(&paths).map(|folder| packing(paths, folder, recipe))
}

pub(super) fn ask(dialog: &PackDialog<'_>, paths: &[PathBuf], folder: &Path) {
    forget(dialog);
    dialog.set_title(match paths {
        [path] => format!("Compress {}", path.file_name().unwrap_or_default().to_string_lossy()).into(),
        _ => format!("Compress {} items", paths.len()).into(),
    });
    dialog.set_name(name_for(paths).into());
    dialog.set_place(folder.display().to_string().into());
    dialog.set_open(true);
}

/// What the dialog says. None shows the reason in the dialog.
pub(super) fn recipe(dialog: &PackDialog<'_>) -> Option<Recipe> {
    let container = match dialog.get_format() {
        0 => Container::Zip,
        1 => Container::SevenZip,
        _ => Container::TarZst,
    };
    let whole = container == Container::TarZst;
    let typed = dialog.get_name().trim().to_owned();
    let ending = format!(".{}", container.extension());
    let name = match typed.len().checked_sub(ending.len()).filter(|&at| typed.is_char_boundary(at)) {
        Some(at) if at > 0 && typed[at..].eq_ignore_ascii_case(&ending) => typed[..at].to_owned(),
        _ => typed,
    };
    let password = if whole { Default::default() } else { dialog.get_password() };
    let size = if whole { Ok(None) } else { part(dialog.get_split(), &dialog.get_split_size()) };
    let problem = if !crate::archives::valid_filename(&format!("{name}{ending}")) {
        "Windows cannot use this name"
    } else if password != dialog.get_repeat() && !whole {
        "The two passwords are different"
    } else {
        size.err().unwrap_or_default()
    };
    dialog.set_problem(problem.into());
    if !problem.is_empty() {
        return None;
    }
    let recipe = Recipe {
        name,
        container,
        effort: match dialog.get_effort() {
            0 => Effort::Fast,
            1 => Effort::Balanced,
            _ => Effort::Smallest,
        },
        secret: Secret::new(&password),
        hide_names: container == Container::SevenZip && dialog.get_hide_names() && !password.is_empty(),
        part: size.unwrap_or_default(),
    };
    forget(dialog);
    Some(recipe)
}

/// Passwords never wait in a closed dialog.
pub(super) fn forget(dialog: &PackDialog<'_>) {
    dialog.set_password("".into());
    dialog.set_repeat("".into());
    dialog.set_shown(false);
    dialog.set_problem("".into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archives_get_a_fitting_name() {
        let room = tempfile::tempdir().unwrap();
        let folder = room.path().join("v1.2 final");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(name_for(std::slice::from_ref(&folder)), "v1.2 final");
        assert_eq!(name_for(&[folder.join("notes.old.txt")]), "notes.old");
        assert_eq!(name_for(&[folder.join("a.txt"), folder.join("b.txt")]), "v1.2 final");
        assert_eq!(name_for(&["C:\\a.txt".into(), "C:\\b.txt".into()]), "Archive");
    }

    #[test]
    fn part_sizes_are_read_with_point_and_comma() {
        assert_eq!(part(0, "x"), Ok(None));
        assert_eq!(part(1, ""), Ok(Some(25 * MB)));
        assert_eq!(part(5, " 1,5 "), Ok(Some(3 * MB / 2)));
        assert!(["", "0", "-4", "many", "inf"].into_iter().all(|size| part(5, size).is_err()));
    }
}
