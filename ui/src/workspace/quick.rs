//! The small window for work that was started in File Explorer. It belongs to Velocity when that is running,
//! and otherwise to a process of its own that ends with the work.
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use slint::{ComponentHandle, Timer, TimerMode};
use tokio::{net::windows::named_pipe::NamedPipeServer, runtime::Handle, sync::mpsc};
use velocity_core::config::{Config, SearchPlacement};
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, SetForegroundWindow, SystemParametersInfoW, SPI_GETSCREENREADER},
};

use super::{
    compress,
    queue::{Finished, Kind, Phase, Queue, Report, Request},
    transfers::{act, paint_jobs, unpacking},
    Browser,
};
use crate::{
    archives::{supports, unpack::Shape, Secret},
    desktop_appearance::{self, Appearance},
    explorer_menu::{courier, Order, Verb},
    options::{self, Look},
    window_placement, FileDesk, JobsWindow, PackDialog, Theme, WorkspaceWindow,
};

/// How long a result without problems stays on the screen.
const LINGER: Duration = Duration::from_secs(4);
const JOBS: (f32, f32) = (500., 270.);
const DIALOG: (f32, f32) = (590., 520.);

thread_local! {
    static LOOK: Cell<Option<Appearance>> = const { Cell::new(None) };
    static DESK: RefCell<Option<Rc<Desk>>> = const { RefCell::new(None) };
}

pub(crate) fn apply_appearance(appearance: Appearance) {
    LOOK.set(Some(appearance));
    DESK.with_borrow(|desk| {
        if let Some(desk) = desk {
            appearance.apply(&desk.ui.global::<Theme>());
        }
    });
}

struct Desk {
    ui: JobsWindow,
    queue: Arc<Queue>,
    runtime: Handle,
    report: Arc<Report>,
    /// The jobs that this window shows.
    mine: RefCell<Vec<i32>>,
    /// What the open dialog will compress, and where to.
    packing: RefCell<(Vec<PathBuf>, PathBuf)>,
    /// Orders that wait for the dialog.
    later: RefCell<VecDeque<Vec<PathBuf>>>,
    /// The process ends with this window.
    alone: bool,
    closing: Cell<bool>,
    calm: Cell<Option<Instant>>,
    clock: Timer,
}

impl Desk {
    fn new(queue: Arc<Queue>, runtime: Handle, report: Arc<Report>, alone: bool) -> Result<Rc<Self>> {
        let desk = Rc::new(Self {
            ui: JobsWindow::new()?,
            queue,
            runtime,
            report,
            mine: RefCell::default(),
            packing: RefCell::default(),
            later: RefCell::default(),
            alone,
            closing: Cell::new(false),
            calm: Cell::new(None),
            clock: Timer::default(),
        });
        if let Some(look) = LOOK.get() {
            look.apply(&desk.ui.global::<Theme>());
        }
        desk.wire();
        #[cfg(feature = "desktop-acceptance")]
        crate::desktop_acceptance::watch_jobs(&desk.ui);
        Ok(desk)
    }

