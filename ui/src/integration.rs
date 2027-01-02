//! Query the running native index from another invocation of the same installation.
use super::{FolderProvider, IndexProvider, SearchBar, SearchKind, SearchQuery, SearchResults};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use std::{
    cell::RefCell, os::windows::io::AsRawHandle, path::PathBuf, rc::Rc, sync::Arc, time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
    time::timeout,
};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::{GetTokenInformation, TokenStatistics, TOKEN_QUERY, TOKEN_STATISTICS},
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
        Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub(crate) enum Handoff {
    Browse(Option<PathBuf>),
    Reveal(PathBuf),
}

impl Handoff {
    fn parse(reveal: bool, argument: Option<std::ffi::OsString>) -> Result<Self> {
        let Some(argument) = argument else {
            ensure!(!reveal, "Usage: --reveal PATH");
            return Ok(Self::Browse(None));
        };
        ensure!(!argument.is_empty(), "Expected a path");
        let path = super::default_explorer::asked_folder(&argument);
        ensure!(!path.as_os_str().to_string_lossy().contains('"'), "Invalid path");
        let path = std::path::absolute(path)?;
        // Drive and share roots have no containing folder. Open the root itself.
        if reveal && path.parent().is_some() {
            Ok(Self::Reveal(path))
        } else {
            Ok(Self::Browse(Some(path)))
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Browse(None) => Ok(()),
            Self::Browse(Some(path)) if path.is_absolute() => Ok(()),
            Self::Reveal(path) if path.is_absolute() && path.parent().is_some() => Ok(()),
            _ => anyhow::bail!("Expected an absolute handoff path"),
        }
    }

    pub(crate) fn explorer(&self) -> Result<std::process::Command> {
        use std::os::windows::process::CommandExt;
        let root = std::env::var_os("SystemRoot").context("Missing Windows folder")?;
        let mut command = std::process::Command::new(PathBuf::from(root).join("explorer.exe"));
        match self {
            Self::Browse(None) => {}
            Self::Browse(Some(path)) => { command.arg(path); }
            Self::Reveal(path) => {
                // Explorer needs /select, immediately followed by the quoted path.
                ensure!(!path.as_os_str().to_string_lossy().contains('"'), "Invalid path");
                let mut arg = std::ffi::OsString::from("/select,\"");
                arg.push(path);
                arg.push("\"");
                command.raw_arg(arg);
            }
        }
        Ok(command)
    }
}

pub enum Startup {
    Desktop,
    Folder(PathBuf),
    Archive(PathBuf),
    /// A folder for a tab, or This PC.
    Browse(Handoff),
    /// Windows started it, so it waits near the clock.
    Background,
    Handled,
}

#[derive(Deserialize, Serialize)]
enum Request {
    Search {
        text: String,
        scope: Option<PathBuf>,
    },
    Folder(PathBuf),
    Archive(PathBuf),
    Browse(Handoff),
    /// A second start. The window comes to the front, unless Windows started that one.
    Window { show: bool },
    /// A newer version is about to take the place of this one.
    Quit,
}

/// What another start asked this one to show.
pub(crate) enum Show {
    Folder(PathBuf),
    Archive(PathBuf),
    Browse(Handoff),
    /// Answered once the window is there.
    Window(tokio::sync::oneshot::Sender<()>),
    Quit,
}

fn logon(pid: u32) -> Result<u64> {
    // Free handles even when the token cannot be queried.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        opened?;
        let mut stats = TOKEN_STATISTICS::default();
        let mut len = 0;
        let read = GetTokenInformation(
            token,
            TokenStatistics,
            Some(std::ptr::addr_of_mut!(stats).cast()),
            size_of::<TOKEN_STATISTICS>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        read?;
        let id = stats.AuthenticationId;
        Ok((id.HighPart as u64) << 32 | id.LowPart as u64)
    }
}

pub(crate) fn endpoint() -> Result<String> {
    endpoint_of(&std::env::current_exe()?)
}

fn endpoint_of(exe: &std::path::Path) -> Result<String> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    exe.hash(&mut hash);
    Ok(format!(
        r"\\.\pipe\Velocity-{}-{:x}",
        logon(std::process::id())?,
        hash.finish()
    ))
}

