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

/// Windows gives every process of a session the same private clipboard, so the tests that use it take turns.
fn clipboard_turn() -> fs::File {
    let turn = fs::File::create(std::env::current_exe().unwrap().with_extension("clipboard")).unwrap();
    turn.lock().unwrap();
    turn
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
                "Timed out: {what}. Notice: {}. Rows: {:?}. Jobs: {:?}. Renaming: {} {}",
                self.ui.get_action_notice(),
                self.names(),
                self.ui.global::<crate::FileDesk>().get_transfers().iter().map(|job| format!("{} {}", job.title, job.detail)).collect::<Vec<_>>(),
                self.ui.get_renaming(),
                self.ui.get_rename_text()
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
    let _turn = clipboard_turn();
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
        (false, 4),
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
    // This folder has its own order.
    desk.ui.invoke_change_view(1, 0);
    desk.until("sorted by name too", |ui| !ui.get_first().loading && ui.get_first().view.sort == 0);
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
        "Move “New” to the Recycle Bin?"
    );
    desk.turn();
    desk.press(&[], Key::Escape);
    assert!(!desk.ui.get_confirm_recycle());
    assert!(desk.ui.get_browsing());
    assert!(from.join("New").is_dir());

    // A refresh can replace the selection without a click on a different row.
    desk.ui.invoke_file_command(crate::FileCommand::Delete);
    desk.until("delete identity check", |ui| ui.get_recycle_ready());
    {
        let mut state = browser.state.lock().unwrap();
        let pane = state.active_mut().unwrap().active_mut();
        let index = pane.entries.iter().position(|e| e.path == from.join("delta.txt")).unwrap();
        pane.pick(index, false, false);
    }
    desk.ui.invoke_confirm_delete();
    desk.ui.invoke_confirm_delete();
    assert!(desk.ui.get_action_notice().contains("Selection changed"));
    assert!(from.join("New").is_dir() && from.join("delta.txt").is_file());
    assert!(!desk.ui.get_transfer_busy());
    desk.turn();

    // Right-clicking empty space offers folder actions, and a file offers its own.
    desk.click(&[], last + 100., PointerEventButton::Right);
    let labels = |ui: &WorkspaceWindow| -> Vec<String> {
        ui.get_explorer_commands()
            .iter()
            .map(|item| item.label.into())
            .collect()
    };
    assert_eq!(labels(&desk.ui)[..4], ["New folder", "New text file", "Paste", "Undo"]);
    assert_eq!(labels(&desk.ui).last().unwrap(), "Properties");
    desk.press(&[], Key::Return);
    desk.idle();
    desk.until("naming from the menu", |ui| ui.get_renaming());
    desk.press(&[], Key::Escape);
    assert!(from.join("New folder").is_dir());
    desk.press(&[Key::Control], "z");
    desk.idle();
    assert!(!from.join("New folder").exists());
    // A text file never replaces one that is there, and Undo takes it away again.
    fs::write(from.join("New text file.txt"), "mine").unwrap();
    desk.press(&[], Key::F5);
    desk.idle();
    browser.run_command(&desk.ui, crate::commands::Target::Action(crate::commands::Action::NewTextFile));
    desk.idle();
    desk.until("naming the text file", |ui| ui.get_renaming());
    for letter in ["N", "o", "t", "e"] {
        desk.press(&[], letter);
    }
    desk.press(&[], Key::Return);
    desk.idle();
    assert_eq!(fs::read(from.join("Note.txt")).unwrap(), b"");
    assert_eq!(fs::read(from.join("New text file.txt")).unwrap(), b"mine");
    // Properties of the selected file, and of the folder when nothing is selected.
    let asked = || std::mem::take(&mut *crate::shell_windows::ASKED.lock().unwrap());
    asked();
    desk.press(&[Key::Alt], Key::Return);
    desk.click(&[], last + 100., left);
    desk.press(&[Key::Alt], Key::Return);
    assert_eq!(asked(), [("properties", vec![from.join("Note.txt")]), ("properties", vec![from.clone()])]);
    desk.press(&[Key::Control], "z");
    desk.idle();
    desk.press(&[Key::Control], "z");
    desk.idle();
    assert!(!from.join("Note.txt").exists() && !from.join("New text file (2).txt").exists());
    fs::remove_file(from.join("New text file.txt")).unwrap();
    fingers_go_back_and_forward(&desk, &from, &to);
    // Windows asks for a folder: a new tab, or the one that shows it already.
    let tabs = || desk.ui.get_tabs().row_count();
    let before = tabs();
    let home = desk.ui.get_active_tab();
    browser.browse(&desk.ui, Some(to.clone()));
    desk.until("the folder from Windows", |ui| !ui.get_first().loading && Path::new(ui.get_first().location.as_str()) == to);
    browser.browse(&desk.ui, Some(from.clone()));
    desk.until("the tab from before", |ui| !ui.get_first().loading && Path::new(ui.get_first().location.as_str()) == from);
    assert_eq!((tabs(), desk.ui.get_active_tab()), (before + 1, home));
    let extra = desk.ui.get_tabs().iter().find(|tab| tab.id != home && tab.name == to.file_name().unwrap().to_string_lossy().as_ref()).unwrap().id;
    desk.ui.invoke_close_tab(extra);
    a_click_on_the_address_types_it(&desk, &from);
    // Windows+E comes without a folder and shows Home, ready for a new search.
    desk.ui.invoke_restore_search("old words".into(), 0);
    desk.ui.invoke_begin_browsing();
    browser.handoff(&desk.ui, crate::integration::Handoff::Browse(None));
    desk.turn();
    assert!(!desk.ui.get_browsing() && desk.ui.get_query_text().is_empty() && desk.ui.get_query_focused());
    assert_eq!(tabs(), before);
    // Somebody who chooses a file for another app is not sent away from it.
    desk.ui.invoke_begin_browsing();
    desk.ui.global::<crate::PickDesk>().set_active(true);
    browser.handoff(&desk.ui, crate::integration::Handoff::Browse(None));
    desk.idle();
    assert!(desk.ui.get_browsing());
    desk.ui.global::<crate::PickDesk>().set_active(false);
    if desk.ui.get_active_tab() != home {
        desk.ui.invoke_close_tab(desk.ui.get_active_tab());
        desk.ui.invoke_activate_tab(home);
    }
    desk.idle();
    desk.ui.invoke_focus_list();
    desk.press(&[], Key::F5);
    desk.idle();
    desk.click(&[], row(1.), PointerEventButton::Right);
    assert_eq!(
        labels(&desk.ui)[..6],
        ["Cut", "Copy", "Rename", "Delete", "Open", "Open with…"]
    );
    // Hovering moves the highlight, so Enter runs the row under the pointer: Copy, not Open.
    // One movement onto an item is enough.
    let top = {
        let (main, tools) = (desk.ui.get_explorer_main(), desk.ui.get_explorer_tools());
        let gaps = desk.ui.get_explorer_commands().row_data(main as usize - 1).unwrap().gaps;
        row(1.).min(760. - 8. - (62. + 33. * (main - tools) as f32 + 12. + 7. * gaps as f32)).max(8.)
    };
    let hover = |x: f32, down: f32| {
        desk.window.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(700. + x, top + down),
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
        "Move “new.txt” to the Recycle Bin?"
    );
    desk.turn();
    desk.press(&[], Key::Escape);
    assert!(desk.ui.get_result_delete().is_empty());
    assert!(!desk.ui.get_browsing());

    // A refreshed result must not inherit a previous confirmation.
    desk.ui.invoke_result_command(crate::FileCommand::Delete);
    desk.until("search target reviewed", |ui| ui.get_result_delete_ready());
    search.lock().unwrap().paths.swap(0, 1);
    desk.ui.invoke_delete_results();
    assert!(desk.ui.get_action_notice().contains("Selection changed"));
    assert!(from.join("x.txt").is_file());
    search.lock().unwrap().paths.swap(0, 1);
    desk.ui.set_result_delete("".into());
    desk.turn();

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
    late_answers_fit_the_list(&desk, &from, &search);

    typed_letters_stay_in_their_folder(&desk, &browser, root.path());
    everyday_basics(&desk, &browser, root.path());
    archives_feel_like_folders(&desk, &browser, root.path());
    hidden_items_come_and_go(&desk, &browser, root.path());
    icons_look_like_explorer(&desk, root.path());
    phones_feel_like_folders(&desk, &browser, root.path());
    results_in_archives_work_like_files(&desk, &browser, root.path(), &search);

    // Measure the UI callback separately from the background file checks.
    let bulk = root.path().join("delete review");
    fs::create_dir(&bulk).unwrap();
    for i in 0..1000 {
        fs::write(bulk.join(format!("{i}.txt")), "fixture").unwrap();
    }
    assert!(browser.open_tab(&desk.ui, bulk.clone(), true));
    desk.ui.invoke_begin_browsing();
    desk.open(&bulk);
    desk.ui.invoke_file_command(crate::FileCommand::SelectAll);
    desk.turn();
    assert_eq!(browser.selected_files().len(), 1000);
    let start = Instant::now();
    desk.ui.invoke_file_command(crate::FileCommand::Delete);
    let dispatched = start.elapsed();
    desk.until("1,000 delete checks", |ui| ui.get_recycle_ready());
    eprintln!("Delete review, 1000 items: UI callback {dispatched:?}, ready by {:?}", start.elapsed());
    desk.press(&[], Key::Escape);
    assert!(!desk.ui.get_confirm_recycle());
    desk.ui.invoke_confirm_delete();
    assert_eq!(fs::read_dir(bulk).unwrap().count(), 1000);
    four_panes_and_photos(&desk, &browser, root.path());
    recycle_shot_confirms_one_reviewed_job(&desk, root.path());
}

fn recycle_shot_confirms_one_reviewed_job(desk: &Desk, root: &Path) {
    let folder = root.join("recycle-shot");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("sample.txt");
    fs::write(&path, "sample").unwrap();
    let settings = root.join("shot-settings.toml");
    fs::write(&settings, "recycle_shot = true\nask_before_deleting = true\n").unwrap();
    crate::options::start(&desk.ui, Some(settings), "dark");
    desk.ui.invoke_select_arrangement(0);
    desk.ui.invoke_activate_pane(0);
    desk.open(&folder);
    desk.ui.invoke_pick_row(0, false, false);
    let shot = desk.ui.global::<crate::RecycleShotDesk>();
    let files = desk.ui.global::<crate::FileDesk>();
    let ready = |ui: &WorkspaceWindow| ui.global::<crate::RecycleShotDesk>().get_ready();
    shot.invoke_start();
    desk.until("Recycle Shot reviewed the fixture", ready);
    // Drawing this window takes a debug build longer than a frame of the flight, so nothing is drawn meanwhile.
    let land = || {
        let start = Instant::now();
        while shot.get_flying() {
            assert!(start.elapsed() < Duration::from_secs(8), "The ball never came down");
            std::thread::sleep(Duration::from_millis(15));
            shot.invoke_tick();
        }
        desk.turn();
    };
    shot.set_aim(0.);
    shot.invoke_action(1);
    assert!(shot.get_flying());
    land();
    shot.invoke_tick();
    assert!(shot.get_open() && shot.get_message().starts_with("Missed"));
    assert!(files.get_question().is_empty() && path.is_file());
    // A ball in the air counts for nothing after Cancel.
    shot.set_aim(shot.get_target() as f32);
    shot.invoke_action(1);
    shot.invoke_tick();
    shot.invoke_action(0);
    shot.invoke_tick();
    assert!(!shot.get_open() && !shot.get_flying() && path.is_file() && files.get_question().is_empty());

    // Another window came to the front during a good throw, and went away again.
    let front = &super::recycle_shot::IN_FRONT;
    shot.invoke_start();
    desk.until("Recycle Shot reviewed the fixture after a cancel", ready);
    shot.set_aim(shot.get_target() as f32);
    shot.invoke_action(1);
    front.set(false);
    shot.invoke_tick();
    front.set(true);
    shot.invoke_tick();
    assert!(!shot.get_open() && !shot.get_flying() && path.is_file() && files.get_question().is_empty());
    assert!(desk.ui.get_action_notice().contains("lost focus"));

    // A slow hand throws nothing and a quick one does. Reduced motion never throws.
    shot.invoke_start();
    desk.until("Recycle Shot reviewed the fixture for a swipe", ready);
    shot.invoke_swipe(0, 110., 180.);
    shot.invoke_swipe(2, 110., 179.);
    assert!(!shot.get_flying() && (shot.get_aim() - 23.5).abs() < 0.1, "A click aims at its place");
    // The hand holds the page as a ball and sees where it would go.
    shot.invoke_swipe(0, 110., 180.);
    shot.invoke_swipe(1, 96., 235.);
    assert!(shot.get_held() && shot.get_crumpled() && shot.get_guide().row_count() > 4);
    shot.invoke_swipe(1, 110., 150.);
    std::thread::sleep(Duration::from_millis(130));
    shot.invoke_swipe(2, 110., 150.);
    assert!(!shot.get_flying() && !shot.get_held() && shot.get_message().starts_with("Pull the page further"));
    shot.invoke_swipe(2, 110., 20.);
    assert!(!shot.get_flying(), "A release without a press");
    let theme = desk.ui.global::<crate::Theme>();
    let calm = theme.get_windows_reduce_motion();
    theme.set_windows_reduce_motion(true);
    desk.turn();
    shot.invoke_action(1);
    assert!(!shot.get_flying());
    theme.set_windows_reduce_motion(calm);
    desk.turn();
    shot.invoke_swipe(0, 110., 180.);
    std::thread::sleep(Duration::from_millis(30));
    shot.invoke_swipe(2, 20., 120.);
    assert!(shot.get_flying());
    land();
    assert!(shot.get_message().starts_with("Missed") && path.is_file());
    // Let go after a pull downward, without any speed.
    shot.invoke_swipe(0, 110., 180.);
    shot.invoke_swipe(1, 130., 230.);
    std::thread::sleep(Duration::from_millis(130));
    shot.invoke_swipe(2, 130., 230.);
    assert!(shot.get_flying(), "A pull throws like a slingshot");
    land();
    assert!(shot.get_message().starts_with("Missed") && path.is_file());
    shot.invoke_action(0);

    shot.invoke_start();
    desk.until("Recycle Shot reviewed the fixture again", ready);
    shot.set_aim(shot.get_target() as f32);
    shot.invoke_action(1);
    land();
    shot.invoke_tick();
    shot.invoke_tick();
    assert!(!shot.get_open() && path.is_file());
    assert_eq!(files.get_question_button(), "Move to Recycle Bin");
    files.invoke_answer(true);
    files.invoke_answer(true);
    desk.until("the shot recycled the reviewed file", |ui| !path.exists() && !ui.get_transfer_busy());
    desk.ui.invoke_focus_list();
    desk.press(&[Key::Control], "z");
    desk.until("the shot was undone", |ui| path.is_file() && !ui.get_transfer_busy());
    assert_eq!(fs::read(path).unwrap(), b"sample");
}

