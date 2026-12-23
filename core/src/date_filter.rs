use chrono::{Datelike, Days, Local, Months, NaiveDate, NaiveTime, TimeZone, Weekday};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateRange {
    pub from: NaiveDate,
    pub through: NaiveDate,
}

const FIRST: NaiveDate = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
const LAST: NaiveDate = NaiveDate::from_ymd_opt(9999, 12, 31).unwrap();
const MONTHS: [&str; 12] = [
    "january", "february", "march", "april", "may", "june", "july", "august", "september",
    "october", "november", "december",
];

impl DateRange {
    pub fn parse(text: &str) -> Option<Self> {
        let (from, through) = text.split_once("..").unwrap_or((text, text));
        let from = parse_date(from)?;
        let through = parse_date(through)?;
        (from <= through).then_some(Self { from, through })
    }

    pub fn contains(self, date: NaiveDate) -> bool {
        (self.from..=self.through).contains(&date)
    }

    /// Reads exact dates and relative phrases such as `last week`, `past 7 days`,
    /// `march 2025`, `>2025-01-01` and `monday..today`.
    pub fn resolve(text: &str, today: NaiveDate) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        for (prefix, after, inclusive) in [
            (">=", true, true), ("<=", false, true), (">", true, false), ("<", false, false),
            ("since ", true, true), ("after ", true, false), ("before ", false, false),
        ] {
            let Some(rest) = text.strip_prefix(prefix) else { continue };
            let point = Self::period(rest.trim(), today)?;
            return match (after, inclusive) {
                (true, true) => Some(Self { from: point.from, through: LAST }),
                (true, false) => Some(Self { from: point.through.succ_opt()?, through: LAST }),
                (false, true) => Some(Self { from: FIRST, through: point.through }),
                (false, false) => Some(Self { from: FIRST, through: point.from.pred_opt()? }),
            };
        }
        if let Some((from, through)) = text.split_once("..") {
            let from = if from.is_empty() { FIRST } else { Self::period(from.trim(), today)?.from };
            let through = if through.is_empty() { LAST } else { Self::period(through.trim(), today)?.through };
            return (from <= through).then_some(Self { from, through });
        }
        Self::period(&text, today)
    }

    fn period(text: &str, today: NaiveDate) -> Option<Self> {
        if let Some(date) = parse_date(text) {
            return Some(Self { from: date, through: date });
        }
        let day = |date| Some(Self { from: date, through: date });
        // `last-week` saves typing quotes.
        let text = text.replace(['-', '_'], " ");
        let words: Vec<_> = text.split_whitespace().collect();
        let monday = |date: NaiveDate| {
            date.checked_sub_days(Days::new(date.weekday().num_days_from_monday().into()))
        };
        match words.as_slice() {
            ["today"] => day(today),
            ["yesterday"] => day(today.pred_opt()?),
            ["this", "week"] => Some(Self { from: monday(today)?, through: today }),
            ["last" | "previous", "week"] => {
                let start = monday(today)?;
                Some(Self { from: start.checked_sub_days(Days::new(7))?, through: start.pred_opt()? })
            }
            ["this", "month"] => Some(Self { from: today.with_day(1)?, through: today }),
            ["last" | "previous", "month"] => {
                let end = today.with_day(1)?.pred_opt()?;
                Some(Self { from: end.with_day(1)?, through: end })
            }
            ["this", "year"] => Some(Self { from: NaiveDate::from_ymd_opt(today.year(), 1, 1)?, through: today }),
            ["last" | "previous", "year"] => year(today.year() - 1),
            ["last" | "past", count, unit] => {
                let from = back(today, amount(count)?, unit)?;
                // "Past 7 days" includes today.
                let from = if unit.starts_with("day") { from.succ_opt()? } else { from };
                Some(Self { from, through: today })
            }
            [count, unit, "ago"] => {
                let date = back(today, amount(count)?, unit)?;
                if unit.starts_with("day") { return day(date); }
                if unit.starts_with("week") {
                    let from = monday(date)?;
                    return Some(Self { from, through: from.checked_add_days(Days::new(6))? });
                }
                if unit.starts_with("month") { return month(date.year(), date.month()); }
                year(date.year())
            }
            ["last", name] | [name] if weekday(name).is_some() => {
                let ago = today.weekday().days_since(weekday(name)?);
                let ago = if ago == 0 && words.len() == 2 { 7 } else { ago };
                day(today.checked_sub_days(Days::new(ago.into()))?)
            }
            [name] if month_number(name).is_some() => {
                let number = month_number(name)?;
                month(today.year() - i32::from(number > today.month()), number)
            }
            [name, value] if month_number(name).is_some() => month(year_number(value)?, month_number(name)?),
            [value, number] if value.len() == 4 && number.len() == 2 => month(year_number(value)?, number.parse().ok()?),
            [value] => year(year_number(value)?),
            _ => None,
        }
    }

    /// Unix seconds of the first moment inside and the first moment after this range, in local time.
    pub fn unix_seconds(self) -> (i64, i64) {
        let midnight = |date: NaiveDate| {
            // Some places skip midnight when their clocks change.
            (0..3).find_map(|hour| {
                Local
                    .from_local_datetime(&date.and_time(NaiveTime::from_hms_opt(hour, 0, 0)?))
                    .earliest()
            }).map(|time| time.timestamp())
        };
        let end = self.through.succ_opt().and_then(midnight).unwrap_or(i64::MAX);
        (if self.from <= FIRST { i64::MIN } else { midnight(self.from).unwrap_or(i64::MIN) }, end)
    }
}