/// The other side runs as the same user. Returns its process.
pub(crate) fn verify_peer(pipe: &impl AsRawHandle, server: bool) -> Result<u32> {
    let mut pid = 0;
    let handle = HANDLE(pipe.as_raw_handle());
    unsafe {
        if server {
            GetNamedPipeServerProcessId(handle, &mut pid)?;
        } else {
            GetNamedPipeClientProcessId(handle, &mut pid)?;
        }
    }
    ensure!(
        logon(pid)? == logon(std::process::id())?,
        "Different Windows logon"
    );
    Ok(pid)
}

/// Hands a plain start to the Velocity that already runs. Two of them would keep two indexes in memory.
fn join(show: bool) -> Startup {
    let alone = if show { Startup::Desktop } else { Startup::Background };
    // Tests start many at once on purpose.
    if cfg!(feature = "desktop-acceptance") || endpoint().is_err() {
        return alone;
    }
    let answer = tokio::runtime::Builder::new_current_thread().enable_all().build().map(|runtime| {
        let search = async {
            loop {
                if matches!(send(Request::Window { show }).await, Ok(Startup::Handled)) {
                    return Startup::Handled;
                }
                if claim() {
                    return if show { Startup::Desktop } else { Startup::Background };
                }
                // Another copy is about to open or to close.
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        };
        // A time limit can only be made while the runtime runs.
        runtime.block_on(async { timeout(Duration::from_secs(6), search).await })
    });
    // One that hangs cannot answer. Then this one starts as usual.
    answer.ok().and_then(Result::ok).unwrap_or(alone)
}

/// Kept from the first moment until Velocity ends, long before it can answer others.
static RUNNING: std::sync::Mutex<Option<std::os::windows::io::OwnedHandle>> = std::sync::Mutex::new(None);

/// True when no other copy of this program is starting or running.
fn claim() -> bool {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{Foundation::{GetLastError, ERROR_ALREADY_EXISTS}, System::Threading::CreateMutexW};
    let Ok(name) = endpoint() else { return true };
    let name: Vec<u16> = name.replace(r"\\.\pipe\", r"Local\").encode_utf16().chain([0]).collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        let taken = handle.is_null() || GetLastError() == ERROR_ALREADY_EXISTS;
        let handle = (!handle.is_null()).then(|| OwnedHandle::from_raw_handle(handle));
        if !taken {
            *RUNNING.lock().unwrap() = handle;
        }
        !taken
    }
}

/// This copy will not answer others, so they need not wait for it.
pub(crate) fn release() {
    RUNNING.lock().unwrap().take();
}

pub fn dispatch() -> Result<Startup> {
    let mut args = std::env::args_os().skip(1);
    let request = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("--jump-list") => {
            let mode = args.next().context("Choose enable or disable")?;
            ensure!(
                (mode == "enable" || mode == "disable") && args.next().is_none(),
                "Usage: --jump-list enable|disable"
            );
            jump_list(mode == "enable")?;
            return Ok(Startup::Handled);
        }
        Some("--downloads") => {
            Request::Folder(super::workspace::downloads_address().context("Downloads unavailable")?)
        }
        Some("--home") => Request::Folder(
            std::env::var_os("USERPROFILE")
                .context("Home unavailable")?
                .into(),
        ),
        Some("search") => {
            ensure!(
                args.next().as_deref() == Some(std::ffi::OsStr::new("--json")),
                "Usage: search --json QUERY [--in FOLDER]"
            );
            let text = args
                .next()
                .and_then(|s| s.into_string().ok())
                .context("Missing search text")?;
            let scope = if let Some(flag) = args.next() {
                ensure!(flag == "--in", "Expected --in FOLDER");
                Some(std::path::absolute(args.next().context("Missing folder")?)?)
            } else {
                None
            };
            Request::Search { text, scope }
        }
        Some("--search-folder") => {
            Request::Folder(std::path::absolute(args.next().context("Missing folder")?)?)
        }
        Some("--open") => Request::Archive(std::path::absolute(args.next().context("Missing archive")?)?),
        Some(flag @ (super::default_explorer::BROWSE | super::default_explorer::REVEAL)) => {
            let target = Handoff::parse(flag == super::default_explorer::REVEAL, args.next())?;
            ensure!(args.next().is_none(), "Unexpected arguments");
            // Acceptance builds browse an isolated fixture without shell registration.
            if !cfg!(feature = "desktop-acceptance") && !super::default_explorer::picker_enabled() {
                target.explorer()?.spawn()?;
                return Ok(Startup::Handled);
            }
            Request::Browse(target)
        }
        Some(super::options::BACKGROUND) => return Ok(join(false)),
        Some(super::update::SEPARATE | super::update::UPDATED) => return Ok(join(true)),
        None if std::env::args_os().len() == 1 => return Ok(join(true)),
        _ => return Ok(Startup::Desktop),
    };
    ensure!(args.next().is_none(), "Unexpected arguments");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async { timeout(Duration::from_secs(15), send(request)).await? })
}

