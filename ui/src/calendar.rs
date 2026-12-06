use std::cell::RefCell;
use std::rc::Rc;

use chrono::{Datelike, Days, Local, Months, NaiveDate};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use velocity_core::{
    date_filter::DateRange,
    query_syntax::{tokenize, Operator},
};

use crate::{CalendarDay, CalendarWeek, SearchBar};

struct Calendar {
    month: NaiveDate,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    choosing_end: bool,
}

impl Calendar {
    fn new(today: NaiveDate, selection: Option<DateRange>) -> Self {
        let shown = selection.map_or(today, |range| range.from);
        Self {
            month: shown.with_day(1).unwrap(),
            start: selection.map(|range| range.from),
            end: selection
                .filter(|range| range.from != range.through)
                .map(|range| range.through),
            choosing_end: false,
        }
    }

    fn select(&mut self, day: NaiveDate) {
        if self.choosing_end {
            self.end = Some(day);
        } else {
            self.start = Some(day);
            self.end = None;
        }
        self.choosing_end = !self.choosing_end;
    }

    fn selection(&self) -> Option<DateRange> {
        let start = self.start?;
        let end = self.end.unwrap_or(start);
        Some(DateRange {
            from: start.min(end),
            through: start.max(end),
        })
    }

    fn show(&self, ui: &SearchBar, today: NaiveDate) {
        let first = self.month - Days::new(self.month.weekday().num_days_from_monday().into());
        let selection = self.selection();
        let weeks = (0..6)
            .map(|week| {
                let days = (0..7)
                    .map(|weekday| {
                        let date = first + Days::new(week * 7 + weekday);
                        CalendarDay {
                            value: date.to_string().into(),
                            label: date.day().to_string().into(),
                            description: date.format("%A, %B %-d, %Y").to_string().into(),
                            current_month: date.month() == self.month.month(),
                            today: date == today,
                            selected: selection.is_some_and(|range| range.contains(date)),
                            endpoint: selection
                                .is_some_and(|range| range.from == date || range.through == date),
                        }
                    })
                    .collect::<Vec<_>>();
                CalendarWeek {
                    days: ModelRc::new(VecModel::from(days)),
                }
            })
            .collect::<Vec<_>>();
        let month = self.month.format("%B %Y").to_string();
        let shown = ui.get_calendar_weeks();
        if ui.get_calendar_month() == month.as_str() && shown.row_count() == weeks.len() {
            for (current, next) in shown.iter().zip(weeks) {
                for (index, day) in next.days.iter().enumerate() {
                    current.days.set_row_data(index, day);
                }
            }
        } else {
            ui.set_calendar_weeks(ModelRc::new(VecModel::from(weeks)));
            ui.set_calendar_month(month.into());
        }
        ui.set_calendar_value(
            selection
                .map(|range| range.to_string())
                .unwrap_or_default()
                .into(),
        );
        ui.set_calendar_summary(
            match selection {
                Some(range) if range.from == range.through => {
                    range.from.format("%b %-d, %Y").to_string()
                }
                Some(range) => format!(
                    "{} to {}",
                    range.from.format("%b %-d, %Y"),
                    range.through.format("%b %-d, %Y")
                ),
                None => "Choose one day or two for a range.".into(),
            }
            .into(),
        );
    }
}

pub(crate) fn wire(ui: &SearchBar) {
    let calendar = Rc::new(RefCell::new(Calendar::new(Local::now().date_naive(), None)));
    let weak = ui.as_weak();
    let state = calendar.clone();
    ui.on_calendar_requested(move || {
        let Some(ui) = weak.upgrade() else { return };
        let (tokens, _) = tokenize(&ui.get_visual_filters());
        let date = tokens
            .iter()
            .rev()
            .filter_map(|token| token.filter())
            .find_map(|(kind, value)| {
                if kind == Operator::Modified {
                    DateRange::parse(value)
                } else {
                    None
                }
            });
        let today = Local::now().date_naive();
        let mut calendar = state.borrow_mut();
        *calendar = Calendar::new(today, date);
        calendar.show(&ui, today);
    });
    let weak = ui.as_weak();
    let state = calendar.clone();
    ui.on_calendar_move_month(move |direction| {
        let Some(ui) = weak.upgrade() else { return };
        let mut calendar = state.borrow_mut();
        let next = if direction < 0 {
            calendar.month.checked_sub_months(Months::new(1))
        } else {
            calendar.month.checked_add_months(Months::new(1))
        };
        if let Some(month) = next.filter(|month| (1..=9999).contains(&month.year())) {
            calendar.month = month;
            calendar.show(&ui, Local::now().date_naive());
        }
    });
    let weak = ui.as_weak();
    ui.on_calendar_select(move |value| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(range) = DateRange::parse(&value) else {
            return;
        };
        let mut calendar = calendar.borrow_mut();
        calendar.select(range.from);
        calendar.show(&ui, Local::now().date_naive());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_orders_two_clicks_across_months_and_then_starts_a_new_selection() {
        let december = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let november = NaiveDate::from_ymd_opt(2026, 11, 29).unwrap();
        let mut calendar = Calendar::new(december, None);
        calendar.select(december);
        assert_eq!(calendar.selection().unwrap().to_string(), "2026-12-03");
        calendar.select(november);
        assert_eq!(
            calendar.selection().unwrap().to_string(),
            "2026-11-29..2026-12-03"
        );
        calendar.select(november);
        assert_eq!(calendar.selection().unwrap().to_string(), "2026-11-29");
    }
}
