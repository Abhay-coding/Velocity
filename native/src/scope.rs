//! What is searched without being asked for, and what the user decided about it.

use std::path::{Path, PathBuf};

/// Whole drives are searched by themselves. These folders narrow or widen that.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutomaticScope {
    /// Roots that nobody chose. Folders that only tools fill are left out of them.
    pub drives: Vec<PathBuf>,
    /// Folders the user asked for. They are searched wherever they are.
    pub kept: Vec<PathBuf>,
    /// Folders the user does not want to search.
    pub left_out: Vec<PathBuf>,
}

/// The same folders as lowercase paths that end with a slash.
#[derive(Clone, Default)]
pub(crate) struct Rules {
    drives: Vec<String>,
    kept: Vec<String>,
    left_out: Vec<String>,
}

impl Rules {
    pub(crate) fn new(scope: &AutomaticScope) -> Self {
        let keys = |folders: &[PathBuf]| folders.iter().map(|folder| folder_key(folder)).collect();
        Self { drives: keys(&scope.drives), kept: keys(&scope.kept), left_out: keys(&scope.left_out) }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.drives.is_empty() && self.kept.is_empty() && self.left_out.is_empty()
    }

    pub(crate) fn is_drive(&self, root: &Path) -> bool {
        self.drives.contains(&folder_key(root))
    }

    /// Text that changes whenever the rules do, for saved lists.
    pub(crate) fn describe(&self) -> impl Iterator<Item = String> + '_ {
        [("drive", &self.drives), ("kept", &self.kept), ("left out", &self.left_out)]
            .into_iter()
            .flat_map(|(kind, folders)| folders.iter().map(move |folder| format!("{kind}: {folder}")))
    }

    /// Whether a folder with this name needs a closer look.
    pub(crate) fn concerns(&self, name: &str) -> bool {
        !self.left_out.is_empty() || !self.drives.is_empty() && looks_like_tool(name)
    }

    /// Whether a kept folder is somewhere below `parent`, so that only the way to it is searched.
    pub(crate) fn leads_to_kept(&self, parent: &Path) -> bool {
        !self.kept.is_empty() && {
            let parent = folder_key(parent);
            self.kept.iter().any(|kept| kept.len() > parent.len() && kept.starts_with(&parent))
        }
    }

    /// `named` tells whether a pattern leaves out every folder with this name.
    pub(crate) fn excludes(&self, path: &Path, is_directory: bool, named: impl Fn(&str) -> bool) -> bool {
        let path = folder_key(path);
        let mut start = 0;
        while let Some(length) = path[start..].find('/') {
            let end = start + length + 1;
            let (name, folder) = (&path[start..end - 1], &path[..end]);
            start = end;
            if name.is_empty() || end == path.len() && !is_directory {
                continue;
            }
            let chosen = named(name) || self.left_out.iter().any(|left| left == folder);
            let below = |drive: &String| folder.len() > drive.len() && folder.starts_with(drive.as_str());
            let tool = !chosen && self.drives.iter().any(below) && is_tool_folder(name, folder);
            if !chosen && !tool {
                continue;
            }
            let kept = self.kept.iter().any(|kept| {
                kept.starts_with(&path) || path.starts_with(kept) && (tool || kept.starts_with(folder))
            });
            if !kept {
                return true;
            }
        }
        false
    }
}

/// Settings, caches and packages of programs. A drive can hold millions of these files, and
/// they would hide the files people look for. A search inside such a folder still finds them.
fn looks_like_tool(name: &str) -> bool {
    (name.len() > 1 && name.starts_with('.'))
        || ["venv", "site-packages", "__pycache__", "target"].iter().any(|tool| name.eq_ignore_ascii_case(tool))
}

fn is_tool_folder(name: &str, folder: &str) -> bool {
    // Anybody may have a folder called target. Build tools mark theirs.
    looks_like_tool(name) && (name != "target" || {
        let folder = Path::new(folder);
        folder.join(BUILD_MARK).exists() || folder.with_file_name("Cargo.toml").exists()
    })
}

pub(crate) const BUILD_MARK: &str = "CACHEDIR.TAG";

pub(crate) fn folder_key(path: &Path) -> String {
    let key = crate::folder::path_key(path);
    let mut key = match key.strip_prefix("//?/unc/") {
        Some(share) => format!("//{share}"),
        None => key.strip_prefix("//?/").unwrap_or(&key).to_owned(),
    };
    if !key.ends_with('/') {
        key.push('/');
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Rules {
        Rules::new(&AutomaticScope {
            drives: vec![r"D:\".into()],
            kept: vec![r"D:\Code\.notes".into(), r"D:\Users\me\AppData\Local\Game".into(), r"D:\Old\Photos".into()],
            left_out: vec![r"D:\Old".into()],
        })
    }

    fn excluded(path: &str) -> bool {
        rules().excludes(Path::new(path), true, |name| ["appdata", "node_modules"].contains(&name))
    }

    #[test]
    fn drives_leave_out_what_only_tools_use() {
        for path in [r"D:\Code\.venv", r"D:\Code\app\venv\Lib\x", r"D:\Code\__pycache__", r"D:\.cache\a", r"D:\Users\you\AppData", r"\\?\D:\Code\.git"] {
            assert!(excluded(path), "{path}");
        }
        for path in [r"D:\Code\app", r"D:\Code\target", r"D:\venv.old", r"D:\", r"E:\Code\.venv"] {
            assert!(!excluded(path), "{path}");
        }
        assert!(!rules().excludes(Path::new(r"D:\Code\.gitignore"), false, |_| false));
    }

    #[test]
    fn a_marked_build_folder_is_left_out() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let rules = Rules::new(&AutomaticScope { drives: vec![temp.path().into()], ..Default::default() });
        assert!(!rules.excludes(&target.join("debug"), true, |_| false));
        std::fs::write(target.join(BUILD_MARK), "").unwrap();
        assert!(rules.excludes(&target.join("debug"), true, |_| false));
        std::fs::remove_file(target.join(BUILD_MARK)).unwrap();
        std::fs::write(temp.path().join("Cargo.toml"), "").unwrap();
        assert!(rules.excludes(&target.join("debug"), true, |_| false));
    }

    #[test]
    fn choices_of_the_user_win() {
        assert!(!excluded(r"D:\Old") && excluded(r"D:\old\Papers") && excluded(r"D:\Old\Papers\x"));
        // Only the way to a kept folder is open, not what lies beside it.
        for path in [r"D:\Code\.notes", r"D:\Code\.notes\.venv\x", r"D:\Users\me\AppData\Local", r"D:\Users\me\AppData\Local\Game\Saves", r"D:\Old\Photos\2020"] {
            assert!(!excluded(path), "{path}");
        }
        assert!(excluded(r"D:\Users\me\AppData\Roaming") && excluded(r"D:\Users\me\AppData\Local\Other"));
        assert!(excluded(r"D:\Users\me\AppData\Local\Game\node_modules"));
        assert!(rules().leads_to_kept(Path::new(r"D:\Old")) && !rules().leads_to_kept(Path::new(r"D:\Old\Photos")));
    }
}
