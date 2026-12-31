//! Selecting with a box that is drawn over empty space.
use std::{cell::RefCell, collections::HashSet, ops::Range, path::PathBuf, rc::Rc};

use slint::{ComponentHandle, Model};

use super::{lines::Lines, model::Entry, status_text, Browser, Location, Pane, WorkspaceWindow};
use crate::{commands::Marks, BoxDesk, BoxReach};

/// What a box covers: whole lines in details, cells in a grid.
#[derive(Clone, Debug, Default, PartialEq)]
struct Reach {
    lines: Range<usize>,
    cells: Range<usize>,
    /// Where the rows are.
    layout: Rc<Lines>,
}

impl Reach {
    fn new(layout: &Rc<Lines>, at: &BoxReach) -> Self {
        let (height, tiled) = (at.line.max(1.), at.cell > 0.);
        // Around every tile there are a few pixels that belong to nothing.
        let space = if tiled { 5. } else { 0. };
        let top = |line: usize| layout.top(line, height, at.heading);
        let lines = bisect(layout.count(), |line| top(line) + height - space <= at.top)..bisect(layout.count(), |line| top(line) + space < at.bottom);
        let cells = if tiled {
            let columns = at.columns.max(1) as usize;
            let first = ((at.left + 1.) / at.cell).floor().max(0.) as usize;
            let end = ((at.right - 5.) / at.cell).ceil().max(0.) as usize;
            first.min(columns)..end.min(columns)
        } else {
            0..1
        };
        Self { lines, cells, layout: layout.clone() }
    }

    fn holds(&self, index: usize) -> bool {
        let (line, cell) = self.layout.place(index);
        self.lines.contains(&line) && self.cells.contains(&cell)
    }

    fn span(&self) -> Range<usize> {
        if self.cells.is_empty() { 0..0 } else { self.layout.rows(&self.lines) }
    }
}

/// How many of the first items pass, when all that pass come first.
pub(super) fn bisect(count: usize, passes: impl Fn(usize) -> bool) -> usize {
    let (mut low, mut high) = (0, count);
    while low < high {
        let middle = (low + high) / 2;
        if passes(middle) { low = middle + 1 } else { high = middle }
    }
    low
}

struct Drawing {
    slot: i32,
    pane: (u64, Location),
    /// The rows this was counted with. A new listing is counted from the start.
    listing: (u64, usize),
    before: Marks,
    cursor: Option<PathBuf>,
    toggle: bool,
    add: bool,
    layout: Rc<Lines>,
    columns: i32,
    reach: Reach,
    count: usize,
    bytes: u64,
}

impl Drawing {
    fn new(pane: &mut Pane, slot: i32, toggle: bool, add: bool) -> Self {
        let cursor = pane.view().selected.clone();
        let mut before = pane.view().marks.clone();
        if let Some(cursor) = cursor.as_ref().filter(|_| before.count() == 0) {
            before.insert(cursor);
        }
        let mut drawing = Self {
            slot,
            pane: (pane.key(0).pane, pane.view().location.clone()),
            listing: (0, usize::MAX),
            before,
            cursor,
            toggle,
            add,
            layout: Rc::default(),
            columns: 0,
            reach: Reach::default(),
            count: 0,
            bytes: 0,
        };
        if !toggle && !add {
            pane.clear_selection();
        } else {
            *pane.selection_mut().0 = drawing.before.clone();
        }
        drawing.count_again(pane);
        drawing
    }

    fn count_again(&mut self, pane: &Pane) {
        self.listing = (pane.key(0).generation, pane.entries.len());
        let marks = &pane.view().marks;
        (self.count, self.bytes) = pane.entries.iter().filter(|entry| marks.contains(&entry.path)).fold((0, 0), |(count, bytes), entry| (count + 1, bytes + entry.size.unwrap_or(0)));
    }

    fn wants(&self, reach: &Reach, index: usize, entry: &Entry) -> bool {
        let inside = reach.holds(index);
        match (self.toggle, self.add) {
            (true, _) => inside != self.before.contains(&entry.path),
            (_, true) => inside || self.before.contains(&entry.path),
            _ => inside,
        }
    }

