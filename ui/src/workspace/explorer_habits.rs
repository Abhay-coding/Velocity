//! Drives the real folder window with keys and clicks, without showing it on the desktop.
use std::{
    fs,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        EventLoopProxy, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    },
    ComponentHandle, LogicalPosition, Model, PhysicalSize, SharedString,
};

use super::{clipboard, Browser};
use crate::{commands::Commands, WorkspaceWindow};

type Task = Box<dyn FnOnce() + Send>;

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    started: Instant,
    tasks: Arc<Mutex<Vec<Task>>>,
}

struct Proxy(Arc<Mutex<Vec<Task>>>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        Ok(())
    }
    fn invoke_from_event_loop(&self, task: Task) -> Result<(), slint::EventLoopError> {
        self.0.lock().unwrap().push(task);
        Ok(())
    }
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.started.elapsed()
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.tasks.clone())))
    }
}

/// Gives this process its own clipboard, so the test never touches the user's.
fn private_clipboard() {
    #[link(name = "user32")]
    extern "system" {
        fn CreateWindowStationW(
            name: *const u16,
            flags: u32,
            access: u32,
            security: *const u8,
        ) -> isize;
        fn SetProcessWindowStation(station: isize) -> i32;
    }
    unsafe {
        let station = CreateWindowStationW(std::ptr::null(), 0, 0x37f, std::ptr::null());
        assert_ne!(station, 0, "{}", std::io::Error::last_os_error());
        assert_ne!(SetProcessWindowStation(station), 0);
    }
}

struct Desk {
    ui: WorkspaceWindow,
    window: Rc<MinimalSoftwareWindow>,
    tasks: Arc<Mutex<Vec<Task>>>,
}

impl Desk {
    fn turn(&self) {
        slint::platform::update_timers_and_animations();
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        tasks.into_iter().for_each(|task| task());
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            let mut buffer = vec![slint::Rgb8Pixel::default(); 1200 * 760];
            renderer.render(&mut buffer, 1200);
        });
    }

    #[track_caller]
    fn until(&self, what: &str, done: impl Fn(&WorkspaceWindow) -> bool) {
        let start = Instant::now();
        self.turn();
        while !done(&self.ui) {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "Timed out: {what}. Notice: {}. Rows: {:?}",
                self.ui.get_action_notice(),
                self.names()
            );
            std::thread::sleep(Duration::from_millis(5));
            self.turn();
        }
        // Let scroll restoration and focus settle.
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(5));
            self.turn();
        }
    }

    fn press(&self, held: &[Key], key: impl Into<SharedString>) {
        let key = key.into();
        for held in held {
            self.window.dispatch_event(WindowEvent::KeyPressed {
                text: (*held).into(),
            });
        }
        self.window
            .dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        self.window
            .dispatch_event(WindowEvent::KeyReleased { text: key });
        for held in held.iter().rev() {
            self.window.dispatch_event(WindowEvent::KeyReleased {
                text: (*held).into(),
            });
        }
        self.turn();
    }

    fn click(&self, held: &[Key], y: f32, button: PointerEventButton) {
        let position = LogicalPosition::new(700., y);
        for held in held {
            self.window.dispatch_event(WindowEvent::KeyPressed {
                text: (*held).into(),
            });
        }
        self.window
            .dispatch_event(WindowEvent::PointerMoved { position });
        self.window
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.window
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        for held in held.iter().rev() {
            self.window.dispatch_event(WindowEvent::KeyReleased {
                text: (*held).into(),
            });
        }
        self.turn();
    }

    fn names(&self) -> Vec<String> {
        self.ui
            .get_first()
            .rows
            .iter()
            .map(|row| row.name.into())
            .collect()
    }

    fn chosen(&self) -> Vec<String> {
        let pane = self.ui.get_first();
        let marked: Vec<String> = pane
            .rows
            .iter()
            .filter(|row| row.marked)
            .map(|row| row.name.into())
            .collect();
        if marked.is_empty() {
            pane.rows
                .row_data(pane.selected as usize)
                .map(|row| row.name.into())
                .into_iter()
                .collect()
        } else {
            marked
        }
    }

    fn open(&self, folder: &Path) {
        self.ui
            .invoke_enter_address(folder.to_string_lossy().into_owned().into());
        self.until("folder opened", |ui| {
            !ui.get_first().loading && Path::new(ui.get_first().location.as_str()) == folder
        });
        self.ui.invoke_focus_list();
        self.turn();
    }

    fn idle(&self) {
        self.until("file operation finished", |ui| {
            !ui.get_transfer_busy() && !ui.get_first().loading
        });
    }
}

