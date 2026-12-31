//! Drives the tour with real keys and clicks in a window that is never shown.
use std::{
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    },
    ComponentHandle, LogicalPosition, PhysicalSize, SharedString,
};

use super::*;
use crate::{options, SettingsDesk, Theme, WelcomeDesk};

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    started: Instant,
}

// Without a proxy for events: Slint keeps one for the whole process, and another test has it.
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.started.elapsed()
    }
}

struct Room {
    ui: SearchBar,
    window: Rc<MinimalSoftwareWindow>,
    folder: tempfile::TempDir,
}

impl Room {
    fn new(width: u32, height: u32) -> Self {
        Self::with(width, height, "")
    }

    /// Starts with these saved settings.
    fn with(width: u32, height: u32, saved: &str) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless { window: window.clone(), started: Instant::now() })).unwrap();
        let folder = tempfile::tempdir().unwrap();
        if !saved.is_empty() {
            std::fs::write(folder.path().join("appearance.toml"), saved).unwrap();
        }
        let ui = SearchBar::new().unwrap();
        options::start(&ui, Some(folder.path().join("appearance.toml")), "dark");
        options::wire(&ui);
        crate::query_help::wire(&ui);
        ui.show().unwrap();
        window.set_size(PhysicalSize::new(width, height));
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        let room = Self { ui, window, folder };
        room.turn();
        room
    }

    /// The first test of a window that is still, so that every page shows its finished example.
    fn calm(width: u32, height: u32) -> Self {
        let room = Self::new(width, height);
        room.ui.global::<Theme>().set_windows_reduce_motion(true);
        room.turn();
        room
    }

    fn desk(&self) -> TourDesk<'_> {
        self.ui.global::<TourDesk>()
    }

    fn draw(&self) -> Vec<slint::Rgb8Pixel> {
        let size = self.window.size();
        let mut buffer = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, size.width as usize);
        });
        buffer
    }

    fn turn(&self) {
        // What appears in one turn can take the keyboard or start a timer in the next.
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.draw();
        }
    }

    fn rest(&self, time: Duration) {
        let started = Instant::now();
        while started.elapsed() < time {
            std::thread::sleep(Duration::from_millis(10));
            self.turn();
        }
    }

    #[track_caller]
    fn wait(&self, what: &str, done: impl Fn(&TourDesk) -> bool) {
        let started = Instant::now();
        while !done(&self.desk()) {
            assert!(started.elapsed() < Duration::from_secs(30), "Waited too long for {what}");
            std::thread::sleep(Duration::from_millis(10));
            self.turn();
        }
    }

    fn press(&self, held: &[Key], key: impl Into<SharedString>) {
        let key = key.into();
        for held in held {
            self.window.dispatch_event(WindowEvent::KeyPressed { text: (*held).into() });
        }
        self.window.dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        self.window.dispatch_event(WindowEvent::KeyReleased { text: key });
        for held in held.iter().rev() {
            self.window.dispatch_event(WindowEvent::KeyReleased { text: (*held).into() });
        }
        self.turn();
    }

    fn write(&self, text: &str) {
        text.chars().for_each(|letter| self.press(&[], letter));
    }

    fn point(&self, x: f32, y: f32) {
        self.window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
        self.turn();
    }

    fn down(&self, x: f32, y: f32) {
        self.point(x, y);
        self.window.dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(x, y), button: PointerEventButton::Left });
        self.turn();
    }

    fn up(&self, x: f32, y: f32) {
        self.point(x, y);
        self.window.dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(x, y), button: PointerEventButton::Left });
        self.turn();
    }

    /// Saves a picture when TOUR_SHOTS names a folder.
    fn shot(&self, name: &str) {
        self.turn();
        let pixels = self.draw();
        let Some(folder) = std::env::var_os("TOUR_SHOTS").map(PathBuf::from) else { return };
        std::fs::create_dir_all(&folder).unwrap();
        let bytes: Vec<u8> = pixels.iter().flat_map(|pixel| [pixel.r, pixel.g, pixel.b]).collect();
        let size = self.window.size();
        image::save_buffer(folder.join(format!("{name}.png")), &bytes, size.width, size.height, image::ColorType::Rgb8).unwrap();
    }
}

#[test]
fn pages_turn_with_keys_and_stop_at_both_ends() {
    let room = Room::calm(1180, 760);
    show(&room.ui, false);
    room.turn();
    room.press(&[], Key::LeftArrow);
    assert_eq!(room.desk().get_page(), 0);
    for page in 1..=5 {
        room.press(&[], Key::RightArrow);
        assert_eq!(room.desk().get_page(), page);
    }
    room.press(&[], Key::RightArrow);
    assert_eq!((room.desk().get_page(), room.desk().get_open()), (5, true));
    for page in (0..5).rev() {
        room.press(&[], Key::LeftArrow);
        assert_eq!(room.desk().get_page(), page);
    }
    room.press(&[], Key::Escape);
    assert!(!room.desk().get_open());
}