fn four_panes_and_photos(desk: &Desk, browser: &Browser, root: &Path) {
    let folder = root.join("photo view");
    let nested = folder.join("second album");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("cover.png"), b"fixture").unwrap();
    fs::write(nested.join("notes.txt"), b"fixture").unwrap();
    assert!(browser.open_tab(&desk.ui, folder.clone(), true));
    desk.open(&folder);
    desk.ui.invoke_select_arrangement(4);
    desk.until("four independent pane listings", |ui| {
        ui.get_pane_count() == 4 && [ui.get_first(), ui.get_second(), ui.get_third(), ui.get_fourth()]
            .iter().all(|pane| !pane.loading && pane.rows.row_count() == 1)
    });
    desk.press(&[Key::Alt], "4");
    assert_eq!(desk.ui.get_active_pane(), 3);
    desk.ui.invoke_enter_address(nested.to_string_lossy().as_ref().into());
    desk.until("fourth pane opened another folder", |ui| ui.get_fourth().rows.row_count() == 2);
    desk.ui.invoke_change_view(0, 5);
    desk.until("fourth pane shows its photo month", |ui| {
        let pane = ui.get_fourth();
        !pane.loading && pane.view.mode == 5 && pane.photo_months.row_count() == 1
            && pane.rows.iter().map(|row| row.name.to_string()).eq(["cover.png".to_owned()])
    });
    desk.ui.invoke_select_arrangement(2);
    assert_eq!(desk.ui.get_pane_count(), 2);
    desk.ui.invoke_select_arrangement(4);
    desk.until("the fourth pane retained its album", |ui| ui.get_fourth().view.mode == 5);
    assert_eq!(desk.ui.get_fourth().location.as_str(), nested.to_string_lossy().as_ref());
}

/// Answers that were on their way during a delete show neither the deleted file nor lose a chosen one.
fn late_answers_fit_the_list(desk: &Desk, from: &Path, search: &Mutex<crate::SearchState>) {
    let rows = |ui: &WorkspaceWindow| ui.get_search_results().iter().map(|row| (row.id, row.name.to_string())).collect::<Vec<_>>();
    let answer = |names: &[&str]| {
        let paths: Vec<_> = names.iter().map(|name| from.join(name).to_string_lossy().into_owned()).collect();
        crate::settled::tests::found(&paths.iter().map(String::as_str).collect::<Vec<_>>())
    };
    let gone = |name: &str| (from.join(name), None);
    let mut state = search.lock().unwrap();
    state.marks.insert(&from.join("x.txt"));
    state.settled = vec![vec![gone("new.txt")]];
    // A newer file pushed the marked one past the one row that is shown.
    crate::receive_page(&desk.ui, &mut state, Ok(answer(&["newer.txt", "new.txt", "x.txt", "y.txt"])), Some(1));
    assert_eq!(rows(&desk.ui), [(0, "newer.txt".into()), (1, "x.txt".into())]);
    assert_eq!(state.chosen(None), [from.join("x.txt")]);
    assert_eq!((state.total, state.removed), (Some(19), 1));
    // Another row goes while the next page is on its way.
    drop(state);
    desk.turn();
    assert_eq!(desk.ui.get_detail().name, "x.txt");
    super::search_menu::settle(&desk.ui, search, &[gone("newer.txt")]);
    let mut state = search.lock().unwrap();
    crate::update_page(&desk.ui, &mut state, answer(&["y.txt", "z.txt"]), 3, None);
    assert_eq!(rows(&desk.ui), [(0, "x.txt".into()), (1, "y.txt".into()), (2, "z.txt".into())]);
    drop(state);
    super::search_menu::settle(&desk.ui, search, &[gone("y.txt"), gone("z.txt")]);
    let mut state = search.lock().unwrap();
    state.marks = Default::default();
    state.settled.clear();
    drop(state);
    desk.turn();
    assert_eq!(rows(&desk.ui), [(0, "x.txt".into())]);
}

/// Letters typed in one folder, tab or pane never count in another, even when they follow quickly.
fn typed_letters_stay_in_their_folder(desk: &Desk, browser: &Browser, root: &Path) {
    let [first, second] = ["typed first", "typed second"].map(|name| root.join(name));
    for folder in [&first, &second] {
        fs::create_dir(folder).unwrap();
        for name in ["apple.txt", "banana.txt", "bee.txt"] {
            fs::write(folder.join(name), name).unwrap();
        }
    }
    let ui = &desk.ui;
    let shows = |folder: &Path| {
        let folder = folder.to_owned();
        move |ui: &WorkspaceWindow| !ui.get_first().loading && ui.get_first().rows.row_count() == 3 && Path::new(ui.get_first().location.as_str()) == folder
    };
    let row = |name: &str| desk.names().iter().position(|row| row == name).unwrap() as i32;
    let typed = |text: &str| ui.invoke_find_typed(text.into());
    let rest = || browser.typed.borrow_mut().0.clear();
    assert!(browser.open_tab(ui, first.clone(), true));
    ui.invoke_begin_browsing();
    desk.until("the first folder", shows(&first));
    let home = ui.get_active_tab();
    // Each folder keeps its own order.
    for folder in [&second, &first] {
        ui.invoke_enter_address(folder.to_string_lossy().as_ref().into());
        desk.until("the next folder", shows(folder));
        ui.invoke_change_view(1, 0);
        desk.until("sorted by name", shows(folder));
    }

    // Another folder in the same tab, and the way back.
    rest();
    assert_eq!(typed("a"), row("apple.txt"));
    ui.invoke_enter_address(second.to_string_lossy().as_ref().into());
    desk.until("the second folder", shows(&second));
    assert_eq!(typed("b"), row("banana.txt"));
    ui.invoke_go_back();
    desk.until("the first folder again", shows(&first));
    assert_eq!(typed("a"), row("apple.txt"));

    // Reading the same folder again keeps the word that is being typed.
    rest();
    assert_eq!(typed("b"), row("banana.txt"));
    ui.invoke_refresh();
    desk.until("the folder read again", shows(&first));
    assert_eq!(typed("e"), row("bee.txt"));

    // Another tab with the same folder, and back without typing there.
    rest();
    assert!(browser.open_tab(ui, second.clone(), true));
    let other = ui.get_active_tab();
    assert_ne!(home, other);
    ui.invoke_activate_tab(home);
    desk.until("the first tab", shows(&first));
    assert_eq!(typed("a"), row("apple.txt"));
    ui.invoke_activate_tab(other);
    desk.until("the other tab", shows(&second));
    ui.invoke_activate_tab(home);
    desk.until("the first tab again", shows(&first));
    assert_eq!(typed("b"), row("banana.txt"));

    // The other half of a split window.
    rest();
    ui.invoke_toggle_split();
    desk.until("both halves", |ui| ui.get_split() && !ui.get_first().loading && !ui.get_second().loading);
    let at = ui.get_active_pane();
    assert_eq!(typed("a"), row("apple.txt"));
    ui.invoke_activate_pane(1 - at);
    assert!(typed("b") >= 0);
    ui.invoke_toggle_split();
    desk.until("one half", |ui| !ui.get_split() && !ui.get_first().loading);
    ui.invoke_close_tab(other);
    ui.invoke_close_tab(home);
    desk.turn();
    ui.set_browsing(false);
    ui.invoke_focus_list();
}

