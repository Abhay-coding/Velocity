use std::{
    ffi::OsString,
    fs,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use velocity_core::{VelocityError, VelocityResult};
use velocity_native::AutomaticScope;
use windows::{
    core::HRESULT,
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::Shell::{
            FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
            FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        },
    },
};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<PathBuf>,
    added: Vec<PathBuf>,
    removed: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_impact: Option<bool>,
}

pub struct Plan {
    pub roots: Vec<PathBuf>,
    pub scope: AutomaticScope,
}

impl FolderSettings {
    pub fn roots(&self, configured: &[PathBuf]) -> Vec<PathBuf> {
        let mut roots = if configured.is_empty() {
            self.folder.iter().cloned().collect::<Vec<_>>()
        } else {
            configured.to_vec()
        };
        roots.extend(self.added.iter().cloned());
        roots.retain(|path| !self.removed.contains(path));
        roots.sort();
        roots.dedup();
        roots
    }

    /// Everything that is searched: the drives of this PC, the folders the user added, and what is left out.
    pub fn plan(&self, configured: &[PathBuf], drives: &[PathBuf]) -> Plan {
        let inside = |folder: &Path, drives: &[PathBuf]| drives.iter().any(|drive| folder != drive && folder.starts_with(drive));
        let chosen = self.roots(configured);
        let automatic: Vec<_> = drives.iter().filter(|drive| !self.removed.contains(drive)).cloned().collect();
        let (kept, others): (Vec<_>, Vec<_>) = chosen.into_iter().partition(|folder| inside(folder, &automatic));
        let mut roots = automatic.clone();
        roots.extend(others.into_iter().filter(|folder| !automatic.contains(folder)));
        let left_out = self.removed.iter().filter(|folder| inside(folder, &automatic)).cloned().collect();
        Plan { roots, scope: AutomaticScope { drives: automatic, kept, left_out } }
    }

    /// What the user left out of the drives, for the list in the window.
    pub fn left_out(&self, drives: &[PathBuf]) -> Vec<PathBuf> {
        self.removed.iter().filter(|folder| drives.iter().any(|drive| folder.starts_with(drive))).cloned().collect()
    }

    /// Searches a folder again that was left out.
    pub fn restore(&mut self, folder: &Path) {
        self.removed.retain(|path| path != folder);
    }

    pub fn edit(&mut self, folder: PathBuf, add: bool) {
        if add {
            self.removed.retain(|path| path != &folder);
            if !self.added.contains(&folder) {
                self.added.push(folder);
            }
        } else {
            self.added.retain(|path| path != &folder);
            if !self.removed.contains(&folder) {
                self.removed.push(folder);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_edits_preserve_legacy_and_configured_folders() {
        let old = PathBuf::from(r"C:\Old");
        let configured = PathBuf::from(r"C:\Configured");
        let added = PathBuf::from(r"C:\Added");
        let mut settings: FolderSettings = toml::from_str(r"folder = 'C:\Old'").unwrap();
        assert_eq!(settings.roots(&[]), [old]);
        assert_eq!(
            settings.roots(std::slice::from_ref(&configured)),
            [configured.clone()]
        );
        settings.edit(added.clone(), true);
        settings.edit(configured.clone(), false);
        let persisted: FolderSettings =
            toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(persisted.roots(&[configured]), [added]);
    }

    #[test]
    fn drives_are_searched_without_a_choice_and_the_user_can_leave_folders_out() {
        let drives = [PathBuf::from(r"C:\"), PathBuf::from(r"D:\")];
        let mut settings = FolderSettings::default();
        assert_eq!(settings.plan(&[], &drives).roots, drives);
        assert!(settings.plan(&[], &[]).roots.is_empty());

        // Choices from before stay choices.
        settings.edit(r"C:\Tools\.notes".into(), true);
        settings.edit(r"\\server\share".into(), true);
        settings.edit(r"D:\Old".into(), false);
        let plan = settings.plan(&[], &drives);
        assert_eq!(plan.roots, [drives[0].clone(), drives[1].clone(), r"\\server\share".into()]);
        assert_eq!(plan.scope.kept, [PathBuf::from(r"C:\Tools\.notes")]);
        assert_eq!(plan.scope.left_out, [PathBuf::from(r"D:\Old")]);

        settings.edit(drives[1].clone(), false);
        let plan = settings.plan(&[], &drives);
        assert_eq!(plan.scope.drives, [drives[0].clone()]);
        assert!(!plan.roots.contains(&drives[1]) && plan.scope.left_out.is_empty());
        assert_eq!(settings.left_out(&drives).len(), 2);
        settings.restore(&drives[1]);
        assert_eq!(settings.plan(&[], &drives).scope.drives, drives);
    }
}

pub fn settings_path(filename: &str) -> VelocityResult<PathBuf> {
    Ok(velocity_core::Config::settings_directory()?.join(filename))
}

pub fn load(path: &Path) -> VelocityResult<FolderSettings> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FolderSettings::default())
        }
        Err(err) => return Err(err.into()),
    };
    let saved: FolderSettings = toml::from_str(&content)
        .map_err(|err| VelocityError::Config(format!("Cannot read the saved folder: {err}")))?;
    if saved
        .folder
        .iter()
        .chain(&saved.added)
        .chain(&saved.removed)
        .any(|folder| !folder.is_absolute())
    {
        return Err(VelocityError::Config(
            "The saved search folder must be an absolute path".into(),
        ));
    }
    Ok(saved)
}

#[test]
fn settings_survive_failed_replacement_and_invalid_input() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("config.toml");
    let config = velocity_core::config::Config::default();
    config.save_config(Some(temp.path().into())).unwrap();
    let original = fs::read(&path).unwrap();
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    let old = permissions.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).unwrap();
    let result = velocity_core::config::write_settings(&path, "replacement");
    fs::set_permissions(&path, old).unwrap();
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    fs::write(&path, "invalid [").unwrap();
    assert!(index_settings::<FolderSettings>(Some(&path)).is_err());
    assert!(save_index(&path, &FolderSettings::default()).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "invalid [");
    fs::remove_file(&path).unwrap();
    save_index(&path, &FolderSettings::default()).unwrap();
    assert!(index_settings::<FolderSettings>(Some(&path)).is_ok());
}

