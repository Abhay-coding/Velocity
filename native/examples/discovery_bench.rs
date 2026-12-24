//! Measures ranked searches the way the app sends them.
//!
//! cargo run --release -p velocity-native --example discovery_bench -- prepare <folder> <entries>
//! cargo run --release -p velocity-native --example discovery_bench -- run <folder> <entries>
//!
//! With VELOCITY_ARCHIVES=1000 the search also covers that many archives with 500 files each.
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use velocity_core::{IndexProvider, SearchQuery};
use velocity_native::{FolderProvider, Inside, InsideFile, Listing};

const WORDS: [&str; 40] = [
    "budget", "report", "invoice", "meeting", "notes", "holiday", "photo", "design", "draft",
    "final", "contract", "summary", "project", "plan", "review", "backup", "release", "client",
    "presentation", "schedule", "research", "analysis", "family", "travel", "recipe", "music",
    "lecture", "chapter", "thesis", "resume", "screenshot", "inventory", "payroll", "marketing",
    "campaign", "roadmap", "proposal", "estimate", "ticket", "export",
];
const EXTENSIONS: [&str; 16] = [
    "pdf", "docx", "jpg", "png", "txt", "xlsx", "mp4", "md", "rs", "js", "json", "zip", "pptx",
    "mp3", "csv", "log",
];
const FILES_PER_FOLDER: usize = 249;

fn mix(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
    value ^ (value >> 31)
}

fn prepare(root: &Path, count: usize) -> std::io::Result<()> {
    fs::create_dir(root)?;
    let folders = count / (FILES_PER_FOLDER + 1);
    let workers = 8;
    let now = SystemTime::now();
    std::thread::scope(|scope| {
        for worker in 0..workers {
            scope.spawn(move || {
                for folder in (worker..folders).step_by(workers) {
                    let path = root.join(format!("{}-{folder:05}", WORDS[mix(folder as u64) as usize % WORDS.len()]));
                    fs::create_dir(&path).unwrap();
                    for index in 0..FILES_PER_FOLDER {
                        let number = folder * FILES_PER_FOLDER + index;
                        let seed = mix(number as u64 + 1);
                        let name = format!(
                            "{}-{}-{number:07}.{}",
                            WORDS[seed as usize % 40],
                            WORDS[(seed >> 8) as usize % 40],
                            EXTENSIONS[(seed >> 16) as usize % 16]
                        );
                        let mut file = fs::File::create_new(path.join(name)).unwrap();
                        file.write_all(&[b'x'; 500][..(seed >> 24) as usize % 500]).unwrap();
                        file.set_modified(now - Duration::from_secs((seed >> 32) % (3 * 365 * 86_400))).unwrap();
                    }
                }
            });
        }
    });
    Ok(())
}

fn query(text: &str, offset: usize) -> SearchQuery {
    SearchQuery {
        scope: None,
        text: text.into(),
        max_results: 100,
        offset,
        kind: Default::default(),
        roots: Vec::new(),
        rank: velocity_core::index_provider::Ranking::Newest,
        only: None,
        close: 0,
        inside: true,
    }
}

/// Archives are read in rounds, as the app does it.
fn add_archives(provider: &FolderProvider, root: &Path, count: usize) {
    let started = Instant::now();
    for first in (0..count).step_by(100) {
        let listings = (first..count.min(first + 100)).map(|archive| Listing {
            archive: root.join(format!("{}-{archive:05}.zip", WORDS[mix(archive as u64) as usize % 40])),
            modified: 1,
            size: 1,
            files: (0..500).map(|index| {
                let seed = mix((archive * 500 + index) as u64 + 1);
                InsideFile {
                    name: format!("{}/{}-{}-{:07}.{}", WORDS[index / 50], WORDS[seed as usize % 40], WORDS[(seed >> 8) as usize % 40], archive * 500 + index, EXTENSIONS[(seed >> 16) as usize % 16]),
                    size: Some(seed % 100_000),
                    modified: Some(1_700_000_000 + seed % 50_000_000),
                }
            }).collect(),
        }).collect();
        let (next, full): (Inside, bool) = provider.inside().with(|_| true, listings, usize::MAX);
        assert!(!full);
        provider.set_inside(std::sync::Arc::new(next));
    }
    let inside = provider.inside();
    println!("archives={} names={} bytes={:.1}MB build={:.2}s", inside.archives(), inside.len(), inside.bytes() as f64 / 1048576., started.elapsed().as_secs_f64());
}