/// Asks the Velocity in this file to close. It stays when files are still being copied, and shows them.
pub(crate) fn ask_to_quit(exe: &std::path::Path) -> Result<()> {
    let name = endpoint_of(exe)?;
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        timeout(Duration::from_secs(4), async {
            deliver(ClientOptions::new().open(&name)?, &Request::Quit).await.map(drop)
        }).await?
    })
}

async fn send(request: Request) -> Result<Startup> {
    let name = endpoint()?;
    let pipe = loop {
        match ClientOptions::new().open(&name) {
            Ok(pipe) => break pipe,
            Err(e) if e.raw_os_error() == Some(231) => {
                tokio::time::sleep(Duration::from_millis(25)).await
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !matches!(request, Request::Window { .. } | Request::Search { .. }) {
                    claim();
                }
                return match request {
                    Request::Folder(folder) => Ok(Startup::Folder(folder)),
                    Request::Archive(archive) => Ok(Startup::Archive(archive)),
                    Request::Browse(folder) => Ok(Startup::Browse(folder)),
                    Request::Window { .. } => Ok(Startup::Desktop),
                    Request::Search { .. } => anyhow::bail!("Start Velocity with native search before running a query"),
                    Request::Quit => Ok(Startup::Handled),
                };
            }
            Err(e) => return Err(e.into()),
        }
    };
    deliver(pipe, &request).await
}

async fn deliver(mut pipe: tokio::net::windows::named_pipe::NamedPipeClient, request: &Request) -> Result<Startup> {
    let owner = verify_peer(&pipe, true)?;
    // Windows only lets a program come to the front when the one in front allows it.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(owner) };
    let data = serde_json::to_vec(request)?;
    ensure!(data.len() <= 65536, "Request too long");
    pipe.write_u32(data.len() as u32).await?;
    pipe.write_all(&data).await?;
    let mut reply = Vec::new();
    pipe.take(64 * 1024 * 1024).read_to_end(&mut reply).await?;
    let page: Result<Option<SearchResults>, String> = serde_json::from_slice(&reply)?;
    if let Some(page) = page.map_err(anyhow::Error::msg)? {
        println!("{}", serde_json::to_string(&page)?);
    }
    Ok(Startup::Handled)
}

type Scope = Rc<RefCell<Option<PathBuf>>>;
pub fn show_folder(ui: &SearchBar, scope: &Scope, folder: PathBuf) {
    super::tour::close(ui);
    super::project_search::set_scope(ui, scope, Some(folder));
    ui.set_visual_filters("".into());
    ui.invoke_restore_search("".into(), 0);
    super::show_window(ui.clone_strong());
}

pub fn listen(
    runtime: &tokio::runtime::Runtime,
    engine: Arc<FolderProvider>,
    limit: usize,
    ui: &SearchBar,
    scope: Scope,
    browse: impl Fn(&SearchBar, Handoff) + 'static,
) {
    let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
    let weak = ui.as_weak();
    slint::spawn_local(async move {
        while let Some(wanted) = receiver.recv().await {
            let Some(ui) = weak.upgrade() else { break };
            match wanted {
                Show::Folder(path) => show_folder(&ui, &scope, path),
                Show::Archive(path) => super::archives::open(path, None),
                Show::Browse(folder) => {
                    // Before the window asks for the keyboard, or the tour would take it along.
                    super::tour::close(&ui);
                    super::show_window(ui.clone_strong());
                    browse(&ui, folder);
                }
                Show::Window(shown) => {
                    super::show_window(ui);
                    let _ = shown.send(());
                }
                Show::Quit => super::quit(ui),
            }
        }
    })
    .expect("UI thread");
    runtime.spawn(async move {
        if let Err(error) = serve(engine, limit, sender).await {
            tracing::warn!(%error,"External search unavailable");
        }
    });
}