    /// Selects what the box covers now. Returns the rows that changed.
    fn stretch(&mut self, pane: &mut Pane, at: &BoxReach) -> Vec<usize> {
        let count = pane.entries.len();
        let fresh = self.listing != (pane.key(0).generation, count);
        if fresh || self.columns != at.columns {
            self.columns = at.columns;
            self.layout = Rc::new(Lines::new(pane.starts(), count, at.columns.max(1) as usize));
        }
        let reach = Reach::new(&self.layout, at);
        if reach == self.reach && !fresh {
            return vec![];
        }
        let (old, new) = (self.reach.span(), reach.span());
        let looked = if fresh {
            0..count
        } else if old.is_empty() || new.is_empty() {
            if old.is_empty() { new } else { old }
        } else {
            old.start.min(new.start)..old.end.max(new.end)
        };
        let mut changed = vec![];
        let mut gone = HashSet::new();
        for index in looked {
            // Only what enters or leaves the box can change.
            if !fresh && self.reach.holds(index) == reach.holds(index) {
                continue;
            }
            let entry = &pane.entries[index];
            let wanted = self.wants(&reach, index, entry);
            if wanted == pane.view().marks.contains(&entry.path) {
                continue;
            }
            changed.push(index);
            if wanted {
                self.count += 1;
                self.bytes += entry.size.unwrap_or(0);
                let path = entry.path.clone();
                pane.selection_mut().0.insert(&path);
            } else {
                self.count -= 1;
                self.bytes -= entry.size.unwrap_or(0);
                gone.insert(entry.path.clone());
            }
        }
        if !gone.is_empty() {
            pane.selection_mut().0.retain(|path| !gone.contains(path));
        }
        if fresh {
            self.count_again(pane);
        }
        self.reach = reach;
        changed
    }

    /// The item at the pointer gets the cursor, and the one where the box began the anchor for Shift.
    fn finish(self, pane: &mut Pane, keep: bool, down: bool) {
        if !keep {
            let (marks, selected) = pane.selection_mut();
            *marks = if self.cursor.is_some() && self.before.count() == 1 { Marks::default() } else { self.before };
            *selected = self.cursor;
            return;
        }
        let covered: Vec<_> = self.reach.span().filter(|&index| self.reach.holds(index)).collect();
        let ends = covered.first().zip(covered.last()).map(|(&first, &last)| if down { (first, last) } else { (last, first) });
        let chosen = |pane: &Pane, index: usize| pane.view().marks.contains(&pane.entries[index].path);
        let cursor = ends.map(|(_, end)| end).filter(|&end| chosen(pane, end)).map(|end| pane.entries[end].path.clone());
        let anchor = ends.map(|(start, _)| pane.entries[start].path.clone());
        let (marks, selected) = pane.selection_mut();
        *selected = cursor.or_else(|| marks.last().cloned());
        // One item is simply selected, as after a click.
        if marks.count() == 1 {
            *marks = Marks::default();
        }
        if anchor.is_some() {
            pane.set_anchor(anchor);
        }
    }
}