/// Drawing a box, Ctrl+Z after a delete, shortcuts, the creation date and what belongs to Windows.
fn everyday_basics(desk: &Desk, browser: &Browser, root: &Path) {
    use crate::commands::{Action, Target};
    let place = root.join("basics");
    fs::create_dir(&place).unwrap();
    let names: Vec<_> = (0..60).map(|index| format!("item {index:02}.txt")).collect();
    names.iter().for_each(|name| fs::write(place.join(name), "made up").unwrap());
    fs::write(place.join("setup.exe"), "made up").unwrap();
    assert!(browser.open_tab(&desk.ui, place.clone(), true));
    desk.ui.invoke_begin_browsing();
    desk.ui.invoke_change_view(0, 0);
    desk.ui.invoke_change_view(1, 0);
    desk.until("the list by name", |ui| !ui.get_first().loading && ui.get_first().view.sort == 0 && ui.get_first().rows.row_data(0).is_some_and(|row| row.name == "item 00.txt"));
    let left = PointerEventButton::Left;
    let at = |x: f32, y: f32| LogicalPosition::new(x, y);
    let move_to = |x: f32, y: f32| {
        desk.window.dispatch_event(WindowEvent::PointerMoved { position: at(x, y) });
        desk.turn();
    };
    let down = |x: f32, y: f32| {
        move_to(x, y);
        desk.window.dispatch_event(WindowEvent::PointerPressed { position: at(x, y), button: left });
        desk.turn();
    };
    let up = |x: f32, y: f32| {
        desk.window.dispatch_event(WindowEvent::PointerReleased { position: at(x, y), button: left });
        desk.turn();
    };
    let boxes = desk.ui.global::<crate::BoxDesk>();

    if let Some(path) = std::env::var_os("HABIT_SHOT") {
        desk.window.request_redraw();
        desk.window.draw_if_needed(|renderer| {
            let mut buffer = vec![slint::Rgb8Pixel::default(); 1200 * 760];
            renderer.render(&mut buffer, 1200);
            let bytes: Vec<u8> = buffer.iter().flat_map(|pixel| [pixel.r, pixel.g, pixel.b]).collect();
            image::save_buffer(&path, &bytes, 1200, 760, image::ColorType::Rgb8).unwrap();
        });
    }
    // From beside the third name down to the fifth.
    let mut first = 330.;
    while desk.chosen() != ["item 00.txt"] {
        first -= 6.;
        assert!(first > 150., "The first row was not found");
        desk.click(&[], first, left);
    }
    let row = |index: f32| first - 12. + index * 36.;
    down(700., row(2.));
    move_to(710., row(2.) + 8.);
    assert_eq!(boxes.get_slot(), 0);
    move_to(760., row(4.));
    assert_eq!(desk.chosen(), names[2..5]);
    assert!(desk.ui.get_first().status.contains('3'), "{}", desk.ui.get_first().status);
    move_to(760., row(3.));
    assert_eq!(desk.chosen(), names[2..4]);
    up(760., row(3.));
    assert_eq!((boxes.get_slot(), desk.chosen()), (-1, names[2..4].to_vec()));

    // Ctrl keeps the others. Escape brings back what was selected before.
    desk.window.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    down(700., row(6.));
    move_to(720., row(7.));
    up(720., row(7.));
    desk.window.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    let four = [2, 3, 6, 7].map(|index| names[index].clone());
    assert_eq!(desk.chosen(), four);
    down(700., row(9.));
    move_to(720., row(11.));
    assert_eq!(desk.chosen(), names[9..12]);
    desk.press(&[], Key::Escape);
    assert_eq!((boxes.get_slot(), desk.chosen()), (-1, four.to_vec()));
    up(720., row(11.));
    assert_eq!(desk.chosen(), four);

    // Below the window the list goes on, also after the first row has left it.
    down(700., row(1.));
    move_to(720., row(2.));
    move_to(720., 800.);
    desk.until("the end of the list", |ui| ui.get_first().rows.iter().filter(|row| row.marked).count() == 60);
    move_to(720., row(5.));
    up(720., row(5.));
    assert_eq!(boxes.get_slot(), -1);
    let some = desk.chosen();
    assert!(some.len() > 20 && some[0] == names[1], "{some:?}");

    browser.run_command(&desk.ui, Target::Action(Action::InvertSelection));
    assert_eq!(desk.chosen().len(), 61 - some.len());
    desk.press(&[Key::Control], "a");
    browser.run_command(&desk.ui, Target::Action(Action::InvertSelection));
    assert!(desk.chosen().is_empty());

    // Over tiles as well.
    desk.ui.invoke_change_view(0, 1);
    desk.until("the tiles", |ui| ui.get_first().view.mode == 1);
    desk.press(&[], Key::Home);
    let empty = [(0..60).map(|step| 1180. - step as f32 * 4.).find(|&x| {
        down(x, 300.);
        move_to(x - 9., 309.);
        let drawing = boxes.get_slot() == 0;
        if !drawing {
            up(x - 9., 309.);
        }
        drawing
    })];
    if let [Some(_)] = empty {
        move_to(420., 420.);
        assert!(desk.chosen().len() > 1, "{:?}", desk.chosen());
        up(420., 420.);
    } else {
        panic!("No empty space between the tiles");
    }
    desk.ui.invoke_change_view(0, 0);
    desk.until("the list again", |ui| ui.get_first().view.mode == 0);

    // Deleted files come back with Ctrl+Z, are selected, and go again with Ctrl+Y.
    let select = |name: &str| {
        let index = desk.names().iter().position(|row| row == name).unwrap();
        desk.ui.invoke_pick_row(index as i32, false, false);
        desk.ui.invoke_focus_list();
        desk.turn();
    };
    select("item 10.txt");
    desk.press(&[Key::Shift], Key::DownArrow);
    desk.ui.invoke_file_command(crate::FileCommand::Delete);
    desk.until("both items checked", |ui| ui.get_recycle_ready());
    desk.ui.invoke_confirm_delete();
    desk.ui.invoke_confirm_delete();
    desk.until("the deleted files", |ui| ui.get_first().rows.row_count() == 59 && !ui.get_transfer_busy());
    assert!(!place.join("item 10.txt").exists());
    desk.ui.invoke_focus_list();
    desk.press(&[Key::Control], "z");
    desk.until("the restored files", |ui| ui.get_first().rows.row_count() == 61 && !ui.get_transfer_busy());
    assert_eq!(fs::read(place.join("item 11.txt")).unwrap(), b"made up");
    assert_eq!(desk.chosen(), names[10..12]);
    assert!(desk.ui.get_action_notice().contains("2 restored from the Recycle Bin"), "{}", desk.ui.get_action_notice());
    desk.press(&[Key::Control], "y");
    desk.until("the files gone again", |ui| ui.get_first().rows.row_count() == 59 && !ui.get_transfer_busy());
    desk.press(&[Key::Control], "z");
    desk.until("the files back again", |ui| ui.get_first().rows.row_count() == 61 && !ui.get_transfer_busy());

    select("item 03.txt");
    browser.run_command(&desk.ui, Target::Action(Action::CreateShortcut));
    desk.until("the shortcut", |ui| ui.get_first().rows.row_count() == 62 && !ui.get_transfer_busy());
    assert_eq!(desk.chosen(), ["item 03.txt - Shortcut"]);
    desk.press(&[Key::Control], "z");
    desk.until("no shortcut", |ui| ui.get_first().rows.row_count() == 61 && !ui.get_transfer_busy());

    // Newest first, with a heading for the day.
    desk.ui.invoke_change_view(8, 1);
    desk.ui.invoke_change_view(1, 6);
    desk.until("the creation dates", |ui| {
        let pane = ui.get_first();
        !pane.loading && pane.view.sort == 6 && pane.view.created && pane.descending && pane.rows.iter().all(|row| !row.created.is_empty())
    });
    assert_eq!(desk.ui.get_first().rows.row_data(0).unwrap().date_group, "Today");
    desk.ui.invoke_change_view(8, 0);
    desk.ui.invoke_change_view(1, 0);
    desk.until("the names again", |ui| !ui.get_first().loading && ui.get_first().view.sort == 0);

    // What belongs to Windows is only offered where it makes sense.
    let menu = |name: &str| {
        let index = desk.names().iter().position(|row| row == name).unwrap();
        desk.ui.invoke_prepare_context(index as i32);
        desk.ui.get_explorer_commands().iter().map(|command| command.label.to_string()).collect::<Vec<_>>()
    };
    let run = |name: &str, label: &str| {
        let index = menu(name).iter().position(|item| item == label).unwrap_or_else(|| panic!("{label} is missing"));
        desk.ui.invoke_run_context(index as i32);
        desk.turn();
    };
    let asked = || crate::shell_windows::ASKED.lock().unwrap().last().cloned().unwrap();
    assert!(!menu("item 01.txt").contains(&"Run as administrator".to_owned()));
    run("setup.exe", "Run as administrator");
    assert_eq!(asked(), ("run as administrator", vec![place.join("setup.exe")]));
    run("item 01.txt", "More options…");
    assert_eq!(asked(), ("windows menu", vec![place.join("item 01.txt")]));

    // Ejecting leaves the drive first. The one here is made up.
    let drive = Path::new(r"Q:\");
    super::devices::pretend(drive);
    assert!(super::devices::ejectable(drive) && !super::devices::ejectable(&place));
    browser.eject(&desk.ui, Some(drive));
    desk.until("the ejected drive", |ui| ui.get_action_notice() == "Sample stick (Q:) can be unplugged now");
    assert_eq!(asked().0, "eject");
    browser.eject(&desk.ui, Some(Path::new(r"C:\")));
    assert_eq!(desk.ui.get_action_notice(), "Open or select a USB drive first");
}

fn results_in_archives_work_like_files(desk: &Desk, browser: &Browser, root: &Path, search: &Arc<Mutex<crate::SearchState>>) {
    let place = root.join("found");
    fs::create_dir(&place).unwrap();
    let (archive, locked) = (place.join("notes.zip"), place.join("quiet.zip"));
    zip(&archive, &[("docs/letter.txt", b"Dear reader"), ("docs/plan.txt", b"first"), ("other.txt", b"other")], None);
    zip(&locked, &[("secret.txt", b"quiet")], Some("sun"));
    let (letter, plan, secret) = (archive.join("docs").join("letter.txt"), archive.join("docs").join("plan.txt"), locked.join("secret.txt"));
    let archives = super::found::Archives::from([(letter.clone(), archive.clone()), (plan.clone(), archive.clone()), (secret.clone(), locked.clone())]);
    let way = super::found::Way::Beside;
    let files = desk.ui.global::<crate::FileDesk>();
    desk.ui.invoke_show_home();
    desk.ui.set_browsing(false);

    // The menu offers what an archive allows. With other files in the choice, only what suits both.
    let actions = |chosen: &[std::path::PathBuf]| browser.found_rows(&desk.ui, chosen, &archives).iter().map(|row| row.1).collect::<Vec<_>>();
    assert_eq!(actions(&[letter.clone()]), ["Open", "Preview", "Show in the archive", "Extract", "Extract to…", "Copy", "Add to Shelf", "Copy path", "Copy filename"]);
    assert_eq!(actions(&[letter.clone(), place.join("plain.txt")]), ["Copy path", "Copy filename"]);

    // Enter opens the file, and an edit can go back into the archive while the results stay.
    let before = super::handed::OPENED.lock().unwrap().len();
    browser.open_found(&desk.ui, archive.clone(), letter.clone());
    desk.until("the opened result", |_| super::handed::OPENED.lock().unwrap().len() > before);
    let copy = super::handed::OPENED.lock().unwrap().last().cloned().unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"Dear reader");
    fs::write(&copy, "Dear reader, more").unwrap();
    desk.until("the offer to save it", |ui| ui.global::<crate::FileDesk>().get_question() == "letter.txt was changed. Save it back into notes.zip?");
    assert!(!desk.ui.get_browsing());
    files.invoke_answer(true);
    let saved = || zip::ZipArchive::new(fs::File::open(&archive).ok()?).ok()
        .and_then(|mut zipped| std::io::read_to_string(zipped.by_name("docs/letter.txt").ok()?).ok());
    desk.until("the saved file", |_| saved().as_deref() == Some("Dear reader, more"));
    desk.idle();

    // Copy and paste, and extract beside the archive.
    clipboard::put(&[], false).unwrap();
    browser.extract_found(&desk.ui, vec![letter.clone(), plan.clone()], &archives, super::found::Way::Copy);
    desk.until("the files to paste", |_| clipboard::get().ok().flatten().is_some_and(|(paths, _)| paths.len() == 2 && paths.iter().all(|path| path.is_file())));
    browser.extract_found(&desk.ui, vec![plan.clone()], &archives, way);
    desk.until("the extracted result", |_| place.join("plan.txt").exists());
    assert_eq!(fs::read(place.join("plan.txt")).unwrap(), b"first");
    assert!(!place.join("other.txt").exists());
    desk.idle();

    // A locked file leads to the archive, which asks.
    browser.open_found(&desk.ui, locked.clone(), secret.clone());
    desk.until("the locked archive", |ui| ui.get_browsing() && ui.get_first().location.ends_with("quiet.zip"));

    // What would change an archive is refused with a reason.
    let state = {
        let mut state = search.lock().unwrap();
        *state = Default::default();
        state.page.push(crate::SearchResultItem { name: "notes.zip › plan.txt".into(), ..Default::default() });
        state.paths.push(plan.clone());
        state.archives.insert(plan.clone(), archive.clone());
        state.folder(0)
    };
    assert_eq!(state, Some(place.clone()));
    assert!(browser.found_command(&desk.ui, crate::commands::Action::OpenContaining, &[], Some(&plan), &archives));
    desk.until("the file in its folder", |ui| ui.get_first().location.ends_with("notes.zip\\docs") && desk.chosen() == ["plan.txt"]);
    assert!(!browser.found_command(&desk.ui, crate::commands::Action::CopyPath, &[plan], None, &archives));
}

fn zip(path: &Path, files: &[(&str, &[u8])], password: Option<&str>) {
    use std::io::Write;
    let mut out = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for (name, data) in files {
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let options = match password {
            Some(password) => options.with_aes_encryption(zip::AesMode::Aes256, password),
            None => options,
        };
        out.start_file(*name, options).unwrap();
        out.write_all(data).unwrap();
    }
    out.finish().unwrap();
}

fn archives_feel_like_folders(desk: &Desk, browser: &Browser, root: &Path) {
    let (home, away) = (root.join("home"), root.join("away"));
    fs::create_dir(&home).unwrap();
    fs::create_dir(&away).unwrap();
    let inner = root.join("inner.zip");
    zip(&inner, &[("deep/note.txt", b"far down")], None);
    let archive = home.join("trip.zip");
    let long = b"sand and water ".repeat(4000);
    let files: [(&str, &[u8]); 4] = [("docs/letter.txt", b"Dear reader"), ("docs/plan.txt", b"first, second"), ("inner.zip", &fs::read(inner).unwrap()), ("beach.txt", &long)];
    zip(&archive, &files, None);
    let ready = |ui: &WorkspaceWindow| !ui.get_first().loading && !ui.get_transfer_busy();
    let shows = |what: &str, wanted: &[&str]| desk.until(what, |ui| ready(ui) && ui.get_first().rows.iter().map(|row| row.name.to_string()).eq(wanted.iter().map(|name| name.to_string())));
    let select = |name: &str| {
        let at = desk.names().iter().position(|row| row == name).unwrap();
        desk.ui.invoke_pick_row(at as i32, false, false);
        desk.ui.invoke_focus_list();
        desk.turn();
    };
    let enter = |name: &str| {
        select(name);
        desk.press(&[], Key::Return);
    };

    // It opens in the same pane, with its summary and its own columns.
    assert!(browser.open_tab(&desk.ui, home.clone(), true));
    shows("the folder", &["trip.zip"]);
    enter("trip.zip");
    shows("the archive", &["docs", "beach.txt", "inner.zip"]);
    let pane = desk.ui.get_first();
    assert!(pane.archive.shown && pane.archive.editable && pane.archive.lock == 0);
    assert!(pane.archive.summary.starts_with("4 files · ") && pane.archive.summary.ends_with("% saved · Not encrypted"), "{}", pane.archive.summary);
    let beach = pane.rows.row_data(1).unwrap();
    assert!(!beach.packed.is_empty() && beach.saved == "99%", "{} {}", beach.packed, beach.saved);
    assert_eq!(pane.location, archive.to_string_lossy().as_ref());
    desk.ui.invoke_change_view(1, 5);
    desk.until("the saved space first", |ui| ready(ui) && ui.get_first().view.sort == 5 && ui.get_first().rows.row_data(1).is_some_and(|row| row.name == "beach.txt"));
    desk.ui.invoke_change_view(1, 0);
    shows("the names again", &["docs", "beach.txt", "inner.zip"]);

    // Folders, Up, Back and typed places work as everywhere.
    enter("docs");
    shows("the folder inside", &["letter.txt", "plan.txt"]);
    let crumbs: Vec<_> = desk.ui.get_crumbs().iter().map(|crumb| crumb.name.to_string()).collect();
    assert!(crumbs.ends_with(&["home".into(), "trip.zip".into(), "docs".into()]), "{crumbs:?}");
    desk.ui.invoke_go_up();
    shows("up again", &["docs", "beach.txt", "inner.zip"]);
    assert_eq!(desk.chosen(), ["docs"]);
    desk.ui.invoke_go_up();
    shows("out of the archive", &["trip.zip"]);
    assert_eq!(desk.chosen(), ["trip.zip"]);
    desk.ui.invoke_enter_address(archive.join("docs").to_string_lossy().into_owned().into());
    shows("the typed place", &["letter.txt", "plan.txt"]);

    // Copy here, paste there.
    select("letter.txt");
    desk.press(&[Key::Control], "a");
    clipboard::put(&[], false).unwrap();
    desk.press(&[Key::Control], "c");
    desk.until("the copied files", |ui| ui.get_action_notice().contains("2 items copied"));
    desk.open(&away);
    desk.press(&[Key::Control], "v");
    desk.until("the pasted files", |ui| ready(ui) && ui.get_first().rows.row_count() == 2);
    assert_eq!(fs::read(away.join("letter.txt")).unwrap(), b"Dear reader");

    // Pasting into the ZIP asks about a taken name.
    clipboard::put(&[away.join("letter.txt")], false).unwrap();
    desk.ui.invoke_enter_address(archive.join("docs").to_string_lossy().into_owned().into());
    shows("the folder inside", &["letter.txt", "plan.txt"]);
    let files = desk.ui.global::<crate::FileDesk>();
    desk.press(&[Key::Control], "v");
    assert_eq!(files.get_question(), "letter.txt is already in this folder of the archive.");
    assert_eq!((files.get_question_button().as_str(), files.get_question_other().as_str()), ("Replace", "Keep both"));
    files.invoke_answer_other();
    shows("both files", &["letter (2).txt", "letter.txt", "plan.txt"]);

    // Rename and delete, with the usual keys.
    select("letter (2).txt");
    desk.press(&[], Key::F2);
    desk.until("the name field", |ui| ui.get_renaming());
    ["n", "e", "w"].iter().for_each(|key| desk.press(&[], *key));
    desk.press(&[], Key::Return);
    shows("the new name", &["letter.txt", "new.txt", "plan.txt"]);
    select("new.txt");
    desk.press(&[], Key::Delete);
    assert!(files.get_question().starts_with("Delete new.txt from trip.zip?"), "{}", files.get_question());
    files.invoke_answer(true);
    shows("the file gone", &["letter.txt", "plan.txt"]);

    // An app changed an opened file.
    enter("letter.txt");
    let opened = || super::handed::OPENED.lock().unwrap().last().cloned();
    desk.until("the opened file", |_| opened().is_some());
    fs::write(opened().unwrap(), "Dear reader, a longer letter").unwrap();
    desk.until("the offer to save it", |ui| ui.global::<crate::FileDesk>().get_question() == "letter.txt was changed. Save it back into trip.zip?");
    files.invoke_answer(true);
    desk.until("the saved file", |ui| ready(ui) && ui.get_first().rows.row_data(0).is_some_and(|row| row.size == "28 B"));
    let mut zipped = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
    assert_eq!(std::io::read_to_string(zipped.by_name("docs/letter.txt").unwrap()).unwrap(), "Dear reader, a longer letter");

    // Closing Velocity before the answer keeps the edited copy, and one that is saved goes away.
    let copy = opened().unwrap();
    super::handed::close();
    assert!(!copy.exists());
    enter("letter.txt");
    desk.until("the letter again", |_| opened().is_some_and(|path| path != copy));
    let copy = opened().unwrap();
    fs::write(&copy, "Only here").unwrap();
    desk.until("the second offer", |ui| ui.global::<crate::FileDesk>().get_question().starts_with("letter.txt was changed"));
    super::handed::close();
    files.invoke_answer(false);
    desk.turn();
    assert_eq!(fs::read(&copy).unwrap(), b"Only here");
    assert!(copy.with_file_name("velocity-edited").exists());
    fs::remove_dir_all(copy.parent().unwrap()).unwrap();

    // An archive in the archive can be read, but not changed.
    desk.ui.invoke_go_up();
    shows("the top", &["docs", "beach.txt", "inner.zip"]);
    enter("inner.zip");
    shows("the inner archive", &["deep"]);
    assert!(!desk.ui.get_first().archive.editable);
    enter("deep");
    shows("its folder", &["note.txt"]);
    select("note.txt");
    desk.press(&[], Key::Delete);
    assert!(files.get_question().is_empty() && desk.ui.get_action_notice().contains("only be read"));
    files.invoke_archive_action(0, 0);
    desk.until("the extracted note", |_| home.join("note.txt").exists());

    // A locked archive asks once.
    let locked = home.join("locked.zip");
    zip(&locked, &[("secret.txt", b"quiet")], Some("sun"));
    desk.idle();
    desk.ui.invoke_enter_address(locked.to_string_lossy().into_owned().into());
    shows("the locked archive", &["secret.txt"]);
    assert!(desk.ui.get_first().archive.summary.contains(" · Encrypted"));
    files.invoke_archive_action(0, 0);
    desk.turn();
    assert_eq!(desk.ui.get_first().archive.lock, 1);
    files.invoke_archive_unlock(0, "moon".into());
    desk.until("the wrong password", |ui| ui.get_first().archive.lock == 3);
    files.invoke_archive_unlock(0, "sun".into());
    desk.until("the unlocked file", |_| home.join("secret.txt").exists());
    assert_eq!(fs::read(home.join("secret.txt")).unwrap(), b"quiet");
    desk.idle();

    // A folder with the same files is pointed out, and one that lost a file is not.
    let copy = home.join("trip");
    let again = |what: &str, extracted: bool| {
        desk.open(&away);
        desk.ui.invoke_enter_address(archive.to_string_lossy().into_owned().into());
        desk.until(what, |ui| ready(ui) && ui.get_first().archive.ready && ui.get_first().archive.extracted == extracted);
    };
    again("nothing extracted yet", false);
    files.invoke_archive_action(0, 0);
    desk.until("the extracted folder", |_| copy.join("beach.txt").exists());
    desk.idle();
    again("the extracted folder found", true);
    assert!(desk.ui.get_first().archive.summary.starts_with("Already extracted? trip has the same names and sizes · 4 files"), "{}", desk.ui.get_first().archive.summary);
    fs::write(copy.join("docs").join("letter.txt"), "x").unwrap();
    again("a changed file", false);

    // Space shows a file without extracting it.
    desk.ui.set_preview_enabled(true);
    desk.ui.invoke_enter_address(archive.join("docs").to_string_lossy().into_owned().into());
    shows("the folder inside", &["letter.txt", "plan.txt"]);
    select("letter.txt");
    desk.ui.invoke_show_quick_look(true);
    desk.until("the preview", |ui| ui.get_preview_ready() && ui.get_preview_data().text.contains("Dear reader"));
    desk.ui.invoke_show_quick_look(false);
    desk.ui.set_preview_enabled(false);
}

fn hidden_items_come_and_go(desk: &Desk, browser: &Browser, root: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};
    let folder = root.join("With hidden items");
    std::fs::create_dir_all(folder.join("Secret folder")).unwrap();
    for (name, attributes) in [("plain.txt", 0), ("secret.txt", FILE_ATTRIBUTE_HIDDEN), ("Secret folder", FILE_ATTRIBUTE_HIDDEN), ("desktop.ini", FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)] {
        let path = folder.join(name);
        if !path.exists() {
            std::fs::write(&path, name).unwrap();
        }
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(Some(0)).collect();
        assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), if attributes == 0 { 0x80 } else { attributes }) }, 0);
    }
    let run = || desk.ui.global::<crate::BarDesk>().invoke_run("hidden_items".into());
    let names = || {
        let mut names = desk.names();
        names.sort();
        names
    };
    browser.commands.show_hidden(false).unwrap();
    desk.ui.invoke_enter_address(folder.to_string_lossy().as_ref().into());
    desk.until("only the plain file", |_| names() == ["plain.txt"]);
    assert!(desk.ui.get_status().contains(" hidden"), "{}", desk.ui.get_status());
    run();
    desk.until("the hidden items", |_| names().contains(&"secret.txt".into()));
    assert!(names().contains(&"Secret folder".into()));
    assert!(desk.ui.get_first().rows.iter().all(|row| row.dim == (row.name != "plain.txt")));
    assert!(desk.ui.global::<crate::BarDesk>().get_hidden_items());
    // A selected hidden item goes away with the others.
    let at = desk.ui.get_first().rows.iter().position(|row| row.name == "secret.txt").unwrap();
    desk.ui.invoke_select_row(at as i32);
    run();
    desk.until("the plain file again", |_| names() == ["plain.txt"]);
    // Opening a hidden folder by its address works all the same.
    std::fs::write(folder.join("Secret folder/inside.txt"), "x").unwrap();
    desk.ui.invoke_enter_address(folder.join("Secret folder").to_string_lossy().as_ref().into());
    desk.until("the hidden folder", |_| names() == ["inside.txt"]);
}