#[test]
fn the_keyboard_never_leaves_the_tour() {
    let room = Room::calm(420, 480);
    show(&room.ui, false);
    room.turn();
    for page in 0..6 {
        room.desk().invoke_turn_to(page);
        room.turn();
        for held in [&[][..], &[Key::Shift]] {
            for _ in 0..16 {
                room.press(held, Key::Tab);
                room.window.dispatch_event(WindowEvent::KeyPressed { text: "x".into() });
                assert_eq!(room.ui.get_query_text(), "", "page {page}");
            }
        }
        room.ui.invoke_focus_search();
        room.press(&[], "x");
        room.ui.invoke_focus_list();
        room.press(&[], "x");
        assert_eq!(room.ui.get_query_text(), "", "page {page}");
        assert!(room.desk().get_open() && room.desk().get_page() == page && !room.ui.get_browsing());
        // The keys still belong to the tour.
        room.desk().invoke_turn_to(3);
        room.turn();
        room.press(&[], Key::RightArrow);
        assert_eq!(room.desk().get_page(), 4);
    }
    room.press(&[], Key::Escape);
    assert!(!room.desk().get_open());
    assert!(room.ui.get_query_focused(), "Closing the tour gives the keyboard back");
    room.press(&[], "x");
    assert_eq!(room.ui.get_query_text(), "x", "Closing the tour gives the keyboard back");
}

#[test]
fn the_opening_ends_by_itself_or_at_a_key() {
    let room = Room::new(1180, 760);
    let started = Instant::now();
    show(&room.ui, true);
    room.turn();
    assert!(room.desk().get_opening());
    room.wait("the end of the opening", |desk| !desk.get_opening());
    assert!(started.elapsed() > Duration::from_millis(900));
    room.desk().set_open(false);
    room.turn();

    show(&room.ui, true);
    room.turn();
    room.press(&[], Key::RightArrow);
    assert_eq!((room.desk().get_opening(), room.desk().get_page()), (false, 0));
    room.desk().set_open(false);
    room.turn();

    show(&room.ui, false);
    assert!(!room.desk().get_opening());
    room.desk().set_open(false);
    room.ui.global::<Theme>().set_windows_reduce_motion(true);
    show(&room.ui, true);
    assert!(!room.desk().get_opening(), "Reduced motion leaves the opening out");
}

#[test]
fn a_closed_tour_moves_nothing() {
    let room = Room::new(1180, 760);
    show(&room.ui, false);
    room.rest(Duration::from_millis(300));
    room.press(&[], Key::Escape);
    room.rest(Duration::from_secs(1));
    for _ in 0..20 {
        room.turn();
        assert!(!room.window.has_active_animations());
    }
}

fn names(text: &str) -> Vec<String> {
    find(text).hits.into_iter().map(|hit| hit.name.into()).collect()
}

fn on_page(desk: &TourDesk) -> Vec<String> {
    desk.get_hits().iter().map(|hit| hit.name.into()).collect()
}

fn filters(desk: &TourDesk) -> Vec<String> {
    desk.get_filters().iter().map(Into::into).collect()
}

fn all<T: 'static>(model: ModelRc<T>) -> Vec<T> {
    model.iter().collect()
}

#[test]
fn the_example_search_understands_typos_and_words() {
    assert_eq!(names("budgt"), ["Budget 2026.xlsx", "Budget draft.docx"]);
    assert_eq!(names("sunst"), ["Lake sunset.jpg", "Sunset harbour.mp4", "Old sunset.jpg"]);
    assert_eq!(names("BUDGET"), names("budget"));
    assert_eq!(find("sunset photos from last week").filters, ["Images", "Modified last week"]);
    assert_eq!(names("sunst photos from last week"), ["Lake sunset.jpg"]);
    assert_eq!(names("invoice pdfs"), ["Invoice March.pdf", "Invoice April.pdf"]);
    assert_eq!(names("last week").len(), 4);
    assert!(names("zzzz").is_empty());
    assert_eq!(names("").len(), 9);
    assert_eq!(find("budgt").hits[0].found, "Budget");
    assert_eq!(find("harb").hits[0].found, "harb");
}

#[test]
fn unfinished_words_do_not_empty_the_example() {
    for whole in ["budgt", "sunst photos from last week", "photos from last week", "invoice pdfs"] {
        // From the third letter on, as short beginnings can be anything.
        for end in 3..=whole.len() {
            assert!(!names(&whole[..end]).is_empty(), "{}", &whole[..end]);
        }
    }
    assert!(names("sunset zz").is_empty());
}

#[test]
fn every_group_of_leftovers_has_room() {
    for (width, height, size) in [(560, 480, 0), (560, 480, 3), (420, 480, 0), (420, 360, 0), (760, 420, 0), (1180, 760, 3)] {
        alone(|| {
            let room = Room::calm(width, height);
            room.ui.global::<SettingsDesk>().invoke_choose_text_size(size);
            show(&room.ui, false);
            room.desk().invoke_turn_to(2);
            room.turn();
            // Along a line through the groups, 4px apart.
            let mut heights = [0; 3];
            let x = if width >= 784 { width as f32 / 2. + 60. } else { width as f32 / 2. };
            // Below the steps at the top, which would turn the page.
            for y in (if height > 500 { 120 } else { 60 }..height).step_by(4) {
                let before = all(room.desk().get_ticked());
                let position = LogicalPosition::new(x, y as f32);
                room.window.dispatch_event(WindowEvent::PointerMoved { position });
                room.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
                room.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
                let after = all(room.desk().get_ticked());
                for group in 0..3 {
                    heights[group] += 4 * usize::from(before[group] != after[group]);
                }
            }
            assert!(heights.iter().all(|height| *height >= if size == 3 { 24 } else { 16 }), "{width} x {height}, text {size}: {heights:?}");
        });
    }
}

