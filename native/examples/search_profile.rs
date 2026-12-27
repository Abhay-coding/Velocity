//! Times many kinds of searches in an existing folder and compares every answer with a plain
//! reference that reads the folder itself and shares no code with the search engine.
//!
//! `search_profile <folder> [samples]`
//!
//! Lines that start with `digest` depend only on the folder, so two versions can be compared.
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use velocity_core::{index_provider::Ranking, IndexProvider, SearchQuery};
use velocity_native::FolderProvider;

const PAGE: usize = 100;

struct Known {
    path: PathBuf,
    /// Lowercase, with `/` between folders.
    key: String,
    name: usize,
    folder: bool,
    written: u64,
    size: u64,
}

impl Known {
    fn name(&self) -> &str {
        &self.key[self.name..]
    }
}

fn read(folder: &Path, known: &mut Vec<Known>) {
    for item in fs::read_dir(folder).unwrap() {
        let item = item.unwrap();
        let (path, data) = (item.path(), item.metadata().unwrap());
        let key = path.to_str().unwrap().replace('\\', "/").to_lowercase();
        let name = key.rfind('/').unwrap() + 1;
        let folder = data.is_dir();
        if folder {
            read(&path, known);
        }
        known.push(Known { path, key, name, folder, written: data.last_write_time(), size: if folder { 0 } else { data.file_size() } });
    }
}

type Test = Box<dyn Fn(&Known) -> bool>;

fn words(text: &'static str) -> Test {
    Box::new(move |file| text.split(' ').all(|word| file.name().contains(word)))
}

fn extension(file: &Known) -> &str {
    file.name().rsplit_once('.').filter(|(stem, _)| !stem.is_empty() && !file.folder).map_or("", |(_, extension)| extension)
}

/// How well one word fits, written down as the documentation describes it.
fn fit(file: &Known, word: &str) -> u64 {
    let name = file.name();
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !file.folder && !stem.is_empty() => stem,
        _ => name,
    };
    if stem == word || name == word {
        0
    } else if name.starts_with(word) {
        1
    } else if name.match_indices(word).any(|(at, _)| name[..at].ends_with(|ch: char| !ch.is_alphanumeric())) {
        2
    } else {
        3
    }
}

fn request(text: &str, rank: Ranking, offset: usize, max_results: usize) -> SearchQuery {
    SearchQuery {
        scope: None,
        text: text.to_owned(),
        roots: Vec::new(),
        rank,
        only: None,
        close: 0,
        inside: true,
        kind: Default::default(),
        max_results,
        offset,
    }
}

fn report(label: &str, times: &mut [Duration]) {
    times.sort_unstable();
    let at = |percent: usize| times[(times.len() * percent).div_ceil(100) - 1].as_secs_f64() * 1000.;
    println!("time,{label},n={},p50_ms={:.3},p95_ms={:.3},p99_ms={:.3},max_ms={:.3}", times.len(), at(50), at(95), at(99), at(100));
}

fn memory(label: &str) {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // The larger structure begins like the one that the function names.
    let done = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb) };
    if done != 0 {
        println!("memory,{label},private_mib={:.1},peak_working_set_mib={:.1}",
            counters.PrivateUsage as f64 / 1_048_576., counters.PeakWorkingSetSize as f64 / 1_048_576.);
    }
}

