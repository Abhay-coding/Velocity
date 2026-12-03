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

#[derive(Serialize, Deserialize)]
struct SavedFolder {
    folder: PathBuf,
}

pub fn settings_path() -> VelocityResult<PathBuf> {
    let exe = std::env::current_exe()?;
    let directory = exe
        .parent()
        .ok_or_else(|| VelocityError::Config("Cannot locate the app folder".into()))?;
    Ok(directory.join("search-folder.toml"))
}

pub fn load(path: &Path) -> VelocityResult<Option<PathBuf>> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let saved: SavedFolder = toml::from_str(&content)
        .map_err(|err| VelocityError::Config(format!("Cannot read the saved folder: {err}")))?;
    if !saved.folder.is_absolute() {
        return Err(VelocityError::Config(
            "The saved search folder must be an absolute path".into(),
        ));
    }
    Ok(Some(saved.folder))
}

pub fn save(path: &Path, folder: PathBuf) -> VelocityResult<()> {
    let content = toml::to_string(&SavedFolder { folder })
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
        dialog.SetTitle(w!("Choose a folder to search"))?;
        dialog.SetOptions(
            dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
        )?;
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