#[test]
fn odd_text_does_no_harm() {
    for text in ["", "   ", "é", "🏖🏖🏖🏖", "İstanbul", "sunset\u{301}", "\0\t", &"a".repeat(5000), &"sunset ".repeat(900)] {
        for hit in find(text).hits {
            assert_eq!(format!("{}{}{}", hit.before, hit.found, hit.after), hit.name.as_str(), "{text:.20}");
        }
    }
}

#[test]
fn typing_filters_and_removing_them_work() {
    let room = Room::calm(1180, 760);
    show(&room.ui, false);
    room.turn();
    assert_eq!(room.desk().get_query(), "sunst photos from last week", "Without motion the finished example is there");
    assert!(!room.desk().get_tried().row_data(0).unwrap());
    room.write("sunset photos");
    let desk = room.desk();
    assert_eq!(desk.get_query(), "sunset photos", "Typing starts afresh");
    assert_eq!((filters(&desk), on_page(&desk).len()), (vec!["Images".to_owned()], 2));
    assert!(desk.get_tried().row_data(0).unwrap());
    desk.invoke_remove_filter(0);
    assert_eq!(desk.get_query(), "sunset");
    assert!(filters(&desk).is_empty() && on_page(&desk).len() == 3);
    room.write("zz");
    assert!(on_page(&room.desk()).is_empty());
    room.shot("find-nothing");
}

#[test]
fn arrows_belong_to_the_text_that_is_typed() {
    let room = Room::calm(1180, 760);
    show(&room.ui, false);
    room.turn();
    room.write("ab");
    room.press(&[], Key::LeftArrow);
    room.write("x");
    assert_eq!((room.desk().get_query().as_str(), room.desk().get_page()), ("axb", 0));
    for _ in 0..3 {
        room.press(&[], Key::RightArrow);
        room.press(&[], Key::Backspace);
    }
    assert_eq!(room.desk().get_query(), "");
    room.press(&[], Key::RightArrow);
    assert_eq!(room.desk().get_page(), 1);
}

#[test]
fn the_first_example_plays_once_and_stops_at_a_touch() {
    let room = Room::new(420, 480);
    show(&room.ui, false);
    room.turn();
    assert_eq!(room.desk().get_query(), "");
    room.wait("the example to play", |desk| desk.get_query() == "sunst photos from last week");
    assert_eq!(on_page(&room.desk()), ["Lake sunset.jpg"]);
    assert!(!room.desk().get_tried().row_data(0).unwrap(), "Watching is not trying");

    room.desk().invoke_turn_to(1);
    room.turn();
    room.desk().invoke_turn_to(0);
    room.turn();
    room.wait("the first letters", |desk| desk.get_query().len() > 1);
    room.press(&[], "b");
    room.rest(Duration::from_millis(1500));
    assert_eq!(room.desk().get_query(), "b");
}

#[test]
fn space_and_arrows_look_at_files() {
    let room = Room::new(1180, 760);
    show(&room.ui, false);
    room.desk().invoke_turn_to(1);
    room.turn();
    assert!(!room.desk().get_looking());
    room.press(&[], " ");
    assert!(room.desk().get_looking() && room.desk().get_tried().row_data(1).unwrap());
    for file in [1, 2, 3, 3] {
        room.press(&[], Key::DownArrow);
        assert_eq!((room.desk().get_file(), room.desk().get_looking()), (file, true));
    }
    room.press(&[], Key::UpArrow);
    room.press(&[], " ");
    assert_eq!((room.desk().get_file(), room.desk().get_looking()), (2, false));
    room.rest(Duration::from_millis(1700));
    assert!(!room.desk().get_looking(), "The example does not play after a touch");
}

#[test]
fn a_new_size_or_theme_keeps_the_example() {
    let room = Room::calm(1180, 760);
    show(&room.ui, false);
    room.turn();
    room.write("budgt");
    room.window.set_size(PhysicalSize::new(420, 480));
    room.turn();
    room.ui.global::<SettingsDesk>().invoke_choose_theme(1);
    room.turn();
    let desk = room.desk();
    assert_eq!((desk.get_page(), desk.get_query().as_str(), on_page(&desk).len()), (0, "budgt", 2));
    assert!(desk.get_tried().row_data(0).unwrap());
    room.write("x");
    assert_eq!(desk.get_query(), "budgtx", "The keyboard is still in the box");
}

#[test]
fn cleaning_frees_only_what_is_ticked() {
    let room = Room::new(1180, 760);
    show(&room.ui, false);
    room.desk().invoke_turn_to(2);
    room.rest(Duration::from_secs(2));
    let desk = room.desk();
    let near = |free: f32| (desk.get_free() - free).abs() < 0.001;
    assert_eq!((all(desk.get_ticked()), all(desk.get_cleaned())), (vec![true, true, false], vec![false; 3]), "It never plays by itself");
    assert!(near(42.) && (desk.get_chosen() - 5.).abs() < 0.001);
    desk.invoke_clean();
    desk.invoke_clean();
    assert!(near(47.), "{}", desk.get_free());
    assert_eq!(all(desk.get_cleaned()), [true, true, false]);
    assert!(desk.get_tried().row_data(2).unwrap());
    desk.invoke_tick(0);
    assert_eq!(desk.get_chosen(), 0., "What is gone cannot be chosen again");
    desk.invoke_tick(2);
    desk.invoke_clean();
    assert!(near(47.6) && all(desk.get_cleaned()) == [true; 3]);
    // The empty drive is not negative and the tour goes on.
    room.turn();
    room.press(&[], Key::RightArrow);
    room.press(&[], Key::LeftArrow);
    assert_eq!((room.desk().get_page(), room.desk().get_free(), all(room.desk().get_cleaned())), (2, 42., vec![false; 3]));
}

