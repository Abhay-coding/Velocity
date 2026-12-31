//! A short tour of what Velocity offers. Its examples are made up, and nothing in it touches a real file.
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{options, SearchBar, SettingsDesk, Theme, TourDesk, TourFile, TourHit, TourSquare, WelcomeDesk};

struct Example {
    name: &'static str,
    icon: &'static str,
    place: &'static str,
    last_week: bool,
}

const fn example(name: &'static str, icon: &'static str, place: &'static str, last_week: bool) -> Example {
    Example { name, icon, place, last_week }
}

const FILES: [Example; 9] = [
    example("Lake sunset.jpg", "image", "Summer trip", true),
    example("Sunset harbour.mp4", "media", "Summer trip", true),
    example("Old sunset.jpg", "image", "2024", false),
    example("Budget 2026.xlsx", "sheet", "Finance", false),
    example("Budget draft.docx", "document", "Finance", false),
    example("Invoice March.pdf", "pdf", "Client work", false),
    example("Invoice April.pdf", "pdf", "Client work", true),
    example("Launch brief.pdf", "pdf", "Aurora", true),
    example("Playlist.mp3", "audio", "Music", false),
];

/// What the first example types by itself.
const SAID: &str = "sunst photos from last week";

struct Filter {
    label: &'static str,
    words: &'static [&'static str],
    keeps: fn(&Example) -> bool,
}

const KINDS: [Filter; 3] = [
    Filter { label: "Images", words: &["photo", "photos", "picture", "pictures", "image", "images"], keeps: |file| file.icon == "image" },
    Filter { label: "PDFs", words: &["pdf", "pdfs"], keeps: |file| file.icon == "pdf" },
    Filter { label: "Videos", words: &["video", "videos"], keeps: |file| file.icon == "media" },
];
const LAST_WEEK: Filter = Filter { label: "Modified last week", words: &[], keeps: |file| file.last_week };

struct Found {
    hits: Vec<TourHit>,
    filters: Vec<&'static str>,
}

/// One letter for one letter, so that places in the lower case are places in the name.
fn lower(text: &str) -> Vec<char> {
    text.chars().map(|letter| letter.to_lowercase().next().unwrap_or(letter)).collect()
}

/// The filters in the text with the words that mean them, and the words that are left.
fn read(text: &str) -> (Vec<(&'static Filter, Vec<usize>)>, Vec<String>) {
    let words: Vec<String> = text.split_whitespace().map(|word| lower(word).into_iter().collect()).collect();
    let mut filters: Vec<(&Filter, Vec<usize>)> = KINDS
        .iter()
        .filter_map(|filter| words.iter().position(|word| filter.words.contains(&word.as_str())).map(|place| (filter, vec![place])))
        .collect();
    if let Some(place) = words.windows(2).position(|pair| pair == ["last", "week"]) {
        let from = place - usize::from(place > 0 && words[place - 1] == "from");
        filters.push((&LAST_WEEK, (from..place + 2).collect()));
    }
    let rest = words.into_iter().enumerate().filter(|(place, _)| !filters.iter().any(|(_, used)| used.contains(place))).map(|(_, word)| word).collect();
    (filters, rest)
}

fn distance(one: &[char], other: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=other.len()).collect();
    for (i, a) in one.iter().enumerate() {
        let mut corner = std::mem::replace(&mut row[0], i + 1);
        for (j, b) in other.iter().enumerate() {
            let next = (corner + usize::from(a != b)).min(row[j] + 1).min(row[j + 1] + 1);
            corner = std::mem::replace(&mut row[j + 1], next);
        }
    }
    row[other.len()]
}

/// Where the word is in the name. With a typo, the whole word in the name counts.
fn place_of(word: &[char], name: &[char], typo: bool) -> Option<(usize, usize)> {
    if !typo {
        return name.windows(word.len()).position(|part| part == word).map(|start| (start, word.len()));
    }
    if word.len() < 4 {
        return None;
    }
    let mut start = 0;
    for part in name.split(|letter| matches!(letter, ' ' | '.')) {
        let beginning = &part[..part.len().min(word.len())];
        if distance(word, part).min(distance(word, beginning)) <= 1 {
            return Some((start, part.len()));
        }
        start += part.len() + 1;
    }
    None
}

/// The beginning of a word that means a filter, as it is while somebody types.
fn unfinished(word: &str) -> bool {
    KINDS.iter().flat_map(|filter| filter.words).chain(&["from", "last", "week"]).any(|known| known.starts_with(word))
}

/// While the last word is not finished, the files for the words before it stay.
fn find(text: &str) -> Found {
    let text: String = text.chars().take(200).collect();
    let (filters, mut words) = read(&text);
    let mut hits = matching(&filters, &words);
    while hits.is_empty() && words.last().is_some_and(|word| unfinished(word)) {
        words.pop();
        hits = matching(&filters, &words);
    }
    Found { hits, filters: filters.iter().map(|(filter, _)| filter.label).collect() }
}