    fn wire(self: &Rc<Self>) {
        let files = self.ui.global::<FileDesk>();
        let desk = Rc::downgrade(self);
        files.on_transfer_action(move |id, action| {
            let Some(desk) = desk.upgrade() else { return };
            if !act(&desk.queue, id, action) {
                match action {
                    7 => desk.reveal(id),
                    9 => {
                        if let Some(request) = desk.queue.originals(id) {
                            desk.start(request);
                        }
                    }
                    _ => {}
                }
            }
            desk.queue.pump(&desk.runtime, &desk.report);
            desk.watch();
        });
        let desk = Rc::downgrade(self);
        files.on_conflict_answer(move |id, step, action, name, all| {
            let Some(desk) = desk.upgrade() else { return "".into() };
            match desk.queue.decide_item(id, step, action, &name, all) {
                Ok(()) => {
                    desk.queue.pump(&desk.runtime, &desk.report);
                    desk.watch();
                    "".into()
                }
                Err(error) => error.into(),
            }
        });
        let desk = Rc::downgrade(self);
        files.on_transfer_unlock(move |id, password| {
            if let Some(desk) = desk.upgrade() {
                desk.queue.unlock(id, Secret::new(&password));
                desk.watch();
            }
        });
        let desk = Rc::downgrade(self);
        files.on_answer(move |stop| {
            let Some(desk) = desk.upgrade() else { return };
            desk.ui.global::<FileDesk>().set_question("".into());
            if stop {
                for id in desk.mine.borrow().iter() {
                    desk.queue.cancel(*id);
                }
                desk.close();
            }
        });
        let desk = Rc::downgrade(self);
        self.ui.on_leave(move || {
            if let Some(desk) = desk.upgrade() {
                desk.leave();
            }
        });
        let desk = Rc::downgrade(self);
        self.ui.window().on_close_requested(move || {
            if let Some(desk) = desk.upgrade() {
                desk.leave();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });

        let dialog = self.ui.global::<PackDialog>();
        let desk = Rc::downgrade(self);
        dialog.on_choose_place(move || {
            let Some(desk) = desk.upgrade() else { return };
            let pending = Rc::downgrade(&desk);
            crate::folder_setup::pick(&desk.ui, "Choose where to save the archive", true, move |ui, result| {
                let Some(desk) = pending.upgrade() else { return };
                match result {
                    Ok(Some(folder)) => {
                        ui.global::<PackDialog>().set_place(folder.display().to_string().into());
                        desk.packing.borrow_mut().1 = folder;
                    }
                    Ok(None) => {}
                    Err(error) => ui.global::<PackDialog>().set_problem(error.into()),
                }
            });
        });
        let desk = Rc::downgrade(self);
        dialog.on_create(move || {
            let Some(desk) = desk.upgrade() else { return false };
            let Some(recipe) = compress::recipe(&desk.ui.global::<PackDialog>()) else { return false };
            let (paths, folder) = desk.packing.take();
            desk.start(compress::packing(paths, folder, recipe));
            desk.next_dialog();
            true
        });
        let desk = Rc::downgrade(self);
        dialog.on_dismissed(move || {
            let Some(desk) = desk.upgrade() else { return };
            desk.packing.take();
            compress::forget(&desk.ui.global::<PackDialog>());
            desk.next_dialog();
        });
    }

    /// False when the window is about to go, so that another one takes the order.
    fn take(self: &Rc<Self>, order: Order) -> bool {
        if self.closing.get() {
            return false;
        }
        let Order { verb, paths } = order;
        match verb {
            Verb::Smart | Verb::Folder => {
                // A mixed selection can bring other files along.
                let (archives, others): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| supports(path));
                let archives = if archives.is_empty() { others } else { archives };
                let shape = if verb == Verb::Smart { Shape::Smart } else { Shape::Folder };
                self.start(unpacking(archives, Kind::Extract(shape), Secret::default()));
            }
            Verb::Zip => {
                if let Some(request) = compress::zipping(paths) {
                    self.start(request);
                }
            }
            Verb::Open => return true,
            Verb::Options => {
                self.later.borrow_mut().push_back(paths);
                if !self.asking() {
                    self.next_dialog();
                }
            }
        }
        self.show();
        true
    }

    fn asking(&self) -> bool {
        self.ui.global::<PackDialog>().get_open()
    }

    fn next_dialog(self: &Rc<Self>) {
        // The dialog that calls this closes itself afterwards.
        let desk = Rc::downgrade(self);
        Timer::single_shot(Duration::ZERO, move || {
            let Some(desk) = desk.upgrade() else { return };
            let next = desk.later.borrow_mut().pop_front();
            if let Some((paths, folder)) = next.and_then(|paths| compress::place_for(&paths).map(|folder| (paths, folder))) {
                compress::ask(&desk.ui.global::<PackDialog>(), &paths, &folder);
                desk.packing.replace((paths, folder));
                desk.resize(DIALOG);
            } else if desk.mine.borrow().is_empty() {
                desk.close();
            } else {
                desk.resize(JOBS);
            }
        });
    }

