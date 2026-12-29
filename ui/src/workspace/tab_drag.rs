//! Tabs that are dragged: along their strip, onto the panes, and from one window to another.
use std::cell::{Cell, RefCell};

use slint::{ComponentHandle, LogicalPosition, ModelRc};

use super::{
    model::{self, Grip, Location, Spot},
    pane_label,
    panes::{self, Aim, Side, WHOLE},
    Browser,
};
use crate::{PaneArea, PaneLine, PaneTab, TabDesk, WorkspaceWindow};

thread_local! {
    /// What is on its way.
    static CARRIED: Cell<Option<Grip>> = const { Cell::new(None) };
    static WINDOWS: RefCell<Vec<(slint::Weak<WorkspaceWindow>, Browser)>> = const { RefCell::new(Vec::new()) };
}

/// Where the tab would go if it were let go now.
enum Target {
    Here(Spot),
    Window(WorkspaceWindow, Browser, Option<Spot>),
    New,
    Nowhere,
}

fn area([x, y, width, height]: panes::Area) -> PaneArea {
    PaneArea { x, y, width, height }
}

pub(super) fn paint_areas(ui: &WorkspaceWindow, tab: &model::Tab) {
    let desk = ui.global::<TabDesk>();
    let areas = tab.areas(ui.get_panes_in_rows());
    let lines = panes::lines(&areas).into_iter().map(|line| PaneLine { upright: line.upright, at: line.at, from: line.from, to: line.to }).collect();
    let areas = areas.into_iter().map(area).collect();
    desk.set_areas(crate::models::with_rows(desk.get_areas(), |model| crate::models::sync(model, areas, |_, _| true)));
    // The line that is dragged has to stay the same one.
    desk.set_lines(crate::models::with_rows(desk.get_lines(), |model| crate::models::sync(model, lines, |old: &PaneLine, new| old.upright == new.upright)));
}

pub(super) fn pane_tabs(shown: ModelRc<PaneTab>, pane: &model::Pane) -> ModelRc<PaneTab> {
    let next = pane
        .tabs()
        .map(|tab| {
            let (name, address) = pane_label(tab);
            PaneTab { id: tab.id() as i32, name: name.into(), address: address.into() }
        })
        .collect();
    crate::models::with_rows(shown, |model| crate::models::sync(model, next, |old: &PaneTab, new| old.id == new.id))
}

fn side_number(side: Side) -> i32 {
    Side::ALL.iter().position(|&one| one == side).unwrap_or(0) as i32
}

/// Takes every sign of the drag off a window.
fn clear(ui: &WorkspaceWindow) {
    let desk = ui.global::<TabDesk>();
    desk.set_dragging(false);
    desk.set_held(-1);
    calm(ui);
}

fn calm(ui: &WorkspaceWindow) {
    let desk = ui.global::<TabDesk>();
    desk.set_aimed(false);
    desk.set_guide(-1);
    desk.set_lit(-1);
    desk.set_rim(-1);
    desk.set_strip(-2);
}

/// Another window of Velocity below the pointer, and the place in it. None over other programs.
fn below_pointer(from: &WorkspaceWindow) -> Option<(WorkspaceWindow, Browser, LogicalPosition)> {
    use windows_sys::Win32::{
        Foundation::POINT,
        Graphics::Gdi::ScreenToClient,
        UI::WindowsAndMessaging::{GetAncestor, GetCursorPos, WindowFromPoint, GA_ROOT},
    };
    let own = crate::window_placement::window_handle(from.window())?;
    let mut at = POINT { x: 0, y: 0 };
    let below = unsafe {
        GetCursorPos(&mut at);
        GetAncestor(WindowFromPoint(at), GA_ROOT)
    };
    if below == own {
        return None;
    }
    WINDOWS.with_borrow(|windows| {
        windows.iter().find_map(|(ui, browser)| {
            let ui = ui.upgrade()?;
            let hwnd = crate::window_placement::window_handle(ui.window()).filter(|&hwnd| hwnd == below)?;
            // The search view has no tabs.
            if !ui.get_browsing() {
                return None;
            }
            unsafe { ScreenToClient(hwnd, &mut at) };
            let scale = ui.window().scale_factor();
            Some((ui, browser.clone(), LogicalPosition::new(at.x as f32 / scale, at.y as f32 / scale)))
        })
    })
}

