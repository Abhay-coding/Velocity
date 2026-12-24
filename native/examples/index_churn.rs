use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use velocity_core::{index_provider::SearchKind, IndexProvider, SearchQuery};
use velocity_native::{FolderProvider, RootState};

const BATCHES: usize = 8;
const FILES: usize = 256;

fn query(scope: &Path, text: impl Into<String>, limit: usize) -> SearchQuery {
    SearchQuery {
        scope: Some(scope.to_owned()),
        text: text.into(),
        max_results: limit,
        offset: 0,
        roots: Vec::new(),
        rank: Default::default(),
        only: None,
        close: 0,
        inside: false,
        kind: SearchKind::Files,
    }
}

fn p95(samples: &mut [u128]) -> u128 {
    samples.sort_unstable();
    samples[(samples.len() * 95).div_ceil(100) - 1]
}

#[cfg(windows)]
fn process_usage() -> (u128, u64, u64) {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{
            GetCurrentProcess, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS,
        },
    };
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    let mut io = IO_COUNTERS::default();
    unsafe {
        let process = GetCurrentProcess();
        assert_ne!(GetProcessTimes(process, created, exited, kernel, user), 0);
        assert_ne!(GetProcessIoCounters(process, &mut io), 0);
    }
    let micros = |time: FILETIME| {
        ((u128::from(time.dwHighDateTime) << 32) + u128::from(time.dwLowDateTime)) / 10
    };
    (
        micros(*kernel) + micros(*user),
        io.ReadTransferCount,
        io.WriteTransferCount,
    )
}

#[cfg(not(windows))]
fn process_usage() -> (u128, u64, u64) {
    (0, 0, 0)
}

#[tokio::main]
async fn main() -> io::Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let mut arguments = std::env::args_os().skip(1);
    let fixture = PathBuf::from(arguments.next().expect("supply a new fixture directory"));
    let low_impact = match arguments
        .next()
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
    {
        None => false,
        Some("--low-impact") => true,
        _ => panic!("expected --low-impact or no option"),
    };
    assert!(arguments.next().is_none());
    fs::create_dir(&fixture)?;
    let fixture = fixture.canonicalize()?;
    let changed = fixture.join("changed");
    let healthy = fixture.join("healthy");
    fs::create_dir(&changed)?;
    fs::create_dir(&healthy)?;
    for index in 0..20_000 {
        fs::File::create(healthy.join(format!("reference-report-{index:05}.txt")))?;
    }
    let original = changed.join("original");
    let moved = changed.join("moved");
    fs::create_dir(&original)?;
    let mut expected = BTreeSet::new();
    for index in 0..1024 {
        let name = format!("relocated-{index:04}.txt");
        fs::File::create(original.join(&name))?;
        expected.insert(moved.join(name));
    }
    let provider = Arc::new(
        FolderProvider::new(vec![healthy.clone(), changed.clone()], &[])
            .unwrap()
            .with_low_impact(low_impact),
    );
    let monitor = provider.start_monitor();
    tokio::time::timeout(Duration::from_secs(30), async {
        while !provider
            .status()
            .roots
            .iter()
            .all(|root| root.state == RootState::Ready)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("initial folder snapshot");

    let mut typing = Vec::new();
    let mut event = Vec::new();
    let before = process_usage();
    let mut last_event = Instant::now();
    for batch in 0..BATCHES {
        let root = changed.clone();
        let (marker, done) = tokio::sync::oneshot::channel();
        let marker_name = format!("sentinel-{batch:02}.txt");
        let marker_path = changed.join(&marker_name);
        let output = marker_path.clone();
        let writer = tokio::task::spawn_blocking(move || -> io::Result<()> {
            for file in 0..FILES {
                fs::File::create(root.join(format!("built-{batch:02}-{file:04}.tmp")))?;
            }
            fs::File::create(output)?;
            let _ = marker.send(Instant::now());
            Ok(())
        });
        let elapsed = tokio::time::timeout(Duration::from_secs(30), async {
            let mut done = Some(done);
            loop {
                let start = Instant::now();
                let page = provider
                    .search(query(&healthy, "report-0000", 100))
                    .await
                    .unwrap();
                typing.push(start.elapsed().as_micros());
                assert_eq!(page.total_count, Some(10));
                let page = provider
                    .search(query(&changed, &marker_name, 1))
                    .await
                    .unwrap();
                if page
                    .results
                    .first()
                    .is_some_and(|row| row.path == marker_path)
                {
                    last_event = done.take().unwrap().await.unwrap();
                    break last_event.elapsed().as_micros();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("burst marker became searchable");
        writer.await.unwrap()?;
        event.push(elapsed);
        expected.insert(marker_path);
        expected
            .extend((0..FILES).map(|file| changed.join(format!("built-{batch:02}-{file:04}.tmp"))));
    }

    fs::rename(original, &moved)?;
    last_event = Instant::now();
    let backlog_us = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let page = provider
                .search(query(&changed, "", expected.len() + 1))
                .await
                .unwrap();
            let observed = page
                .results
                .iter()
                .map(|row| row.path.clone())
                .collect::<BTreeSet<_>>();
            if observed == expected {
                assert_eq!(page.results.len(), observed.len(), "duplicate index paths");
                break last_event.elapsed().as_micros();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the entire changed-root manifest converged");
    let after = process_usage();
    let idle_window = Instant::now();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let idle = process_usage();
    println!("churn low_impact={low_impact} file_creates={} moved_files=1024 healthy_query_p95_us={} event_to_visible_p95_us={} move_to_manifest_us={backlog_us} missing=0 extra=0 duplicates=0 cpu_us={} read_bytes={} write_bytes={} idle_cpu_us={} idle_wall_us={}",
        BATCHES * (FILES + 1), p95(&mut typing), p95(&mut event),
        after.0 - before.0, after.1 - before.1, after.2 - before.2,
        idle.0 - after.0, idle_window.elapsed().as_micros());
    provider.shutdown().await.unwrap();
    monitor.await.unwrap();
    Ok(())
}