fn fnv(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash = (*hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
    }
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().expect("name an existing folder"));
    let root = std::path::absolute(root).unwrap();
    let samples: usize = args.next().map_or(100, |count| count.to_str().unwrap().parse().unwrap());

    let provider = Arc::new(FolderProvider::new(vec![root.clone()], &[]).unwrap());
    let started = Instant::now();
    provider.initialize().await.unwrap();
    println!("index_ms={}", started.elapsed().as_millis());
    memory("index");

    let mut known = Vec::new();
    read(&root, &mut known);
    // Newest first, and the lowercase name and then the lowercase path decide between equal dates.
    known.sort_by(|a, b| a.name().cmp(b.name()).then_with(|| a.key.cmp(&b.key)));
    println!("entries={}", known.len());
    assert_eq!(provider.status().indexed_entries, known.len());

    let march = {
        use chrono::{Local, NaiveDate, TimeZone};
        let ticks = |month| {
            let day = NaiveDate::from_ymd_opt(2026, month, 1).unwrap().and_hms_opt(0, 0, 0).unwrap();
            (Local.from_local_datetime(&day).unwrap().timestamp() as u64 + 11_644_473_600) * 10_000_000
        };
        ticks(3)..ticks(4)
    };
    use Ranking::{Name, Newest, Relevance, Size};
    let cases: Vec<(&str, &str, Ranking, Test)> = vec![
        ("exact", "0012345", Newest, words("0012345")),
        ("exact-name-order", "0012345", Name, words("0012345")),
        ("zero-plain", "zzqxvbnk", Newest, words("zzqxvbnk")),
        ("zero-letters-present", "tropeger", Newest, words("tropeger")),
        ("zero-two-words", "budget zzqxvbnk", Newest, words("budget zzqxvbnk")),
        ("zero-with-symbol", "absent-ef8047", Newest, words("absent-ef8047")),
        ("one-letter", "e", Newest, words("e")),
        ("one-letter-name-order", "e", Name, words("e")),
        ("common", "report", Newest, words("report")),
        ("common-name-order", "report", Name, words("report")),
        ("common-relevance", "report", Relevance, words("report")),
        ("common-size", "report", Size, words("report")),
        ("two-words", "budget report", Newest, words("budget report")),
        ("three-words", "budget report 00", Newest, words("budget report 00")),
        ("two-words-relevance", "report budget", Relevance, words("report budget")),
        ("unicode", "ОТЧ", Newest, words("отч")),
        ("extension", "ext:pdf", Newest, Box::new(|file| extension(file) == "pdf")),
        ("word-and-extension", "report ext:pdf;docx", Newest, Box::new(|file| file.name().contains("report") && ["pdf", "docx"].contains(&extension(file)))),
        ("date", "modified:2026-03", Newest, Box::new({ let march = march.clone(); move |file| march.contains(&file.written) })),
        ("word-and-date", "report modified:2026-03", Newest, Box::new(move |file| file.name().contains("report") && march.contains(&file.written))),
        ("size", "size:>500b", Newest, Box::new(|file| !file.folder && file.size > 500)),
        ("size-order", "size:>500b", Size, Box::new(|file| !file.folder && file.size > 500)),
        ("type", "type:pdf", Newest, Box::new(|file| extension(file) == "pdf")),
        ("path", "large\\budget", Newest, Box::new(|file| file.key.contains("large/budget"))),
        ("everything", "", Newest, Box::new(|_| true)),
    ];
    for (label, text, rank, test) in &cases {
        let mut expected: Vec<&Known> = known.iter().filter(|file| test(file)).collect();
        // Both sorts keep the order by name between equals.
        match rank {
            Name => {}
            Newest => expected.sort_by_key(|file| std::cmp::Reverse(file.written)),
            Size => expected.sort_by_key(|file| (std::cmp::Reverse(file.size), std::cmp::Reverse(file.written))),
            Relevance => expected.sort_by_key(|file| {
                (text.split(' ').map(|word| fit(file, word)).sum::<u64>(), file.name().len(), std::cmp::Reverse(file.written))
            }),
        }
        // Folder sizes have no meaning, so their place among empty files is not compared.
        let compare = |offset: usize, rows: &[velocity_core::SearchResult]| {
            let wanted = &expected[offset.min(expected.len())..(offset + rows.len()).min(expected.len())];
            assert_eq!(rows.len(), wanted.len(), "{label} at {offset}");
            for (row, file) in rows.iter().zip(wanted) {
                assert_eq!(row.path, file.path, "{label} at {offset}");
            }
        };
        let mut times = Vec::with_capacity(samples);
        for sample in 0..samples + 3 {
            let started = Instant::now();
            let page = provider.search(request(text, *rank, 0, PAGE)).await.unwrap();
            let time = started.elapsed();
            if sample >= 3 { times.push(time); }
            assert_eq!(page.total_count, Some(expected.len()), "{label}");
            if !expected.is_empty() {
                assert_eq!(page.results.len(), expected.len().min(PAGE), "{label}");
                if *label != "common-size" { compare(0, &page.results); }
            }
        }
        report(label, &mut times);
        println!("digest,{label},total={}", expected.len());
        // Every page follows the one before, without gaps or repeated rows.
        let mut seen = 0;
        for offset in (0..expected.len()).step_by(expected.len().div_ceil(6).max(1)) {
            let page = provider.search(request(text, *rank, offset, PAGE)).await.unwrap();
            assert_eq!(page.results.len(), (expected.len() - offset).min(PAGE), "{label} at {offset}");
            if *label != "common-size" { compare(offset, &page.results); }
            seen += page.results.len();
        }
        assert!(seen > 0 || expected.is_empty());
    }

    for (label, text) in [
        ("typo-swap", "bugdet"), ("typo-missing", "reprt"), ("typo-extra", "harbouur"), ("typo-wrong", "qusrter"),
        ("typo-two-words", "budgt reprt"), ("typo-and-word", "bugdet report"), ("typo-and-filter", "bugdet ext:pdf"),
        ("fuzzy-joined", "budgetreport"), ("fuzzy-two-mistakes", "radeings"), ("fuzzy-initials", "brx"),
        ("fuzzy-long", "harbourinvoicesurvey"), ("fuzzy-unicode", "παράδιεγμα"),
    ] {
        let mut times = Vec::with_capacity(samples);
        let mut hash = 0xcbf2_9ce4_8422_2325;
        let mut found = 0;
        for sample in 0..samples + 3 {
            let started = Instant::now();
            let page = provider.search(request(text, Newest, 0, PAGE)).await.unwrap();
            let time = started.elapsed();
            if sample >= 3 { times.push(time); }
            if sample == 0 {
                assert_eq!(page.total_count, Some(0), "{label} must have no exact match");
                found = page.results.len();
                for row in &page.results {
                    fnv(&mut hash, row.path.strip_prefix(&root).unwrap().to_str().unwrap().as_bytes());
                    for span in &row.suggested_name {
                        fnv(&mut hash, span.text.as_bytes());
                        fnv(&mut hash, &[u8::from(span.matched)]);
                    }
                }
            }
        }
        report(label, &mut times);
        println!("digest,{label},rows={found},{hash:016x}");
    }

    // The last pages of a long list.
    for part in [10, 50, 100] {
        let offset = (known.len() * part / 100).saturating_sub(PAGE);
        let mut times = Vec::new();
        for _ in 0..samples.min(30) {
            let started = Instant::now();
            assert_eq!(provider.search(request("", Newest, offset, PAGE)).await.unwrap().results.len(), PAGE);
            times.push(started.elapsed());
        }
        report(&format!("page-at-{part}-percent"), &mut times);
    }

    // Quick typing: every search but the last is dropped after a millisecond.
    let mut times = Vec::new();
    let mut stops = Vec::new();
    for _ in 0..samples.min(50) {
        for text in ["re", "rep", "repo", "repor"] {
            let (search, text) = (provider.clone(), text.to_owned());
            let job = tokio::spawn(async move { search.search(request(&text, Newest, 0, PAGE)).await.map(|page| page.results.len()) });
            tokio::time::sleep(Duration::from_millis(1)).await;
            let started = Instant::now();
            job.abort();
            let _ = job.await;
            stops.push(started.elapsed());
        }
        let started = Instant::now();
        assert!(provider.search(request("report", Newest, 0, PAGE)).await.unwrap().total_count.unwrap() > 0);
        times.push(started.elapsed());
    }
    report("search-after-canceled-ones", &mut times);
    report("canceled-search-ends", &mut stops);

    // Searches while the folder is read once more. The answer may not change.
    let before = provider.search(request("report", Newest, 0, PAGE)).await.unwrap();
    let scan = tokio::spawn({ let provider = provider.clone(); async move { provider.reindex().await } });
    let mut times = Vec::new();
    while !scan.is_finished() {
        let started = Instant::now();
        let page = provider.search(request("report", Newest, 0, PAGE)).await.unwrap();
        times.push(started.elapsed());
        assert_eq!(page.total_count, before.total_count);
        assert!(page.results.iter().map(|row| &row.path).eq(before.results.iter().map(|row| &row.path)));
    }
    scan.await.unwrap().unwrap();
    if !times.is_empty() { report("common-while-indexing", &mut times); }
    memory("end");
    println!("correct=true");
}