#[test]
fn the_keyboard_ticks_and_cleans() {
    let room = Room::calm(1180, 760);
    show(&room.ui, false);
    room.desk().invoke_turn_to(2);
    room.turn();
    let mut presses = 0;
    while all(room.desk().get_ticked()) != [true, true, true] {
        room.press(&[], Key::Tab);
        presses += 1;
        assert!(presses < 20, "The third group cannot be reached");
        let before = all(room.desk().get_ticked());
        if room.desk().get_group() == 2 {
            room.press(&[], " ");
            assert_ne!(all(room.desk().get_ticked()), before);
        }
    }
    room.press(&[], Key::Tab);
    room.press(&[], Key::Return);
    assert_eq!(all(room.desk().get_cleaned()), [true; 3]);
    room.press(&[], Key::RightArrow);
    assert_eq!(room.desk().get_page(), 3, "The keyboard is not lost with the button");
}

#[test]
fn the_archive_opens_and_packs_again() {
    let room = Room::new(420, 480);
    show(&room.ui, false);
    room.desk().invoke_turn_to(3);
    room.turn();
    assert!(!room.desk().get_inside());
    for _ in 0..2 {
        // Before Next in the order of Tab.
        room.press(&[Key::Shift], Key::Tab);
        room.press(&[Key::Shift], Key::Tab);
        room.press(&[], Key::Return);
        assert!(room.desk().get_inside() && room.desk().get_tried().row_data(3).unwrap());
        room.press(&[], Key::Return);
        room.wait("the archive to close", |desk| !desk.get_inside());
        room.rest(Duration::from_millis(1900));
        assert!(!room.desk().get_inside(), "It stays closed after a touch");
        room.desk().invoke_turn_to(2);
        room.turn();
        room.desk().invoke_turn_to(3);
        room.turn();
    }
}

#[test]
fn an_example_does_not_play_under_the_keyboard() {
    let room = Room::new(420, 480);
    show(&room.ui, false);
    room.desk().invoke_turn_to(3);
    room.turn();
    room.press(&[Key::Shift], Key::Tab);
    room.press(&[Key::Shift], Key::Tab);
    room.rest(Duration::from_millis(1900));
    assert!(!room.desk().get_inside());
    room.press(&[], Key::Return);
    assert!(room.desk().get_inside());
}

fn sides(desk: &TourDesk) -> [Vec<String>; 2] {
    [desk.get_left(), desk.get_right()].map(|side| side.iter().map(|file| file.name.into()).collect())
}

#[test]
fn a_file_moves_with_keys_and_comes_back() {
    let room = Room::calm(1180, 760);
    room.desk().set_undo_key("Ctrl+Z".into());
    show(&room.ui, false);
    room.desk().invoke_turn_to(4);
    room.turn();
    // Without motion the finished example shows the first file on the other side.
    assert_eq!(sides(&room.desk()), [vec!["Boat trip.mp4", "Hotel.pdf"], vec!["Beach.jpg", "Lake sunset.jpg"]]);
    assert!(!room.desk().get_tried().row_data(4).unwrap());
    room.press(&[Key::Control], "z");
    let start = [vec!["Lake sunset.jpg", "Boat trip.mp4", "Hotel.pdf"], vec!["Beach.jpg"]];
    assert_eq!(sides(&room.desk()), start);
    assert_eq!(room.desk().get_notice(), "Move undone");
    room.press(&[Key::Control], "z");
    assert_eq!(sides(&room.desk()), start, "There is one step");

    let mut presses = 0;
    while room.desk().get_pane() != 0 {
        room.press(&[], Key::Tab);
        presses += 1;
        assert!(presses < 20, "The files cannot be reached");
    }
    room.press(&[], Key::DownArrow);
    room.press(&[], Key::Return);
    assert_eq!(sides(&room.desk()), [vec!["Lake sunset.jpg", "Hotel.pdf"], vec!["Beach.jpg", "Boat trip.mp4"]]);
    assert_eq!(room.desk().get_notice(), "Boat trip.mp4 moved");
    assert!(room.desk().get_tried().row_data(4).unwrap());
    // The keyboard stays in the pane, also when it is empty.
    for _ in 0..4 {
        room.press(&[], Key::Return);
    }
    assert_eq!(sides(&room.desk())[0].len(), 0);
    room.press(&[], Key::RightArrow);
    assert_eq!(room.desk().get_page(), 5);
}

