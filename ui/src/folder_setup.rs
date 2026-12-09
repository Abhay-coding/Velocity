use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::Write,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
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

pub fn save(path: &Path, settings: &impl Serialize) -> VelocityResult<()> {
    let content = toml::to_string(settings)
        .map_err(|err| VelocityError::Config(format!("Cannot save the selected folder: {err}")))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = path.with_extension(format!("{}-{stamp}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = file
        .write_all(content.as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    let saved = written.and_then(|_| fs::rename(&temporary, path));
    if saved.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    Ok(saved?)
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