fn icons_look_like_explorer(desk: &Desk, root: &Path) {
    let folder = root.join("With a shortcut");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("notes.txt"), "notes").unwrap();
    let notepad = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/notepad.exe");
    crate::preview::shell_picture::make_shortcut(&folder.join("My editor.lnk"), &notepad, None);
    desk.ui.invoke_enter_address(folder.to_string_lossy().as_ref().into());
    let pictures = |ui: &WorkspaceWindow| -> Vec<(String, u32)> {
        let pane = ui.get_first();
        pane.rows.iter().zip(pane.thumbnails.iter()).map(|(row, picture)| (row.name.to_string(), picture.size().width)).collect()
    };
    let shown = |ui: &WorkspaceWindow| {
        let pictures = pictures(ui);
        pictures.len() == 2 && pictures.iter().all(|(name, width)| (name == "My editor") == (*width > 0))
    };
    desk.until("the icon of the app in the list", |ui| shown(ui));
    assert!(desk.ui.get_first().rows.iter().any(|row| row.name == "My editor" && row.kind == "Shortcut"));
    let small = pictures(&desk.ui).iter().map(|(_, width)| *width).max().unwrap();
    for (key, mode, tile) in [("!", 4, 272), ("@", 4, 176), ("#", 1, 176), ("%", 2, 176), ("1", 4, 272), ("^", 0, 272)] {
        desk.press(&[Key::Control, Key::Shift], key);
        desk.until("the view for the key", |ui| {
            let pane = ui.get_first();
            pane.view.mode == mode && pane.view.tile == tile && !pane.loading && shown(ui)
        });
        if mode == 4 {
            desk.until("a larger icon", |ui| pictures(ui).iter().any(|(_, width)| *width > small));
        }
    }
    let note = desk.ui.get_first().rows.iter().position(|row| row.name == "notes.txt").unwrap();
    desk.ui.invoke_select_row(note as i32);
    desk.until("the size of the selection", |ui| ui.get_first().status.ends_with("Selected notes.txt · 5 B"));

    desk.ui.invoke_enter_address("This PC".into());
    desk.until("the drives with their free space", |ui| {
        let pane = ui.get_first();
        let filled = pane.rows.iter().any(|row| row.used > 0. && row.used <= 1. && row.category == "drive" && row.parent.contains(" free of "));
        pane.computer && filled
    });
}

fn phones_feel_like_folders(desk: &Desk, browser: &Browser, root: &Path) {
    let (phone, away) = (root.join("a phone"), root.join("from the phone"));
    let camera = phone.join("Internal storage/DCIM/Camera");
    fs::create_dir_all(&camera).unwrap();
    fs::create_dir_all(&away).unwrap();
    for name in ["one.txt", "two.txt"] {
        fs::write(camera.join(name), format!("this is {name}")).unwrap();
    }
    let cable = crate::phones::pretend::connect("Test phone", &phone);
    let ready = |ui: &WorkspaceWindow| !ui.get_first().loading;
    let shows = |what: &str, names: &[&str]| desk.until(what, |ui| ready(ui) && {
        let mut shown = desk.names();
        shown.sort();
        shown == names
    });
    let enter = |name: &str| {
        let index = desk.names().iter().position(|row| row == name).unwrap();
        desk.ui.invoke_open_row(index as i32);
    };

    // It joins the sidebar under This PC, and a click opens it.
    let sidebar = || desk.ui.get_places().iter().map(|place| place.name.to_string()).collect::<Vec<_>>();
    browser.look_for_devices();
    desk.until("the phone in the sidebar", |_| sidebar().contains(&"Test phone".into()));
    let at = |name: &str| sidebar().iter().position(|place| place == name).unwrap();
    assert!(at("This PC") < at("Test phone") && at("Test phone") < at("Network"));
    desk.ui.invoke_open_place(at("Test phone") as i32);
    shows("its storage from the sidebar", &["Internal storage"]);

    // The phone stands beside the drives, and its folders open like any other.
    desk.ui.invoke_enter_address(r"This PC\Test phone".into());
    shows("its storage", &["Internal storage"]);
    desk.ui.invoke_go_up();
    desk.until("This PC", |ui| ready(ui) && ui.get_first().computer && desk.names().contains(&"Test phone".into()));
    assert_eq!(desk.chosen(), ["Test phone"]);
    enter("Test phone");
    shows("its storage again", &["Internal storage"]);
    enter("Internal storage");
    shows("the folders", &["DCIM"]);
    enter("DCIM");
    enter_when(desk, "Camera");
    shows("the photos", &["one.txt", "two.txt"]);
    let pane = desk.ui.get_first();
    assert_eq!(pane.location, r"This PC\Test phone\Internal storage\DCIM\Camera");
    assert!(pane.phone.shown && pane.phone.summary.starts_with("Test phone · 64.0 GB free of 256"), "{}", pane.phone.summary);
    let crumbs: Vec<_> = desk.ui.get_crumbs().iter().map(|crumb| crumb.name.to_string()).collect();
    assert_eq!(crumbs, ["This PC", "Test phone", "Internal storage", "DCIM", "Camera"]);

    // Copy here, paste there.
    desk.press(&[Key::Control], "a");
    clipboard::put(&[], false).unwrap();
    desk.press(&[Key::Control], "c");
    desk.until("the copied files", |ui| ui.get_action_notice().contains("2 items copied"));
    desk.press(&[], Key::Delete);
    assert!(desk.ui.get_action_notice().contains("never changes them") && !desk.ui.get_confirm_recycle());
    desk.open(&away);
    desk.press(&[Key::Control], "v");
    shows("the pasted files", &["one.txt", "two.txt"]);
    assert_eq!(fs::read(away.join("two.txt")).unwrap(), b"this is two.txt");

    // Subfolders and the filter work, and a pulled cable is said plainly.
    desk.ui.invoke_enter_address(r"This PC\Test phone\Internal storage".into());
    shows("the storage", &["DCIM"]);
    desk.ui.invoke_apply_filter("two".into(), true);
    shows("the found file", &["two.txt"]);
    desk.ui.invoke_clear_filter();
    shows("everything", &["DCIM"]);
    cable.pull_after(0);
    browser.look_for_devices();
    desk.until("the sidebar without it", |_| !sidebar().contains(&"Test phone".into()));
    desk.ui.invoke_refresh();
    desk.until("the reason", |ui| ready(ui) && ui.get_first().problem.starts_with("This phone is not connected"));
    assert!(desk.names().is_empty());
    // It comes back by itself.
    cable.pull_after(i64::MAX);
    desk.until("the phone again", |ui| ready(ui) && ui.get_first().problem.is_empty() && desk.names() == ["DCIM"]);
    assert_eq!(fs::read_dir(&camera).unwrap().count(), 2);
    cable.pull_after(0);
    crate::phones::close();
    desk.open(&away);
}

/// Like the address bar of File Explorer: one click beside the names, and the address can be typed.
fn a_click_on_the_address_types_it(desk: &Desk, folder: &Path) {
    let position = LogicalPosition::new(desk.ui.get_address_x(), desk.ui.get_address_y());
    let click = |position| {
        desk.window.dispatch_event(WindowEvent::PointerMoved { position });
        desk.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        desk.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        desk.turn();
    };
    desk.ui.invoke_focus_list();
    desk.turn();
    click(position);
    assert!(desk.ui.get_editing_address());
    // Escape keeps the folder.
    desk.press(&[], Key::Escape);
    assert!(!desk.ui.get_editing_address() && desk.ui.get_browsing());
    // So does going on with the files.
    click(position);
    assert!(desk.ui.get_editing_address());
    desk.ui.invoke_focus_list();
    desk.turn();
    assert!(!desk.ui.get_editing_address());
    // The whole address is selected, so typing replaces it.
    click(position);
    for letter in folder.parent().unwrap().to_str().unwrap().chars() {
        desk.press(&[], letter.to_string());
    }
    desk.press(&[], Key::Return);
    desk.until("the typed folder", |ui| !ui.get_first().loading && Path::new(ui.get_first().location.as_str()) == folder.parent().unwrap());
    assert!(!desk.ui.get_editing_address());
    desk.ui.invoke_go_back();
    desk.until("the folder from before", |ui| !ui.get_first().loading && Path::new(ui.get_first().location.as_str()) == folder);
}

