//! Where the lines of a list or a grid stand. Every date heading begins a new line.
use std::ops::Range;

use slint::{ComponentHandle, Model};

use crate::{ListLine, ListLines, WorkspaceWindow};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Lines {
    /// The first row and the first line of each section.
    sections: Vec<(usize, usize)>,
    /// The first section begins with a heading, and so does every other one.
    headed: bool,
    rows: usize,
    columns: usize,
}

impl Default for Lines {
    fn default() -> Self {
        Self::new([], 0, 1)
    }
}

impl Lines {
    /// `starts` are the rows that have a heading above them, in order.
    pub fn new(starts: impl IntoIterator<Item = usize>, rows: usize, columns: usize) -> Self {
        let columns = columns.max(1);
        let mut sections: Vec<(usize, usize)> = vec![];
        for start in starts.into_iter().filter(|start| *start < rows) {
            let line = sections.last().map_or(0, |(row, line)| line + (start - row).div_ceil(columns));
            sections.push((start, line));
        }
        let headed = !sections.is_empty();
        if !headed {
            sections.push((0, 0));
        }
        Self { sections, headed, rows, columns }
    }

    pub fn count(&self) -> usize {
        let (row, line) = self.sections[self.sections.len() - 1];
        line + (self.rows - row).div_ceil(self.columns)
    }

    /// The line of a row, and which cell it has there.
    pub fn place(&self, row: usize) -> (usize, usize) {
        let (first, line) = self.sections[self.sections.partition_point(|(first, _)| *first <= row).max(1) - 1];
        let along = row.saturating_sub(first);
        (line + along / self.columns, along % self.columns)
    }

    /// The rows of a line, and the section it is in.
    fn line(&self, line: usize) -> (Range<usize>, usize) {
        let section = self.sections.partition_point(|(_, first)| *first <= line).max(1) - 1;
        let (row, first) = self.sections[section];
        let end = self.sections.get(section + 1).map_or(self.rows, |(row, _)| *row);
        let start = (row + (line - first) * self.columns).min(end);
        (start..(start + self.columns).min(end), section)
    }

    /// The headings up to a line, with its own.
    fn headings(&self, section: usize) -> usize {
        if self.headed { section + 1 } else { 0 }
    }

    /// Where the rows of a line begin, below its heading.
    pub fn top(&self, line: usize, height: f32, heading: f32) -> f32 {
        line as f32 * height + self.headings(self.line(line).1) as f32 * heading
    }

    /// The rows of these lines, without holes.
    pub fn rows(&self, lines: &Range<usize>) -> Range<usize> {
        if lines.is_empty() { 0..0 } else { self.line(lines.start).0.start..self.line(lines.end - 1).0.end }
    }

    /// The line at this height. A heading belongs to the line below it.
    fn at(&self, y: f32, height: f32, heading: f32) -> usize {
        super::box_select::bisect(self.count(), |line| self.top(line, height, heading) + height <= y).min(self.count().saturating_sub(1))
    }

    /// The row above or below this one, `by` lines away.
    fn step(&self, row: i32, by: i32) -> i32 {
        let last = self.rows as i32 - 1;
        let Ok(row) = usize::try_from(row) else { return 0.min(last) };
        let (line, cell) = self.place(row.min(self.rows.saturating_sub(1)));
        let target = line as i64 + i64::from(by);
        if target < 0 { return 0.min(last) }
        if target as usize >= self.count() { return last }
        let cells = self.line(target as usize).0;
        (cells.start + cell).min(cells.end - 1) as i32
    }
}

pub(super) fn wire(ui: &WorkspaceWindow) {
    let desk = ui.global::<ListLines>();
    let lines = |starts: slint::ModelRc<i32>, rows: i32, columns: i32| Lines::new(starts.iter().map(|start| start as usize), rows.max(0) as usize, columns.max(1) as usize);
    desk.on_count(move |starts, rows, columns| lines(starts, rows, columns).count() as i32);
    desk.on_line(move |starts, rows, columns, line| {
        let lines = lines(starts, rows, columns);
        if line < 0 || line as usize >= lines.count() {
            return ListLine::default();
        }
        let (cells, section) = lines.line(line as usize);
        ListLine {
            first: cells.start as i32,
            cells: cells.len() as i32,
            heading: lines.headed && lines.sections[section].1 == line as usize,
            headings: lines.headings(section) as i32,
        }
    });
    desk.on_line_of(move |starts, rows, columns, row| lines(starts, rows, columns).place(row.max(0) as usize).0 as i32);
    desk.on_line_at(move |starts, rows, columns, y, height, heading| lines(starts, rows, columns).at(y, height.max(1.), heading) as i32);
    desk.on_step(move |starts, rows, columns, row, by| lines(starts, rows, columns).step(row, by));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_heading_begins_a_new_line() {
        // One row today, five yesterday and three before, in lines of four.
        let lines = Lines::new([0, 1, 6], 9, 4);
        assert_eq!(lines.count(), 4);
        assert_eq!((0..4).map(|line| lines.line(line)).collect::<Vec<_>>(), [(0..1, 0), (1..5, 1), (5..6, 1), (6..9, 2)]);
        assert_eq!([0, 1, 4, 5, 6, 8].map(|row| lines.place(row)), [(0, 0), (1, 0), (1, 3), (2, 0), (3, 0), (3, 2)]);
        assert_eq!([0, 1, 2, 3].map(|line| lines.top(line, 100., 30.)), [30., 160., 260., 390.]);
        // A heading counts as the start of its line.
        assert_eq!([0., 129., 130., 159., 259., 261., 360., 9000.].map(|y| lines.at(y, 100., 30.)), [0, 0, 1, 1, 1, 2, 3, 3]);
        assert_eq!(lines.rows(&(1..3)), 1..6);
        assert_eq!(lines.rows(&(2..2)), 0..0);
    }

    #[test]
    fn arrow_keys_cross_the_headings() {
        let lines = Lines::new([0, 1, 6], 9, 4);
        let step = |row, by| lines.step(row, by);
        assert_eq!([step(0, 1), step(4, 1), step(5, 1), step(8, 1)], [1, 5, 6, 8]);
        assert_eq!([step(8, -1), step(5, -1), step(4, -1), step(0, -1)], [5, 1, 0, 0]);
        assert_eq!([step(3, 9), step(8, -9), step(-1, -1), step(-1, 1)], [8, 0, 0, 0]);
        assert_eq!(Lines::new([], 0, 4).step(3, 1), -1);
    }

    #[test]
    fn without_headings_all_lines_are_full() {
        let lines = Lines::new([], 10, 4);
        assert_eq!((lines.count(), lines.line(2), lines.place(9)), (3, (8..10, 0), (2, 1)));
        assert_eq!((lines.top(2, 100., 30.), lines.at(199., 100., 30.)), (200., 1));
        let none = Lines::new([0, 5], 0, 0);
        assert_eq!((none.count(), none.at(50., 10., 5.), none.place(3)), (0, 0, (3, 0)));
    }

    #[test]
    fn a_very_long_list_answers_at_once() {
        let lines = Lines::new((0..100_000).step_by(50), 100_000, 1);
        let started = std::time::Instant::now();
        for y in 0..10_000 {
            let line = lines.at(y as f32 * 360., 36., 29.);
            assert!(lines.top(line, 36., 29.) + 36. > y as f32 * 360. || line == 99_999);
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
    }
}