    fn resize(&self, (width, height): (f32, f32)) {
        let scale = self.ui.global::<Theme>().get_text_scale();
        self.ui.window().set_size(slint::LogicalSize::new(width * scale, height * scale));
    }

    fn start(self: &Rc<Self>, request: Request) {
        let id = self.queue.add(request, &self.runtime, self.report.clone());
        self.mine.borrow_mut().push(id);
        self.watch();
    }

    fn show(self: &Rc<Self>) {
        let foreground = window_placement::foreground_window();
        let new = !self.ui.window().is_visible();
        if self.ui.show().is_err() {
            return;
        }
        if new {
            self.resize(if self.asking() || !self.later.borrow().is_empty() { DIALOG } else { JOBS });
            window_placement::position(self.ui.window(), foreground, SearchPlacement::ActiveMonitor);
        }
        if let Some(window) = window_placement::window_handle(self.ui.window()) {
            unsafe { SetForegroundWindow(window) };
        }
        self.watch();
    }

    fn paint(&self) {
        let mine = self.mine.borrow();
        paint_jobs(&self.ui.global::<FileDesk>(), &self.queue, |id| mine.contains(&id));
    }

    /// Repaints while the window is open, and closes it when everything went well.
    fn watch(self: &Rc<Self>) {
        self.calm.set(None);
        self.ui.set_leaving(false);
        self.paint();
        let desk = Rc::downgrade(self);
        self.clock.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            if let Some(desk) = desk.upgrade() {
                desk.tick();
            }
        });
    }

    fn tick(self: &Rc<Self>) {
        self.queue.sample();
        self.paint();
        let mine = self.mine.borrow().clone();
        let fine = self.queue.read(|jobs| {
            jobs.iter().filter(|job| mine.contains(&job.id)).all(|job| matches!(job.phase, Phase::Done | Phase::Canceled))
        });
        let calm = fine && !mine.is_empty() && !self.asking() && self.later.borrow().is_empty() && !busy_reading(&self.ui);
        self.ui.set_leaving(calm);
        if !calm {
            self.calm.set(None);
            return;
        }
        let since = self.calm.get().unwrap_or_else(Instant::now);
        self.calm.set(Some(since));
        if since.elapsed() >= LINGER {
            self.close();
        }
    }

    fn working(&self) -> bool {
        let mine = self.mine.borrow();
        self.queue.read(|jobs| jobs.iter().any(|job| mine.contains(&job.id) && !job.phase.finished()))
    }

    /// The user closes the window.
    fn leave(&self) {
        // In Velocity the work goes on and stays visible in Transfers.
        if self.alone && self.working() {
            let files = self.ui.global::<FileDesk>();
            files.set_question_button("Stop and close".into());
            files.set_question("Velocity is still working. Stop it and close? Finished files stay.".into());
        } else {
            self.close();
        }
    }

    fn close(&self) {
        self.clock.stop();
        self.calm.set(None);
        self.later.borrow_mut().clear();
        self.packing.take();
        compress::forget(&self.ui.global::<PackDialog>());
        self.ui.global::<PackDialog>().set_open(false);
        self.mine.borrow_mut().clear();
        let _ = self.ui.hide();
        if self.alone {
            self.closing.set(true);
            let _ = slint::quit_event_loop();
        }
    }

    /// The folder opens in File Explorer, where the user came from, unless folders belong to Velocity.
    fn reveal(&self, id: i32) {
        if let Some(folder) = self.queue.folder(id) {
            let started = match crate::default_explorer::browser() {
                Some(velocity) => std::process::Command::new(velocity).arg(crate::default_explorer::BROWSE).arg(folder).spawn().map_err(Into::into),
                None => crate::integration::Handoff::Browse(Some(folder)).explorer().and_then(|mut explorer| Ok(explorer.spawn()?)),
            };
            if let Err(error) = started {
                tracing::warn!(%error, "Could not show the folder");
            }
        }
    }
}