fn fingers_go_back_and_forward(desk: &Desk, from: &Path, to: &Path) {
    let settings = desk.ui.global::<crate::SettingsDesk>();
    let at = |ui: &WorkspaceWindow, folder: &Path| !ui.get_first().loading && Path::new(ui.get_first().location.as_str()) == folder;
    let swipe = |steps: usize, delta_x: f32, delta_y: f32| {
        let position = LogicalPosition::new(700., 400.);
        for _ in 0..steps {
            desk.window.dispatch_event(WindowEvent::PointerScrolled { position, delta_x, delta_y });
            desk.turn();
        }
    };
    let rest = || {
        std::thread::sleep(Duration::from_millis(230));
        desk.turn();
    };
    settings.set_swipe(true);
    desk.open(to);
    desk.open(from);
    // Too short, up and down, and a wheel that tilts all do nothing.
    for (steps, x, y) in [(6, 13., 0.), (30, 2., 13.), (8, 60., 0.)] {
        swipe(steps, x, y);
        rest();
        assert!(at(&desk.ui, from), "{steps} steps of {x} and {y}");
    }
    // One long movement goes back once, also while it runs out.
    swipe(40, 13., 0.);
    desk.until("back", |ui| at(ui, to));
    rest();
    swipe(20, -13., 0.);
    desk.until("forward", |ui| at(ui, from));
    rest();
    settings.set_swipe(false);
    swipe(20, 13., 0.);
    rest();
    assert!(at(&desk.ui, from), "The gesture is off");
    desk.ui.invoke_focus_list();
}

fn enter_when(desk: &Desk, name: &str) {
    desk.until(name, |ui| !ui.get_first().loading && desk.names() == [name]);
    desk.ui.invoke_open_row(0);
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

/// Saves what the window shows when DRAWER_SHOTS names a folder, and returns it.
fn picture(desk: &Desk, name: &str) -> Vec<slint::Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    let mut pixels = vec![slint::Rgb8Pixel::default(); 1200 * 760];
    desk.window.request_redraw();
    desk.window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, 1200);
    });
    if let Some(folder) = std::env::var_os("DRAWER_SHOTS").map(std::path::PathBuf::from) {
        fs::create_dir_all(&folder).unwrap();
        let bytes: Vec<u8> = pixels.iter().flat_map(|pixel| [pixel.r, pixel.g, pixel.b]).collect();
        image::save_buffer(folder.join(format!("{name}.png")), &bytes, 1200, 760, image::ColorType::Rgb8).unwrap();
    }
    pixels
}

/// Gives the first window its own screen, so another one never draws over it. The clock can be stopped,
/// so that motion does not depend on how fast this computer draws.
struct Apart(Headless, std::cell::Cell<bool>, Rc<std::cell::Cell<Option<Duration>>>);

impl Platform for Apart {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        if self.1.replace(true) { Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer)) } else { self.0.create_window_adapter() }
    }
    fn duration_since_start(&self) -> Duration {
        self.2.get().unwrap_or_else(|| self.0.duration_since_start())
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        self.0.new_event_loop_proxy()
    }
}

/// Slint gives the event loop to one test of a process, so each of these gets a process of its own.
fn alone(test: &str) -> bool {
    in_own_process(&format!("workspace::explorer_habits::{test}"))
}

/// Runs the test with this full name again in a process of its own, away from the settings that other tests change.
/// True once it passed there, false in that process.
pub(super) fn in_own_process(name: &str) -> bool {
    const ALONE: &str = "VELOCITY_TEST_ALONE";
    if std::env::var_os(ALONE).is_some() {
        return false;
    }
    let run = std::process::Command::new(std::env::current_exe().unwrap()).args([name, "--exact", "--nocapture"]).env(ALONE, "1").output().unwrap();
    let told = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && told.contains("1 passed"), "{told}{}", String::from_utf8_lossy(&run.stderr));
    true
}

/// A window of its own that shows `folder`, with its settings kept in `settings`.
/// The clock stands still while it holds a time.
fn own_desk(folder: &Path, settings: &Path) -> (Desk, Browser, tokio::runtime::Runtime, Rc<std::cell::Cell<Option<Duration>>>) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let tasks = Arc::default();
    let headless = Headless { window: window.clone(), started: Instant::now(), tasks: Arc::clone(&tasks) };
    let clock = Rc::<std::cell::Cell<Option<Duration>>>::default();
    slint::platform::set_platform(Box::new(Apart(headless, Default::default(), clock.clone()))).unwrap();
    super::folder_tools::configure(Some(settings.to_path_buf()));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let ui = WorkspaceWindow::new().unwrap();
    let native = Arc::new(velocity_native::FolderProvider::new(vec![], &[]).unwrap());
    let browser = Browser::new(&ui, runtime.handle().clone(), native, None, Commands::new(None), (false, 4));
    browser.wire_commands(&ui);
    window.set_size(PhysicalSize::new(1200, 760));
    ui.show().unwrap();
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    ui.global::<crate::Theme>().set_accelerated(true);
    assert!(browser.open_tab(&ui, folder.to_path_buf(), true));
    ui.invoke_begin_browsing();
    (Desk { ui, window, tasks }, browser, runtime, clock)
}

#[test]
fn the_folder_key_goes_on_where_it_was_when_asked() {
    if alone("the_folder_key_goes_on_where_it_was_when_asked") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let settings = root.path().join("appearance.toml");
    let (first, last) = (root.path().join("First"), root.path().join("Last"));
    fs::create_dir(&first).unwrap();
    fs::create_dir(&last).unwrap();
    let (desk, browser, _runtime, _) = own_desk(&first, &root.path().join("views.toml"));
    crate::options::start(&desk.ui, Some(settings.clone()), "dark");
    crate::options::wire(&desk.ui);
    assert!(browser.open_tab(&desk.ui, last.clone(), true));
    let press = || {
        browser.handoff(&desk.ui, crate::integration::Handoff::Browse(None));
        desk.turn();
    };
    let shows = |what: &str, folder: &Path| desk.until(what, |ui| ui.get_browsing() && !ui.get_first().loading && Path::new(ui.get_first().location.as_str()) == folder);
    let tabs = || desk.ui.get_tabs().row_count();
    shows("the last folder", &last);
    let all = tabs();
    press();
    assert!(!desk.ui.get_browsing(), "Home, until somebody asks for the other way");

    let switch = desk.ui.global::<crate::SettingsDesk>();
    switch.invoke_turn("key-continues".into(), true);
    assert!(switch.get_key_continues());
    press();
    shows("the last folder from Home", &last);
    press();
    shows("the last folder once more", &last);
    assert_eq!(tabs(), all, "Nothing opens twice");

    // With every tab closed, the one closed last comes back, and without any there is only Home.
    while tabs() > 0 {
        desk.ui.invoke_close_tab(desk.ui.get_tabs().iter().find(|tab| tab.id != desk.ui.get_active_tab()).map_or(desk.ui.get_active_tab(), |tab| tab.id));
        desk.turn();
    }
    press();
    shows("the folder that was closed last", &last);
    assert_eq!(tabs(), 1);
    {
        let mut state = browser.state.lock().unwrap();
        state.close_all();
        state.closed.clear();
    }
    browser.present(&desk.ui, None);
    press();
    assert!(!desk.ui.get_browsing());

    // The choice is there after the next start.
    crate::settings_write::flush();
    crate::options::start(&desk.ui, Some(settings), "dark");
    assert!(crate::options::key_continues() && switch.get_key_continues());
}

#[test]
fn each_folder_keeps_its_own_view() {
    if alone("each_folder_keeps_its_own_view") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let settings = root.path().join("views.toml");
    let (pictures, downloads) = (root.path().join("Pictures"), root.path().join("Downloads"));
    let album = pictures.join("Album");
    fs::create_dir_all(&album).unwrap();
    fs::create_dir_all(&downloads).unwrap();
    let (desk, browser, _runtime, _) = own_desk(&pictures, &settings);
    let shows = |what: &str, mode: i32, sort: i32| {
        desk.until(what, |ui| {
            let pane = ui.get_first();
            !pane.loading && (pane.view.mode, pane.view.sort) == (mode, sort)
        });
    };
    desk.open(&pictures);
    shows("the usual view", 0, 1);
    desk.ui.invoke_change_view(0, 1);
    shows("medium icons", 1, 1);

    // Another folder has nothing to do with it, and neither has a folder inside.
    desk.open(&downloads);
    shows("the usual view elsewhere", 0, 1);
    desk.ui.invoke_change_view(1, 0);
    shows("names first", 0, 0);
    desk.open(&album);
    shows("the usual view inside", 0, 1);
    desk.open(&pictures);
    shows("medium icons again", 1, 1);
    desk.ui.invoke_change_view(6, 200);
    desk.open(&downloads);
    shows("names first again", 0, 0);
    assert!(browser.open_tab(&desk.ui, pictures.clone(), true));
    shows("medium icons in a new tab", 1, 1);
    assert_eq!(desk.ui.get_first().view.tile, 200);

    // Places that are no folders keep theirs too.
    desk.ui.invoke_enter_address("This PC".into());
    desk.until("the drives", |ui| ui.get_first().computer && !ui.get_first().loading);
    desk.ui.invoke_change_view(0, 4);
    shows("large drives", 4, 1);
    desk.open(&downloads);
    shows("names first after the drives", 0, 0);
    desk.ui.invoke_enter_address("This PC".into());
    shows("large drives again", 4, 1);

    // All of it is there after the next start.
    crate::settings_write::flush();
    super::folder_tools::configure(Some(settings));
    assert!(browser.open_tab(&desk.ui, downloads.clone(), true));
    shows("names first after a start", 0, 0);
    desk.open(&pictures);
    shows("medium icons after a start", 1, 1);
}

/// Files that were changed so many days ago.
fn dated(folder: &Path, days: &[u64]) {
    fs::create_dir_all(folder).unwrap();
    for (index, days) in days.iter().enumerate() {
        let path = folder.join(format!("file {index:03}.txt"));
        fs::write(&path, "made up").unwrap();
        let time = std::time::SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60) - Duration::from_millis(index as u64);
        fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
    }
}

#[test]
fn date_headings_stand_between_the_tiles() {
    if alone("date_headings_stand_between_the_tiles") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("Pictures");
    // One today, three in the last week, two in the last month and many before.
    let days: Vec<_> = [0, 4, 4, 4, 20, 20].into_iter().chain([90; 60]).collect();
    dated(&folder, &days);
    let (desk, _browser, _runtime, _) = own_desk(&folder, &root.path().join("views.toml"));
    desk.open(&folder);
    let headings = || desk.ui.get_first().rows.iter().enumerate().filter(|(_, row)| !row.date_group.is_empty()).map(|(index, row)| (index, row.date_group.to_string())).collect::<Vec<_>>();
    let wanted = [(0, "Today"), (1, "Last 7 days"), (4, "Last 30 days"), (6, "Older")].map(|(index, name)| (index, name.to_owned()));
    let place = || desk.ui.get_first().selected;
    let left = PointerEventButton::Left;
    for mode in [1, 4, 5] {
        desk.ui.invoke_change_view(0, mode);
        if mode == 5 {
            // Photos shows pictures only, and there are none.
            desk.until("no photos", |ui| !ui.get_first().loading && ui.get_first().rows.row_count() == 0);
            continue;
        }
        desk.until("the tiles", |ui| !ui.get_first().loading && ui.get_first().view.mode == mode);
        assert_eq!(headings(), wanted);
        picture(&desk, &format!("50-dates-{mode}"));
        // Every heading begins a new line, so the arrows go from section to section.
        desk.ui.invoke_focus_list();
        desk.press(&[], Key::Home);
        for row in [1, 4, 6] {
            desk.press(&[], Key::DownArrow);
            assert_eq!(place(), row, "mode {mode}");
        }
        for row in [4, 1, 0] {
            desk.press(&[], Key::UpArrow);
            assert_eq!(place(), row, "mode {mode}");
        }
        desk.press(&[], Key::RightArrow);
        assert_eq!(place(), 1);
        // The only file of today is found, and beside it there is nothing.
        let first = (200..400).step_by(4).find(|&y| {
            desk.click(&[], 0., left);
            desk.ui.invoke_pick_row(-1, false, false);
            let position = LogicalPosition::new(330., y as f32);
            desk.window.dispatch_event(WindowEvent::PointerMoved { position });
            desk.window.dispatch_event(WindowEvent::PointerPressed { position, button: left });
            desk.window.dispatch_event(WindowEvent::PointerReleased { position, button: left });
            desk.turn();
            place() == 0
        });
        let first = first.expect("The first tile was not found") as f32;
        desk.click(&[], first, left);
        assert_eq!(place(), -1, "Beside the only tile of a section there is empty space");
        // End and Home reach the ends.
        desk.press(&[], Key::End);
        assert_eq!(place(), 65);
        assert!(desk.ui.invoke_list_scroll() > 100.);
        picture(&desk, &format!("51-dates-end-{mode}"));
        desk.press(&[], Key::Home);
        assert_eq!((place(), desk.ui.invoke_list_scroll()), (0, 0.));
    }
}