fn matching(filters: &[(&Filter, Vec<usize>)], words: &[String]) -> Vec<TourHit> {
    let words: Vec<Vec<char>> = words.iter().map(|word| word.chars().collect()).collect();
    let search = |typo: bool| -> Vec<TourHit> {
        FILES
            .iter()
            .filter(|file| filters.iter().all(|(filter, _)| (filter.keeps)(file)))
            .filter_map(|file| {
                let name = lower(file.name);
                let places = words.iter().map(|word| place_of(word, &name, false).or_else(|| typo.then(|| place_of(word, &name, true)).flatten())).collect::<Option<Vec<_>>>()?;
                let (start, length) = places.first().copied().unwrap_or((0, 0));
                let part = |skip: usize, take: usize| -> SharedString { file.name.chars().skip(skip).take(take).collect::<String>().into() };
                Some(TourHit {
                    name: file.name.into(),
                    before: part(0, start),
                    found: part(start, length),
                    after: part(start + length, usize::MAX),
                    icon: file.icon.into(),
                    place: file.place.into(),
                })
            })
            .collect()
    };
    let hits = search(false);
    if hits.is_empty() { search(true) } else { hits }
}

fn without_filter(text: &str, index: usize) -> String {
    let (filters, _) = read(text);
    let used = filters.get(index).map(|(_, used)| used.as_slice()).unwrap_or_default();
    text.split_whitespace().enumerate().filter(|(place, _)| !used.contains(place)).map(|(_, word)| word).collect::<Vec<_>>().join(" ")
}

fn list<T: Clone + 'static>(items: impl Into<Vec<T>>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items.into()))
}

fn search(desk: &TourDesk) {
    let found = find(&desk.get_query());
    desk.set_hits(list(found.hits));
    desk.set_filters(list(found.filters.into_iter().map(SharedString::from).collect::<Vec<_>>()));
}

/// The example drive: files, with leftovers of three kinds between them, and free space at the end.
fn squares() -> Vec<TourSquare> {
    const FULL: usize = 84;
    let mut squares: Vec<_> = (0..120).map(|place| TourSquare { kind: if place < FULL { -1 } else { -2 }, rank: 0 }).collect();
    let mut rank = 0;
    for (kind, count) in [16, 9, 3].into_iter().enumerate() {
        for step in 0..count {
            let mut place = (5 + kind * 3 + step * (5 + kind * 4)) % FULL;
            while squares[place].kind != -1 {
                place = (place + 1) % FULL;
            }
            squares[place] = TourSquare { kind: kind as i32, rank };
            rank += 1;
        }
    }
    squares
}

fn files(names: &[(&str, &str)]) -> ModelRc<TourFile> {
    list(names.iter().map(|(name, icon)| TourFile { name: (*name).into(), icon: (*icon).into() }).collect::<Vec<_>>())
}

/// How much is ticked and still there.
fn weigh(desk: &TourDesk) {
    let (sizes, ticked, cleaned) = (desk.get_sizes(), desk.get_ticked(), desk.get_cleaned());
    desk.set_chosen(sizes.iter().zip(ticked.iter().zip(cleaned.iter())).filter(|(_, (ticked, cleaned))| *ticked && !cleaned).map(|(size, _)| size).sum());
}