#[test]
fn a_file_is_dragged_across() {
    // In a still window nothing moves by itself in between.
    let room = Room::calm(1180, 760);
    show(&room.ui, false);
    room.desk().invoke_turn_to(4);
    room.turn();
    room.desk().invoke_undo();
    room.turn();
    // The first pane is in the left half of the stage.
    let grab = || {
        let mut y = 220.;
        while room.desk().get_held().is_empty() {
            assert!(y < 560., "No file can be taken");
            room.down(540., y);
            room.point(560., y + 4.);
            if room.desk().get_held().is_empty() {
                room.up(560., y + 4.);
            }
            y += 8.;
        }
    };
    let count = || sides(&room.desk()).map(|side| side.len());
    grab();
    room.shot("drag");
    let name = room.desk().get_held();
    room.up(400., 640.);
    assert_eq!((count(), room.desk().get_held().as_str()), ([3, 1], ""), "Dropped nowhere");
    grab();
    room.press(&[], Key::Escape);
    assert_eq!(room.desk().get_held(), "");
    assert!(room.desk().get_open(), "Escape lets go of the file first");
    room.up(900., 300.);
    assert_eq!(count(), [3, 1]);
    grab();
    room.point(900., 300.);
    room.up(900., 300.);
    assert_eq!(count(), [2, 2]);
    assert!(sides(&room.desk())[1].contains(&name.to_string()) && room.desk().get_tried().row_data(4).unwrap());
}

#[test]
fn every_scene_can_be_chosen() {
    let room = Room::calm(1180, 760);
    show(&room.ui, false);
    room.desk().invoke_turn_to(5);
    room.turn();
    let mut seen = std::collections::BTreeSet::new();
    // From Next over Back to the last of the six.
    room.press(&[Key::Shift], Key::Tab);
    for _ in 0..6 {
        room.press(&[Key::Shift], Key::Tab);
        room.press(&[], " ");
        assert_eq!((room.desk().get_open(), room.desk().get_page()), (true, 5));
        seen.insert(room.desk().get_scene());
    }
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), [0, 1, 2, 3, 4, 5]);
}

