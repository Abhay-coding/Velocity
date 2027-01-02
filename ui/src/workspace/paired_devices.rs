use std::{
    cell::RefCell,
    ffi::OsString,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::Browser;
use crate::{file_jobs, DeviceShareDesk, WorkspaceWindow};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Device {
    id: String,
    name: String,
}

#[derive(Default)]
struct Share {
    files: Vec<PathBuf>,
    reviewed: Option<Arc<file_jobs::Reviewed>>,
    program: Option<PathBuf>,
    devices: Vec<Device>,
    generation: u64,
    task: Option<tokio::task::AbortHandle>,
}

enum Outcome {
    Listed {
        devices: Vec<Device>,
        can_browse: bool,
    },
    Sent,
    OpenedBrowser,
}

fn offers_browse(help: &str) -> bool {
    help.lines()
        .any(|line| line.split_whitespace().next() == Some("--browse"))
}

fn installed_cli() -> Option<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .flat_map(|root| {
            [
                root.join("KDE Connect/bin/kdeconnect-cli.exe"),
                root.join("KDE Connect/kdeconnect-cli.exe"),
            ]
        })
        .find(|path| path.is_file())
}

impl Share {
    fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn devices(output: &str) -> Vec<Device> {
    let mut result = Vec::new();
    for line in output.lines() {
        let Some((id, name)) = line.trim().split_once(' ') else {
            continue;
        };
        let name = name.trim();
        if id.is_empty()
            || id.len() > 128
            || id.starts_with('-')
            || name.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || name.chars().any(char::is_control)
            || result.iter().any(|device: &Device| device.id == id)
        {
            continue;
        }
        result.push(Device {
            id: id.into(),
            name: name.chars().take(100).collect(),
        });
        if result.len() == 64 {
            break;
        }
    }
    result
}

/// How long the provider may take. Tests do not wait that long for one that hangs.
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 12 });

async fn call(program: &Path, args: Vec<OsString>) -> anyhow::Result<std::process::Output> {
    let mut command = std::process::Command::new(program);
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let parent = program
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Choose the KDE Connect executable"))?;
    command.current_dir(parent).args(args);
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    Ok(
        tokio::time::timeout(PATIENCE, command.output())
            .await
            .map_err(|_| {
                anyhow::anyhow!("KDE Connect did not respond. Check its status before retrying.")
            })??,
    )
}

async fn reachable(program: &Path) -> anyhow::Result<Vec<Device>> {
    // The CLI returns 1 for an empty device list. Other failures remain visible below.
    let answer = call(
        program,
        ["--list-available".into(), "--id-name-only".into()].into(),
    )
    .await?;
    let list = devices(&String::from_utf8_lossy(&answer.stdout));
    anyhow::ensure!(
        answer.status.success() || (answer.status.code() == Some(1) && answer.stderr.is_empty()),
        "KDE Connect could not list devices. Check that KDE Connect is running."
    );
    Ok(list)
}

struct ReviewedShare {
    urls: Vec<OsString>,
    identities: file_jobs::Reviewed,
    _pinned: Vec<std::fs::File>,
}

fn file_urls(
    files: &[PathBuf],
    reviewed: Option<&file_jobs::Reviewed>,
) -> anyhow::Result<ReviewedShare> {
    let mut identities = file_jobs::Reviewed::new();
    let mut pinned = Vec::new();
    let urls = files
        .iter()
        .map(|path| {
            anyhow::ensure!(
                crate::preview::can_read_local(path),
                "Only local regular files can be sent from this dialog"
            );
            let parents = file_jobs::pin_folders(
                path.parent()
                    .ok_or_else(|| anyhow::anyhow!("Choose a file"))?,
            )?;
            let file = file_jobs::source_file(path)?;
            let actual = file_jobs::file_identity(path)?;
            anyhow::ensure!(
                reviewed.is_none_or(|checked| checked.get(path) == Some(&actual)),
                "A file changed after review. Close and select the files again."
            );
            identities.insert(path.clone(), actual);
            let url = url::Url::from_file_path(path)
                .map_err(|_| anyhow::anyhow!("An item no longer has a usable file path"))?;
            if reviewed.is_some() {
                pinned.extend(parents);
                pinned.push(file);
            }
            Ok(OsString::from(url.as_str()))
        })
        .collect::<anyhow::Result<_>>()?;
    Ok(ReviewedShare {
        urls,
        identities,
        _pinned: pinned,
    })
}