impl Browser {
    pub(super) fn wire_box(&self, ui: &WorkspaceWindow) {
        let drawing: Rc<RefCell<Option<(Drawing, bool)>>> = Rc::default();
        let (this, weak, held) = (self.clone(), ui.as_weak(), drawing.clone());
        ui.global::<BoxDesk>().on_began(move |slot, toggle, add| {
            let Some(ui) = weak.upgrade() else { return };
            this.finish_rename(&ui, false);
            ui.set_confirm_recycle(false);
            let mut state = this.state.lock().unwrap();
            let Some(tab) = state.active_mut().filter(|tab| tab.active as i32 == slot) else { return };
            let new = Drawing::new(tab.active_mut(), slot, toggle, add);
            super::paint_marks(&ui, tab.active(), slot as usize);
            super::paint_pane(&ui, tab.active(), slot as usize, false);
            *held.borrow_mut() = Some((new, true));
        });
        let (this, weak, held) = (self.clone(), ui.as_weak(), drawing.clone());
        ui.global::<BoxDesk>().on_reached(move |at| {
            let (Some(ui), Some((drawing, down))) = (weak.upgrade(), &mut *held.borrow_mut()) else { return };
            *down = at.down;
            let mut state = this.state.lock().unwrap();
            let Some(pane) = drawing.pane_in(&mut state) else { return };
            let changed = drawing.stretch(pane, &at);
            if changed.is_empty() {
                return;
            }
            let mut model = super::pane_model(&ui, drawing.slot as usize);
            for index in changed {
                if let Some(mut row) = model.rows.row_data(index) {
                    row.marked = !row.marked;
                    model.rows.set_row_data(index, row);
                }
            }
            model.status = status_text(pane, (drawing.count, drawing.bytes)).into();
            super::set_pane_model(&ui, drawing.slot as usize, model);
        });
        let (this, weak) = (self.clone(), ui.as_weak());
        ui.global::<BoxDesk>().on_ended(move |keep| {
            let (Some(ui), Some((drawing, down))) = (weak.upgrade(), drawing.borrow_mut().take()) else { return };
            let mut state = this.state.lock().unwrap();
            let slot = drawing.slot as usize;
            let Some(pane) = drawing.pane_in(&mut state) else { return };
            drawing.finish(pane, keep, down);
            super::paint_pane(&ui, pane, slot, false);
            super::paint_marks(&ui, pane, slot);
            this.dock.update(&ui, &state, &this.services.runtime);
        });
    }
}

