use chrono::NaiveDate;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateRange {
    pub from: NaiveDate,
    pub through: NaiveDate,
}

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
