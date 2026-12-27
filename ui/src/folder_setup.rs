use std::{
    ffi::OsString,
    fs,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use velocity_core::{VelocityError, VelocityResult};
use windows::{
    core::{w, HRESULT},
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

pub fn choose(window: &slint::Window) -> windows::core::Result<Option<PathBuf>> {
    choose_titled(window, w!("Choose a folder to search"))
}

pub(crate) fn choose_titled(
    window: &slint::Window,
    title: windows::core::PCWSTR,
) -> windows::core::Result<Option<PathBuf>> {
    choose_item(window, title, true)
}

pub(crate) fn choose_existing_file(
    window: &slint::Window,
    title: windows::core::PCWSTR,
) -> windows::core::Result<Option<PathBuf>> {
    choose_item(window, title, false)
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