/// Asks the provider for one thing. A chosen recipient has to be reachable at that moment.
async fn request(
    program: &Path,
    action: i32,
    browse_mode: bool,
    selected: Option<Device>,
    files: Vec<PathBuf>,
    reviewed: Option<Arc<file_jobs::Reviewed>>,
) -> anyhow::Result<Outcome> {
    let list = reachable(program).await?;
    let Some(device) = selected else {
        let can_browse = if browse_mode && !list.is_empty() {
            let help = call(program, vec!["--help".into()]).await?;
            help.status.success() && offers_browse(&String::from_utf8_lossy(&help.stdout))
        } else { false };
        return Ok(Outcome::Listed { devices: list, can_browse });
    };
    anyhow::ensure!(list.contains(&device), "The selected device is no longer reachable. Find devices again.");
    if action == 4 {
        let answer = call(program, vec!["--device".into(), device.id.into(), "--browse".into()]).await?;
        anyhow::ensure!(answer.status.success(), "KDE Connect could not open this device. Check pairing and storage sharing.");
        return Ok(Outcome::OpenedBrowser);
    }
    let reviewed = reviewed.ok_or_else(|| anyhow::anyhow!("Review the selected files before sending"))?;
    let reviewed = tokio::task::spawn_blocking(move || file_urls(&files, Some(&reviewed))).await??;
    let mut urls = reviewed.urls.into_iter();
    let first = urls.next().ok_or_else(|| anyhow::anyhow!("Choose files to send"))?;
    let mut args = vec!["--device".into(), device.id.into(), "--share".into(), first, "--".into()];
    args.extend(urls);
    anyhow::ensure!(args.iter().map(|arg| arg.encode_wide().count() + 3).sum::<usize>()
        .saturating_add(program.as_os_str().encode_wide().count()) < 30_000,
        "This selection is too long for one send. Select a smaller batch.");
    let answer = call(program, args).await?;
    anyhow::ensure!(answer.status.success(), "KDE Connect did not accept the send request.");
    Ok(Outcome::Sent)
}

impl Browser {
    pub(super) fn open_paired_devices(&self, ui: &WorkspaceWindow, browsing: bool) {
        ui.global::<DeviceShareDesk>().invoke_start(browsing);
    }