pub fn index_settings<T: serde::de::DeserializeOwned + Default>(path: Option<&Path>) -> Result<T, String> {
    let Some(path) = path else { return Ok(T::default()) };
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|_| "Invalid index settings. Repair or rename the settings file before saving.".into()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(err) => Err(format!("Cannot read index settings: {err}")),
    }
}

pub fn save_index<T: Serialize + serde::de::DeserializeOwned + Default>(path: &Path, next: &T) -> Result<(), String> {
    index_settings::<T>(Some(path))?;
    save(path, next).map_err(|err| err.to_string())
}

pub fn save(path: &Path, settings: &impl Serialize) -> VelocityResult<()> {
    let content = toml::to_string(settings)
        .map_err(|err| VelocityError::Config(format!("Cannot save the selected folder: {err}")))?;
    velocity_core::config::write_settings(path, &content)
}

/// Use the account's folder-opener preference for prompts owned by this process.
pub(crate) fn pick<W: slint::ComponentHandle + 'static>(
    owner: &W,
    title: &str,
    folder: bool,
    done: impl FnOnce(&W, Result<Option<PathBuf>, String>) + 'static,
) {
    if crate::default_explorer::picker_enabled() {
        let weak = owner.as_weak();
        crate::file_picker::open(owner.window(), title, folder, Box::new(move |result| {
            if let Some(owner) = weak.upgrade() { done(&owner, result); }
        }));
    } else {
        let title = windows::core::HSTRING::from(title);
        done(owner, choose_item(owner.window(), windows::core::PCWSTR(title.as_ptr()), folder)
            .map_err(|error| error.to_string()));
    }
}

fn choose_item(
    window: &slint::Window,
    title: windows::core::PCWSTR,
    folder: bool,
) -> windows::core::Result<Option<PathBuf>> {
    let window = window.window_handle();
    let owner = match window.window_handle().map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => HWND(handle.hwnd.get() as _),
        _ => HWND::default(),
    };

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // Balance the successful initialization on this thread.
            unsafe { CoUninitialize() };
        }
    }

    // The modal dialog runs on the UI thread and owns the returned UTF-16 allocation.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(title)?;
        let kind = if folder { FOS_PICKFOLDERS } else { windows::Win32::UI::Shell::FOS_FILEMUSTEXIST };
        dialog.SetOptions(dialog.GetOptions()? | kind | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
        match dialog.Show(owner) {
            Err(err) if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => return Ok(None),
            result => result?,
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let folder = PathBuf::from(OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast()));
        Ok(Some(folder))
    }
}