impl Drawing {
    /// The pane it was begun in, unless that shows another place by now.
    fn pane_in<'a>(&self, state: &'a mut super::Workspace) -> Option<&'a mut Pane> {
        let pane = state.active_mut()?.panes.get_mut(self.slot as usize)?;
        (pane.key(0).pane == self.pane.0 && pane.view().location == self.pane.1).then_some(pane)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::model::{entry, TabSnapshot};

    fn pane(count: usize) -> Pane {
        let mut pane = Pane::restore(1, TabSnapshot::at(Location::folder(PathBuf::from(r"C:\Made up"))).panes.remove(0));
        pane.entries = (0..count).map(|index| {
            let name = format!("{index:06}.txt");
            entry(PathBuf::from(r"C:\Made up").join(&name), name, false, Some(10), None, false)
        }).collect();
        pane
    }

    fn details(from: f32, to: f32) -> BoxReach {
        BoxReach { top: from.min(to), bottom: from.max(to), left: 0., right: 5., line: 20., heading: 0., columns: 1, cell: 0., down: to >= from }
    }

    fn chosen(pane: &Pane) -> Vec<usize> {
        (0..pane.entries.len()).filter(|&index| pane.view().marks.contains(&pane.entries[index].path)).collect()
    }

    #[test]
    fn a_box_selects_what_it_touches_and_lets_go_again() {
        let mut pane = pane(20);
        let mut drawing = Drawing::new(&mut pane, 0, false, false);
        assert_eq!(drawing.stretch(&mut pane, &details(45., 101.)), [2, 3, 4, 5]);
        assert_eq!((drawing.count, drawing.bytes), (4, 40));
        assert_eq!(drawing.stretch(&mut pane, &details(45., 60.)), [3, 4, 5]);
        drawing.stretch(&mut pane, &details(45., 5.));
        assert_eq!(chosen(&pane), [0, 1, 2]);
        drawing.finish(&mut pane, true, false);
        assert_eq!(pane.selected(), Some(0));
        // Shift goes on from where the box began.
        pane.pick(4, false, true);
        assert_eq!(chosen(&pane), [2, 3, 4]);

        // Beyond the last row there is nothing.
        let mut drawing = Drawing::new(&mut pane, 0, false, false);
        assert!(drawing.stretch(&mut pane, &details(500., 900.)).is_empty());
        drawing.stretch(&mut pane, &details(500., 385.));
        drawing.finish(&mut pane, true, false);
        assert_eq!((pane.selected(), pane.view().marks.count()), (Some(19), 0));
    }

    #[test]
    fn ctrl_turns_around_shift_adds_and_escape_brings_everything_back() {
        let mut pane = pane(10);
        pane.pick(1, false, false);
        pane.pick(3, true, false);
        let mut drawing = Drawing::new(&mut pane, 0, true, false);
        drawing.stretch(&mut pane, &details(25., 90.));
        assert_eq!(chosen(&pane), [2, 4]);
        drawing.stretch(&mut pane, &details(25., 30.));
        assert_eq!(chosen(&pane), [3]);
        drawing.finish(&mut pane, false, true);
        assert_eq!((chosen(&pane), pane.selected()), (vec![1, 3], Some(3)));
        let mut drawing = Drawing::new(&mut pane, 0, false, true);
        drawing.stretch(&mut pane, &details(100., 130.));
        assert_eq!(chosen(&pane), [1, 3, 5, 6]);
        drawing.finish(&mut pane, true, true);
        assert_eq!(pane.selected(), Some(6));
        // A single selected item comes back as it was.
        pane.pick(2, false, false);
        let mut drawing = Drawing::new(&mut pane, 0, false, false);
        drawing.stretch(&mut pane, &details(0., 90.));
        drawing.finish(&mut pane, false, true);
        assert_eq!((pane.selected(), pane.view().marks.count()), (Some(2), 0));
    }

    #[test]
    fn a_box_over_tiles_and_date_headings_takes_only_what_lies_under_it() {
        let mut pane = pane(10);
        let mut drawing = Drawing::new(&mut pane, 0, false, false);
        let tiles = |left, top, right, bottom| BoxReach { top, bottom, left, right, line: 100., heading: 0., columns: 4, cell: 100., down: true };
        drawing.stretch(&mut pane, &tiles(120., 20., 250., 150.));
        assert_eq!(chosen(&pane), [1, 2, 5, 6]);
        // The gap between two tiles belongs to neither, and the last line is not full.
        drawing.stretch(&mut pane, &tiles(101., 150., 103., 290.));
        assert!(chosen(&pane).is_empty());
        drawing.stretch(&mut pane, &tiles(150., 150., 390., 290.));
        assert_eq!(chosen(&pane), [5, 6, 7, 9]);

        for (index, entry) in pane.entries.iter_mut().enumerate() {
            entry.row.date_group = if index == 0 { "Today" } else if index == 3 { "Yesterday" } else { "" }.into();
        }
        let mut drawing = Drawing::new(&mut pane, 0, false, false);
        // Rows 0 to 2 end at 90, the heading ends at 120.
        drawing.stretch(&mut pane, &BoxReach { heading: 30., ..details(91., 119.) });
        assert!(chosen(&pane).is_empty());
        drawing.stretch(&mut pane, &BoxReach { heading: 30., ..details(89., 121.) });
        assert_eq!(chosen(&pane), [2, 3]);
        // Tiles begin a new line under each heading: 0 to 2 end at 130, 3 to 6 end at 260.
        let mut drawing = Drawing::new(&mut pane, 0, false, false);
        let tiles = |left, top, right, bottom| BoxReach { heading: 30., ..tiles(left, top, right, bottom) };
        drawing.stretch(&mut pane, &tiles(120., 40., 250., 200.));
        assert_eq!(chosen(&pane), [1, 2, 4, 5]);
        drawing.stretch(&mut pane, &tiles(120., 132., 250., 158.));
        assert!(chosen(&pane).is_empty());
        drawing.stretch(&mut pane, &tiles(320., 40., 390., 200.));
        assert_eq!(chosen(&pane), [6]);
    }

    #[test]
    fn a_box_stays_quick_in_a_very_large_folder() {
        let mut pane = pane(100_000);
        let mut drawing = Drawing::new(&mut pane, 0, false, false);
        let started = std::time::Instant::now();
        for step in 0..1_000 {
            drawing.stretch(&mut pane, &details(0., step as f32 * 2_000.));
        }
        for step in (0..1_000).rev().step_by(100) {
            drawing.stretch(&mut pane, &details(0., step as f32 * 2_000.));
        }
        let each = started.elapsed() / 1_010;
        println!("one step of the box took {each:?}");
        assert!(each < std::time::Duration::from_millis(16), "{each:?}");
    }
}