/// Somebody points at the window, or a screen reader may still be reading it.
fn busy_reading(ui: &JobsWindow) -> bool {
    let Some(window) = window_placement::window_handle(ui.window()) else { return false };
    let (mut point, mut area, mut reader) = (POINT::default(), RECT::default(), 0i32);
    unsafe {
        SystemParametersInfoW(SPI_GETSCREENREADER, 0, (&mut reader as *mut i32).cast(), 0);
        GetCursorPos(&mut point);
        GetWindowRect(window, &mut area);
    }
    reader != 0 || (area.left..area.right).contains(&point.x) && (area.top..area.bottom).contains(&point.y)
}

fn listen(desk: impl Fn() -> Option<Rc<Desk>> + 'static, mut orders: mpsc::UnboundedReceiver<courier::Parcel>) {
    let _ = slint::spawn_local(async move {
        while let Some((order, taken)) = orders.recv().await {
            if desk().is_some_and(|desk| desk.take(order)) {
                let _ = taken.send(());
            }
        }
    });
}

impl Browser {
    /// Velocity does the work of the File Explorer menu for as long as it runs.
    pub(crate) fn take_orders(&self, ui: &WorkspaceWindow) {
        let Ok(name) = courier::address() else { return };
        let (send, orders) = mpsc::unbounded_channel();
        self.services.runtime.spawn(courier::host(name, send));
        let (browser, weak) = (self.clone(), ui.as_weak());
        listen(
            move || {
                let ui = weak.upgrade()?;
                let desk = DESK.with_borrow_mut(|desk| {
                    if desk.is_none() {
                        let queue = browser.services.transfers.queue.clone();
                        *desk = Desk::new(queue, browser.services.runtime.clone(), browser.report(&ui), false).ok();
                    }
                    desk.clone()
                })?;
                desk.ui.set_dark(ui.get_dark());
                browser.watch_transfers();
                Some(desk)
            },
            orders,
        );
    }
}

/// Runs without the rest of Velocity until the work is done and the window is closed.
pub(crate) fn run_alone(runtime: tokio::runtime::Runtime, name: String, door: NamedPipeServer, order: Order) -> Result<()> {
    let queue = Arc::new(Queue::default());
    let settle = queue.clone();
    let report: Arc<Report> = Arc::new(move |end: Finished| {
        let queue = settle.clone();
        let _ = slint::invoke_from_event_loop(move || queue.settle(end.id));
    });
    let desk = Desk::new(queue.clone(), runtime.handle().clone(), report, true)?;
    DESK.set(Some(desk.clone()));
    let theme = Config::load().map_or_else(|_| "system".into(), |config| config.ui.theme);
    let (theme, windows_accent) = options::saved_look(&theme);
    desk.ui.set_dark(theme.prefers_dark());
    desk.ui.global::<Theme>().set_windows_accent(windows_accent);
    let weak = desk.ui.as_weak();
    let _look = desktop_appearance::watch(move |look| {
        if let Some(ui) = weak.upgrade().filter(|_| theme == Look::System) {
            ui.set_dark(look.dark);
        }
        apply_appearance(look);
    });
    let (send, orders) = mpsc::unbounded_channel();
    runtime.spawn(async move { courier::serve(&name, door, send).await });
    let owner = Rc::downgrade(&desk);
    listen(move || owner.upgrade(), orders);
    desk.take(order);
    slint::run_event_loop_until_quit()?;
    queue.shut_down();
    DESK.set(None);
    // Do not wait for visitors who were turned away.
    runtime.shutdown_timeout(Duration::from_millis(500));
    Ok(())
}