async fn serve(
    engine: Arc<FolderProvider>,
    limit: usize,
    sender: tokio::sync::mpsc::Sender<Show>,
) -> Result<()> {
    let name = endpoint()?;
    let mut pipe = ServerOptions::new()
        .reject_remote_clients(true)
        .first_pipe_instance(true)
        .create(&name)?;
    loop {
        pipe.connect().await?;
        let next = ServerOptions::new()
            .reject_remote_clients(true)
            .create(&name)?;
        let _ = timeout(Duration::from_secs(12), async {
            verify_peer(&pipe, false)?;
            let response = handle(&mut pipe, &engine, limit, &sender)
                .await
                .map_err(|e| e.to_string());
            pipe.write_all(&serde_json::to_vec(&response)?).await?;
            Ok::<_, anyhow::Error>(())
        })
        .await;
        pipe = next;
    }
}

async fn handle(
    pipe: &mut NamedPipeServer,
    engine: &FolderProvider,
    limit: usize,
    sender: &tokio::sync::mpsc::Sender<Show>,
) -> Result<Option<SearchResults>> {
    let size = pipe.read_u32().await?;
    ensure!(size <= 65536, "Request too long");
    let mut bytes = vec![0; size as usize];
    pipe.read_exact(&mut bytes).await?;
    match serde_json::from_slice(&bytes)? {
        Request::Folder(path) => {
            ensure!(path.is_absolute(), "Expected an absolute folder");
            sender.send(Show::Folder(path)).await?;
            Ok(None)
        }
        Request::Archive(path) => {
            ensure!(path.is_absolute(), "Expected an absolute path");
            sender.send(Show::Archive(path)).await?;
            Ok(None)
        }
        Request::Browse(folder) => {
            folder.validate()?;
            ensure!(cfg!(feature = "desktop-acceptance") || super::default_explorer::picker_enabled(), "Folder integration is turned off");
            sender.send(Show::Browse(folder)).await?;
            Ok(None)
        }
        Request::Quit => {
            sender.send(Show::Quit).await?;
            Ok(None)
        }
        Request::Window { show } => {
            if show {
                let (shown, wait) = tokio::sync::oneshot::channel();
                sender.send(Show::Window(shown)).await?;
                // A copy that is closing never answers, and the new one takes its place.
                timeout(Duration::from_secs(2), wait).await??;
            }
            Ok(None)
        }
        Request::Search { text, scope } => {
            ensure!(engine.status().searchable, "The index is not ready");
            let text = text.trim().to_owned();
            ensure!(text.chars().count() >= 2, "Type at least two characters");
            ensure!(
                scope.as_ref().is_none_or(|path| path.is_absolute()),
                "Expected an absolute folder"
            );
            Ok(Some(
                engine
                    .search(SearchQuery {
                        text,
                        scope,
                        max_results: limit,
                        offset: 0,
                        roots: Vec::new(),
                        rank: velocity_core::index_provider::Ranking::Newest,
                        only: None,
                        close: 0,
                        inside: false,
                        kind: SearchKind::All,
                    })
                    .await?,
            ))
        }
    }
}

// Only static tasks belong in the Jump List. Never publish query history or pinned paths.
fn jump_list(enable: bool) -> Result<()> {
    use windows::{
        core::{Interface, GUID, HSTRING, PCWSTR, PROPVARIANT},
        Win32::{
            System::Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_APARTMENTTHREADED,
            },
            UI::Shell::{
                Common::{IObjectArray, IObjectCollection},
                DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW,
                PropertiesSystem::{IPropertyStore, PROPERTYKEY},
                ShellLink,
            },
        },
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    let executable = HSTRING::from(std::env::current_exe()?.as_os_str());
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        if !enable {
            list.DeleteList(PCWSTR::null())?;
            return Ok(());
        }
        let items: IObjectCollection =
            CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
        let title = PROPERTYKEY {
            fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
            pid: 2,
        };
        for (label, argument) in [
            ("Search Downloads", "--downloads"),
            ("Search home folder", "--home"),
        ] {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&executable)?;
            link.SetArguments(&HSTRING::from(argument))?;
            let properties: IPropertyStore = link.cast()?;
            properties.SetValue(&title, &PROPVARIANT::from(label))?;
            properties.Commit()?;
            items.AddObject(&link)?;
        }
        let mut slots = 0;
        let _removed: IObjectArray = list.BeginList(&mut slots)?;
        if let Err(error) = list
            .AddUserTasks(&items.cast::<IObjectArray>()?)
            .and_then(|_| list.CommitList())
        {
            let _ = list.AbortList();
            return Err(error.into());
        }
    }
    Ok(())
}