impl Browser {
    pub(super) fn wire_tab_drag(&self, ui: &WorkspaceWindow) {
        WINDOWS.with_borrow_mut(|windows| {
            windows.retain(|(ui, _)| ui.upgrade().is_some());
            windows.push((ui.as_weak(), self.clone()));
        });
        let desk = ui.global::<TabDesk>();
        macro_rules! handle {
            ($event:ident, |$owner:ident, $window:ident $(, $arg:ident)*| $body:expr) => {{
                let ($owner, weak) = (self.clone(), ui.as_weak());
                desk.$event(move |$($arg),*| {
                    let Some($window) = weak.upgrade() else { return };
                    $body
                });
            }};
        }
        handle!(on_begin, |this, ui, slot, id, index, title| {
            let grip = if slot < 0 { Grip::Tab(id) } else { Grip::Pane { slot: slot as usize, index: index as usize } };
            this.begin_tab_drag(&ui, grip, id, title);
        });
        handle!(on_moved, |this, ui, x, y, copy| this.move_tab_drag(&ui, x, y, copy));
        handle!(on_finish, |this, ui, copy| this.finish_tab_drag(&ui, copy));
        handle!(on_cancel, |_this, ui| end(&ui));
        handle!(on_slide, |this, ui, line, to, _done| {
            this.edit(&ui, |state| state.slide(line.max(0) as usize, to));
            if let Some(tab) = this.state.lock().unwrap().active() {
                paint_areas(&ui, tab);
            }
        });
        handle!(on_tab_action, |this, ui, id, action| {
            this.edit(&ui, |state| state.close_others(id, action == 1));
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_pane_action, |this, ui, slot, index, action| this.pane_action(&ui, slot.max(0) as usize, index.max(0) as usize, action));
    }

    fn pane_action(&self, ui: &WorkspaceWindow, slot: usize, index: usize, action: i32) {
        let grip = Grip::Pane { slot, index };
        if action == 6 {
            self.send_to_new_window(ui, grip, false);
            return;
        }
        self.edit(ui, |state| match action {
            0 => state.show_in_pane(slot, index),
            1 => state.close_in_pane(slot, index),
            2 => {
                let location = state.active().and_then(|tab| Some(tab.panes.get(slot)?.view().location.clone()));
                state.add_to_pane(slot, location.unwrap_or(Location::Computer));
            }
            3 => state.close_pane(slot),
            4 => {
                state.drop_tab(grip, Spot::Strip(slot, index + 1), true, false);
            }
            5 => {
                let after = state.active + 1;
                state.drop_tab(grip, Spot::Top(after), false, false);
            }
            _ => {}
        });
        self.present(ui, None);
        ui.invoke_focus_list();
    }

    pub(super) fn split_beside(&self, ui: &WorkspaceWindow, below: bool) {
        let rows = ui.get_panes_in_rows();
        let side = if below { Side::Bottom } else { Side::Right };
        let done = self.edit(ui, |state| {
            let Some(tab) = state.active() else { return false };
            let (slot, grip) = (tab.active, if tab.split { Grip::Pane { slot: tab.active, index: tab.active().place.min(tab.active().behind.len()) } } else { Grip::Tab(tab.id) });
            state.drop_tab(grip, Spot::At(Aim::Beside(slot, side)), true, rows)
        });
        if done {
            self.present(ui, None);
            ui.invoke_focus_list();
        } else {
            ui.set_action_notice("There is room for four panes.".into());
        }
    }

    fn begin_tab_drag(&self, ui: &WorkspaceWindow, grip: Grip, id: i32, title: slint::SharedString) {
        let desk = ui.global::<TabDesk>();
        CARRIED.set(Some(grip));
        desk.set_title(title);
        desk.set_held(id);
        calm(ui);
        desk.set_dragging(true);
        // Escape has to reach the window.
        ui.invoke_focus_list();
    }

    /// The gap in a strip, or the place on the panes, that this point means in this window.
    fn spot_at(&self, ui: &WorkspaceWindow, x: f32, y: f32) -> Option<Spot> {
        let top = ui.invoke_top_spot(x, y);
        if top >= 0 {
            return Some(Spot::Top(top as usize));
        }
        let state = self.state.lock().unwrap();
        let tab = state.active()?;
        if tab.split {
            for slot in 0..tab.visible() {
                let gap = ui.invoke_pane_spot(slot as i32, x, y);
                if gap >= 0 {
                    return Some(Spot::Strip(slot, gap as usize));
                }
            }
        }
        // Too small for all of them, the window shows one pane. A place in it would mean something else.
        if ui.get_panes_compact() {
            return None;
        }
        let areas = tab.areas(ui.get_panes_in_rows());
        panes::aim(&areas, ui.get_pane_content_width(), ui.get_pane_content_height(), x - ui.get_panes_x(), y - ui.get_panes_y()).map(Spot::At)
    }

    /// Draws the buttons, the half that the tab would get, and the gap in a strip. Gives back a spot that can take the tab.
    fn show_spot(&self, ui: &WorkspaceWindow, grip: Option<Grip>, spot: Option<Spot>, x: f32, y: f32, copy: bool) -> Option<Spot> {
        let desk = ui.global::<TabDesk>();
        let rows = ui.get_panes_in_rows();
        let state = self.state.lock().unwrap();
        let tab = state.active()?;
        let areas = tab.areas(rows);
        let plan = |aim: Aim| match grip {
            Some(grip) => state.plan(grip, aim, copy, rows).is_some(),
            // From another window: there has to be room for one more.
            None => matches!(aim, Aim::Into(_)) || panes::cut(&areas, aim).is_some_and(|areas| areas.len() <= model::MAX_PANES),
        };
        let (wide, high) = (ui.get_pane_content_width(), ui.get_pane_content_height());
        let (left, top) = (x - ui.get_panes_x(), y - ui.get_panes_y());
        let inside = |area: &panes::Area| {
            left >= area[0] * wide && left < (area[0] + area[2]) * wide && top >= area[1] * high && top < (area[1] + area[3]) * high
        };
        let strip = matches!(spot, Some(Spot::Top(_) | Spot::Strip(..)));
        let below = areas.iter().position(inside).filter(|_| !strip && !ui.get_panes_compact());
        let sides = below.is_some_and(|slot| Side::ALL.into_iter().any(|side| plan(Aim::Beside(slot, side)) || plan(Aim::Along(side))));
        let middle = below.is_some_and(|slot| tab.split && plan(Aim::Into(slot)));
        desk.set_guide(below.filter(|_| sides || middle).map_or(-1, |slot| slot as i32));
        if let Some(slot) = below {
            desk.set_guide_area(area(areas[slot]));
        }
        desk.set_guide_sides(sides);
        desk.set_guide_middle(middle);
        let spot = spot.filter(|spot| match *spot {
            Spot::At(aim) => plan(aim),
            Spot::Strip(slot, _) => !matches!(grip, Some(Grip::Tab(id)) if id == tab.id) && slot < tab.visible(),
            Spot::Top(_) => true,
        });
        let (mut lit, mut rim, mut gap) = (-1, -1, (-2, 0));
        let goal = match spot {
            Some(Spot::At(Aim::Into(slot))) => { lit = 0; Some(areas[slot]) }
            Some(Spot::At(Aim::Beside(slot, side))) => { lit = side_number(side) + 1; Some(panes::half(areas[slot], side)) }
            Some(Spot::At(Aim::Along(side))) => { rim = side_number(side); Some(panes::half(WHOLE, side)) }
            Some(Spot::Top(to)) => { gap = (-1, to as i32); None }
            Some(Spot::Strip(slot, to)) => { gap = (slot as i32, to as i32); None }
            None => None,
        };
        desk.set_lit(lit);
        desk.set_rim(rim);
        desk.set_strip(gap.0);
        desk.set_gap(gap.1);
        desk.set_aimed(goal.is_some());
        if let Some(goal) = goal {
            desk.set_goal(area(goal));
        }
        spot
    }

    fn tab_target(&self, ui: &WorkspaceWindow, x: f32, y: f32, copy: bool) -> Target {
        let Some(grip) = CARRIED.get() else { return Target::Nowhere };
        let other = below_pointer(ui);
        let kept = other.as_ref().map(|(_, browser, _)| browser.detached);
        WINDOWS.with_borrow(|windows| {
            let left = windows.iter().filter(|(_, browser)| browser.detached != self.detached && Some(browser.detached) != kept);
            left.filter_map(|(window, _)| window.upgrade()).filter(|window| window.global::<TabDesk>().get_dragging()).for_each(|window| clear(&window));
        });
        if let Some((window, browser, at)) = other {
            calm(ui);
            let desk = window.global::<TabDesk>();
            desk.set_title(ui.global::<TabDesk>().get_title());
            desk.set_x(at.x);
            desk.set_y(at.y);
            desk.set_dragging(true);
            let spot = browser.spot_at(&window, at.x, at.y);
            let spot = browser.show_spot(&window, None, spot, at.x, at.y, copy);
            return Target::Window(window, browser, spot);
        }
        let size = ui.window().size().to_logical(ui.window().scale_factor());
        if x < 0. || y < 0. || x > size.width || y > size.height {
            calm(ui);
            // The only tab of a window is in a window of its own already.
            let alone = matches!(grip, Grip::Tab(_)) && self.state.lock().unwrap().tabs.len() < 2;
            return if copy || !alone { Target::New } else { Target::Nowhere };
        }
        let spot = self.spot_at(ui, x, y);
        self.show_spot(ui, Some(grip), spot, x, y, copy).map_or(Target::Nowhere, Target::Here)
    }

    fn move_tab_drag(&self, ui: &WorkspaceWindow, x: f32, y: f32, copy: bool) {
        let desk = ui.global::<TabDesk>();
        desk.set_x(x);
        desk.set_y(y);
        desk.set_copy(copy);
        let target = self.tab_target(ui, x, y, copy);
        let label = match &target {
            Target::Nowhere | Target::Window(_, _, None) => "Drop on a side or on a tab strip",
            Target::New if copy => "Copy to a new window",
            Target::New => "Move to a new window (Ctrl to copy)",
            _ if copy => "Copy",
            _ => "Move (Ctrl to copy)",
        };
        desk.set_label(label.into());
        if let Target::Window(window, ..) = &target {
            window.global::<TabDesk>().set_label(label.into());
        }
    }

    fn finish_tab_drag(&self, ui: &WorkspaceWindow, copy: bool) {
        let desk = ui.global::<TabDesk>();
        let target = self.tab_target(ui, desk.get_x(), desk.get_y(), copy);
        let grip = CARRIED.get();
        end(ui);
        let Some(grip) = grip else { return };
        let last = matches!(grip, Grip::Tab(_)) && self.state.lock().unwrap().tabs.len() < 2;
        // Its progress would go away together with the window.
        if last && !copy && matches!(target, Target::Window(..)) && ui.get_transfer_busy() {
            ui.set_action_notice("Files are still being copied or moved here. Move this tab when that is done.".into());
            return;
        }
        match target {
            Target::Here(spot) => {
                let rows = ui.get_panes_in_rows();
                if self.edit(ui, |state| state.drop_tab(grip, spot, copy, rows)) {
                    self.present(ui, None);
                }
                ui.invoke_focus_list();
            }
            Target::Window(window, browser, Some(spot)) => {
                let Some(tab) = self.edit(ui, |state| state.release(grip, copy)) else { return };
                let rows = window.get_panes_in_rows();
                browser.edit(&window, |state| state.take_in(tab, spot, rows));
                self.present(ui, None);
                browser.present(&window, None);
                crate::window_placement::raise(window.window());
                window.invoke_focus_list();
            }
            Target::New => {
                if let Some(window) = self.send_to_new_window(ui, grip, copy) {
                    place_at_pointer(&window);
                }
            }
            Target::Window(..) | Target::Nowhere => ui.invoke_focus_list(),
        }
    }
}

fn end(ui: &WorkspaceWindow) {
    CARRIED.set(None);
    clear(ui);
    WINDOWS.with_borrow(|windows| windows.iter().filter_map(|(window, _)| window.upgrade()).for_each(|window| clear(&window)));
}

/// The new window stands where the tab was let go, with its tabs below the pointer.
fn place_at_pointer(ui: &WorkspaceWindow) {
    let mut at = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut at) } == 0 {
        return;
    }
    let weak = ui.as_weak();
    // After the window found its first place and size.
    slint::Timer::single_shot(std::time::Duration::from_millis(90), move || {
        if let Some(ui) = weak.upgrade() {
            crate::window_placement::beside(ui.window(), at.x, at.y);
        }
    });
}