#[test]
fn a_long_list_scrolls_evenly_and_keeps_its_length() {
    if alone("a_long_list_scrolls_evenly_and_keeps_its_length") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("Many");
    let days: Vec<_> = (0..400).map(|index| index / 10).collect();
    dated(&folder, &days);
    let began = Instant::now();
    let (desk, _browser, _runtime, clock) = own_desk(&folder, &root.path().join("views.toml"));
    desk.open(&folder);
    let place = || desk.ui.invoke_list_scroll();
    let end = || {
        desk.ui.invoke_focus_list();
        desk.press(&[], Key::End);
        for _ in 0..3 {
            desk.turn();
        }
        let last = place();
        desk.press(&[], Key::Home);
        desk.turn();
        assert_eq!(place(), 0.);
        last
    };
    // Today, yesterday, two spans of days and older: five headings make the list longer by their own height only.
    let dated = end();
    desk.ui.invoke_change_view(1, 0);
    desk.until("names first", |ui| !ui.get_first().loading && ui.get_first().view.sort == 0);
    let plain = end();
    let more = dated - plain;
    assert!((more - 5. * 29.).abs() < 1.5, "{dated} {plain}");
    desk.ui.invoke_change_view(1, 1);
    desk.until("newest first", |ui| !ui.get_first().loading && ui.get_first().view.sort == 1);
    desk.ui.invoke_restore_scroll(0.);
    desk.until("the start of the list", |_| place() == 0.);

    // From now on every frame takes 16 ms.
    let mut now = began.elapsed() + Duration::from_secs(1);
    let mut frame = || {
        now += Duration::from_millis(16);
        clock.set(Some(now));
        desk.turn();
        place()
    };
    let turn = |up: bool, part: f32| {
        let position = LogicalPosition::new(700., 400.);
        desk.window.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: if up { 60. } else { -60. } * part });
    };
    frame();
    // One notch: it starts softly, never goes back and ends after about three rows.
    turn(false, 1.);
    let steps: Vec<_> = (0..40).map(|_| frame()).collect();
    let moves = |from: f32, steps: &[f32]| steps.iter().scan(from, |last, place| Some(place - std::mem::replace(last, *place))).collect::<Vec<_>>();
    let one = moves(0., &steps);
    assert!(one.iter().all(|step| *step >= 0.), "{one:?}");
    assert!((95. ..110.).contains(&steps[39]), "{steps:?}");
    assert!(one[0] < one[1] && one.iter().all(|step| *step < 25.), "{one:?}");
    // Notches that follow each other melt into one movement, without a jolt between two frames.
    let mut last = steps[39];
    let mut all = vec![];
    for _ in 0..12 {
        turn(false, 1.);
        all.extend((0..4).map(|_| frame()));
    }
    let many = moves(last, &all);
    assert!(many.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 14.), "{many:?}");
    // Fingers move the list by exactly what they went.
    last = (0..60).map(|_| frame()).last().unwrap();
    for _ in 0..20 {
        turn(true, 0.13);
        frame();
    }
    let after = (0..30).map(|_| frame()).last().unwrap();
    assert!((last - after - 20. * 0.13 * 60.).abs() < 1.5, "{last} {after}");
    // The ends hold, and a key takes over at once.
    for _ in 0..60 {
        turn(true, 1.);
        frame();
    }
    assert_eq!((0..60).map(|_| frame()).last().unwrap(), 0.);
    turn(false, 1.);
    frame();
    desk.press(&[], Key::End);
    let there = place();
    assert_eq!((0..20).map(|_| frame()).last().unwrap(), there);
    assert!((there - dated).abs() < 1.5);
}

#[test]
fn the_drawer_and_the_folder_lists_follow_a_drag() {
    if alone("the_drawer_and_the_folder_lists_follow_a_drag") {
        return;
    }
    use super::cascade::{Cascade, Hit};
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("Home");
    let photos = home.join("Adventures/2026/Iceland/Photos");
    for folder in ["Adventures/2024", "Adventures/2025", "Adventures/2026/Iceland/Flights", "Adventures/2026/Iceland/Maps", "Adventures/2026/Japan", "Adventures/2026/Peru", "Cats", "Holidays", "Sweets", "Vinyl"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::create_dir(&photos).unwrap();
    for name in ["geyser.jpg", "glacier.jpg", "waterfall.jpg"] {
        fs::write(photos.join(name), "x").unwrap();
    }
    let paint = |name: &str, tone: [u8; 3]| {
        image::RgbImage::from_fn(300, 400, |x, y| image::Rgb([tone[0], tone[1].saturating_add((y / 3) as u8), tone[2].saturating_add((x / 4) as u8)])).save(home.join(name)).unwrap();
    };
    paint("whale.png", [20, 60, 120]);
    paint("aurora.png", [30, 120, 60]);
    paint("volcano with a long name.png", [200, 40, 20]);
    fs::write(home.join("list.txt"), "Bread").unwrap();
    fs::write(home.join("backup.zip"), "x").unwrap();

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let tasks = Arc::default();
    let clock = Rc::new(std::cell::Cell::new(None));
    let begun = Instant::now();
    let headless = Headless { window: window.clone(), started: Instant::now(), tasks: Arc::clone(&tasks) };
    slint::platform::set_platform(Box::new(Apart(headless, Default::default(), Rc::clone(&clock)))).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let ui = WorkspaceWindow::new().unwrap();
    ui.window().set_size(PhysicalSize::new(1200, 760));
    crate::shelf::initialize(runtime.handle().clone(), None).unwrap();
    let native = Arc::new(velocity_native::FolderProvider::new(vec![], &[]).unwrap());
    let browser = Browser::new(&ui, runtime.handle().clone(), native, None, Commands::new(None), (false, 4));
    browser.wire_commands(&ui);
    window.set_size(PhysicalSize::new(1200, 760));
    ui.show().unwrap();
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    assert!(browser.open_tab(&ui, home.clone(), true));
    ui.invoke_begin_browsing();
    let desk = Desk { ui, window, tasks };
    desk.open(&home);
    desk.ui.invoke_change_view(0, 1);
    desk.until("the grid", |ui| !ui.get_first().loading && ui.get_first().view.mode == 1);
    let files = desk.ui.global::<crate::FileDesk>();
    let rest = |time: u64| {
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(time) {
            std::thread::sleep(Duration::from_millis(5));
            desk.turn();
        }
    };
    rest(500);
    picture(&desk, "0-home");

    // The drag starts and the empty drawer rises.
    files.set_drop_count(1);
    files.set_shelf_invites(true);
    files.set_dropping(true);
    rest(60);
    picture(&desk, "1-drawer-rises");
    rest(300);
    picture(&desk, "2-drawer-empty");

    // Rest on Adventures.
    let mut at = LogicalPosition::new(300., 260.);
    'found: for y in (150..500).step_by(10) {
        for x in (230..1100).step_by(20) {
            at = LogicalPosition::new(x as f32, y as f32);
            desk.window.dispatch_event(WindowEvent::PointerMoved { position: at });
            if files.get_drop_kind() == 1 && desk.names()[files.get_drop_index() as usize] == "Adventures" {
                break 'found;
            }
        }
    }
    assert_eq!(files.get_drop_kind(), 1);
    let tile = (files.get_drop_x(), files.get_drop_top(), files.get_drop_width(), files.get_drop_height());
    assert!(tile.2 > 60. && at.x >= tile.0 && at.x < tile.0 + tile.2, "{tile:?} {at:?}");
    files.set_drop_ok(true);
    files.set_cascade_slot(0);
    files.set_cascade_index(files.get_drop_index());
    let shared = Arc::new(Mutex::new(Cascade::default()));
    Cascade::root(&shared, &desk.ui, at, Some(tile), Some(home.join("Adventures")), runtime.handle());
    let panel = |depth: usize| files.get_cascade_panels().row_data(depth);
    let listed = |depth: usize, name: &str| {
        desk.until("the next list", |_| panel(depth).is_some_and(|panel| panel.rows.iter().any(|row| row.name == name)));
    };
    listed(0, "2026");
    let first = panel(0).unwrap();
    assert!((first.x - (tile.0 + tile.2 + 8.)).abs() < 0.5, "It opens beside the folder");
    rest(300);
    let drawn = picture(&desk, "3-first-list");
    // It is drawn where it answers. The lists once were a sidebar and a header away from that.
    let pixel = |x: f32, y: f32| { let pixel = drawn[y.round() as usize * 1200 + x.round() as usize]; [pixel.r, pixel.g, pixel.b] };
    let (inside, middle) = (pixel(first.x + 3., first.y + 40.), first.y + 40.);
    assert_eq!(inside, [0x1a, 0x1b, 0x26]);
    assert_eq!(pixel(first.x + first.width - 3., middle), inside);
    assert_ne!(pixel(first.x - 3., middle), inside);
    assert_ne!(pixel(first.x + first.width + 3., middle), inside);

    // Down four levels without letting go. Every list starts at the row that opened it.
    let over = |depth: usize, name: &str| {
        let panel = panel(depth).unwrap();
        let row = panel.rows.iter().position(|row| row.name == name).unwrap();
        (LogicalPosition::new(panel.x + 60., panel.y + 4. + row as f32 * 26. + 13.), panel.y + row as f32 * 26.)
    };
    for (depth, name, inner) in [(0, "2026", "Iceland"), (1, "Iceland", "Photos"), (2, "Photos", "geyser.jpg")] {
        let (at, top) = over(depth, name);
        let Hit::Folder(target, _) = Cascade::hit(&shared, &desk.ui, at, false, runtime.handle()) else { panic!("{name}") };
        assert_eq!(target.file_name().unwrap(), name);
        Cascade::land(&shared, &desk.ui, Some("whale.png".into()));
        listed(depth + 1, inner);
        assert_eq!(panel(depth + 1).unwrap().y, top);
        assert!(panel(depth).unwrap().rows.iter().any(|row| row.name == name && row.lit));
        assert_eq!(files.get_cascade_panels().row_count(), depth + 2);
    }
    let (over_file, _) = over(3, "waterfall.jpg");
    assert!(matches!(Cascade::hit(&shared, &desk.ui, over_file, false, runtime.handle()), Hit::Folder(target, _) if target == photos));
    Cascade::land(&shared, &desk.ui, Some("whale.png".into()));
    let names: Vec<_> = panel(3).unwrap().rows.iter().map(|row| row.name.to_string()).collect();
    assert_eq!(names, ["geyser.jpg", "glacier.jpg", "waterfall.jpg", "whale.png"]);
    assert!(panel(3).unwrap().target);
    rest(300);
    picture(&desk, "4-four-levels");
    let theme = desk.ui.global::<crate::Theme>();
    theme.set_dark(false);
    rest(150);
    picture(&desk, "4-light");
    theme.set_dark(true);
    theme.set_high_contrast(true);
    rest(150);
    picture(&desk, "4-contrast");
    theme.set_high_contrast(false);
    let below = LogicalPosition::new(over_file.x, over_file.y + 26.);
    assert!(matches!(Cascade::hit(&shared, &desk.ui, below, true, runtime.handle()), Hit::Folder(target, _) if target == photos), "The new row takes the drop too");
    super::cascade::leave(&desk.ui, 0);
    assert_eq!((files.get_cascade_panels().row_count(), files.get_cascade_leaving().row_count()), (0, 4));
    rest(50);
    picture(&desk, "5-lists-fade");
    desk.until("the faded lists to go", |_| files.get_cascade_leaving().row_count() == 0);

    // Dropped into the drawer: the cards rise and the drawer stays.
    files.set_drop_kind(5);
    rest(200);
    picture(&desk, "6-drawer-lit");
    files.set_dropping(false);
    files.set_shelf_invites(false);
    files.set_drop_kind(0);
    let kept = ["whale.png", "aurora.png", "volcano with a long name.png", "list.txt", "backup.zip", "Cats"];
    crate::shelf::add(kept.map(|name| home.join(name)).to_vec(), None);
    files.set_shelf_open(true);
    let rows = || files.get_shelf_rows();
    let started = Instant::now();
    while rows().row_count() < 6 {
        assert!(started.elapsed() < Duration::from_secs(8), "The cards never came");
        slint::platform::update_timers_and_animations();
        std::mem::take(&mut *desk.tasks.lock().unwrap()).into_iter().for_each(|task| task());
    }
    // Every frame of their way up, where nothing but the cards and their names moves.
    let cards = |pixels: &[slint::Rgb8Pixel]| pixels[612 * 1200..670 * 1200].to_vec();
    let stopped = begun.elapsed();
    let mut frames = Vec::new();
    for step in 0..20 {
        clock.set(Some(stopped + Duration::from_millis(step * 20)));
        frames.push(cards(&picture(&desk, &format!("7-cards-{step:02}"))));
    }
    clock.set(None);
    assert!(frames[15..].windows(2).all(|pair| pair[0] == pair[1]), "The cards come to rest");
    frames.dedup();
    assert!(frames.len() > 8, "The cards rise in {} steps", frames.len());
    desk.until("their pictures", |_| rows().iter().filter(|row| row.picture.size().width > 0).count() >= 3);
    rest(400);
    picture(&desk, "8-drawer-full");

    // One card leaves and the others keep their pictures.
    files.invoke_shelf_action(2, 1);
    desk.until("one less", |_| rows().row_count() == 5);
    assert!(rows().iter().all(|row| row.name != "aurora.png"));
    assert!(rows().row_data(0).unwrap().picture.size().width > 0);
    picture(&desk, "9-gap-closes");
    rest(250);
    files.invoke_shelf_action(7, 0);
    assert!(!files.get_shelf_open());
    assert_eq!(rows().row_count(), 5, "The cards leave with the drawer");
    desk.until("the empty shelf", |_| rows().row_count() == 0);
    rest(200);
    picture(&desk, "10-put-away");
    assert!(home.join("whale.png").exists(), "The files were never touched");

    // Without motion the lists are there at once and nothing lingers.
    desk.ui.global::<crate::Theme>().set_windows_reduce_motion(true);
    files.set_dropping(true);
    let calm = Arc::new(Mutex::new(Cascade::default()));
    Cascade::root(&calm, &desk.ui, at, Some(tile), Some(home.join("Adventures")), runtime.handle());
    listed(0, "2026");
    super::cascade::leave(&desk.ui, 0);
    assert_eq!(files.get_cascade_leaving().row_count(), 0);
    files.set_dropping(false);

    // More cards than fit. The newest is in view, and the wheel goes back to the first.
    let more: Vec<_> = (1..=14).map(|at| home.join(format!("page {at:02}.txt"))).collect();
    more.iter().for_each(|path| fs::write(path, "x").unwrap());
    crate::shelf::add(more, None);
    files.set_shelf_open(true);
    desk.until("many cards", |_| rows().row_count() == 14);
    rest(300);
    let ending = picture(&desk, "11-newest-in-view");
    let over_cards = LogicalPosition::new(600., 650.);
    for _ in 0..20 {
        desk.window.dispatch_event(WindowEvent::PointerScrolled { position: over_cards, delta_x: 0., delta_y: 120. });
    }
    rest(100);
    assert!(cards(&picture(&desk, "12-first-in-view")) != cards(&ending), "The wheel moves the cards");

    let click = |x: f32, y: f32| {
        let (position, button) = (LogicalPosition::new(x, y), PointerEventButton::Left);
        desk.window.dispatch_event(WindowEvent::PointerMoved { position });
        desk.window.dispatch_event(WindowEvent::PointerPressed { position, button });
        desk.window.dispatch_event(WindowEvent::PointerReleased { position, button });
        desk.turn();
    };
    click(360., 644.);
    desk.until("the first card gone", |_| rows().row_count() == 13);
    assert_eq!(rows().row_data(0).unwrap().name, "page 02.txt");
    // The same with the keyboard: Tab reaches the card, which shows it, and Delete takes it off.
    let accent = desk.ui.global::<crate::Theme>().get_accent().to_argb_u8();
    let marked = |pixels: &[slint::Rgb8Pixel]| {
        let pixel = pixels[662 * 1200 + 303];
        [pixel.r, pixel.g, pixel.b] == [accent.red, accent.green, accent.blue]
    };
    let reached = (0..80).any(|_| {
        desk.press(&[], Key::Tab);
        marked(&picture(&desk, "13-card-focused"))
    });
    assert!(reached, "Tab never reached a card");
    desk.press(&[], Key::Delete);
    desk.until("the next card gone", |_| rows().row_count() == 12);
    assert_eq!(rows().row_data(0).unwrap().name, "page 03.txt");
    assert!(home.join("page 01.txt").exists() && home.join("page 02.txt").exists());

    theme.set_dark(false);
    picture(&desk, "14-light");
    theme.set_dark(true);
    theme.set_high_contrast(true);
    picture(&desk, "15-contrast");
    theme.set_high_contrast(false);
    theme.set_windows_text_scale(1.5);
    rest(100);
    picture(&desk, "16-large-text");
    theme.set_windows_text_scale(1.);
    desk.window.set_size(PhysicalSize::new(560, 760));
    rest(100);
    picture(&desk, "17-narrow");
    desk.window.set_size(PhysicalSize::new(1200, 760));
    rest(100);
    // The handle closes the drawer and keeps what is in it.
    click(716., 679.);
    assert!(!files.get_shelf_open());
    assert_eq!(rows().row_count(), 12);
}

