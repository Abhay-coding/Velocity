//! Compares texts by meaning, without a language model at run time.
//!
//! Every common English word part has 128 numbers in a table inside the app. A
//! text is the average of its words, and two texts are close when their averages
//! point the same way. That takes a table lookup and a few additions, so any
//! processor can do it. The embedded table is unpacked once, when it is first used.
//! `tools/meaning/README.md` explains how the table was made.

use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::OnceLock,
};

use super::segment::{checksum, words};

static PACKED_TABLE: &[u8] = include_bytes!("../../assets/meaning.bin");
const MAX_TABLE_BYTES: usize = 8 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"VMEANPT1";
const SIZE: usize = 128;
/// Two numbers from -7 to 7 share a byte in saved passage vectors.
const ROW: usize = SIZE / 2;
const SCALE: f32 = 32.;
/// Short passages at the start of a file, then wider ones for the rest.
const OPENING: usize = 8;
const REST: usize = 7;
const SHORT: usize = 24;
const MAX_FILE: u64 = 256 * 1024 * 1024;

type Numbers = [f32; SIZE];

struct Table {
    /// Where each word part starts in `names`. They are in byte order.
    starts: Vec<u32>,
    names: &'static [u8],
    steps: &'static [u8],
    rows: &'static [u8],
}

fn table_data() -> &'static [u8] {
    static DATA: OnceLock<Box<[u8]>> = OnceLock::new();
    DATA.get_or_init(|| {
        let (length, compressed) = PACKED_TABLE.split_first_chunk::<4>().expect("meaning table length");
        let length = u32::from_le_bytes(*length) as usize;
        assert!((20..=MAX_TABLE_BYTES).contains(&length), "embedded meaning table size");
        let mut data = vec![0; length].into_boxed_slice();
        let mut stream = flate2::read::ZlibDecoder::new(compressed);
        stream.read_exact(&mut data).expect("embedded meaning table");
        assert_eq!(stream.read(&mut [0]).expect("meaning table checksum"), 0);
        data
    })
}

#[test]
fn packed_meaning_table_preserves_every_original_byte() {
    let data = table_data();
    assert_eq!(data.len(), 3_792_938);
    assert_eq!(checksum(data), 0x759c_1bc2_0e1d_8d2a);
}

fn table() -> &'static Table {
    static OPEN: OnceLock<Table> = OnceLock::new();
    OPEN.get_or_init(|| {
        let data = table_data();
        let number = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let (count, length) = (number(8), number(16));
        let (names, rest) = data[20..].split_at(length);
        let (steps, rows) = rest.split_at(count * 2);
        let mut starts = Vec::with_capacity(count + 1);
        starts.push(0);
        starts.extend(names.iter().enumerate().filter(|(_, byte)| **byte == b'\n').map(|(at, _)| at as u32 + 1));
        starts.push(length as u32 + 1);
        Table { starts, names, steps, rows }
    })
}

