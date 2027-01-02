//! Keeps files beside the portable EXE, for example in Downloads, from being loaded as Windows libraries.
//! `build.rs` does the same for the libraries that Windows loads before `main`.
use windows_sys::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_LIBRARY_SEARCH_USER_DIRS};

/// From here on a library without a folder in its name comes from Windows, or from a folder that an extension
/// of Windows adds by itself. Libraries with a full path, such as those extensions, load as before.
pub(crate) fn from_windows_only() {
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_USER_DIRS) } == 0 {
        // Windows 10 and 11 always have this. Without it the search order of Windows stays.
        eprintln!("Could not limit where libraries come from: {}", std::io::Error::last_os_error());
    }
}

#[cfg(test)]
mod tests {
    use std::{os::windows::ffi::OsStrExt, path::{Path, PathBuf}};
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

    fn loads(library: &Path) -> bool {
        let name: Vec<u16> = library.as_os_str().encode_wide().chain(Some(0)).collect();
        !unsafe { LoadLibraryW(name.as_ptr()) }.is_null()
    }

    #[test]
    fn libraries_come_from_windows() {
        const ALONE: &str = "VELOCITY_TEST_LIBRARIES";
        // The choice holds for a whole process, so the test has one of its own.
        if std::env::var_os(ALONE).is_none() {
            let folder = tempfile::tempdir().unwrap();
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/version.dll");
            for name in ["velocity-first.dll", "velocity-second.dll"] {
                std::fs::copy(&system, folder.path().join(name)).unwrap();
            }
            let run = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["libraries::tests::libraries_come_from_windows", "--exact", "--nocapture"])
                .current_dir(folder.path())
                .env(ALONE, "1")
                .output()
                .unwrap();
            let told = String::from_utf8_lossy(&run.stdout);
            assert!(run.status.success() && told.contains("1 passed"), "{told}{}", String::from_utf8_lossy(&run.stderr));
            return;
        }
        assert!(loads(Path::new("velocity-first.dll")), "Windows did not look in this folder to begin with");
        super::from_windows_only();
        assert!(!loads(Path::new("velocity-second.dll")));
        assert!(loads(Path::new("winhttp.dll")));
        assert!(loads(&std::env::current_dir().unwrap().join("velocity-second.dll")));
    }
}