#[test]
fn the_tour_touches_nothing_real() {
    let room = Room::calm(1180, 760);
    let calls = Rc::new(std::cell::Cell::new(0));
    let count = || {
        let calls = calls.clone();
        move || calls.set(calls.get() + 1)
    };
    let (search, file, result, clean, move_to) = (count(), count(), count(), count(), count());
    room.ui.on_search_requested(move |_, _| search());
    room.ui.on_file_command(move |_| file());
    room.ui.on_result_command(move |_| result());
    room.ui.global::<SettingsDesk>().on_clean_up(clean);
    room.ui.on_enter_address(move |_| move_to());
    show(&room.ui, false);
    room.turn();
    room.write("sunset photos");
    let desk = room.desk();
    desk.invoke_turn_to(1);
    room.turn();
    room.press(&[], " ");
    desk.invoke_turn_to(2);
    desk.invoke_clean();
    desk.invoke_turn_to(3);
    desk.set_inside(true);
    desk.invoke_turn_to(4);
    desk.invoke_move_file(0, 0);
    desk.invoke_undo();
    desk.invoke_turn_to(5);
    desk.set_scene(3);
    room.turn();
    room.press(&[], Key::Escape);
    room.rest(Duration::from_millis(200));
    assert_eq!(calls.get(), 0);
    // Only that the tour was seen is remembered.
    let kept: Vec<_> = std::fs::read_dir(room.folder.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert!(kept.iter().all(|name| name.to_string_lossy().starts_with("appearance.toml")), "{kept:?}");
}

#[test]
fn every_page_draws_in_every_size() {
    let room = Room::calm(1180, 760);
    room.desk().set_undo_key("Ctrl+Z".into());
    for (theme, look) in [(2, "dark"), (1, "light")] {
        room.ui.global::<SettingsDesk>().invoke_choose_theme(theme);
        for (width, height, size) in [(1180, 760, 0), (420, 360, 0), (420, 480, 0), (1180, 760, 3)] {
            room.window.set_size(PhysicalSize::new(width, height));
            room.ui.global::<SettingsDesk>().invoke_choose_text_size(size);
            show(&room.ui, false);
            for page in 0..6 {
                room.desk().invoke_turn_to(page);
                room.shot(&format!("{look}-{width}x{height}-{size}-page{}", page + 1));
            }
        }
    }
}

/// Slint takes one window for each thread.
fn alone(test: impl FnOnce() + Send) {
    std::thread::scope(|scope| {
        if let Err(problem) = scope.spawn(test).join() {
            std::panic::resume_unwind(problem);
        }
    });
}

#[test]
fn the_first_start_decides_once() {
    assert_eq!(first_start(false, false, true), First::Tour { asks: true });
    // Folders already open in Velocity.
    assert_eq!(first_start(false, false, false), First::Tour { asks: false });
    // Velocity was closed in the middle of the tour.
    assert_eq!(first_start(true, false, true), First::Question);
    assert_eq!(first_start(true, false, false), First::Nothing);
    for toured in [false, true] {
        for can_ask in [false, true] {
            assert_eq!(first_start(toured, true, can_ask), First::Nothing);
        }
    }
}

#[test]
fn only_the_very_first_window_fills_the_screen() {
    for (first, fills) in [(First::Tour { asks: true }, true), (First::Tour { asks: false }, true), (First::Question, false), (First::Nothing, false)] {
        alone(move || {
            let room = Room::calm(1180, 760);
            make_room(&room.ui, &first);
            assert_eq!(room.ui.window().is_maximized(), fills, "{first:?}");
        });
    }
}

#[test]
fn leaving_the_tour_leads_to_the_right_place() {
    // On the first page Enter is Next, so Skip is pressed with the pointer. On the last page Enter is Done.
    for (way, asks) in [("skip", true), ("done", true), ("escape", true), ("skip", false), ("done", false), ("escape", false)] {
        alone(|| {
        let room = Room::calm(1180, 760);
        let question = room.ui.global::<WelcomeDesk>();
        assert!(!options::toured());
        show(&room.ui, asks);
        assert!(options::toured() && !options::welcomed(), "Closing Velocity now does not bring the tour again");
        room.turn();
        match way {
            "skip" => {
                // The card is 940 x 560 in the middle, and Skip is in its corner.
                room.down(1025., 125.);
                room.up(1025., 125.);
            }
            "done" => {
                room.desk().invoke_turn_to(5);
                room.turn();
                room.press(&[], Key::Return);
            }
            _ => room.press(&[], Key::Escape),
        }
        assert!(!room.desk().get_open(), "{way} {asks}");
        assert_eq!(question.get_open(), asks, "{way} {asks}");
        assert!(!options::welcomed(), "{way} {asks}: leaving the tour is no answer");
        if question.get_open() {
            room.window.dispatch_event(WindowEvent::KeyPressRepeated { text: Key::Escape.into() });
            room.turn();
            assert!(question.get_open(), "An Escape that is still held is no answer");
            room.press(&[], "x");
            assert_eq!(room.ui.get_query_text(), "", "The question has the keyboard");
            room.press(&[], Key::Escape);
            assert!(!question.get_open() && options::welcomed());
        }
        room.press(&[], "x");
        assert_eq!(room.ui.get_query_text(), "x", "{way} {asks}: the search box has the keyboard again");
        });
    }
}

#[test]
fn a_folder_from_outside_closes_the_tour() {
    let room = Room::calm(1180, 760);
    show(&room.ui, true);
    room.turn();
    close(&room.ui);
    room.turn();
    assert!(!room.desk().get_open() && !room.ui.global::<WelcomeDesk>().get_open());
    assert!(!options::welcomed() && options::toured(), "The next start asks and does not repeat the tour");
    // The question makes room as well, answered or not.
    let question = room.ui.global::<WelcomeDesk>();
    for done in [false, true] {
        question.set_done(done);
        question.set_open(true);
        room.turn();
        close(&room.ui);
        room.turn();
        assert!(!question.get_open() && !question.get_done() && !options::welcomed());
    }
}

#[test]
fn carrying_the_folder_changes_no_setting() {
    // In a still window the folder rests in the left picture.
    let room = Room::calm(1180, 760);
    let question = room.ui.global::<WelcomeDesk>();
    let folders = room.ui.global::<SettingsDesk>().get_folders();
    question.set_open(true);
    room.turn();
    room.shot("card-still");
    let carry = |x: f32, y: f32| {
        room.down(512., 235.);
        room.point(560., 235.);
        room.up(x, y);
    };
    carry(440., 210.);
    assert!(!question.get_carried(), "Dropped beside the window it goes back");
    carry(608., 210.);
    assert!(!question.get_carried(), "13px before the window is too far");
    room.down(400., 300.);
    room.up(690., 210.);
    assert!(!question.get_carried(), "Without the folder nothing arrives");
    carry(690., 210.);
    assert!(question.get_carried(), "Dropped on the window of Velocity it is inside");
    room.shot("card-carried");
    assert!(!question.get_done() && !options::welcomed());
    assert_eq!(room.ui.global::<SettingsDesk>().get_folders(), folders);
    room.press(&[], Key::Escape);
    assert!(!question.get_open() && options::welcomed(), "Escape still means not now");
    assert!(!question.get_carried() && !question.get_from_tour());
}

#[test]
fn the_question_keeps_its_buttons_in_a_small_window() {
    // The place of "Not now".
    for (width, height, size, x, y) in [(420, 360, 0, 214., 315.), (420, 360, 3, 153., 316.), (560, 480, 0, 334., 358.)] {
        alone(|| {
            let room = Room::calm(width, height);
            room.ui.global::<SettingsDesk>().invoke_choose_text_size(size);
            let question = room.ui.global::<WelcomeDesk>();
            question.set_open(true);
            room.turn();
            room.shot(&format!("card-{width}-{height}-{size}"));
            room.down(x, y);
            room.up(x, y);
            assert!(!question.get_open() && options::welcomed(), "{width} x {height}, text {size}: Not now is out of reach");
        });
    }
}

#[test]
fn after_the_tour_the_card_folds_down() {
    let room = Room::new(1180, 760);
    // The card of the tour covers this place, and the smaller card does not.
    let covered = || {
        let size = room.window.size();
        let pixel = room.draw()[(400 * size.width + 135) as usize];
        pixel.r as u32 + pixel.g as u32 + pixel.b as u32
    };
    show(&room.ui, true);
    room.turn();
    room.press(&[], Key::RightArrow);
    room.rest(Duration::from_millis(700));
    let tour = covered();
    room.desk().invoke_leave();
    room.draw();
    let first = covered();
    room.rest(Duration::from_millis(900));
    let after = covered();
    assert!(tour > after + 20 && first > after + 20, "tour {tour}, first {first}, after {after}");
    room.press(&[], Key::Escape);
    room.rest(Duration::from_millis(600));
    assert!(!room.window.has_active_animations());
}

#[test]
fn current_users_get_one_line_on_home() {
    alone(|| {
        let room = Room::with(1180, 760, "welcomed = true");
        assert!(room.desk().get_offered() && !room.desk().get_open());
        room.ui.set_native_backend(true);
        room.shot("home-line");
        room.desk().invoke_offer(false);
        room.turn();
        room.shot("home");
        assert!(!room.desk().get_offered() && !room.desk().get_open() && options::toured());
        let path = room.folder.path().join("appearance.toml");
        room.wait("the saved choice", |_| std::fs::read_to_string(&path).is_ok_and(|text| text.contains("toured = true")));
    });
    alone(|| {
        let room = Room::with(1180, 760, "welcomed = true");
        room.desk().invoke_offer(true);
        room.turn();
        assert!(room.desk().get_open() && !room.desk().get_asks() && !room.desk().get_offered() && options::toured());
    });
    for (width, height, shown) in [(1180, 760, true), (1120, 700, true), (420, 360, false), (1180, 560, false)] {
        alone(|| {
            let room = Room::with(width, height, "welcomed = true");
            room.ui.set_native_backend(true);
            // Without the blinking cursor of the search box.
            room.window.dispatch_event(WindowEvent::WindowActiveChanged(false));
            room.rest(Duration::from_millis(300));
            let offered = room.draw();
            assert!(room.desk().get_offered());
            room.desk().set_offered(false);
            room.turn();
            let plain = room.draw();
            assert_eq!(offered != plain, shown, "{width} x {height}");
            // The line sits beside the heading. Everything else on Home stays where it was.
            let changed: Vec<_> = (0..height as usize).filter(|row| {
                let row = row * width as usize..(row + 1) * width as usize;
                offered[row.clone()] != plain[row]
            }).collect();
            assert!(changed.last().unwrap_or(&0) - changed.first().unwrap_or(&0) < 60, "{width} x {height}: {changed:?}");
        });
    }
    for saved in ["", "welcomed = true\ntoured = true"] {
        alone(|| assert!(!Room::with(1180, 760, saved).desk().get_offered(), "New people get the tour itself"));
    }
}

#[test]
fn settings_and_the_command_list_open_the_tour() {
    let room = Room::calm(1180, 760);
    room.ui.global::<SettingsDesk>().invoke_tour();
    room.turn();
    assert!(room.desk().get_open() && !room.desk().get_asks() && !room.desk().get_opening());
    room.press(&[], Key::Escape);
    assert!(!room.desk().get_open() && !options::welcomed() && !room.ui.global::<WelcomeDesk>().get_open());
}

#[test]
fn the_command_list_hands_the_keyboard_to_the_tour() {
    use crate::{commands, CommandState};
    for browsing in [false, true] {
        alone(|| {
            let room = Room::calm(1180, 760);
            commands::wire(&room.ui, commands::Commands::new(None), |_| Default::default(), |ui, target| {
                assert!(matches!(target, commands::Target::Action(commands::Action::Tour)));
                ui.global::<SettingsDesk>().invoke_tour();
            });
            if browsing {
                room.ui.invoke_begin_browsing();
            }
            room.turn();
            room.ui.global::<CommandState>().invoke_show(0);
            room.turn();
            room.write("show the tour");
            room.press(&[], Key::Return);
            assert!(room.desk().get_open(), "The command opens the tour");
            room.press(&[], "x");
            assert_eq!((room.desk().get_query().as_str(), room.ui.get_query_text().as_str()), ("x", ""), "browsing {browsing}");
            room.press(&[], Key::Escape);
            assert!(!room.desk().get_open());
        });
    }
}

#[test]
fn enter_pressed_too_often_does_not_say_yes() {
    let room = Room::calm(1180, 760);
    let answers = Rc::new(std::cell::Cell::new(0));
    // The real answer would change the settings of Windows.
    room.ui.global::<WelcomeDesk>().on_answer({
        let answers = answers.clone();
        move |_| answers.set(answers.get() + 1)
    });
    show(&room.ui, true);
    room.desk().invoke_turn_to(3);
    room.turn();
    for _ in 0..8 {
        room.press(&[], Key::Return);
        room.press(&[], " ");
    }
    assert!(!room.desk().get_open() && room.ui.global::<WelcomeDesk>().get_open());
    assert_eq!(answers.get(), 0);
}

#[test]
fn the_question_keeps_the_keyboard() {
    let room = Room::calm(1180, 760);
    let question = room.ui.global::<WelcomeDesk>();
    question.set_open(true);
    room.turn();
    // The window comes to the front, or a list arrives.
    room.ui.invoke_focus_search();
    room.press(&[], "x");
    room.ui.invoke_focus_list();
    room.press(&[], "x");
    assert_eq!(room.ui.get_query_text(), "");
    room.press(&[], Key::Escape);
    assert!(!question.get_open() && options::welcomed());
    room.press(&[], "x");
    assert_eq!(room.ui.get_query_text(), "x");
}

#[test]
fn an_interrupted_drag_lets_go() {
    let right = |room: &Room, x, y| {
        let position = LogicalPosition::new(x, y);
        room.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Right });
        room.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Right });
        room.turn();
    };
    alone(|| {
        let room = Room::calm(1180, 760);
        let question = room.ui.global::<WelcomeDesk>();
        question.set_open(true);
        room.turn();
        room.down(512., 235.);
        room.point(690., 210.);
        room.press(&[], Key::Escape);
        assert!(question.get_open() && !options::welcomed(), "The first Escape only lets go of the folder");
        room.up(690., 210.);
        assert!(!question.get_carried());
        room.down(512., 235.);
        room.point(690., 210.);
        right(&room, 690., 210.);
        room.up(690., 210.);
        assert!(!question.get_carried(), "Another button lets go");
        room.press(&[], Key::Escape);
        assert!(!question.get_open() && options::welcomed());
    });
    alone(|| {
        let room = Room::calm(1180, 760);
        show(&room.ui, false);
        room.desk().invoke_turn_to(4);
        room.turn();
        let before = all(room.desk().get_left()).len();
        // The first file on the left, to the folder on the right.
        room.down(620., 265.);
        room.point(900., 300.);
        assert_ne!(room.desk().get_held(), "", "The file is taken");
        right(&room, 900., 300.);
        room.up(900., 300.);
        assert_eq!((room.desk().get_held().as_str(), all(room.desk().get_left()).len()), ("", before));
    });
}