fn year(value: i32) -> Option<DateRange> {
    Some(DateRange { from: NaiveDate::from_ymd_opt(value, 1, 1)?, through: NaiveDate::from_ymd_opt(value, 12, 31)? })
}

fn month(year: i32, month: u32) -> Option<DateRange> {
    let from = NaiveDate::from_ymd_opt(year, month, 1)?;
    Some(DateRange { from, through: from.checked_add_months(Months::new(1))?.pred_opt()? })
}

fn year_number(text: &str) -> Option<i32> {
    (text.len() == 4).then(|| text.parse().ok())?.filter(|year| (1970..=2199).contains(year))
}

fn month_number(text: &str) -> Option<u32> {
    let short = text.len() == 3 || text == "sept";
    MONTHS.iter().position(|name| *name == text || (short && name.starts_with(text))).map(|index| index as u32 + 1)
}

fn weekday(text: &str) -> Option<Weekday> {
    // chrono also accepts "mon" and "tues".
    (text.len() >= 3).then(|| text.parse().ok())?
}

fn amount(text: &str) -> Option<u32> {
    let words = ["a", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
    words.iter().position(|word| *word == text).map(|index| (index as u32).max(1))
        .or_else(|| text.parse().ok()).filter(|count| (1..=5_000).contains(count))
}

fn back(today: NaiveDate, count: u32, unit: &str) -> Option<NaiveDate> {
    match unit {
        "day" | "days" => today.checked_sub_days(Days::new(count.into())),
        "week" | "weeks" => today.checked_sub_days(Days::new(u64::from(count) * 7)),
        "month" | "months" => today.checked_sub_months(Months::new(count)),
        "year" | "years" => today.checked_sub_months(Months::new(count * 12)),
        _ => None,
    }
}

impl fmt::Display for DateRange {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.from == self.through {
            write!(out, "{}", self.from)
        } else {
            write!(out, "{}..{}", self.from, self.through)
        }
    }
}

fn parse_date(text: &str) -> Option<NaiveDate> {
    if text.len() != 10
        || text.as_bytes()[4] != b'-'
        || text.as_bytes()[7] != b'-'
        || !text
            .bytes()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
    {
        return None;
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
}

#[cfg(test)]
#[test]
fn relative_dates_follow_the_local_calendar() {
    // A Friday in a leap year.
    let today = NaiveDate::from_ymd_opt(2024, 3, 1).unwrap();
    for (text, expected) in [
        ("last month", "2024-02-01..2024-02-29"),
        ("this week", "2024-02-26..2024-03-01"),
        ("last-week", "2024-02-19..2024-02-25"),
        ("yesterday", "2024-02-29"),
        ("past 7 days", "2024-02-24..2024-03-01"),
        ("last two weeks", "2024-02-16..2024-03-01"),
        ("3 days ago", "2024-02-27"),
        ("friday", "2024-03-01"),
        ("last friday", "2024-02-23"),
        ("monday", "2024-02-26"),
        ("december", "2023-12-01..2023-12-31"),
        ("feb 2023", "2023-02-01..2023-02-28"),
        ("2023-02", "2023-02-01..2023-02-28"),
        ("2023", "2023-01-01..2023-12-31"),
        ("last year", "2023-01-01..2023-12-31"),
        ("since 2023", "2023-01-01..9999-12-31"),
        ("before 2023", "1970-01-01..2022-12-31"),
        (">2024-01-31", "2024-02-01..9999-12-31"),
        ("monday..today", "2024-02-26..2024-03-01"),
        ("2024-01-01..2024-01-05", "2024-01-01..2024-01-05"),
    ] {
        assert_eq!(DateRange::resolve(text, today).map(|dates| dates.to_string()).as_deref(), Some(expected), "{text}");
    }
    for bad in ["", "03/01/2024", "last", "soon", "0 days ago", "2023-13", "2024-02-30", "today..yesterday", "last 99999999 years", "1066"] {
        assert_eq!(DateRange::resolve(bad, today), None, "{bad}");
    }
}