    pub(super) fn wire_device_share(&self, ui: &WorkspaceWindow) {
        let state = Rc::new(RefCell::new(Share::default()));
        let desk = ui.global::<DeviceShareDesk>();
        let (weak, browser, session) = (ui.as_weak(), self.clone(), state.clone());
        desk.on_start(move |browsing| {
            let Some(ui) = weak.upgrade() else { return };
            if !browsing && !browser.active_folder().as_deref().is_some_and(|path| super::devices::Access::folder(path).send) { return; }
            let files = if browsing { Vec::new() } else { browser.selected_files() };
            if !browsing && files.is_empty() { return; }
            let mut work_state = session.borrow_mut();
            work_state.cancel();
            work_state.files = files;
            work_state.reviewed = None;
            work_state.devices.clear();
            let desk = ui.global::<DeviceShareDesk>();
            desk.set_browsing(browsing);
            desk.set_can_browse(false);
            desk.set_files(work_state.files.iter().take(5).map(|path| super::folder_name(path)).collect::<Vec<_>>().join(", ").into());
            desk.set_count(work_state.files.len().min(i32::MAX as usize) as i32);
            desk.set_recipients(ModelRc::default());
            desk.set_recipient(-1);
            desk.set_busy(true);
            desk.set_message("Checking selected files…".into());
            desk.set_open(true);
            if browsing {
                desk.set_busy(false);
                desk.set_message("Find reachable paired devices. KDE Connect opens authorized storage.".into());
                return;
            }
            let files = work_state.files.clone();
            let version = work_state.generation;
            drop(work_state);
            let task = browser.services.runtime.spawn_blocking(move || file_urls(&files, None));
            let (weak, shared) = (weak.clone(), session.clone());
            let _ = slint::spawn_local(async move {
                let result = task.await;
                let Some(ui) = weak.upgrade() else { return };
                let mut shared = shared.borrow_mut();
                if shared.generation != version { return; }
                let desk = ui.global::<DeviceShareDesk>();
                desk.set_busy(false);
                match result {
                    Ok(Ok(files)) => {
                        shared.reviewed = Some(Arc::new(files.identities));
                        desk.set_message("Choose KDE Connect if needed, then find your paired devices.".into());
                    }
                    _ => desk.set_message("Choose local regular files that are available, then open this command again.".into()),
                }
            });
        });
        let (weak, runtime) = (ui.as_weak(), self.services.runtime.clone());
        desk.on_action(move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let desk = ui.global::<DeviceShareDesk>();
            if action == 0 {
                state.borrow_mut().cancel();
                desk.set_open(false);
                desk.set_busy(false);
                return;
            }
            if desk.get_busy() { return; }
            if action == 1 {
                let state = state.clone();
                crate::folder_setup::pick(&ui, "Choose kdeconnect-cli.exe", false, move |ui, result| {
                    let desk = ui.global::<DeviceShareDesk>();
                    match result {
                        Ok(Some(path)) if path.is_absolute() && path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("kdeconnect-cli.exe")) => {
                            let mut session = state.borrow_mut();
                            session.program = Some(path);
                            session.devices.clear();
                            desk.set_recipients(ModelRc::default());
                            desk.set_recipient(-1);
                            desk.set_can_browse(false);
                            desk.set_message("KDE Connect selected for this session.".into());
                        }
                        Ok(Some(_)) => desk.set_message("Select kdeconnect-cli.exe from your KDE Connect installation.".into()),
                        Ok(None) => {}
                        Err(_) => desk.set_message("Could not choose the KDE Connect executable.".into()),
                    }
                });
                return;
            }
            let browse_mode = desk.get_browsing();
            let (program, files, reviewed, selected, generation) = {
                let mut state = state.borrow_mut();
                let selected = if action == 3 || action == 4 {
                    let Some(device) = state.devices.get(desk.get_recipient() as usize) else { return };
                    Some(device.clone())
                } else if action == 2 { None } else { return };
                let reviewed = state.reviewed.clone();
                if action == 3 && reviewed.is_none() {
                    return desk.set_message("The selection could not be verified. Close and choose local files again.".into());
                }
                if action == 4 && (!browse_mode || !desk.get_can_browse()) { return; }
                state.cancel();
                (state.program.clone(), state.files.clone(), reviewed, selected, state.generation)
            };
            desk.set_busy(true);
            desk.set_message(if selected.is_some() { "Checking the recipient and selected files…" } else { "Finding paired, reachable devices…" }.into());
            let task = runtime.spawn(async move {
                let program = program.or_else(installed_cli)
                    .ok_or_else(|| anyhow::anyhow!("KDE Connect was not found. Install it or choose kdeconnect-cli.exe."))?;
                request(&program, action, browse_mode, selected, files, reviewed).await
            });
            state.borrow_mut().task = Some(task.abort_handle());
            let (weak, shared) = (ui.as_weak(), state.clone());
            let _ = slint::spawn_local(async move {
                let result = task.await;
                let Some(ui) = weak.upgrade() else { return };
                let mut shared = shared.borrow_mut();
                if shared.generation != generation { return; }
                shared.task = None;
                let desk = ui.global::<DeviceShareDesk>();
                desk.set_busy(false);
                match result {
                    Ok(Ok(Outcome::Listed { devices: list, can_browse })) => {
                        let names: Vec<SharedString> = list.iter().map(|device| format!("{} · {}", device.name, device.id).into()).collect();
                        desk.set_recipients(ModelRc::new(VecModel::from(names)));
                        desk.set_recipient(-1);
                        desk.set_can_browse(can_browse);
                        desk.set_message(if list.is_empty() { "No paired devices are reachable." }
                            else if browse_mode && can_browse { "Choose a device to open its shared storage through KDE Connect." }
                            else if browse_mode { "This KDE Connect installation does not offer storage browsing." }
                            else { "Choose the recipient, then send the listed files." }.into());
                        shared.devices = list;
                    }
                    Ok(Ok(Outcome::Sent)) => {
                        desk.set_recipient(-1);
                        desk.set_message("Send request handed to KDE Connect. Check KDE Connect for delivery status.".into());
                    }
                    Ok(Ok(Outcome::OpenedBrowser)) => {
                        desk.set_message("Browse request handed to KDE Connect. Any authorization or connection error appears there.".into());
                    }
                    Ok(Err(error)) => {
                        if action != 2 { desk.set_recipient(-1); }
                        desk.set_message(error.to_string().into());
                    }
                    Err(_) => desk.set_message("The device request stopped.".into()),
                }
            });
        });
    }
}

#[test]
fn device_list_preserves_names_and_rejects_option_like_ids() {
    let listed = devices("abc123 My phone\n--share Spoof\nother Work tablet\nabc123 Duplicate");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].name, "My phone");
    assert_eq!(listed[1].id, "other");
}