#[test]
fn settings_place_and_remove_the_icons() {
    let room = Room::with(1180, 760, "welcomed = true\ntoured = true");
    let places = room.folder.path().to_owned();
    for name in ["Start", "Desktop"] {
        std::fs::create_dir(places.join(name)).unwrap();
    }
    crate::app_icon::tests::ROOM.set(Some(places.clone()));
    let sheet = room.ui.global::<SettingsDesk>();
    sheet.invoke_show_page(4);
    room.turn();
    room.shot("settings-icons");
    assert!(!sheet.get_in_start_menu() && !sheet.get_on_desktop() && !options::has_icon());
    sheet.invoke_place_icon(true, true);
    assert!(!sheet.get_in_start_menu() && sheet.get_on_desktop() && !options::has_icon());
    sheet.invoke_place_icon(false, true);
    assert!(sheet.get_in_start_menu() && places.join("Start/Velocity.lnk").is_file() && options::has_icon());
    room.turn();
    room.shot("settings-icons-on");
    sheet.invoke_place_icon(false, false);
    assert!(!sheet.get_in_start_menu() && !places.join("Start/Velocity.lnk").exists() && options::has_icon(), "It does not come back by itself");
    // What goes wrong is said.
    std::fs::remove_dir(places.join("Start")).unwrap();
    sheet.invoke_place_icon(false, true);
    assert!(!sheet.get_in_start_menu() && sheet.get_problem().starts_with("The icon did not change."));
}