#[test]
fn a_tab_is_dragged_to_a_place_a_pane_and_back() {
    if alone("a_tab_is_dragged_to_a_place_a_pane_and_back") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let folders = ["Portraits", "Vinyl", "Holidays"].map(|name| root.path().join(name));
    for folder in &folders {
        fs::create_dir_all(folder.join("Inside")).unwrap();
        fs::write(folder.join("notes.txt"), "x").unwrap();
    }
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let tasks = Arc::default();
    let headless = Headless { window: window.clone(), started: Instant::now(), tasks: Arc::clone(&tasks) };
    slint::platform::set_platform(Box::new(Apart(headless, Default::default(), Default::default()))).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let ui = WorkspaceWindow::new().unwrap();
    let native = Arc::new(velocity_native::FolderProvider::new(vec![], &[]).unwrap());
    let browser = Browser::new(&ui, runtime.handle().clone(), native, None, Commands::new(None), (false, 4));
    browser.wire_commands(&ui);
    window.set_size(PhysicalSize::new(1200, 760));
    ui.show().unwrap();
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    for folder in &folders {
        assert!(browser.open_tab(&ui, folder.clone(), true));
    }
    ui.invoke_begin_browsing();
    let desk = Desk { ui, window, tasks };
    desk.open(&folders[2]);
    let rest = |time: u64| {
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(time) {
            std::thread::sleep(Duration::from_millis(5));
            desk.turn();
        }
    };
    rest(300);
    let ui = &desk.ui;
    let tabs = || ui.get_tabs().iter().map(|tab| if tab.pair.is_empty() { tab.name } else { tab.pair }.to_string()).collect::<Vec<_>>();
    let strip = |slot: i32| {
        let shown = super::pane_model(ui, slot as usize);
        shown.tabs.iter().map(|tab| tab.name.to_string()).collect::<Vec<_>>()
    };
    let start = tabs().len() - 3;
    assert_eq!(tabs()[start..], ["Portraits", "Vinyl", "Holidays"]);
    picture(&desk, "20-tabs-on-top");
    let drag = ui.global::<crate::TabDesk>();
    let button = PointerEventButton::Left;
    let to = |x: f32, y: f32| {
        desk.window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
        desk.turn();
    };
    let down = |x: f32, y: f32| {
        to(x, y);
        desk.window.dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(x, y), button });
        desk.turn();
        to(x + 5., y + 3.);
        to(x + 12., y + 3.);
        assert!(drag.get_dragging(), "The drag starts at {x} {y}");
    };
    let up = |x: f32, y: f32| {
        to(x, y);
        desk.window.dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(x, y), button });
        desk.turn();
        rest(250);
        assert!(!drag.get_dragging());
    };
    // The middle of a tab, found by the gaps on both of its sides.
    let middle = |slot: i32, index: i32| {
        let gap = |x: f32, y: f32| if slot < 0 { ui.invoke_top_spot(x, y) } else { ui.invoke_pane_spot(slot, x, y) };
        let rows = (0..700).map(|y| y as f32).filter(|&y| (0..60).any(|x| gap(x as f32 * 20., y) >= 0)).collect::<Vec<_>>();
        let y = rows[rows.len() / 2];
        let edge = |to: i32| (0..1200).map(|x| x as f32).find(|&x| gap(x, y) >= to).unwrap();
        // The gap changes at the middle of each tab.
        ((edge(index + 1)), y)
    };
    let first = start as i32;

    // Along the strip.
    let (x, y) = middle(-1, first + 2);
    let (left, _) = middle(-1, first);
    down(x, y);
    to(left - 20., y);
    assert_eq!((drag.get_strip(), drag.get_gap()), (-1, first));
    picture(&desk, "21-along-the-strip");
    up(left - 20., y);
    assert_eq!(tabs()[start..], ["Holidays", "Portraits", "Vinyl"]);

    // Escape puts it back.
    let (x, y) = middle(-1, first + 1);
    down(x, y);
    to(left - 20., y);
    desk.press(&[], Key::Escape);
    assert!(!drag.get_dragging());
    desk.window.dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(left - 20., y), button });
    rest(50);
    assert_eq!(tabs()[start..], ["Holidays", "Portraits", "Vinyl"]);

    // Onto the right half of the files: guides and a preview, then two panes.
    ui.invoke_activate_tab(ui.get_tabs().row_data(start).unwrap().id);
    rest(100);
    let place = |x: f32, y: f32| (ui.get_panes_x() + ui.get_pane_content_width() * x, ui.get_panes_y() + ui.get_pane_content_height() * y);
    let (x, y) = middle(-1, first + 1);
    down(x, y);
    let (cx, cy) = place(0.5, 0.5);
    to(cx + 44., cy);
    assert_eq!((drag.get_guide(), drag.get_aimed(), drag.get_lit()), (0, true, 2));
    assert!((drag.get_goal().x - 0.5).abs() < 0.01 && drag.get_label().starts_with("Move"));
    rest(200);
    picture(&desk, "22-guides");
    up(cx + 44., cy);
    assert_eq!((ui.get_pane_count(), tabs().len()), (2, start + 2));
    assert_eq!((strip(0), strip(1)), (vec!["Holidays".to_string()], vec!["Portraits".to_string()]));
    picture(&desk, "23-two-panes");

    // Copied below the second pane, then a tab of its own in the strip of the first.
    let (x, y) = middle(1, 0);
    down(x, y);
    desk.window.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    let (cx, cy) = place(0.75, 0.5);
    to(cx, cy + 44.);
    assert!(drag.get_copy() && drag.get_label().starts_with("Copy"), "{}", drag.get_label());
    rest(150);
    picture(&desk, "24-copy-below");
    up(cx, cy + 44.);
    desk.window.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    assert_eq!(ui.get_pane_count(), 3);
    let (x, y) = middle(2, 0);
    let (sx, sy) = middle(0, 0);
    down(x, y);
    to(sx + 30., sy);
    assert_eq!((drag.get_strip(), drag.get_gap()), (0, 1));
    up(sx + 30., sy);
    assert_eq!((ui.get_pane_count(), strip(0)), (2, vec!["Holidays".to_string(), "Portraits".to_string()]));
    picture(&desk, "25-tabs-in-a-pane");

    // A pane's tab goes back up to the window's tabs.
    let (x, y) = middle(0, 1);
    down(x, y);
    let (left, top) = middle(-1, first);
    up(left - 20., top);
    assert_eq!((tabs().len(), strip(0).len()), (start + 3, 1));

    // The same without a mouse.
    let active = || ui.get_active_tab();
    let id = |at: usize| ui.get_tabs().row_data(at).unwrap().id;
    desk.press(&[Key::Control], "1");
    assert_eq!(active(), id(0));
    desk.press(&[Key::Control], "9");
    assert_eq!(active(), id(tabs().len() - 1));
    let moved = active();
    desk.press(&[Key::Control, Key::Shift], Key::PageUp);
    assert_eq!(id(tabs().len() - 2), moved);
    let panes = ui.get_pane_count();
    desk.press(&[Key::Alt, Key::Shift], Key::RightArrow);
    assert_eq!(ui.get_pane_count(), panes + 1);
    desk.press(&[Key::Alt, Key::Shift], "W");
    assert_eq!(ui.get_pane_count(), panes);
    ui.global::<crate::Theme>().set_dark(false);
    rest(150);
    picture(&desk, "26-light");
    ui.global::<crate::Theme>().set_dark(true);

    // A new tab shows the overview, and a folder opens from it.
    ui.invoke_new_tab();
    let page = ui.global::<crate::HomeDesk>();
    desk.until("the overview", |ui| ui.get_first().home && page.get_blocks().row_count() > 0);
    assert_eq!(tabs().last().unwrap(), "Overview");
    assert!(page.get_blocks().iter().any(|block| block.id == "folders" && block.items.iter().any(|item| item.name == "Vinyl")));
    rest(150);
    assert_eq!(ui.global::<crate::Hint>().get_text(), "", "No hint stays behind");
    picture(&desk, "28-overview");
    page.invoke_open(0, "folders".into(), folders[1].display().to_string().into(), false);
    desk.until("the folder from the overview", |ui| !ui.get_first().home && !ui.get_first().loading && desk.names().len() == 2);
    ui.invoke_go_back();
    desk.until("the overview again", |ui| ui.get_first().home);
    page.invoke_search(0, folders[0].display().to_string().into());
    desk.until("the typed folder", |ui| ui.get_first().location.ends_with("Portraits"));
    ui.global::<crate::Theme>().set_sidebar_tabs(true);
    rest(150);
    picture(&desk, "27-tabs-in-the-sidebar");
}

