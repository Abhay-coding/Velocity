use std::{
    collections::HashSet,
    fs,
    io::Read,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

use serde_json::Value;
use url::Url;
use windows::{
    core::GUID,
    Win32::{
        Foundation::HANDLE,
        System::Com::CoTaskMemFree,
        UI::Shell::{
            FOLDERID_CommonPrograms, FOLDERID_LocalAppData, FOLDERID_Programs,
            SHGetKnownFolderPath, KF_FLAG_DEFAULT,
        },
    },
};

const MAX_ENTRIES: usize = 4096;
const MAX_BOOKMARK_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone)]
pub(crate) enum Target {
    App(PathBuf),
    Setting(&'static str),
    Bookmark(Url),
}

#[derive(Clone)]
pub(crate) struct Entry {
    pub title: String,
    pub target: Target,
}

impl Entry {
    pub(crate) fn key(&self) -> String {
        match &self.target {
            Target::App(path) => path.to_string_lossy().to_lowercase(),
            Target::Setting(uri) => (*uri).into(),
            Target::Bookmark(url) => url.as_str().into(),
        }
    }

    pub(crate) fn description(&self) -> String {
        match &self.target {
            Target::App(_) => "App".into(),
            Target::Setting(_) => "Windows Settings".into(),
            Target::Bookmark(url) => format!("Bookmark · {}", url.host_str().unwrap_or_default()),
        }
    }
}

pub(crate) fn collect() -> Vec<Entry> {
    let mut rows = [
        ("Bluetooth settings", "ms-settings:bluetooth"),
        ("Display settings", "ms-settings:display"),
        ("Sound settings", "ms-settings:sound"),
        ("Network settings", "ms-settings:network-status"),
        ("Wi-Fi settings", "ms-settings:network-wifi"),
        ("Installed apps", "ms-settings:appsfeatures"),
        ("Default apps", "ms-settings:defaultapps"),
        ("Windows Update", "ms-settings:windowsupdate"),
        ("Text size settings", "ms-settings:easeofaccess-display"),
        ("Date and time settings", "ms-settings:dateandtime"),
    ]
    .into_iter()
    .map(|(title, uri)| Entry {
        title: title.into(),
        target: Target::Setting(uri),
    })
    .collect::<Vec<_>>();

    #[cfg(feature = "desktop-acceptance")]
    if let Some(stage) = std::env::var_os("VELOCITY_CONTROLS_ACCEPTANCE") {
        let fixtures = PathBuf::from(stage).join("launcher");
        apps(&fixtures.join("apps"), &mut rows);
        bookmarks(&fixtures.join("Bookmarks"), &mut rows);
        return deduplicate(rows);
    }

    for id in [FOLDERID_Programs, FOLDERID_CommonPrograms] {
        if let Some(directory) = known_folder(&id) {
            apps(&directory, &mut rows);
        }
    }
    if let Some(local) = known_folder(&FOLDERID_LocalAppData) {
        for browser in ["Microsoft/Edge/User Data", "Google/Chrome/User Data"] {
            let Ok(profiles) = fs::read_dir(local.join(browser)) else {
                continue;
            };
            for entry in profiles
                .flatten()
                .filter(|profile| {
                    let name = profile.file_name();
                    (name == "Default" || name.to_string_lossy().starts_with("Profile "))
                        && regular(&profile.path()).is_some_and(|entry| entry.is_dir())
                })
                .take(24)
            {
                bookmarks(&entry.path().join("Bookmarks"), &mut rows);
            }
        }
    }
    deduplicate(rows)
}

fn deduplicate(mut rows: Vec<Entry>) -> Vec<Entry> {
    rows.sort_by_cached_key(|row| (row.title.to_lowercase(), row.key()));
    let mut seen = HashSet::new();
    rows.retain(|row| seen.insert(row.key()));
    rows
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    // The shell owns the allocated UTF-16 path until it is freed with CoTaskMemFree.
    let result = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, HANDLE::default()) }.ok()?;
    let path = unsafe { result.to_string() }.ok().map(PathBuf::from);
    unsafe { CoTaskMemFree(Some(result.0.cast())) };
    path.filter(|path| path.is_absolute())
}

fn regular(path: &Path) -> Option<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).ok()?;
    (metadata.file_attributes() & 0x400 == 0).then_some(metadata)
}

pub(crate) fn app_exists(path: &Path) -> bool {
    path.is_absolute() && regular(path).is_some_and(|entry| entry.is_file())
}

fn apps(root: &Path, rows: &mut Vec<Entry>) {
    let mut pending = vec![root.to_owned()];
    let mut directories = 0;
    while let Some(folder) = pending.pop() {
        directories += 1;
        if directories > 512 || rows.len() >= MAX_ENTRIES {
            return;
        }
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(metadata) = regular(&path) else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
            {
                if let Some(title) = path.file_stem().and_then(|stem| stem.to_str()) {
                    rows.push(Entry {
                        title: title.into(),
                        target: Target::App(path),
                    });
                    if rows.len() >= MAX_ENTRIES {
                        return;
                    }
                }
            }
        }
    }
}

fn bookmarks(path: &Path, rows: &mut Vec<Entry>) {
    if !regular(path).is_some_and(|file| file.is_file() && file.len() <= MAX_BOOKMARK_BYTES) {
        return;
    }
    let Ok(file) = fs::File::open(path) else {
        return;
    };
    let Ok(bookmarks) = serde_json::from_reader::<_, Value>(file.take(MAX_BOOKMARK_BYTES + 1))
    else {
        return;
    };
    let Some(roots) = bookmarks.get("roots").and_then(Value::as_object) else {
        return;
    };
    let mut pending = roots.values().collect::<Vec<_>>();
    while let Some(node) = pending.pop() {
        if rows.len() >= MAX_ENTRIES {
            return;
        }
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            pending.extend(children);
        }
        if node.get("type").and_then(Value::as_str) != Some("url") {
            continue;
        }
        let Some(url) = node.get("url").and_then(Value::as_str).and_then(web_url) else {
            continue;
        };
        let title = node
            .get("name")
            .and_then(Value::as_str)
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| url.host_str().unwrap_or_default())
            .chars()
            .take(256)
            .collect();
        rows.push(Entry {
            title,
            target: Target::Bookmark(url),
        });
    }
}

fn web_url(text: &str) -> Option<Url> {
    if text.len() > 4096 || text.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(text).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_only_accept_web_targets_without_credentials() {
        assert!(web_url("https://example.com/path?a=1").is_some());
        for value in [
            "javascript:alert(1)",
            "file:///C:/Windows",
            "ms-settings:display",
            "https://name@example.com",
            "https://example.com/\n",
        ] {
            assert!(web_url(value).is_none(), "{value}");
        }
    }
}
