//! Git status of one item. The folder may come from anywhere, so nothing its repository asks for may run.
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsStr,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

pub(crate) fn read(folder: &Path, name: &OsStr) -> Result<String> {
    let git = program()?;
    let own = own_programs(&run(&git, folder, |git| {
        // Filters change file contents before Git compares them. Git LFS has extensions that do the same.
        git.args(["config", "--show-scope", "-z", "--get-regexp", r"^(filter\..*\.(clean|process)|lfs\.extension\..*\.clean)$"]);
    })?)?;
    if let Some(setting) = own {
        bail!("Git status is off here, because this folder has its own programs for Git to run ({setting}). Use Git itself if you trust the folder");
    }
    let output = run(&git, folder, |git| {
        // A repository inside this one has settings of its own, so only its commit is compared.
        git.args(["--no-pager", "--literal-pathspecs", "status", "--porcelain=v1", "-z", "--ignore-submodules=dirty", "--"]).arg(name);
    })?;
    ensure!(output.status.success(), "Could not read Git status for this path");
    let report = String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|line| !line.is_empty())
        .take(12)
        .collect::<Vec<_>>()
        .join(" · ");
    Ok(if report.is_empty() { "No Git changes reported for this path".into() } else { report })
}

/// The first setting for a program that the repository brings along. What the user set up for all folders may run.
fn own_programs(settings: &Output) -> Result<Option<String>> {
    // Git answers 1 when there are none.
    ensure!(matches!(settings.status.code(), Some(0 | 1)), "Could not read the Git settings of this folder");
    let text = String::from_utf8_lossy(&settings.stdout);
    let mut parts = text.split('\0');
    let (mut users, mut others) = (Vec::new(), Vec::new());
    while let (Some(scope), Some(setting)) = (parts.next(), parts.next()) {
        if matches!(scope, "system" | "global") { users.push(setting) } else { others.push(setting) }
    }
    // Git LFS can write the user's own settings into a repository once more.
    Ok(others.into_iter().find(|setting| !users.contains(setting)).map(|setting| setting.lines().next().unwrap_or_default().to_owned()))
}

fn program() -> Result<PathBuf> {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|dir| dir.join("git.exe"))
        .find(|path| path.is_absolute() && path.is_file())
        .context("Git is unavailable")
}