impl Table {
    fn find(&self, part: &[u8]) -> Option<usize> {
        let count = self.starts.len() - 1;
        let name = |index: usize| &self.names[self.starts[index] as usize..self.starts[index + 1] as usize - 1];
        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = (low + high) / 2;
            match name(middle).cmp(part) {
                std::cmp::Ordering::Equal => return Some(middle),
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        None
    }

    /// Add a word to `sum`. Rare words are put together from the longest known parts.
    fn add(&self, word: &str, sum: &mut Numbers) {
        let word: String = word.chars().map(plain).collect();
        // A word with other letters is unknown as a whole, never half read.
        if !word.is_ascii() { return; }
        let mut found = Vec::new();
        let mut part = Vec::with_capacity(word.len() + 2);
        let mut from = 0;
        while from < word.len() {
            let hit = (from + 1..=word.len()).rev().find_map(|to| {
                part.clear();
                if from > 0 { part.extend(b"##"); }
                part.extend(&word.as_bytes()[from..to]);
                self.find(&part).map(|index| (index, to))
            });
            let Some((index, to)) = hit else { return };
            found.push(index);
            from = to;
        }
        for index in found {
            let step = f32::from(u16::from_le_bytes([self.steps[index * 2], self.steps[index * 2 + 1]]));
            let row = &self.rows[index * SIZE..][..SIZE];
            for (sum, value) in sum.iter_mut().zip(row) { *sum += f32::from(*value as i8) * step; }
        }
    }
}

/// The table has no accents.
fn plain(ch: char) -> char {
    match ch {
        'à'..='å' => 'a', 'ç' => 'c', 'è'..='ë' => 'e', 'ì'..='ï' => 'i', 'ñ' => 'n',
        'ò'..='ö' => 'o', 'ù'..='ü' => 'u', 'ý' | 'ÿ' => 'y',
        _ => ch,
    }
}

fn direction(sum: Numbers) -> Option<Numbers> {
    let length = sum.iter().map(|value| value * value).sum::<f32>().sqrt();
    (length > 0.).then(|| sum.map(|value| value / length))
}

/// What a request or a line is about. `None` when no word is known.
pub(super) fn of(text: &str) -> Option<Numbers> {
    let mut sum = [0.; SIZE];
    for word in words(text) { table().add(&word, &mut sum); }
    direction(sum)
}

/// Some English word, for generated test files.
#[cfg(test)]
pub(super) fn sample(number: usize) -> &'static str {
    let table = table();
    let count = table.starts.len() - 1;
    let name = |index: usize| std::str::from_utf8(&table.names[table.starts[index] as usize..table.starts[index + 1] as usize - 1]).unwrap();
    (0..count).map(|step| name((number * 7919 + step) % count)).find(|name| name.len() > 2 && name.bytes().all(|byte| byte.is_ascii_lowercase())).unwrap()
}

pub(super) fn closeness(left: &Numbers, right: &Numbers) -> f32 {
    left.iter().zip(right).map(|(left, right)| left * right).sum()
}

/// Passages of the files in one part of the index.
#[derive(Clone)]
pub(super) struct Meanings {
    /// The first passage of each file, then the total.
    starts: Vec<u32>,
    rows: Vec<u8>,
}

impl Default for Meanings {
    fn default() -> Self { Self { starts: vec![0], rows: Vec::new() } }
}

impl Meanings {
    pub fn files(&self) -> usize { self.starts.len() - 1 }

    pub fn memory(&self) -> usize { self.starts.len() * 4 + self.rows.len() }

    /// Add one file. The name counts too, because it often says what a file is about.
    pub fn add(&mut self, name: &str, text: &str) {
        self.passage([name]);
        let mut pieces = Vec::new();
        for line in text.split(['\n', '\r']) {
            for sentence in line.split_inclusive(['.', '!', '?', ';']) {
                let count = words(sentence).count();
                if count > 0 { pieces.push((sentence, count)); }
            }
        }
        // Join very short sentences, such as list items, with the ones that follow.
        let mut at = 0;
        for _ in 0..OPENING { at += self.group(&pieces[at..], SHORT); }
        let left: usize = pieces[at..].iter().map(|piece| piece.1).sum();
        let wide = left.div_ceil(REST).max(SHORT);
        for last in (0..REST).rev() { at += self.group(&pieces[at..], if last == 0 { usize::MAX } else { wide }); }
        self.starts.push((self.rows.len() / ROW) as u32);
    }

    /// Store pieces until they reach `target` words and return how many were used.
    fn group(&mut self, pieces: &[(&str, usize)], target: usize) -> usize {
        let mut total = 0;
        let count = pieces.iter().take_while(|(_, count)| {
            let more = total == 0 || total < 8 || total + count <= target;
            if more { total += count; }
            more
        }).count();
        if count > 0 { self.passage(pieces[..count].iter().map(|piece| piece.0)); }
        count
    }