pub(crate) fn wire(ui: &SearchBar) {
    let desk = ui.global::<TourDesk>();
    let weak = ui.as_weak();
    desk.on_leave(move || {
        let Some(ui) = weak.upgrade() else { return };
        let desk = ui.global::<TourDesk>();
        desk.set_open(false);
        if !desk.get_asks() {
            return;
        }
        let question = ui.global::<WelcomeDesk>();
        question.set_from_tour(true);
        question.set_open(true);
    });
    let weak = ui.as_weak();
    desk.on_offer(move |yes| {
        let Some(ui) = weak.upgrade() else { return };
        if yes {
            show(&ui, false);
        } else {
            options::set_toured();
        }
    });
    let weak = ui.as_weak();
    ui.global::<SettingsDesk>().on_tour(move || {
        if let Some(ui) = weak.upgrade() {
            show(&ui, false);
        }
    });
    macro_rules! handle {
        ($name:ident, |$desk:ident $(, $argument:ident)*| $body:expr) => {
            let weak = ui.as_weak();
            desk.$name(move |$($argument),*| {
                if let Some(ui) = weak.upgrade() {
                    let $desk = ui.global::<TourDesk>();
                    $body
                }
            });
        };
    }
    handle!(on_turn_to, |desk, page| if (0..6).contains(&page) { turn_to(&desk, page) });
    handle!(on_done, |desk| desk.get_tried().set_row_data(desk.get_page() as usize, true));
    handle!(on_search, |desk| search(&desk));
    handle!(on_remove_filter, |desk, index| {
        desk.set_query(without_filter(&desk.get_query(), index as usize).into());
        search(&desk);
    });
    handle!(on_tick, |desk, group| {
        let (ticked, group) = (desk.get_ticked(), group as usize);
        if desk.get_cleaned().row_data(group) == Some(false) {
            ticked.set_row_data(group, !ticked.row_data(group).unwrap_or_default());
            desk.set_freed(0.);
            weigh(&desk);
        }
    });
    handle!(on_clean, |desk| {
        let freed = desk.get_chosen();
        if freed > 0. {
            let cleaned = desk.get_cleaned();
            for (group, ticked) in desk.get_ticked().iter().enumerate().filter(|(_, ticked)| *ticked) {
                cleaned.set_row_data(group, ticked);
            }
            desk.set_freed(freed);
            desk.set_free(desk.get_free() + freed);
            weigh(&desk);
            desk.invoke_done();
        }
    });
    handle!(on_move_file, |desk, side, row| {
        let sides = [desk.get_left(), desk.get_right()];
        let (from, to) = if side == 0 { (0, 1) } else { (1, 0) };
        let mut names: [Vec<TourFile>; 2] = sides.clone().map(|side| side.iter().collect());
        if (row as usize) < names[from].len() {
            let file = names[from].remove(row as usize);
            desk.set_notice(format!("{} moved", file.name).into());
            desk.set_fresh(file.name.clone());
            names[to].push(file);
            let [left, right] = names;
            let [old_left, old_right] = sides;
            desk.set_old_left(old_left);
            desk.set_old_right(old_right);
            desk.set_can_undo(true);
            desk.set_left(list(left));
            desk.set_right(list(right));
        }
    });
    handle!(on_undo, |desk| if desk.get_can_undo() {
        desk.set_left(desk.get_old_left());
        desk.set_right(desk.get_old_right());
        desk.set_can_undo(false);
        desk.set_fresh("".into());
        desk.set_notice("Move undone".into());
    });
    desk.on_said(|count| SAID.chars().take(count.max(0) as usize).collect::<String>().into());
    // Letters, and not the keys that move or change something.
    desk.on_types(|text| !text.is_empty() && text.chars().all(|letter| !letter.is_control() && !('\u{F700}'..='\u{F8FF}').contains(&letter)));
    let weak = ui.as_weak();
    desk.on_undoes(move |text, control, alt, shift| {
        weak.upgrade().is_some_and(|ui| crate::commands::chord(&text, control, alt, shift).is_some_and(|chord| chord == ui.global::<TourDesk>().get_undo_key().as_str()))
    });
}

/// Every page starts with its example as it was made.
fn turn_to(desk: &TourDesk, page: i32) {
    desk.set_back(page < desk.get_page());
    desk.set_page(page);
    desk.set_query("".into());
    search(desk);
    desk.set_file(0);
    desk.set_looking(false);
    desk.set_squares(list(squares()));
    desk.set_ticked(list([true, true, false]));
    desk.set_cleaned(list([false; 3]));
    desk.set_free(42.);
    desk.set_freed(0.);
    weigh(desk);
    desk.set_group(-1);
    desk.set_inside(false);
    desk.set_left(files(&[("Lake sunset.jpg", "image"), ("Boat trip.mp4", "media"), ("Hotel.pdf", "pdf")]));
    desk.set_right(files(&[("Beach.jpg", "image")]));
    desk.set_can_undo(false);
    desk.set_held("".into());
    desk.set_fresh("".into());
    desk.set_notice("".into());
    desk.set_pane(-1);
    desk.set_scene(0);
}

#[derive(Debug, PartialEq)]
pub(crate) enum First {
    Tour { asks: bool },
    Question,
    Nothing,
}

/// What a start that shows the window opens. `can_ask` is false while folders already open in Velocity.
pub(crate) fn first_start(toured: bool, welcomed: bool, can_ask: bool) -> First {
    match (toured, welcomed, can_ask) {
        (_, true, _) => First::Nothing,
        (false, false, asks) => First::Tour { asks },
        // Velocity was closed in the middle of the tour.
        (true, false, true) => First::Question,
        (true, false, false) => First::Nothing,
    }
}

/// The very first window fills the screen. Call before it is shown.
pub(crate) fn make_room(ui: &SearchBar, first: &First) {
    if matches!(first, First::Tour { .. }) {
        ui.window().set_maximized(true);
    }
}

/// Makes room for something that was opened from outside. A question without an answer waits for the next start.
pub(crate) fn close(ui: &SearchBar) {
    ui.global::<TourDesk>().set_open(false);
    let question = ui.global::<WelcomeDesk>();
    question.set_open(false);
    question.set_done(false);
    question.set_from_tour(false);
    question.set_carried(false);
    question.set_held(false);
}

/// With the question about opening folders at the end, the tour is the first thing somebody sees, so it has an opening.
pub(crate) fn show(ui: &SearchBar, asks: bool) {
    let (desk, theme) = (ui.global::<TourDesk>(), ui.global::<Theme>());
    turn_to(&desk, 0);
    desk.set_back(false);
    desk.set_tried(list([false; 6]));
    desk.set_asks(asks);
    desk.set_opening(asks && !theme.get_reduce_motion() && !theme.get_high_contrast());
    desk.set_open(true);
    options::set_toured();
}

#[cfg(test)]
mod tests;