fn run(git: &Path, folder: &Path, arguments: impl FnOnce(&mut Command)) -> Result<Output> {
    let mut command = Command::new(git);
    command.current_dir(folder).stdin(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    // Git may not write to the repository, and may not fetch what is missing in it.
    command.env("GIT_OPTIONAL_LOCKS", "0").env("GIT_NO_LAZY_FETCH", "1").env("GIT_ALLOW_PROTOCOL", "none");
    command.args(["-c", "core.fsmonitor=false"]);
    arguments(&mut command);
    Ok(command.output()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A repository with one staged file, and a command that leaves a harmless mark when it runs.
    struct Repository(tempfile::TempDir);

    impl Repository {
        fn new() -> Self {
            let root = Self(tempfile::tempdir().unwrap());
            fs::create_dir(root.folder()).unwrap();
            root.git(&["init", "-q"]);
            fs::write(root.folder().join("note.txt"), "first\n").unwrap();
            root.git(&["add", "note.txt"]);
            root
        }

        fn folder(&self) -> PathBuf {
            self.0.path().join("work")
        }

        fn mark(&self) -> PathBuf {
            self.0.path().join("mark")
        }

        fn command(&self) -> String {
            format!("touch '{}' #", self.mark().to_string_lossy().replace('\\', "/"))
        }

        fn git_in(&self, folder: &Path, args: &[&str]) {
            let user = ["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"];
            let output = Command::new(program().unwrap()).current_dir(folder).args(user).args(args).output().unwrap();
            assert!(output.status.success(), "{args:?} {}", String::from_utf8_lossy(&output.stderr));
        }

        fn git(&self, args: &[&str]) {
            self.git_in(&self.folder(), args);
        }

        /// The size stays the same, so Git has to read the file.
        fn edit(&self) {
            std::thread::sleep(std::time::Duration::from_millis(20));
            fs::write(self.folder().join("note.txt"), "other\n").unwrap();
        }

        fn status(&self, name: &str) -> Result<String> {
            read(&self.folder(), name.as_ref())
        }

        /// Git itself would run the command here. Otherwise the test would prove nothing.
        fn is_a_trap(&self) {
            let _ = Command::new(program().unwrap()).current_dir(self.folder()).args(["status", "--porcelain"]).output().unwrap();
            assert!(self.mark().exists(), "Git did not run the prepared command");
            fs::remove_file(self.mark()).unwrap();
        }
    }

    #[test]
    fn ordinary_changes_are_reported() {
        let repository = Repository::new();
        assert_eq!(repository.status("note.txt").unwrap(), "A  note.txt");
        repository.git(&["commit", "-qm", "first"]);
        assert_eq!(repository.status("note.txt").unwrap(), "No Git changes reported for this path");
        repository.edit();
        assert_eq!(repository.status("note.txt").unwrap(), " M note.txt");
        assert!(read(repository.0.path(), "work".as_ref()).is_err());
    }

    #[test]
    fn a_file_monitor_from_the_folder_does_not_run() {
        let repository = Repository::new();
        repository.git(&["config", "core.fsmonitor", &repository.command()]);
        repository.is_a_trap();
        assert_eq!(repository.status("note.txt").unwrap(), "A  note.txt");
        assert!(!repository.mark().exists());
    }

    #[test]
    fn filters_from_the_folder_do_not_run() {
        for (key, attribute) in [("filter.Own.clean", "Own"), ("filter.own.process", "own")] {
            let repository = Repository::new();
            // Settings can also hide in a file that the repository includes.
            let hidden = repository.folder().join(".git/more");
            repository.git(&["config", "-f", hidden.to_str().unwrap(), key, &repository.command()]);
            repository.git(&["config", "include.path", "more"]);
            fs::write(repository.folder().join(".gitattributes"), format!("*.txt filter={attribute}\n")).unwrap();
            repository.edit();
            repository.is_a_trap();
            let error = repository.status("note.txt").unwrap_err().to_string();
            assert!(!repository.mark().exists(), "{key}");
            assert!(error.contains("its own programs"), "{error}");
        }
    }

    #[test]
    fn only_programs_of_the_user_are_allowed() {
        let told = |code: u32, text: &str| {
            use std::os::windows::process::ExitStatusExt;
            let status = std::process::ExitStatus::from_raw(code);
            own_programs(&Output { status, stdout: text.replace('|', "\0").into_bytes(), stderr: Vec::new() })
        };
        assert_eq!(told(1, "").unwrap(), None);
        assert!(told(129, "").is_err());
        assert_eq!(told(0, "global|filter.lfs.clean\ngit-lfs clean -- %f|local|filter.lfs.clean\ngit-lfs clean -- %f|").unwrap(), None);
        for scope in ["local", "worktree", "unknown"] {
            let text = format!("global|filter.lfs.clean\ngit-lfs clean -- %f|{scope}|filter.lfs.clean\nother|");
            assert_eq!(told(0, &text).unwrap().unwrap(), "filter.lfs.clean");
        }
        let repository = Repository::new();
        repository.git(&["config", "lfs.extension.own.clean", &repository.command()]);
        assert!(repository.status("note.txt").unwrap_err().to_string().contains("lfs.extension.own.clean"));
    }

    #[test]
    fn a_repository_inside_does_not_run_its_monitor() {
        let repository = Repository::new();
        let inner = repository.folder().join("inner");
        fs::create_dir(&inner).unwrap();
        repository.git_in(&inner, &["init", "-q"]);
        repository.git_in(&inner, &["commit", "-q", "--allow-empty", "-m", "inner"]);
        repository.git(&["add", "inner"]);
        repository.git(&["commit", "-qm", "both"]);
        repository.git_in(&inner, &["config", "core.fsmonitor", &repository.command()]);
        repository.is_a_trap();
        assert_eq!(repository.status("inner").unwrap(), "No Git changes reported for this path");
        assert!(!repository.mark().exists());
        // A different commit in there still counts as a change.
        repository.git_in(&inner, &["-c", "core.fsmonitor=false", "commit", "-q", "--allow-empty", "-m", "next"]);
        let _ = fs::remove_file(repository.mark());
        assert_eq!(repository.status("inner").unwrap(), " M inner");
        assert!(!repository.mark().exists());
    }

    #[test]
    fn missing_contents_are_not_fetched() {
        let repository = Repository::new();
        let lines: String = (0..60).map(|line| format!("line {line}\n")).collect();
        fs::write(repository.folder().join("old.txt"), &lines).unwrap();
        repository.git(&["add", "old.txt"]);
        repository.git(&["commit", "-qm", "first"]);
        let id = Command::new(program().unwrap()).current_dir(repository.folder()).args(["rev-parse", "HEAD:old.txt"]).output().unwrap();
        let id = String::from_utf8(id.stdout).unwrap();
        // A renamed and edited file makes Git compare it with the old contents, which are gone.
        fs::remove_file(repository.folder().join("old.txt")).unwrap();
        fs::write(repository.folder().join("new.txt"), lines + "one more\n").unwrap();
        repository.git(&["add", "-A"]);
        let object = repository.folder().join(".git/objects").join(&id[..2]).join(id[2..].trim());
        let mut access = fs::metadata(&object).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        access.set_readonly(false);
        fs::set_permissions(&object, access).unwrap();
        fs::remove_file(object).unwrap();
        for (key, value) in [
            ("core.repositoryformatversion", "1"),
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.origin.url", "ssh://example.invalid/made-up"),
            ("core.sshCommand", repository.command().as_str()),
        ] {
            repository.git(&["config", key, value]);
        }
        repository.is_a_trap();
        let _ = repository.status("new.txt");
        let _ = read(repository.0.path(), "work".as_ref());
        // The whole folder, so that Git sees both names.
        let _ = repository.status(".");
        assert!(!repository.mark().exists());
    }
}