    fn passage<'a>(&mut self, texts: impl IntoIterator<Item = &'a str>) {
        let mut sum = [0.; SIZE];
        for text in texts {
            for word in words(text) { table().add(&word, &mut sum); }
        }
        let Some(values) = direction(sum) else { return };
        let small = |value: f32| ((value * SCALE).round().clamp(-7., 7.) as i8 + 8) as u8;
        self.rows.extend(values.chunks(2).map(|pair| small(pair[0]) | small(pair[1]) << 4));
    }

    /// A file that is gone keeps its place without passages.
    pub fn skip(&mut self) { self.starts.push((self.rows.len() / ROW) as u32); }

    pub fn copy(&mut self, from: &Self, file: usize) {
        self.rows.extend(&from.rows[from.starts[file] as usize * ROW..from.starts[file + 1] as usize * ROW]);
        self.skip();
    }

    /// How close the best passage of each file is.
    pub fn compare(&self, wanted: &Numbers, mut each: impl FnMut(usize, f32)) {
        let wanted = wanted.map(|value| (value * 1000.).round() as i16);
        let (mut even, mut odd) = ([0_i16; ROW], [0_i16; ROW]);
        for (index, pair) in wanted.chunks(2).enumerate() { (even[index], odd[index]) = (pair[0], pair[1]); }
        // Stored numbers are 8 too high, which adds the same amount to every sum.
        let extra: i32 = wanted.iter().map(|value| i32::from(*value) * 8).sum();
        for file in 0..self.files() {
            let rows = &self.rows[self.starts[file] as usize * ROW..self.starts[file + 1] as usize * ROW];
            let best = rows.chunks(ROW).map(|row| {
                let mut sum = 0_i32;
                for ((byte, even), odd) in row.iter().zip(&even).zip(&odd) {
                    sum += i32::from(i16::from(byte & 15)) * i32::from(*even) + i32::from(i16::from(byte >> 4)) * i32::from(*odd);
                }
                sum - extra
            }).max();
            if let Some(best) = best { each(file, best as f32 / (1000. * SCALE)); }
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut body = Vec::with_capacity(self.memory() + 4);
        body.extend((self.files() as u32).to_le_bytes());
        for start in &self.starts { body.extend(start.to_le_bytes()); }
        body.extend(&self.rows);
        let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        file.write_all(MAGIC)?;
        file.write_all(&checksum(&body).to_le_bytes())?;
        file.write_all(&body)?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    pub fn load(path: &Path, files: usize) -> Option<Self> {
        let mut bytes = Vec::new();
        fs::File::open(path).ok()?.take(MAX_FILE).read_to_end(&mut bytes).ok()?;
        let (sum, body) = bytes.strip_prefix(MAGIC)?.split_first_chunk::<8>()?;
        if u64::from_le_bytes(*sum) != checksum(body) { return None; }
        let (count, body) = body.split_first_chunk::<4>()?;
        if u32::from_le_bytes(*count) as usize != files { return None; }
        let (starts, rows) = body.split_at_checked((files + 1) * 4)?;
        let starts: Vec<_> = starts.chunks(4).map(|value| u32::from_le_bytes(value.try_into().unwrap())).collect();
        let valid = starts[0] == 0 && starts.is_sorted() && starts[files] as usize * ROW == rows.len();
        valid.then(|| Self { starts, rows: rows.to_vec() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(left: &str, right: &str) -> f32 { closeness(&of(left).unwrap(), &of(right).unwrap()) }

    #[test]
    fn the_table_is_complete_and_in_order() {
        let table = table();
        let count = table.starts.len() - 1;
        assert_eq!((table.steps.len(), table.rows.len()), (count * 2, count * SIZE));
        let names: Vec<_> = table.names.split(|byte| *byte == b'\n').collect();
        assert!(names.len() == count && names.is_sorted());
        assert!(["car", "payment", "##ing"].iter().all(|word| table.find(word.as_bytes()).is_some()));
    }

    #[test]
    fn different_words_for_the_same_thing_are_close() {
        assert!(close("car repair", "The automobile was fixed by the mechanic") > close("car repair", "Bees visit the orchard in April") + 0.2);
        assert!(close("Café", "cafe") > 0.99);
        assert!(of("").is_none() && of("квартира 東京 …").is_none());
        assert!(of(&"x".repeat(100_000)).is_some());
    }

    #[test]
    fn long_files_stay_small_and_every_part_counts() {
        let filler = "The bus stop is opposite the bakery. ".repeat(3000);
        let mut meanings = Meanings::default();
        meanings.add("notes", &format!("The automobile was fixed by the mechanic.\n{filler}"));
        meanings.add("", "");
        meanings.skip();
        assert_eq!(meanings.files(), 3);
        assert!(meanings.memory() <= (1 + OPENING + REST) * ROW + 16);
        let mut found = Vec::new();
        meanings.compare(&of("car repair").unwrap(), |file, value| found.push((file, value)));
        assert!(matches!(found[..], [(0, value)] if value > 0.3), "{found:?}");
        // The packed numbers give nearly the same answer.
        let mut one = Meanings::default();
        one.add("", "Supplier expenses for March");
        one.compare(&of("vendor costs").unwrap(), |_, value| assert!((value - close("vendor costs", "Supplier expenses for March")).abs() < 0.05));
    }

    #[test]
    fn stored_meanings_are_checked() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.meaning");
        let mut meanings = Meanings::default();
        meanings.add("a", "holiday plans");
        meanings.save(&path).unwrap();
        assert_eq!(Meanings::load(&path, 1).unwrap().rows, meanings.rows);
        assert!(Meanings::load(&path, 2).is_none());
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(Meanings::load(&path, 1).is_none());
    }

    /// cargo test --release -p velocity-ui measure_meaning -- --ignored --nocapture
    #[test]
    #[ignore = "measures 100,000 generated documents"]
    fn measure_meaning() {
        let mut texts = String::new();
        for word in 0..300 { texts.push_str(sample(word * 31)); texts.push_str(if word % 12 == 11 { ".\n" } else { " " }); }
        let started = std::time::Instant::now();
        for _ in 0..2000 { std::hint::black_box(&mut Meanings::default()).add("budget report", &texts); }
        println!("adding a 300-word file ms={:.3}", started.elapsed().as_secs_f64() / 2.);
        let mut one = Meanings::default();
        one.add("budget report", &texts);
        let mut many = Meanings::default();
        for _ in 0..100_000 { many.copy(&one, 0); }
        for request in ["car repair", "how much did we pay the supplier in march"] {
            let mut times: Vec<_> = (0..200).map(|_| {
                let started = std::time::Instant::now();
                let mut best = 0_f32;
                many.compare(&of(request).unwrap(), |_, value| best = best.max(value));
                std::hint::black_box(best);
                started.elapsed().as_secs_f64() * 1000.
            }).collect();
            times.sort_unstable_by(f64::total_cmp);
            println!("files=100000 passages={} memory_mb={:.1} {request:?} p50_ms={:.2} p95_ms={:.2}", many.rows.len() / ROW, many.memory() as f64 / 1048576., times[99], times[189]);
        }
    }

    /// Forty requests with a document that says the same in other words, among seventy
    /// others. They were not used to make the table or to choose the limits.
    #[test]
    fn finds_reworded_documents() {
        let texts = include_str!("meaning_pairs.txt").replace("\r\n", "\n");
        let (pairs, others) = texts.split_once("\n\n").unwrap();
        let pairs: Vec<_> = pairs.lines().map(|line| line.split_once('|').unwrap()).collect();
        let mut meanings = Meanings::default();
        for text in pairs.iter().map(|pair| pair.1).chain(others.lines()) { meanings.add("", text); }
        let (mut first, mut three, mut shown, mut wrong) = (0, 0, 0, 0);
        for (index, (request, _)) in pairs.iter().enumerate() {
            let mut found = Vec::new();
            meanings.compare(&of(request).unwrap(), |file, value| found.push((value, file)));
            found.sort_by(|left, right| right.0.total_cmp(&left.0));
            let place = found.iter().position(|item| item.1 == index).unwrap();
            first += usize::from(place == 0);
            three += usize::from(place < 3);
            let least = super::super::CLOSE.max(found[0].0 * super::super::CLOSE_SHARE);
            let visible = found.iter().filter(|item| item.0 >= least).count();
            shown += usize::from(place < visible);
            wrong += visible - usize::from(place < visible);
        }
        println!("requests={} documents={} first={first} in_first_three={three} shown={shown} others_shown={wrong}", pairs.len(), meanings.files());
        assert!(three * 10 >= pairs.len() * 7);
    }
}
