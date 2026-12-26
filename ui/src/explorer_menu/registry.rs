//! The few registry calls that the menu needs, all under the current user.
use std::ptr::{null, null_mut};

use anyhow::Result;
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
    System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_ANY, RRF_RT_REG_SZ,
    },
    UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND},
};

#[link(name = "shell32")]
extern "system" {
    fn SHChangeNotify(event: i32, flags: u32, first: *const core::ffi::c_void, second: *const core::ffi::c_void);
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn check(code: u32) -> Result<()> {
    match code {
        0 => Ok(()),
        code => Err(anyhow::Error::from(std::io::Error::from_raw_os_error(code as i32)).context("Windows did not save the setting")),
    }
}

/// File Explorer reads the menus again.
pub(crate) fn announce() {
    const ASSOCIATIONS: i32 = 0x0800_0000;
    unsafe { SHChangeNotify(ASSOCIATIONS, 0, null(), null()) }
}

/// For a start from File Explorer, where no window can show the problem yet.
pub(super) fn complain(problem: &str) {
    unsafe {
        MessageBoxW(null_mut(), wide(problem).as_ptr(), wide("Velocity").as_ptr(), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
    }
}

struct Open(HKEY);
impl Drop for Open {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

#[derive(Clone)]
pub(crate) struct Key(String);

impl Key {
    pub fn user(path: &str) -> Self {
        Self(path.into())
    }

    pub fn at(&self, name: &str) -> Self {
        Self(format!(r"{}\{name}", self.0))
    }

    fn open(&self) -> Option<Open> {
        let mut key = null_mut();
        let code = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide(&self.0).as_ptr(), 0, KEY_READ, &mut key) };
        (code == 0).then_some(Open(key))
    }

    /// An empty name is the default value.
    pub fn set(&self, name: &str, text: &str) -> Result<()> {
        let (mut key, value) = (null_mut(), wide(text));
        unsafe {
            check(RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide(&self.0).as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                null(),
                &mut key,
                null_mut(),
            ))?;
            let key = Open(key);
            check(RegSetValueExW(key.0, wide(name).as_ptr(), 0, REG_SZ, value.as_ptr().cast(), value.len() as u32 * 2))
        }
    }

    pub fn text(&self, name: &str) -> Option<String> {
        let mut buffer = vec![0u16; 33 * 1024];
        let mut size = buffer.len() as u32 * 2;
        let code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide(&self.0).as_ptr(),
                wide(name).as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        (code == 0).then(|| String::from_utf16_lossy(&buffer[..(size as usize / 2).saturating_sub(1)]))
    }

    /// The first number of a value of any kind.
    pub fn first_byte(&self, name: &str) -> Option<u8> {
        let mut buffer = [0u8; 256];
        let mut size = buffer.len() as u32;
        let code = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, wide(&self.0).as_ptr(), wide(name).as_ptr(), RRF_RT_ANY, null_mut(), buffer.as_mut_ptr().cast(), &mut size)
        };
        (code == 0 && size > 0).then_some(buffer[0])
    }

    /// Removes one value.
    pub fn remove(&self, name: &str) -> Result<()> {
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(&self.0).as_ptr(), wide(name).as_ptr()) } {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            code => check(code),
        }
    }

    #[cfg(test)]
    pub fn set_bytes(&self, name: &str, bytes: &[u8]) -> Result<()> {
        use windows_sys::Win32::System::Registry::{RegSetKeyValueW, REG_BINARY};
        self.set("", "")?;
        check(unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, wide(&self.0).as_ptr(), wide(name).as_ptr(), REG_BINARY, bytes.as_ptr().cast(), bytes.len() as u32) })
    }

    /// Removes the key with everything in it.
    pub fn delete(&self) -> Result<()> {
        match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) } {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            code => check(code),
        }
    }

    /// Removes the key when nothing is in it.
    pub fn delete_empty(&self) {
        let (mut keys, mut values) = (1, 1);
        if let Some(key) = self.open() {
            let code = unsafe {
                RegQueryInfoKeyW(
                    key.0, null_mut(), null_mut(), null(), &mut keys, null_mut(), null_mut(), &mut values, null_mut(), null_mut(), null_mut(),
                    null_mut(),
                )
            };
            if code == 0 && keys == 0 && values == 0 {
                unsafe { RegDeleteKeyExW(HKEY_CURRENT_USER, wide(&self.0).as_ptr(), 0, 0) };
            }
        }
    }

    /// Every key and value below this one.
    #[cfg(test)]
    pub fn dump(&self) -> Vec<String> {
        use windows_sys::Win32::System::Registry::{RegEnumKeyW, RegEnumValueW};
        fn walk(key: &Key, path: &str, lines: &mut Vec<String>) {
            let Some(open) = key.open() else { return };
            for index in 0.. {
                let (mut name, mut size) = ([0u16; 300], 300);
                if unsafe { RegEnumValueW(open.0, index, name.as_mut_ptr(), &mut size, null(), null_mut(), null_mut(), null_mut()) } != 0 {
                    break;
                }
                let name = String::from_utf16_lossy(&name[..size as usize]);
                lines.push(format!("{path} [{name}] {}", key.text(&name).unwrap_or_default()));
            }
            for index in 0.. {
                let mut name = [0u16; 300];
                if unsafe { RegEnumKeyW(open.0, index, name.as_mut_ptr(), 300) } != 0 {
                    break;
                }
                let name = String::from_utf16_lossy(&name[..name.iter().position(|&unit| unit == 0).unwrap()]);
                lines.push(format!(r"{path}\{name}"));
                walk(&key.at(&name), &format!(r"{path}\{name}"), lines);
            }
        }
        let mut lines = Vec::new();
        walk(self, "", &mut lines);
        lines
    }
}