#[cfg(all(test, not(feature = "desktop-acceptance")))]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_hands_over_to_the_first() {
        assert!(matches!(join(true), Startup::Desktop));
        assert!(!claim(), "Another copy could start beside this one");
        let (ready, opened) = std::sync::mpsc::channel();
        let first = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                // It takes a moment before the first copy can answer.
                ready.send(()).unwrap();
                tokio::time::sleep(Duration::from_millis(300)).await;
                let mut pipe = ServerOptions::new().first_pipe_instance(true).create(endpoint().unwrap()).unwrap();
                pipe.connect().await.unwrap();
                let mut bytes = vec![0; pipe.read_u32().await.unwrap() as usize];
                pipe.read_exact(&mut bytes).await.unwrap();
                pipe.write_all(&serde_json::to_vec(&Ok::<Option<SearchResults>, String>(None)).unwrap()).await.unwrap();
                matches!(serde_json::from_slice(&bytes).unwrap(), Request::Window { show: true })
            })
        });
        opened.recv().unwrap();
        assert!(matches!(join(true), Startup::Handled));
        assert!(first.join().unwrap());
        release();
        assert!(matches!(join(false), Startup::Background));
        release();
    }

    #[test]
    fn mapped_roots_and_unicode_shares_survive_startup_and_ipc() {
        use Handoff::*;
        for (arg, reveal, expected) in [
            ("Z:", false, Browse(Some(r"Z:\".into()))),
            ("Z:\"", false, Browse(Some(r"Z:\".into()))),
            (r"Z:\", true, Browse(Some(r"Z:\".into()))),
            (r"Z:\Team files\資料", false, Browse(Some(r"Z:\Team files\資料".into()))),
            (r"Z:\Team files\a,b.pdf", true, Reveal(r"Z:\Team files\a,b.pdf".into())),
            (r"\\server\share\資料\été.txt", true, Reveal(r"\\server\share\資料\été.txt".into())),
            (r"\\server\share", true, Browse(Some(r"\\server\share".into()))),
        ] {
            let target = Handoff::parse(reveal, Some(arg.into())).unwrap();
            target.validate().unwrap();
            assert_eq!(target, expected);
            let wire = serde_json::to_vec(&Request::Browse(target)).unwrap();
            let Request::Browse(decoded) = serde_json::from_slice(&wire).unwrap() else { panic!() };
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn invalid_handoffs_are_rejected_before_launch() {
        assert!(Handoff::parse(true, None).is_err());
        assert!(Handoff::parse(false, Some("".into())).is_err());
        assert!(Handoff::parse(true, Some("bad\"name".into())).is_err());
        assert!(Handoff::Reveal("relative".into()).validate().is_err());
        assert!(Handoff::Browse(Some("relative".into())).validate().is_err());
        assert!(Handoff::Reveal(r"Z:\".into()).validate().is_err());
        assert_eq!(Handoff::parse(false, None).unwrap(), Handoff::Browse(None));
    }

    #[test]
    fn an_update_asks_the_copy_in_the_other_file_to_quit() {
        let folder = tempfile::tempdir().unwrap();
        let exe = folder.path().join("Velocity.exe");
        assert!(ask_to_quit(&exe).is_err(), "Nobody is there");
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
            let mut pipe = ServerOptions::new().first_pipe_instance(true).create(endpoint_of(&exe).unwrap()).unwrap();
            let asker = tokio::task::spawn_blocking(move || ask_to_quit(&exe));
            pipe.connect().await.unwrap();
            let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
            let engine = FolderProvider::new(vec![folder.path().to_owned()], &[]).unwrap();
            let answer = handle(&mut pipe, &engine, 1, &sender).await.map_err(|error| error.to_string());
            pipe.write_all(&serde_json::to_vec(&answer).unwrap()).await.unwrap();
            drop(pipe);
            assert!(matches!(receiver.recv().await, Some(Show::Quit)));
            asker.await.unwrap().unwrap();
        });
    }
}
