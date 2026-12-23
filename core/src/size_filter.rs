/// An inclusive range of file sizes in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizeRange {
    pub from: u64,
    pub through: u64,
}

const KB: u64 = 1024;
const MB: u64 = KB * 1024;
const GB: u64 = MB * 1024;

impl SizeRange {
    /// Accepts `>10mb`, `<=500kb`, `1mb..5mb`, `10mb`, and the size names File Explorer uses.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        let through = u64::MAX;
        let named = match text.as_str() {
            "empty" => Some((0, 0)),
            "tiny" => Some((1, 16 * KB)),
            "small" => Some((0, MB)),
            "medium" => Some((MB, 128 * MB)),
            "large" | "big" => Some((128 * MB, through)),
            "huge" => Some((GB, through)),
            _ => None,
        };
        if let Some((from, through)) = named {
            return Some(Self { from, through });
        }
        if let Some(value) = text.strip_prefix(">=") {
            return Some(Self { from: bytes(value)?.0, through });
        }
        if let Some(value) = text.strip_prefix('>') {
            return Some(Self { from: bytes(value)?.0.checked_add(1)?, through });
        }
        if let Some(value) = text.strip_prefix("<=") {
            return Some(Self { from: 0, through: bytes(value)?.0 });
        }
        if let Some(value) = text.strip_prefix('<') {
            return Some(Self { from: 0, through: bytes(value)?.0.checked_sub(1)? });
        }
        if let Some((from, to)) = text.split_once("..") {
            let from = if from.is_empty() { 0 } else { bytes(from)?.0 };
            let through = if to.is_empty() { through } else { bytes(to)?.0 };
            return (from <= through).then_some(Self { from, through });
        }
        // A plain "10mb" means about ten megabytes. Nobody knows a size to the byte.
        let (from, unit) = bytes(&text)?;
        Some(Self { from, through: from.saturating_add(unit - 1) })
    }

    pub fn contains(self, size: u64) -> bool {
        (self.from..=self.through).contains(&size)
    }
}

/// Reads a number with an optional unit. Returns the bytes and the size of the unit.
fn bytes(text: &str) -> Option<(u64, u64)> {
    let text = text.trim();
    let split = text
        .find(|ch: char| !ch.is_ascii_digit() && ch != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let unit = match unit.trim() {
        "" | "b" | "byte" | "bytes" => 1,
        "k" | "kb" | "kib" => KB,
        "m" | "mb" | "mib" | "meg" | "megs" | "megabyte" | "megabytes" => MB,
        "g" | "gb" | "gib" | "gig" | "gigs" | "gigabyte" | "gigabytes" => GB,
        "t" | "tb" | "tib" => GB * 1024,
        _ => return None,
    };
    let number: f64 = number.parse().ok()?;
    let value = number * unit as f64;
    (number.is_finite() && value < 9.0e18).then_some((value as u64, unit))
}

#[cfg(test)]
#[test]
fn reads_sizes_the_way_people_write_them() {
    let range = |text| SizeRange::parse(text).map(|range| (range.from, range.through));
    assert_eq!(range(">10MB"), Some((10 * MB + 1, u64::MAX)));
    assert_eq!(range(">=1.5 gb"), Some((GB + GB / 2, u64::MAX)));
    assert_eq!(range("<500kb"), Some((0, 500 * KB - 1)));
    assert_eq!(range("1mb..5mb"), Some((MB, 5 * MB)));
    assert_eq!(range("..5mb"), Some((0, 5 * MB)));
    assert_eq!(range("10mb"), Some((10 * MB, 11 * MB - 1)));
    assert_eq!(range("empty"), Some((0, 0)));
    for bad in ["", "mb", "10 bananas", "5mb..1mb", "<0", ">", "1.2.3mb", "99999999999999tb"] {
        assert_eq!(range(bad), None, "{bad}");
    }
}