#[cfg(windows)]
mod process {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };

    pub fn cpu_us() -> u128 {
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
        let ticks = |time: FILETIME| (u128::from(time.dwHighDateTime) << 32) | u128::from(time.dwLowDateTime);
        (ticks(kernel) + ticks(user)) / 10
    }

    /// Windows takes an idle app's memory back. The next search has to fault it in again.
    pub fn go_cold() {
        unsafe { K32EmptyWorkingSet(GetCurrentProcess()) };
    }

    pub fn memory() -> (usize, usize) {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb) };
        (counters.PrivateUsage, counters.PeakPagefileUsage)
    }
}

#[cfg(not(windows))]
mod process {
    pub fn cpu_us() -> u128 { 0 }
    pub fn go_cold() {}
    pub fn memory() -> (usize, usize) { (0, 0) }
}

/// Stop sampling a slow case after this long. The sample count is printed with each row.
const LIMIT: Duration = Duration::from_secs(4);

async fn measure(provider: &FolderProvider, label: &str, text: &str, offset: usize, cold: bool, samples: usize) {
    let mut wall = Vec::new();
    let mut cpu = 0;
    let mut total = None;
    let started = Instant::now();
    while wall.len() < samples && (wall.is_empty() || started.elapsed() < LIMIT) {
        if cold { process::go_cold(); }
        let before = process::cpu_us();
        let begin = Instant::now();
        let page = provider.search(query(text, offset)).await.unwrap();
        wall.push(begin.elapsed().as_micros());
        cpu += process::cpu_us() - before;
        total = page.total_count;
    }
    wall.sort_unstable();
    let at = |percent: usize| wall[(wall.len() * percent).div_ceil(100) - 1] as f64 / 1000.;
    println!(
        "{label:<22} {:<5} n={:<3} matches={:<8} p50={:>10.2}ms p95={:>10.2}ms cpu/query={:>9.2}ms",
        if cold { "cold" } else { "warm" }, wall.len(), total.unwrap_or(0), at(50), at(95),
        cpu as f64 / wall.len() as f64 / 1000.
    );
}

#[tokio::main]
async fn main() {
    // A fourth argument runs only the cases whose name contains it.
    let args: Vec<_> = std::env::args().skip(1).take(3).collect();
    let [mode, folder, count] = args.as_slice() else { panic!("prepare|run <folder> <entries>") };
    let folder = PathBuf::from(folder);
    let count: usize = count.parse().unwrap();
    let started = Instant::now();
    if mode == "prepare" {
        prepare(&folder, count).unwrap();
        println!("prepared {count} entries in {:.1}s", started.elapsed().as_secs_f64());
        return;
    }
    let provider = FolderProvider::new(vec![folder.clone()], &[]).unwrap();
    let before = process::cpu_us();
    provider.initialize().await.unwrap();
    let (private, peak) = process::memory();
    println!(
        "index entries={} build={:.2}s cpu={:.2}s private={:.1}MB peak={:.1}MB",
        provider.status().indexed_entries, started.elapsed().as_secs_f64(),
        (process::cpu_us() - before) as f64 / 1e6, private as f64 / 1048576., peak as f64 / 1048576.
    );
    if let Some(archives) = std::env::var("VELOCITY_ARCHIVES").ok().and_then(|count| count.parse().ok()) {
        add_archives(&provider, &folder, archives);
        let (private, peak) = process::memory();
        println!("with archives private={:.1}MB peak={:.1}MB", private as f64 / 1048576., peak as f64 / 1048576.);
    }
    let year = "modified:2026-01-01..2026-12-31";
    let cases = [
        ("one common word", "report".to_owned(), 0),
        ("two words", "budget report".into(), 0),
        ("very common letters", "re".into(), 0),
        ("one exact file", "0050123".into(), 0),
        ("type filter", "ext:pdf invoice".into(), 0),
        ("date filter", format!("invoice {year}"), 0),
        ("page 50", "report".into(), 5_000),
        ("no match", "zzqqxx".into(), 0),
        ("typo", "0050123 bugdet".into(), 0),
        ("typo everywhere", "presentatoin".into(), 0),
    ];
    let chosen = std::env::args().nth(4).unwrap_or_default();
    for (label, text, offset) in cases.iter().filter(|(label, ..)| label.contains(&chosen)) {
        measure(&provider, label, text, *offset, true, 20).await;
        measure(&provider, label, text, *offset, false, 100).await;
    }
    let (private, peak) = process::memory();
    println!("after searches private={:.1}MB peak={:.1}MB", private as f64 / 1048576., peak as f64 / 1048576.);
}