#[test]
fn the_ball_moves_while_it_flies_and_rests_with_the_window() {
    let room = Room::with(1180, 760, "welcomed = true\ntoured = true");
    let desk = room.ui.global::<crate::RecycleShotDesk>();
    let ticks = Rc::new(std::cell::Cell::new(0));
    let count = ticks.clone();
    desk.on_tick(move || count.set(count.get() + 1));
    let watch = || {
        let (start, before) = (Instant::now(), ticks.get());
        let mut turns = 0;
        while start.elapsed() < Duration::from_millis(600) {
            room.turn();
            turns += 1;
            std::thread::sleep(Duration::from_millis(5));
        }
        (ticks.get() - before, turns)
    };
    desk.set_selection("Holiday plan.pdf, Lake sunset.jpg".into());
    desk.set_message("Pull the page back and let go.".into());
    desk.set_category("pdf".into());
    desk.set_count(2);
    desk.set_guide(slint::ModelRc::new(slint::VecModel::from((0..11).map(|i| crate::CourtPoint { x: 118. + i as f32 * 8., y: 155. - i as f32 * 21. + (i * i) as f32 * 1.3 }).collect::<Vec<_>>())));
    desk.set_target(65);
    desk.set_bin_x(251.);
    desk.set_aim(35.);
    desk.set_ready(true);
    desk.set_open(true);
    assert_eq!(watch().0, 0, "Nothing runs while the ball rests");
    room.shot("shot-ready");
    desk.set_crumpled(true);
    desk.set_flying(true);
    for (name, x, y, turn) in [("shot-air", 190., 60., 130.), ("shot-in", 251., 160., 200.)] {
        // Animations count from the last look at the clock, and saving a picture can take longer than the burst.
        slint::platform::update_timers_and_animations();
        desk.set_scored(name == "shot-in");
        desk.set_cheer("Swish!".into());
        if name == "shot-in" {
            // The burst once jumped to its end, because nothing had watched its animation before.
            slint::platform::update_timers_and_animations();
            let first = room.draw();
            watch();
            watch();
            assert!(first != room.draw(), "The burst starts where it ends");
        }
        desk.set_ball_x(x);
        desk.set_ball_y(y);
        desk.set_ball_turn(turn);
        let (ran, turns) = watch();
        assert!(ran > 0, "{turns} turns without a tick");
        eprintln!("{ran} ticks in {turns} turns");
        room.shot(name);
    }
    room.ui.global::<Theme>().set_windows_reduce_motion(true);
    room.turn();
    assert_eq!(watch().0, 0, "Nothing flies with reduced motion");
    room.shot("shot-calm");
    room.ui.global::<Theme>().set_windows_reduce_motion(false);
    desk.set_flying(false);
    desk.set_scored(false);
    desk.set_crumpled(false);
    room.ui.global::<Theme>().set_dark(false);
    room.turn();
    watch();
    room.shot("shot-light");
    desk.set_open(false);
    room.turn();
    assert_eq!(watch().0, 0, "Nothing runs behind a closed sheet");
}