/// Draws the main screens with real files. The pictures are kept when DRAWER_SHOTS names a folder.
#[test]
fn every_screen_works_as_it_looks() {
    if alone("every_screen_works_as_it_looks") {
        return;
    }
    private_clipboard();
    let root = tempfile::tempdir().unwrap();
    let studio = root.path().join("Studio");
    let camera = root.path().join("Camera");
    let other = root.path().join("Second drive");
    for folder in ["Clients", "Invoices", "Moodboards", "Archive 2025"] {
        fs::create_dir_all(studio.join(folder)).unwrap();
        fs::create_dir_all(other.join(folder)).unwrap();
    }
    fs::create_dir_all(&camera).unwrap();
    let size = |name: &str, bytes: usize| fs::write(studio.join(name), vec![b'x'; bytes]).unwrap();
    for (name, bytes) in [("Brand guide.pdf", 2_400_000), ("Budget 2026.xlsx", 48_000), ("Launch film.mp4", 3_600_000), ("Meeting notes.md", 4_200), ("Pitch deck.pptx", 1_800_000), ("Source files.zip", 2_900_000), ("Theme.mp3", 1_100_000), ("main.rs", 900), ("Contract.docx", 64_000)] {
        size(name, bytes);
    }
    let paint = |path: &Path, wide: bool, tone: [u8; 3]| {
        let (width, height) = if wide { (480, 320) } else { (320, 420) };
        image::RgbImage::from_fn(width, height, |x, y| {
            let hill = (height as f32 * (0.62 + 0.09 * (x as f32 / 47.).sin())) as u32;
            let light = if y > hill { 0.35 } else { 0.65 + 0.35 * y as f32 / height as f32 };
            image::Rgb(tone.map(|part| (part as f32 * light) as u8))
        })
        .save(path)
        .unwrap();
    };
    paint(&studio.join("Cover shot.png"), true, [255, 150, 90]);
    let day = Duration::from_secs(24 * 60 * 60);
    let begin = std::time::UNIX_EPOCH + day * 20_640;
    for month in 0..6u32 {
        for shot in 0..7u32 {
            let path = camera.join(format!("IMG {month}{shot:02}.png"));
            paint(&path, shot % 3 != 0, [(90 + month * 30) as u8, (120 + shot * 18) as u8, (240 - month * 28) as u8]);
            fs::File::options().write(true).open(&path).unwrap().set_modified(begin - day * (month * 30 + shot)).unwrap();
        }
    }

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let tasks = Arc::default();
    let headless = Headless { window: window.clone(), started: Instant::now(), tasks: Arc::clone(&tasks) };
    slint::platform::set_platform(Box::new(Apart(headless, Default::default(), Default::default()))).unwrap();
    super::decorations::start(Some(root.path().join("colors.toml")));
    super::folder_tools::configure(Some(root.path().join("filters.toml")));
    for (name, color) in [("Clients", 7), ("Invoices", 4), ("Moodboards", 1)] {
        super::decorations::set(&studio.join(name), color).unwrap();
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let ui = WorkspaceWindow::new().unwrap();
    let native = Arc::new(velocity_native::FolderProvider::new(vec![], &[]).unwrap());
    let browser = Browser::new(&ui, runtime.handle().clone(), native, None, Commands::new(None), (false, 4));
    browser.wire_commands(&ui);
    window.set_size(PhysicalSize::new(1200, 760));
    ui.show().unwrap();
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    // As a graphics card shows it.
    ui.global::<crate::Theme>().set_accelerated(true);
    assert!(browser.open_tab(&ui, camera.clone(), true));
    assert!(browser.open_tab(&ui, studio.clone(), true));
    ui.invoke_begin_browsing();
    let desk = Desk { ui, window, tasks };
    let rest = |time: u64| {
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(time) {
            std::thread::sleep(Duration::from_millis(5));
            desk.turn();
        }
    };
    desk.open(&studio);
    desk.until("all files", |ui| ui.get_first().rows.row_count() == 14);
    let at = desk.names().iter().position(|name| name == "Clients").unwrap();
    desk.ui.invoke_select_row(at as i32);
    rest(400);
    let list = picture(&desk, "30-list");
    // The places keep their colored icons. They once turned into gray lines.
    let vivid = (90..600).flat_map(|y| (14..44).map(move |x| y * 1200 + x)).map(|at| list[at])
        .filter(|pixel| pixel.r.max(pixel.g).max(pixel.b) - pixel.r.min(pixel.g).min(pixel.b) > 70).count();
    assert!(vivid > 400, "The sidebar has {vivid} colored pixels");
    desk.press(&[Key::Control], "a");
    rest(150);
    picture(&desk, "31-list-all");
    desk.ui.invoke_change_view(0, 1);
    rest(500);
    picture(&desk, "32-grid");

    // One dialog for name, kind, size, date and saved filters.
    let sheet = desk.ui.global::<crate::FolderTools>();
    sheet.invoke_show();
    sheet.set_name("Large work files".into());
    sheet.set_minimum("1 MB".into());
    sheet.invoke_act(2);
    assert!(!sheet.get_failed(), "{}", sheet.get_message());
    for name in ["Notes from this week", "Pictures"] {
        sheet.set_name(name.into());
        sheet.invoke_act(2);
    }
    sheet.set_name("".into());
    sheet.set_category(0);
    rest(400);
    picture(&desk, "33-filters");
    sheet.set_minimum("large".into());
    sheet.invoke_act(1);
    assert!(sheet.get_failed() && sheet.get_open(), "A size that cannot be read keeps the dialog open");
    sheet.set_minimum("2 MB".into());
    sheet.set_since(sheet.invoke_day(0));
    sheet.invoke_act(1);
    assert!(!sheet.get_open());
    desk.until("only large files", |ui| ui.get_first().rows.row_count() == 3);
    let mut large = desk.names();
    large.sort();
    assert_eq!(large, ["Brand guide.pdf", "Launch film.mp4", "Source files.zip"]);
    sheet.invoke_show();
    assert_eq!(sheet.get_minimum(), "2 MB", "The limit is written as it was typed");
    sheet.invoke_act(0);
    desk.ui.invoke_clear_filter();
    desk.until("everything again", |ui| ui.get_first().rows.row_count() == 14);

    // A copy that meets the same names is reviewed one by one.
    fs::write(other.join("Meeting notes.md"), "an older version").unwrap();
    fs::File::options().write(true).open(other.join("Meeting notes.md")).unwrap().set_modified(begin).unwrap();
    fs::write(other.join("Contract.docx"), "x").unwrap();
    let wanted = ["Contract.docx", "Meeting notes.md"].map(|name| studio.join(name));
    let turn = clipboard_turn();
    clipboard::put(&wanted, false).unwrap();
    desk.open(&other);
    desk.press(&[Key::Control], "v");
    let jobs = desk.ui.global::<crate::FileDesk>();
    let asked = || jobs.get_transfers().iter().find(|job| job.state == 4);
    desk.until("a review", |_| asked().is_some());
    jobs.set_transfers_open(true);
    rest(400);
    picture(&desk, "34-conflict");
    let job = asked().unwrap();
    assert_eq!((job.conflict_name.as_str(), job.conflict_kind, job.conflict_newer, job.conflict_remaining), ("Contract.docx", 1, 2, 2));
    assert_eq!(jobs.invoke_conflict_answer(job.id, job.conflict_step, 4, "".into(), true), "");
    desk.until("both kept", |_| asked().is_none() && fs::read_dir(&other).unwrap().count() == 8);
    jobs.set_transfers_open(false);
    desk.until("the copy ended", |ui| !ui.get_transfer_busy());
    drop(turn);

    // The history names what each step did.
    fs::write(other.join("draft.txt"), "x").unwrap();
    desk.ui.invoke_refresh();
    desk.until("the draft", |_| desk.names().iter().any(|name| name == "draft.txt"));
    // The newest file is first. Going there with the keyboard also drops the marks of the pasted files.
    assert_eq!(desk.names()[0], "draft.txt");
    desk.ui.invoke_focus_list();
    desk.press(&[], Key::Home);
    desk.until("one row", |ui| ui.get_first().selected == 0 && !ui.get_first().rows.iter().any(|row| row.marked));
    desk.press(&[], Key::F2);
    desk.until("the name field", |ui| ui.get_renaming());
    desk.press(&[Key::Control], "a");
    for letter in ["f", "i", "n", "a", "l"] {
        desk.press(&[], letter);
    }
    desk.press(&[], Key::Return);
    desk.until("the new name", |_| other.join("final").exists() || other.join("final.txt").exists());
    desk.until("the rename ended", |ui| !ui.get_transfer_busy());
    let history = desk.ui.global::<crate::UndoDesk>();
    history.invoke_show();
    rest(400);
    let steps: Vec<_> = history.get_undo().iter().collect();
    assert_eq!((steps[0].kind, steps[0].more), (5, 0));
    assert!(steps[0].name.starts_with("final") && steps[0].detail.starts_with("draft.txt → final"), "{:?}", steps[0]);
    assert_eq!((steps[1].kind, steps[1].more), (0, 1));
    picture(&desk, "35-undo");
    desk.press(&[], Key::Escape);
    assert!(!history.get_open());

    // The date bar follows the grid.
    desk.open(&camera);
    desk.ui.invoke_change_view(0, 5);
    desk.until("photo months", |ui| ui.get_first().photo_months.row_count() >= 5);
    rest(900);
    picture(&desk, "36-photos");
    let before = desk.ui.invoke_list_scroll();
    // The month opens a list that works with the keyboard alone.
    let position = LogicalPosition::new(330., 157.);
    desk.window.dispatch_event(WindowEvent::PointerMoved { position });
    desk.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    desk.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    rest(300);
    picture(&desk, "36-photos-months");
    for key in [Key::DownArrow, Key::DownArrow, Key::Return] {
        desk.press(&[], key);
    }
    rest(300);
    picture(&desk, "36-photos-later");
    assert!(desk.ui.invoke_list_scroll() > before + 100., "The chosen month is in view");
    desk.ui.invoke_change_view(0, 0);
    desk.ui.invoke_enter_address("Overview".into());
    rest(100);
    desk.ui.invoke_new_tab();
    rest(700);
    picture(&desk, "37-overview");

    let empty = studio.join("Clients");
    desk.open(&empty);
    rest(300);
    picture(&desk, "38-empty");
    let settings = desk.ui.global::<crate::SettingsDesk>();
    for (page, name) in [(0, "39-settings"), (1, "40-settings-browsing")] {
        settings.invoke_show_page(page);
        rest(400);
        picture(&desk, name);
    }
    settings.set_open(false);
    desk.ui.global::<crate::Theme>().set_dark(false);
    desk.open(&studio);
    rest(500);
    picture(&desk, "41-light");
    desk.ui.invoke_change_view(0, 1);
    rest(500);
    picture(&desk, "42-light-grid");
    sheet.invoke_show();
    rest(400);
    picture(&desk, "43-light-filters");
    sheet.invoke_act(0);
    desk.ui.global::<crate::Theme>().set_dark(true);
    desk.ui.global::<crate::Theme>().set_high_contrast(true);
    desk.ui.invoke_change_view(0, 0);
    rest(400);
    picture(&desk, "44-contrast");
}

#[test]
fn the_box_above_the_files_searches_in_place() {
    if alone("the_box_above_the_files_searches_in_place") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let pc = root.path().join("pc");
    let from = pc.join("from");
    for folder in ["from/deep", "from/skipped", "other"] {
        fs::create_dir_all(pc.join(folder)).unwrap();
    }
    for file in ["from/plain.txt", "from/report one.txt", "from/deep/report two.txt", "from/skipped/report four.txt", "other/report three.txt"] {
        fs::write(pc.join(file), "made up").unwrap();
    }
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let tasks = Arc::default();
    slint::platform::set_platform(Box::new(Headless { window: window.clone(), started: Instant::now(), tasks: Arc::clone(&tasks) })).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let native = Arc::new(velocity_native::FolderProvider::new(vec![pc.clone()], &["**/skipped/**".into()]).unwrap());
    runtime.block_on(velocity_core::IndexProvider::initialize(&*native)).unwrap();
    let start = Instant::now();
    while native.status().scanning || !native.status().searchable {
        assert!(start.elapsed() < Duration::from_secs(10), "The fixture was not indexed");
        std::thread::sleep(Duration::from_millis(5));
    }
    let ui = WorkspaceWindow::new().unwrap();
    let browser = Browser::new(&ui, runtime.handle().clone(), native.clone(), None, Commands::new(None), (false, 4));
    browser.wire_commands(&ui);
    window.set_size(PhysicalSize::new(1200, 760));
    let places = Rc::new(std::cell::RefCell::new([(0f32, 0f32); 4]));
    let kept = Rc::clone(&places);
    ui.global::<crate::WindowFrame>().on_placed(move |part, _, _, width, height| kept.borrow_mut()[part as usize] = (width, height));
    ui.show().unwrap();
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    ui.global::<crate::WindowFrame>().set_custom(true);
    assert!(browser.open_tab(&ui, from.clone(), true));
    ui.invoke_begin_browsing();
    let desk = Desk { ui, window, tasks };
    desk.open(&from);
    let shows = |what: &str, wanted: &[&str]| {
        desk.until(what, |ui| {
            let mut names = desk.names();
            names.sort();
            !ui.get_first().loading && names == wanted
        });
    };
    let folder = ["deep", "plain.txt", "report one.txt", "skipped"];
    let here = ["report four.txt", "report one.txt", "report two.txt"];
    let everywhere = ["report one.txt", "report three.txt", "report two.txt"];
    let write = |text: &str| text.chars().for_each(|letter| desk.press(&[], letter));
    shows("the folder", &folder);

    // The folder is searched, also where the index does not look, and the keyboard stays in the box.
    desk.press(&[Key::Control], "e");
    write("repo");
    shows("the first letters", &here);
    write("rt");
    desk.until("the whole word", |ui| ui.get_first().query == "report" && !ui.get_first().loading);
    let pane = desk.ui.get_first();
    assert!(pane.searching && !pane.indexed && pane.place == "from");
    assert_eq!(pane.rows.iter().filter(|row| row.marked).count(), 0);
    picture(&desk, "search-1-here");

    let tap = |x: f32, y: f32| {
        let position = LogicalPosition::new(x, y);
        desk.window.dispatch_event(WindowEvent::PointerMoved { position });
        desk.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        desk.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        desk.turn();
    };
    tap(371., 153.);
    shows("the whole PC", &everywhere);
    tap(290., 153.);
    shows("the folder again", &here);
    tap(371., 153.);
    shows("the whole PC again", &everywhere);
    desk.press(&[Key::Control], "e");
    desk.press(&[], Key::End);
    assert!(desk.ui.get_first().indexed && desk.ui.get_first().place == "from");
    picture(&desk, "search-2-everywhere");
    // More letters stay with the wider search.
    write(" th");
    shows("a longer text", &["report three.txt"]);

    // One key brings the folder back and empties the box.
    desk.press(&[], Key::Escape);
    shows("the folder after Escape", &folder);
    assert!(!desk.ui.get_first().searching);
    desk.press(&[Key::Control], "e");
    write("two");
    shows("a new text", &["report two.txt"]);
    desk.press(&[], Key::Return);
    desk.turn();
    assert_eq!(desk.ui.get_first().selected, 0);
    desk.press(&[], Key::Escape);
    shows("the folder after Escape in the list", &folder);
    desk.press(&[Key::Control], "e");
    write("two");
    shows("the text again", &["report two.txt"]);
    desk.press(&[], Key::Backspace);
    desk.press(&[], Key::Backspace);
    desk.press(&[], Key::Backspace);
    shows("the folder after the text was removed", &folder);

    // Nothing to find yet is not the same as nothing there.
    browser.add_tab(&desk.ui, super::TabSnapshot::at(super::Location::Computer));
    desk.until("This PC", |ui| !ui.get_first().loading && ui.get_first().computer);
    browser.index_published(&desk.ui, 1, true, false);
    desk.ui.set_index_scanning(true);
    desk.press(&[Key::Control], "e");
    write("report");
    desk.until("the first scan", |ui| ui.get_first().indexed && !ui.get_first().loading);
    assert!(desk.names().is_empty() && desk.ui.get_first().problem.is_empty() && desk.ui.get_first().place.is_empty());
    picture(&desk, "search-3-indexing");
    browser.index_published(&desk.ui, 2, false, true);
    desk.ui.set_index_scanning(false);
    shows("results after the first scan", &everywhere);

    // A split view, a small window and light colors keep the box and its choices in reach. The cross ends the search.
    desk.open(&from);
    desk.ui.invoke_select_arrangement(2);
    desk.press(&[Key::Control], "e");
    write("report");
    shows("a search beside another pane", &here);
    desk.ui.set_dark(false);
    desk.turn();
    picture(&desk, "search-4-light-split");
    desk.window.set_size(PhysicalSize::new(800, 760));
    desk.turn();
    picture(&desk, "search-5-narrow");
    desk.ui.invoke_select_arrangement(0);
    desk.window.set_size(PhysicalSize::new(1200, 760));
    desk.ui.set_dark(true);
    desk.turn();
    desk.turn();
    tap(1169., 63.);
    shows("the folder after the cross", &folder);

    // On the search page the strip above moves the window. Beside the tabs it must be gone, or they get no clicks.
    desk.ui.invoke_focus_search();
    desk.turn();
    desk.turn();
    assert!(places.borrow()[0].1 > 0.);
    desk.ui.invoke_begin_browsing();
    desk.turn();
    desk.turn();
    assert_eq!(places.borrow()[0].1, 0.);
    assert!(places.borrow()[1].0 > 0.);
}