#[test]
fn browsing_requires_an_explicit_cli_capability() {
    assert!(offers_browse(
        "Options:\n  --device <dev>  Choose a device\n  --browse  Browse storage"
    ));
    assert!(!offers_browse(
        "Options:\n  --browse-other  Try --browse on Windows"
    ));
}

#[test]
fn a_changed_file_is_rejected_before_handoff_to_the_provider() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("report.pdf");
    std::fs::write(&path, b"original").unwrap();
    let chosen = [path.clone()];
    let review = file_urls(&chosen, None).unwrap();
    std::fs::rename(&path, fixture.path().join("old report.pdf")).unwrap();
    std::fs::write(&path, b"new file").unwrap();
    assert!(file_urls(&chosen, Some(&review.identities)).is_err());
}

/// A program that answers like kdeconnect-cli and writes down what it was asked to do.
#[cfg(test)]
fn provider(folder: &Path, list: &str, act: &str) -> PathBuf {
    let path = folder.join("provider.cmd");
    let text = format!(
        "@echo off\r\nif \"%~1\"==\"--list-available\" goto list\r\nif \"%~1\"==\"--help\" goto help\r\necho %* >> \"%~dp0asked.txt\"\r\n{act}\r\n:list\r\n{list}\r\n:help\r\necho   --browse  Browse storage\r\nexit /b 0\r\n"
    );
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn a_provider_that_fails_or_loses_the_device_is_told_apart_from_success() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let room = tempfile::tempdir().unwrap();
    let file = room.path().join("holiday photo.txt");
    std::fs::write(&file, b"fixture").unwrap();
    let asked = room.path().join("asked.txt");
    let phone = Device { id: "abc123".into(), name: "My phone".into() };
    let ask = |program: &Path, action: i32, browsing: bool, chosen: Option<&Device>| {
        let files = vec![file.clone()];
        let reviewed = Arc::new(file_urls(&files, None).unwrap().identities);
        runtime.block_on(request(program, action, browsing, chosen.cloned(), files, Some(reviewed)))
    };
    let problem = |answer: anyhow::Result<Outcome>| answer.err().expect("The provider failed").to_string();
    let good = "echo abc123 My phone\r\nexit /b 0";

    // Nobody is there, which is not a failure.
    let program = provider(room.path(), "exit /b 1", "exit /b 0");
    assert!(matches!(ask(&program, 2, true, None), Ok(Outcome::Listed { devices, can_browse: false }) if devices.is_empty()));
    assert!(problem(ask(&program, 3, false, Some(&phone))).contains("no longer reachable"));
    // The service is not running.
    let program = provider(room.path(), "echo no service 1>&2\r\nexit /b 1", "exit /b 0");
    assert!(problem(ask(&program, 2, false, None)).contains("KDE Connect is running"));
    // Another device took the same id.
    let program = provider(room.path(), "echo abc123 Another phone\r\nexit /b 0", "exit /b 0");
    assert!(problem(ask(&program, 3, false, Some(&phone))).contains("no longer reachable"));
    assert!(problem(ask(&program, 4, true, Some(&phone))).contains("no longer reachable"));
    assert!(!asked.exists(), "Nothing was sent or opened so far");

    // The provider says no.
    let program = provider(room.path(), good, "exit /b 3");
    assert!(problem(ask(&program, 3, false, Some(&phone))).contains("did not accept"));
    assert!(problem(ask(&program, 4, true, Some(&phone))).contains("could not open"));
    std::fs::remove_file(&asked).unwrap();
    // It accepts, for exactly this device and file.
    let program = provider(room.path(), good, "exit /b 0");
    assert!(matches!(ask(&program, 2, true, None), Ok(Outcome::Listed { devices, can_browse: true }) if devices == [phone.clone()]));
    assert!(matches!(ask(&program, 3, false, Some(&phone)), Ok(Outcome::Sent)));
    assert!(matches!(ask(&program, 4, true, Some(&phone)), Ok(Outcome::OpenedBrowser)));
    let asked = std::fs::read_to_string(asked).unwrap();
    let lines: Vec<_> = asked.lines().collect();
    assert_eq!(lines.len(), 2, "{asked}");
    assert!(lines[0].contains("--device abc123 --share") && lines[0].contains("holiday%20photo.txt"), "{asked}");
    assert!(lines[1].contains("--device abc123 --browse"), "{asked}");

    // It is gone, or it never answers.
    assert!(ask(&room.path().join("missing.exe"), 2, false, None).is_err());
    let program = provider(room.path(), "ping -n 12 127.0.0.1 > nul\r\nexit /b 0", "exit /b 0");
    assert!(problem(ask(&program, 2, false, None)).contains("did not respond"));
}