#[test]
fn file_explorer_keys_and_clicks_work_in_the_folder_window() {
    private_clipboard();
    let files = vec![std::env::temp_dir()];
    clipboard::put(&files, true).unwrap();
    let (read, token) = clipboard::get().unwrap().unwrap();
    // Another app may hold the clipboard for a moment after a copy.
    let holder = std::thread::spawn(|| clipboard::hold(Duration::from_millis(400)));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(clipboard::get().unwrap().unwrap().0, files);
    holder.join().unwrap();
    assert_eq!(read, files);
    clipboard::finish_cut(token.unwrap());
    assert!(!clipboard::has_files());
    clipboard::put(&files, false).unwrap();
    assert_eq!(clipboard::get().unwrap().unwrap(), (files, None));
    clipboard::finish_cut(0);
    assert!(
        clipboard::has_files(),
        "Only the cut that moved may be cleared"
    );

    let root = tempfile::tempdir().unwrap();
    let (from, to) = (root.path().join("from"), root.path().join("to"));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    for name in [
        "alpha.txt",
        "beta.txt",
        "bravo.txt",
        "delta.txt",
        "echo.txt",
    ] {
        fs::write(from.join(name), name).unwrap();
    }
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let tasks = Arc::default();
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        started: Instant::now(),
        tasks: Arc::clone(&tasks),
    }))
    .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let ui = WorkspaceWindow::new().unwrap();
    let browser = Browser::new(
        &ui,
        runtime.handle().clone(),
        Arc::new(velocity_native::FolderProvider::new(vec![], &[]).unwrap()),
        None,
        Commands::new(None),
        (false, 0),
    );
    browser.wire_commands(&ui);
    window.set_size(PhysicalSize::new(1200, 760));
    ui.show().unwrap();
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    assert!(browser.open_tab(&ui, from.clone(), true));
    ui.invoke_begin_browsing();
    let desk = Desk { ui, window, tasks };
    desk.open(&from);
    assert_eq!(desk.names().len(), 5);
    desk.ui.invoke_change_view(1, 0);
    desk.until("sorted by name", |ui| !ui.get_first().loading);
    let left = PointerEventButton::Left;

    // Clicking from the bottom up meets empty space first, then the last file.
    let mut last = 740.;
    while desk.chosen() != ["echo.txt"] {
        last -= 6.;
        assert!(last > 150., "No row could be clicked");
        desk.click(&[], last, left);
    }
    last -= 12.;
    let row = |up: f32| last - up * 36.;
    desk.click(&[], row(3.), left);
    assert_eq!(desk.chosen(), ["beta.txt"]);
    desk.click(&[Key::Control], row(1.), left);
    assert_eq!(desk.chosen(), ["beta.txt", "delta.txt"]);
    desk.click(&[], row(4.), left);
    desk.click(&[Key::Shift], row(2.), left);
    assert_eq!(desk.chosen(), ["alpha.txt", "beta.txt", "bravo.txt"]);
    desk.click(&[], last + 60., left);
    assert!(desk.chosen().is_empty());

    // Keyboard selection and type to jump.
    desk.press(&[], "b");
    assert_eq!(desk.chosen(), ["beta.txt"]);
    desk.press(&[], "r");
    assert_eq!(desk.chosen(), ["bravo.txt"]);
    desk.press(&[Key::Shift], Key::DownArrow);
    assert_eq!(desk.chosen(), ["bravo.txt", "delta.txt"]);
    desk.press(&[], Key::End);
    assert_eq!(desk.chosen(), ["echo.txt"]);
    desk.press(&[Key::Control], "a");
    assert_eq!(desk.chosen().len(), 5);

    // Copy leaves the source, and pasting beside the original keeps both.
    desk.press(&[], Key::Home);
    desk.press(&[Key::Control], "c");
    desk.until("copied", |ui| ui.get_action_notice().contains("copied"));
    desk.press(&[Key::Control], "v");
    desk.idle();
    assert_eq!(fs::read(from.join("alpha (2).txt")).unwrap(), b"alpha.txt");
    assert_eq!(desk.chosen(), ["alpha (2).txt"]);
    desk.press(&[Key::Control], "z");
    desk.idle();
    assert!(!from.join("alpha (2).txt").exists());

    // Cut moves on paste, and Backspace goes back.
    desk.press(&[], Key::Home);
    desk.press(&[Key::Shift], Key::DownArrow);
    desk.press(&[Key::Control], "x");
    desk.until("cut", |ui| ui.get_action_notice().contains("ready to move"));
    assert!(from.join("alpha.txt").exists());
    desk.open(&to);
    desk.press(&[Key::Control], "v");
    desk.idle();
    assert_eq!(desk.names(), ["alpha.txt", "beta.txt"]);
    assert_eq!(desk.chosen(), ["alpha.txt", "beta.txt"]);
    assert!(!from.join("alpha.txt").exists());
    assert!(!clipboard::has_files());
    desk.press(&[], Key::Backspace);
    desk.until("went back", |ui| {
        !ui.get_first().loading && Path::new(ui.get_first().location.as_str()) == from
    });
    assert_eq!(desk.names().len(), 3);

    // F2 edits the name in place and keeps the extension.
    desk.press(&[], Key::Home);
    desk.press(&[], Key::F2);
    desk.until("rename field", |ui| ui.get_renaming());
    for letter in ["z", "u", "l", "u"] {
        desk.press(&[], letter);
    }
    desk.press(&[], Key::Return);
    desk.idle();
    assert_eq!(fs::read(from.join("zulu.txt")).unwrap(), b"bravo.txt");
    assert_eq!(desk.chosen(), ["zulu.txt"]);
    desk.press(&[], Key::F2);
    desk.until("rename field", |ui| ui.get_renaming());
    desk.press(&[], "q");
    desk.press(&[], Key::Escape);
    desk.idle();
    assert!(from.join("zulu.txt").exists());

    // Clicking another file saves the name, as Explorer does, and leaves that file alone.
    desk.press(&[], Key::F2);
    desk.until("rename field", |ui| ui.get_renaming());
    desk.press(&[], "y");
    desk.click(&[], row(4.), left);
    desk.idle();
    assert!(from.join("y.txt").exists());
    assert!(from.join("delta.txt").exists());

    // A new folder is ready to be named.
    desk.press(&[Key::Control, Key::Shift], "n");
    desk.idle();
    desk.until("naming the folder", |ui| ui.get_renaming());
    for letter in ["N", "e", "w"] {
        desk.press(&[], letter);
    }
    desk.press(&[], Key::Return);
    desk.idle();
    assert!(from.join("New").is_dir());
    assert!(!from.join("New folder").exists());

    // Delete asks first, and Escape keeps the files.
    desk.press(&[], Key::Delete);
    assert!(desk.ui.get_confirm_recycle());
    assert_eq!(
        desk.ui.get_delete_prompt(),
        "Move \"New\" to the Recycle Bin?"
    );
    desk.turn();
    desk.press(&[], Key::Escape);
    assert!(!desk.ui.get_confirm_recycle());
    assert!(desk.ui.get_browsing());
    assert!(from.join("New").is_dir());

    // Right-clicking empty space offers folder actions, and a file offers its own.
    desk.click(&[], last + 100., PointerEventButton::Right);
    let labels = |ui: &WorkspaceWindow| -> Vec<String> {
        ui.get_explorer_commands()
            .iter()
            .map(|item| item.label.into())
            .collect()
    };
    assert_eq!(labels(&desk.ui)[..3], ["New folder", "Paste", "Undo"]);
    desk.press(&[], Key::Return);
    desk.idle();
    desk.until("naming from the menu", |ui| ui.get_renaming());
    desk.press(&[], Key::Escape);
    assert!(from.join("New folder").is_dir());
    desk.press(&[Key::Control], "z");
    desk.idle();
    assert!(!from.join("New folder").exists());
    desk.click(&[], row(1.), PointerEventButton::Right);
    assert_eq!(
        labels(&desk.ui)[..5],
        ["Cut", "Copy", "Rename", "Delete", "Open"]
    );
    // Hovering moves the highlight, so Enter runs the row under the pointer: Copy, not Open.
    // One movement onto an item is enough.
    let hover = |x: f32, down: f32| {
        desk.window.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(700. + x, row(1.) + down),
        });
        desk.turn();
    };
    hover(100., 180.);
    hover(112., 30.);
    clipboard::put(&[from.clone()], false).unwrap();
    desk.press(&[], Key::Return);
    desk.until("copied by hovering", |ui| {
        ui.get_action_notice().contains("copied")
    });
    assert_ne!(clipboard::get().unwrap().unwrap().0, [from.clone()]);

    // The grid shares the same keys and edits names under the picture.
    desk.ui.invoke_change_view(0, 1);
    desk.idle();
    desk.press(&[], "y");
    desk.press(&[], Key::F2);
    desk.until("rename field in the grid", |ui| ui.get_renaming());
    desk.press(&[], "x");
    desk.press(&[], Key::Return);
    desk.idle();
    assert!(from.join("x.txt").exists());
    desk.ui.invoke_change_view(0, 0);
    desk.idle();

    // Typing in the address bar must not reach the files.
    desk.press(&[Key::Control], "l");
    let before = desk.names();
    desk.press(&[Key::Control], "a");
    desk.press(&[], Key::Delete);
    desk.press(&[], Key::Backspace);
    desk.press(&[], Key::F2);
    desk.press(&[Key::Control, Key::Shift], "n");
    desk.idle();
    assert_eq!(desk.names(), before);
    assert!(!desk.ui.get_confirm_recycle() && !desk.ui.get_renaming());

    // Search results offer the same menu and keys.
    let search = search_results(&from, &["x.txt", "delta.txt"]);
    browser.wire_search_menu(&desk.ui, search.clone());
    desk.ui.invoke_focus_search();
    crate::show_page(&desk.ui, &search.lock().unwrap(), Some(0));
    desk.turn();
    desk.turn();
    let found = |ui: &WorkspaceWindow| -> Vec<String> {
        ui.get_search_results()
            .iter()
            .map(|row| row.name.into())
            .collect()
    };
    let mut y = 60.;
    while labels(&desk.ui).get(4).map(String::as_str) != Some("Open")
        || desk.ui.get_detail().name != "delta.txt"
    {
        y += 6.;
        assert!(y < 400., "No result could be right-clicked");
        desk.ui.set_explorer_commands(Default::default());
        desk.press(&[], Key::Escape);
        desk.ui.invoke_focus_search();
        desk.click(&[], y, PointerEventButton::Right);
    }
    assert_eq!(
        labels(&desk.ui)[..5],
        ["Cut", "Copy", "Rename", "Delete", "Open"]
    );
    // Copy sits just before the row the menu starts on.
    let choose = |back: usize| {
        for _ in 0..back {
            desk.press(&[], Key::UpArrow);
        }
        desk.press(&[], Key::Return);
        desk.turn();
    };
    choose(3);
    desk.until("result copied", |ui| {
        ui.get_action_notice().contains("copied")
    });
    assert_eq!(
        clipboard::get().unwrap().unwrap(),
        (vec![from.join("delta.txt")], None)
    );
    desk.click(&[], y, PointerEventButton::Right);
    choose(2);
    assert!(!desk.ui.get_result_rename_path().is_empty());
    for letter in ["n", "e", "w"] {
        desk.press(&[], letter);
    }
    desk.press(&[], Key::Return);
    desk.idle();
    assert_eq!(fs::read(from.join("new.txt")).unwrap(), b"delta.txt");
    assert_eq!(found(&desk.ui), ["x.txt", "new.txt"]);
    assert_eq!(desk.ui.get_detail().name, "new.txt");
    desk.press(&[], Key::F2);
    desk.turn();
    desk.press(&[], "q");
    desk.press(&[], Key::Escape);
    desk.idle();
    assert!(from.join("new.txt").exists());
    desk.press(&[Key::Control], "z");
    desk.idle();
    assert!(from.join("delta.txt").exists());

    // Delete names the file and Escape keeps it.
    desk.press(&[], Key::Delete);
    assert_eq!(
        desk.ui.get_result_delete(),
        "Move \"new.txt\" to the Recycle Bin?"
    );
    desk.turn();
    desk.press(&[], Key::Escape);
    assert!(desk.ui.get_result_delete().is_empty());
    assert!(!desk.ui.get_browsing());

    // Keys typed in the search box never reach the files.
    desk.ui.invoke_focus_search();
    desk.press(&[], Key::Delete);
    desk.press(&[], Key::F2);
    assert!(desk.ui.get_result_delete().is_empty());
    assert!(desk.ui.get_result_rename_path().is_empty());

    // Results that left the disk leave the list and keep the selection in range.
    super::search_menu::settle(&desk.ui, &search, &[(from.join("new.txt"), None)]);
    desk.turn();
    assert_eq!(found(&desk.ui), ["x.txt"]);
    assert_eq!(desk.ui.get_detail().name, "x.txt");
}

fn search_results(folder: &Path, names: &[&str]) -> Arc<Mutex<crate::SearchState>> {
    let mut state = crate::SearchState::default();
    for (id, name) in names.iter().enumerate() {
        let path = folder.join(name);
        state.page.push(crate::SearchResultItem {
            id: id as i32,
            name: (*name).into(),
            path: path.to_string_lossy().into_owned().into(),
            ..Default::default()
        });
        state.paths.push(path);
    }
    state.total = Some(names.len());
    Arc::new(Mutex::new(state))
}
