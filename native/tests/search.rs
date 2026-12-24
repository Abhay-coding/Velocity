use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicUsize, Ordering}, Arc},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::Value;
use velocity_core::{IndexProvider, SearchQuery, VelocityError};
use velocity_core::index_provider::{Ranking, SearchCompletion, SearchKind};
use velocity_native::{FolderProvider, Inside, InsideFile, Listing, RootState};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("velocity-native-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, relative: &str) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, relative).unwrap();
    }
}

async fn wait_for(mut predicate: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !predicate().await {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("folder monitor should settle");
}

#[tokio::test]
async fn newest_first_ranks_files_and_folders_before_paging() {
    let fixture = Fixture::new();
    fixture.file("report-a.txt");
    fixture.file("report-b.txt");
    fs::create_dir(fixture.0.join("report-folder")).unwrap();
    for (name, seconds) in [
        ("report-a.txt", 100_000),
        ("report-b.txt", 300_000),
        ("report-folder", 200_000),
    ] {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.access_mode(0x100).custom_flags(0x02000000); // FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS
        }
        options.open(fixture.0.join(name)).unwrap().set_modified(
            UNIX_EPOCH + Duration::from_secs(seconds)
        ).unwrap();
    }
    let provider = FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap();
    provider.initialize().await.unwrap();
    for (offset, expected) in ["report-b.txt", "report-folder", "report-a.txt"].iter().enumerate() {
        let mut request = query("report", offset, 1);
        request.rank = velocity_core::index_provider::Ranking::Newest;
        let page = provider.search(request).await.unwrap();
        assert_eq!(page.total_count, Some(3));
        assert_eq!(page.results[0].name, *expected);
    }
}

#[tokio::test]
async fn progressive_page_matches_the_exact_page_and_uses_the_same_revision() {
    let fixture = Fixture::new();
    for index in 0..8 {
        fixture.file(&format!("folder/report-{index}.txt"));
    }
    let provider = FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap();
    provider.initialize().await.unwrap();
    let query = query("report", 0, 3);
    let exact = provider.search(query.clone()).await.unwrap();
    let (send, receive) = tokio::sync::oneshot::channel();
    let completed = provider.search_progressive(query, Box::new(move |page| {
        send.send(page).unwrap();
    })).await.unwrap();
    let first = receive.await.unwrap();
    assert_eq!(first.snapshot_revision, exact.snapshot_revision);
    assert_eq!(first.total_count, None);
    assert!(first.partial);
    assert_eq!(
        first.results.iter().map(|row| &row.path).collect::<Vec<_>>(),
        exact.results.iter().map(|row| &row.path).collect::<Vec<_>>()
    );
    assert!(matches!(completed, SearchCompletion::Count { revision, total: 8 }
        if Some(revision) == first.snapshot_revision));
}

#[tokio::test]
async fn narrowing_keeps_matches_beyond_the_first_page_and_drops_older_revisions() {
    let fixture = Fixture::new();
    for file in ["deep/a/ab-first.txt", "deep/a/ab-second.txt", "deep/b/one/two/three/four/five/abcd-final.txt", "deep/b/one/two/three/four/five/abcd-next.pdf"] {
        fixture.file(file);
    }
    let provider = Arc::new(FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap());
    let monitor = provider.start_monitor();
    wait_for(async || provider.status().searchable).await;
    for (text, kind) in [
        ("ab", Default::default()), ("abc", Default::default()),
        ("abcd", Default::default()), ("ab", Default::default()),
        ("abcd", velocity_core::index_provider::SearchKind::Files),
        ("abcd ext:pdf", Default::default()), ("abcd", Default::default()),
    ] {
        let mut request = query(text, 0, 1);
        request.kind = kind;
        let page = provider.search(request.clone()).await.unwrap();
        let fresh = FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap();
        fresh.initialize().await.unwrap();
        let expected = fresh.search(request).await.unwrap();
        assert_eq!(page.total_count, expected.total_count);
        assert_eq!(page.results[0].path, expected.results[0].path);
    }
    let old = provider.search(query("ab", 0, 1)).await.unwrap();
    fs::rename(fixture.0.join("deep/b/one/two/three/four/five/abcd-final.txt"), fixture.0.join("deep/b/one/two/three/four/five/abc-new.txt")).unwrap();
    wait_for(async || provider.status().revision != old.snapshot_revision.unwrap()).await;
    let narrowed = provider.search(query("abc-n", 0, 1)).await.unwrap();
    assert_eq!(narrowed.total_count, Some(1));
    assert!(narrowed.results[0].path.ends_with("deep/b/one/two/three/four/five/abc-new.txt"));
    fs::rename(fixture.0.join("deep/b"), fixture.0.join("deep/renamed")).unwrap();
    wait_for(async || provider.status().revision != narrowed.snapshot_revision.unwrap()).await;
    let by_path = provider.search(query("deep\\renamed\\one\\two\\three\\four\\five\\abc-new", 0, 10)).await.unwrap();
    assert_eq!(by_path.total_count, Some(1));
    assert!(by_path.results[0].path.ends_with("deep/renamed/one/two/three/four/five/abc-new.txt"));
    provider.shutdown().await.unwrap();
    monitor.await.unwrap();
}

#[tokio::test]
async fn changing_scope_keeps_ready_roots_and_removes_old_matches_immediately() {
    let fixture = Fixture::new();
    fixture.file("first/scope-a.txt");
    fixture.file("second/scope-b.txt");
    let first = fixture.0.join("first");
    let second = fixture.0.join("second");
    let provider = FolderProvider::new(vec![first.clone()], &[]).unwrap();
    provider.initialize().await.unwrap();
    provider.replace_roots(vec![first, second.clone()]).await.unwrap();
    assert_eq!(provider.search(query("scope-a", 0, 10)).await.unwrap().total_count, Some(1));
    provider.initialize().await.unwrap();
    provider.replace_roots(vec![second]).await.unwrap();
    assert_eq!(provider.search(query("scope-a", 0, 10)).await.unwrap().total_count, Some(0));
    assert_eq!(provider.search(query("scope-b", 0, 10)).await.unwrap().total_count, Some(1));
}

#[tokio::test]
async fn suggests_near_names_only_after_an_exact_miss_within_scope() {
    let fixture = Fixture::new();
    for file in [
        "reports/quarterly budget.pdf", "reports/quarterly budget.docx",
        "archive/quarterly budget.pdf", "reports/résumé.pdf", "reports/qxy.txt",
        "reports/quarterly budget draft.pdf",
    ] {
        fixture.file(file);
    }
    for index in 1..=8 {
        fixture.file(&format!("archive/quarterly budget {index}.pdf"));
    }
    let provider = FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap();
    provider.initialize().await.unwrap();
    let scoped = format!("\"{}\" quaterly budg ext:pdf", fixture.0.join("reports").display());
    let page = provider.search(query(&scoped, 0, 10)).await.unwrap();
    assert_eq!(page.total_count, Some(0));
    assert_eq!(page.results.len(), 2);
    assert!(!page.partial);
    let row = &page.results[0];
    assert_eq!(row.path, fixture.0.join("reports/quarterly budget.pdf"));
    assert_eq!(
        row.suggested_name.iter().map(|span| (span.text.as_str(), span.matched)).collect::<Vec<_>>(),
        [("qua", true), ("r", false), ("terly", true), (" ", false), ("budg", true), ("et.pdf", false)],
    );
    let limited = provider.search(query("quaterly budg", 0, 10)).await.unwrap();
    assert_eq!(limited.results.len(), 5);
    assert!(!limited.partial);
    assert!(provider.search(query(&scoped, 1, 10)).await.unwrap().results.is_empty());

    let unicode = provider.search(query("résmué", 0, 10)).await.unwrap();
    assert_eq!(unicode.results[0].name, "résumé.pdf");
    assert_eq!(unicode.results[0].suggested_name[0].text, "résumé");
    assert!(unicode.results[0].suggested_name[0].matched);
    for text in ["qxz", "\"quaterly\"", "quaterly ext:zip"] {
        assert!(provider.search(query(text, 0, 10)).await.unwrap().results.is_empty(), "{text}");
    }
    let exact = provider.search(query("quarterly budg ext:pdf", 0, 20)).await.unwrap();
    assert!(exact.results.len() > 5);
    assert!(exact.results.iter().all(|row| row.suggested_name.is_empty()));
    let short = provider.search(query("qxy", 0, 10)).await.unwrap();
    assert_eq!(short.total_count, Some(1));
    assert!(short.results[0].suggested_name.is_empty());
}

#[tokio::test]
async fn combines_folder_extension_and_exclusion_filters() {
    let fixture = Fixture::new();
    fixture.file("Client Work/release.pdf");
    fixture.file("Client Work/old draft.pdf");
    fixture.file("Client Work/release.txt");
    fixture.file("Other Client Work/release.pdf");
    let provider = FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap();
    provider.initialize().await.unwrap();
    let filtered = provider.search(query("ext:pdf in:\"Client Work\" exclude:\"old draft\"", 0, 20)).await.unwrap();
    assert_eq!(filtered.total_count, Some(1));
    assert_eq!(filtered.results[0].path, fixture.0.join("Client Work/release.pdf"));
    let absolute = format!("ext:pdf in:\"{}\"", fixture.0.join("Client Work").display());
    assert_eq!(provider.search(query(&absolute, 0, 20)).await.unwrap().total_count, Some(2));
    for text in ["in:", "file:pdf", "ext:pdf;", "exclude:"] {
        assert!(matches!(provider.search(query(text, 0, 20)).await, Err(VelocityError::InvalidQuery(_))));
    }
}

#[tokio::test]
async fn follows_modified_dates_and_keeps_pages_consistent() {
    use chrono::{Local, TimeZone};
    let fixture = Fixture::new();
    let set_date = |name: &str, date: (i32, u32, u32)| {
        let time = Local.with_ymd_and_hms(date.0, date.1, date.2, 12, 0, 0).single().unwrap();
        fs::File::options().write(true).open(fixture.0.join(name)).unwrap()
            .set_modified(SystemTime::from(time)).unwrap();
    };
    for (name, date) in [
        ("Downloads/before.pdf", (2024, 1, 31)),
        ("Downloads/first.pdf", (2024, 2, 1)),
        ("Downloads/last.pdf", (2024, 2, 29)),
        ("Downloads/later.pdf", (2024, 3, 1)),
        ("Downloads/other-type.txt", (2024, 2, 29)),
        ("Projects/elsewhere.pdf", (2024, 2, 29)),
    ] {
        fixture.file(name);
        set_date(name, date);
    }
    let provider = Arc::new(FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap());
    let monitor = provider.start_monitor();
    wait_for(async || provider.status().searchable && !provider.status().scanning).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let text = "ext:pdf in:Downloads modified:2024-02-01..2024-02-29";
    let first = provider.search(query(text, 0, 1)).await.unwrap();
    let second = provider.search(query(text, 1, 1)).await.unwrap();
    assert_eq!(first.total_count, Some(2));
    assert_eq!(first.snapshot_revision, second.snapshot_revision);
    assert_eq!(first.results[0].name, "first.pdf");
    assert_eq!(second.results[0].name, "last.pdf");
    assert!(second.results[0].modified.is_some());
    set_date("Downloads/later.pdf", (2024, 2, 15));
    wait_for(async || provider.search(query(text, 0, 10)).await.unwrap().total_count == Some(3)).await;
    let changed = provider.search(query(text, 0, 10)).await.unwrap();
    assert_eq!(changed.total_count, Some(3));
    assert_ne!(changed.snapshot_revision, first.snapshot_revision);
    for invalid in ["2024-02-30", "01/02/2024", "2024-03-01..2024-02-29"] {
        assert!(matches!(provider.search(query(&format!("modified:{invalid}"), 0, 20)).await, Err(VelocityError::InvalidQuery(_))));
    }
    provider.shutdown().await.unwrap();
    monitor.await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn live_changes_and_reconnect_converge_independently() {
    let fixture = Fixture::new();
    fixture.file("live/old-folder/live-file.txt");
    let root = fixture.0.join("live");
    let other = Fixture::new();
    other.file("independent-file.txt");
    let provider = Arc::new(FolderProvider::new(vec![root.clone(), other.0.clone()], &[]).unwrap());
    let monitor = provider.start_monitor();
    wait_for(async || provider.status().revision > 0).await;
    fs::rename(root.join("old-folder"), root.join("new-folder")).unwrap();
    fs::hard_link(
        root.join("new-folder/live-file.txt"),
        root.join("live-link.txt"),
    )
    .unwrap();
    fs::remove_file(root.join("new-folder/live-file.txt")).unwrap();
    fs::write(root.join("new-folder/replacement-file.txt"), b"replacement").unwrap();
    wait_for(async || {
        let results = provider.search(query("", 0, 100)).await.unwrap();
        let actual: BTreeSet<_> = results.results.iter().map(|row| row.path.clone()).collect();
        actual
            == BTreeSet::from([
                root.join("live-link.txt"),
                root.join("new-folder"),
                root.join("new-folder/replacement-file.txt"),
                other.0.join("independent-file.txt"),
            ])
    })
    .await;

    fs::rename(&root, fixture.0.join("offline")).unwrap();
    wait_for(async || {
        provider
            .status()
            .roots
            .iter()
            .any(|entry| entry.root == root && entry.state == RootState::Unavailable)
    })
    .await;
    assert_eq!(
        provider
            .search(query("independent-file", 0, 100))
            .await
            .unwrap()
            .total_count,
        Some(1)
    );
    assert_eq!(
        provider
            .search(query("replacement-file", 0, 100))
            .await
            .unwrap()
            .total_count,
        Some(0)
    );
    fixture.file("offline/offline-change.txt");
    fs::rename(fixture.0.join("offline"), &root).unwrap();
    wait_for(async || {
        provider
            .search(query("offline-change", 0, 100))
            .await
            .unwrap()
            .total_count
            == Some(1)
    })
    .await;
    provider.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), monitor)
        .await
        .unwrap()
        .unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn paused_unavailable_root_waits_for_resume_while_healthy_root_updates() {
    let fixture = Fixture::new();
    fixture.file("healthy/initial.txt");
    fixture.file("remote/old-name.txt");
    let remote = fixture.0.join("remote");
    let offline = fixture.0.join("offline");
    let provider = Arc::new(FolderProvider::new(vec![fixture.0.join("healthy"), remote.clone()], &[]).unwrap());
    let monitor = provider.start_monitor();
    let remote_status = || provider.status().roots.into_iter().find(|root| root.root == remote).unwrap();
    wait_for(async || remote_status().state == RootState::Ready).await;
    fs::rename(&remote, &offline).unwrap();
    wait_for(async || remote_status().state == RootState::Unavailable).await;
    let updated = remote_status().last_successful_update;
    assert!(updated.is_some());
    provider.set_root_paused(&remote, true).unwrap();
    fs::rename(offline.join("old-name.txt"), offline.join("new-name.txt")).unwrap();
    fs::rename(&offline, &remote).unwrap();
    fixture.file("healthy/new-local.txt");
    wait_for(async || provider.search(query("new-local", 0, 10)).await.unwrap().total_count == Some(1)).await;
    provider.retry_unavailable().await.unwrap();
    assert_eq!(remote_status().last_successful_update, updated);
    assert_eq!(provider.search(query("new-name", 0, 10)).await.unwrap().total_count, Some(0));
    provider.set_root_paused(&remote, false).unwrap();
    provider.retry_root(&remote).await.unwrap();
    assert_eq!(provider.search(query("new-name", 0, 10)).await.unwrap().total_count, Some(1));
    assert_eq!(provider.search(query("old-name", 0, 10)).await.unwrap().total_count, Some(0));
    provider.shutdown().await.unwrap();
    monitor.await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn retry_keeps_an_independent_snapshot_searchable() {
    let fixture = Fixture::new();
    fixture.file("healthy/published-name.txt");
    let roots = vec![fixture.0.join("healthy"), fixture.0.join("unavailable")];
    let provider = FolderProvider::new(roots, &[]).unwrap();
    provider.initialize().await.unwrap();
    assert_eq!(provider.status().indexed_entries, 1);
    assert!(provider.status().searchable);
    fixture.file("unavailable/recovered-name.txt");
    fs::rename(
        fixture.0.join("healthy/published-name.txt"),
        fixture.0.join("healthy/edited-name.txt"),
    )
    .unwrap();

    provider.retry_unavailable().await.unwrap();
    assert_eq!(provider.status().indexed_entries, 2);
    assert_eq!(
        provider
            .search(query("recovered-name", 0, 10))
            .await
            .unwrap()
            .total_count,
        Some(1)
    );
    assert_eq!(
        provider
            .search(query("published-name", 0, 10))
            .await
            .unwrap()
            .total_count,
        Some(1)
    );
    assert_eq!(
        provider
            .search(query("edited-name", 0, 10))
            .await
            .unwrap()
            .total_count,
        Some(0)
    );

    provider.reindex().await.unwrap();
    assert_eq!(
        provider
            .search(query("edited-name", 0, 10))
            .await
            .unwrap()
            .total_count,
        Some(1)
    );
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "uses the temporary SMB share created by tools/verify-folder-reconnect.ps1"]
async fn network_root_reconnects_and_reconciles_downtime() {
    let stage = PathBuf::from(std::env::var_os("VELOCITY_M8_STAGE").unwrap());
    let remote = PathBuf::from(std::env::var_os("VELOCITY_M8_SHARE").unwrap());
    let local = stage.join("local");
    let backing = stage.join("network");
    let provider = Arc::new(FolderProvider::new(vec![remote.clone(), local.clone()], &[]).unwrap());
    let monitor = provider.start_monitor();
    let healthy = local.join("still-searchable.txt");
    let old = remote.join("before-disconnect.txt");
    let state = |root: &Path| {
        provider
            .status()
            .roots
            .into_iter()
            .find(|item| item.root == root)
            .unwrap()
            .state
    };
    wait_for(async || state(&remote) == RootState::Ready && state(&local) == RootState::Ready)
        .await;
    assert!(matches_manifest(&provider, &[(old, false), (healthy.clone(), false)]).await);

    fs::write(stage.join("offline-request"), "").unwrap();
    wait_for(async || {
        assert_eq!(state(&local), RootState::Ready);
        assert_eq!(
            provider
                .search(query("still-searchable", 0, 10))
                .await
                .unwrap()
                .total_count,
            Some(1)
        );
        state(&remote) == RootState::Unavailable
    })
    .await;
    assert!(matches_manifest(&provider, &[(healthy.clone(), false)]).await);
    assert!(fs::read_dir(&remote).is_err());
    let previous_update = provider.status().roots.into_iter().find(|root| root.root == remote).unwrap().last_successful_update;
    assert!(previous_update.is_some());
    provider.set_root_paused(&remote, true).unwrap();
    fs::create_dir(backing.join("changed-offline")).unwrap();
    fs::rename(backing.join("before-disconnect.txt"), backing.join("changed-offline/after-reconnect.txt")).unwrap();
    fs::write(stage.join("offline-observed"), "").unwrap();
    wait_for(async || fs::read_dir(&remote).is_ok()).await;
    let local_edit = local.join("healthy-while-paused.txt");
    fs::write(&local_edit, "healthy change").unwrap();
    wait_for(async || provider.search(query("healthy-while-paused", 0, 10)).await.unwrap().total_count == Some(1)).await;
    tokio::time::sleep(Duration::from_millis(2350)).await;
    let paused = provider.status().roots.into_iter().find(|root| root.root == remote).unwrap();
    assert!(paused.paused && paused.state == RootState::Unavailable);
    assert_eq!(paused.last_successful_update, previous_update);
    assert_eq!(provider.search(query("after-reconnect", 0, 10)).await.unwrap().total_count, Some(0));
    provider.set_root_paused(&remote, false).unwrap();
    provider.retry_root(&remote).await.unwrap();

    let updated = remote.join("changed-offline/after-reconnect.txt");
    let dir = remote.join("changed-offline");
    let recovered = [
        (healthy.clone(), false),
        (local_edit.clone(), false),
        (dir.clone(), true),
        (updated, false),
    ];
    wait_for(async || {
        assert_eq!(state(&local), RootState::Ready);
        assert_eq!(
            provider
                .search(query("still-searchable", 0, 10))
                .await
                .unwrap()
                .total_count,
            Some(1)
        );
        state(&remote) == RootState::Ready && matches_manifest(&provider, &recovered).await
    })
    .await;
    assert!(provider.status().roots.into_iter().find(|root| root.root == remote).unwrap().last_successful_update > previous_update);
    provider.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), monitor)
        .await
        .unwrap()
        .unwrap();

    fs::rename(
        backing.join("changed-offline/after-reconnect.txt"),
        backing.join("after-downtime.txt"),
    )
    .unwrap();
    fs::remove_dir(backing.join("changed-offline")).unwrap();
    let restarted = FolderProvider::new(vec![remote.clone(), local], &[]).unwrap();
    restarted.initialize().await.unwrap();
    assert!(
        matches_manifest(
            &restarted,
            &[(healthy, false), (local_edit, false), (remote.join("after-downtime.txt"), false)]
        )
        .await
    );
    println!("The SMB root stayed paused after reconnect, the local root kept updating, and resuming only the share caught up the offline rename and counts");
}

#[cfg(windows)]
async fn matches_manifest(provider: &FolderProvider, manifest: &[(PathBuf, bool)]) -> bool {
    let page = provider
        .search(query("", 0, manifest.len() + 1))
        .await
        .unwrap();
    page.total_count == Some(manifest.len())
        && page
            .results
            .into_iter()
            .map(|row| (row.path, row.is_directory))
            .collect::<BTreeSet<_>>()
            == manifest.iter().cloned().collect()
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "applies and removes a deny ACL on an isolated test directory"]
async fn denied_subtree_is_absent_from_results_and_counts() {
    use std::process::Command;

    let fixture = Fixture::new();
    fixture.file("public-budget.txt");
    fixture.file("restricted/private-budget.txt");
    let restricted = fixture.0.join("restricted");
    let provider =
        Arc::new(FolderProvider::new(vec![fixture.0.clone(), restricted.clone()], &[]).unwrap());
    let monitor = provider.start_monitor();
    wait_for(async || {
        provider
            .search(query("budget", 0, 100))
            .await
            .ok()
            .and_then(|page| page.total_count)
            == Some(2)
    })
    .await;
    let whoami = Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .unwrap();
    assert!(whoami.status.success());
    let output = String::from_utf8_lossy(&whoami.stdout);
    let sid = output.trim().rsplit(',').next().unwrap().trim_matches('"');
    assert!(sid.starts_with("S-1-"));
    let trustee = format!("*{sid}");
    let grant = format!("{trustee}:(RD)");
    let deny = Command::new("icacls")
        .arg(&restricted)
        .args(["/deny", &grant])
        .output()
        .unwrap();
    assert!(deny.status.success(), "{:?}", deny);

    let denied = fs::read_dir(&restricted).is_err();
    let reconciled = tokio::time::timeout(Duration::from_secs(10), async {
        while !provider
            .status()
            .roots
            .iter()
            .any(|root| root.root == restricted && root.state == RootState::AccessDenied)
        {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await;
    let found = provider.search(query("budget", 0, 100)).await;
    let restore = Command::new("icacls")
        .arg(&restricted)
        .args(["/remove:d", &trustee])
        .output()
        .unwrap();
    assert!(restore.status.success(), "{:?}", restore);
    reconciled.expect("access change should withdraw the restricted root");
    assert!(denied);
    let found = found.unwrap();
    assert_eq!(found.total_count, Some(1));
    assert_eq!(found.results[0].path, fixture.0.join("public-budget.txt"));
    wait_for(async || {
        provider
            .search(query("budget", 0, 100))
            .await
            .ok()
            .and_then(|page| page.total_count)
            == Some(2)
    })
    .await;
    provider.shutdown().await.unwrap();
    monitor.await.unwrap();
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn query(text: &str, offset: usize, max_results: usize) -> SearchQuery {
    SearchQuery {
        scope: None,
        text: text.into(),
        roots: Vec::new(),
        rank: Default::default(),
        only: None,
        close: 0,
        inside: false,
        kind: Default::default(),
        offset,
        max_results,
    }
}

/// A real folder with the same files is the model for what an archive has to give.
#[tokio::test]
async fn files_in_archives_search_like_files_in_a_folder() {
    let (packed, plain) = (Fixture::new(), Fixture::new());
    let mut files = Vec::new();
    for (index, name) in ["Report.txt", "report.txt.bak", "Annual report.pdf", "Alpha.md", "réport ä.txt", "zeta.txt"].iter().enumerate() {
        for (at, folder) in ["", "docs/", "Old.zip/", "Old.zip/Docs/deep/", "z/b.7z/"].iter().enumerate() {
            files.push((format!("{folder}{name}"), (index * 7 + at * 3) % 5 * 100, 1_700_000_000 + (index * 5 + at) as u64 % 7 * 1000));
        }
    }
    let write = |root: &Fixture, (path, size, time): &(String, usize, u64)| {
        root.file(path);
        let file = fs::File::options().write(true).open(root.0.join(path)).unwrap();
        file.set_len(*size as u64).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(*time)).unwrap();
    };
    let mut listings = Vec::new();
    for archive in ["Old.zip", "z/b.7z"] {
        let files = files.iter().filter_map(|(path, size, time)| Some(InsideFile {
            name: path.strip_prefix(archive)?[1..].to_owned(),
            size: Some(*size as u64),
            modified: Some(*time),
        })).collect();
        listings.push(Listing { archive: packed.0.join(archive), modified: 1, size: 1, files });
    }
    for file in &files {
        write(&plain, file);
        if !file.0.contains(".zip") && !file.0.contains(".7z") {
            write(&packed, file);
        }
    }
    let with_archives = FolderProvider::new(vec![packed.0.clone()], &[]).unwrap();
    let model = FolderProvider::new(vec![plain.0.clone()], &[]).unwrap();
    with_archives.initialize().await.unwrap();
    model.initialize().await.unwrap();
    let before = with_archives.status().revision;
    with_archives.set_inside(Arc::new(Inside::default().with(|_| true, listings, usize::MAX).0));
    assert_ne!(with_archives.status().revision, before);
    let ask = |root: &Fixture, text: &str, offset, limit| SearchQuery {
        kind: SearchKind::Files,
        inside: true,
        roots: vec![root.0.clone()],
        ..query(text, offset, limit)
    };
    let show = |page: &velocity_core::index_provider::SearchResults, root: &Fixture| -> Vec<_> {
        page.results.iter().map(|row| (relative(&row.path, &root.0), row.name.clone(), row.size, row.modified, row.extension.clone())).collect()
    };
    let texts = [
        "report", "", "zeta", "docs/", "old.zip/docs", "zip/re", "ext:txt", "ext:txt;bak exclude:ann", "size:>150b", "modified:2023", "type:document",
        "in:docs", "in:deep", "b.7z/ report", "ä",
    ];
    for text in texts {
        for rank in velocity_core::index_provider::Ranking::ALL {
            for (offset, limit) in [(0, 100), (0, 3), (2, 5), (7, 4), (100, 5), (0, 0)] {
                let page = with_archives.search(SearchQuery { rank, ..ask(&packed, text, offset, limit) }).await;
                let wanted = model.search(SearchQuery { rank, ..ask(&plain, text, offset, limit) }).await;
                let (page, wanted) = match (page, wanted) {
                    (Ok(page), Ok(wanted)) => (page, wanted),
                    (page, wanted) => panic!("{text}: {:?} {:?}", page.err(), wanted.err()),
                };
                assert_eq!(page.total_count, wanted.total_count, "{text} {rank:?}");
                assert_ne!(wanted.total_count, Some(0), "{text}");
                assert_eq!(show(&page, &packed), show(&wanted, &plain), "{text} {rank:?} {offset} {limit}");
            }
        }
    }
    // A search that is limited to some files, two of them ordered by how close they are.
    let some = |root: &Fixture| Some(Arc::new(["zeta.txt", "Old.zip/Alpha.md", "z/b.7z/Report.txt", "docs/Alpha.md"].map(|path| root.0.join(path)).to_vec()));
    for rank in velocity_core::index_provider::Ranking::ALL {
        let page = with_archives.search(SearchQuery { rank, only: some(&packed), close: 2, ..ask(&packed, "", 0, 9) }).await.unwrap();
        let wanted = model.search(SearchQuery { rank, only: some(&plain), close: 2, ..ask(&plain, "", 0, 9) }).await.unwrap();
        assert_eq!(page.results.len(), 4);
        assert_eq!(show(&page, &packed), show(&wanted, &plain), "{rank:?}");
    }
    // Only searches that ask for them find these files, and they know their archive.
    let page = with_archives.search(SearchQuery { inside: false, ..ask(&packed, "report", 0, 100) }).await.unwrap();
    assert!(page.results.iter().all(|row| row.archive.is_none()) && page.total_count == Some(6));
    let page = with_archives.search(ask(&packed, "in:deep", 0, 1)).await.unwrap();
    assert_eq!(page.results[0].archive, Some(packed.0.join("Old.zip")));
    assert_eq!(with_archives.search(SearchQuery { kind: SearchKind::Folders, ..ask(&packed, "deep", 0, 9) }).await.unwrap().total_count, Some(0));
}

fn relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap()
        .to_str()
        .unwrap()
        .replace('\\', "/")
}

#[tokio::test]
async fn scope_query_order_and_paging() {
    let fixture = Fixture::new();
    for path in [
        "alpha/Budget Draft.pdf",
        "beta/Budget Draft.pdf",
        "beta/予算 budget.pdf",
        "beta/Annual BUDGET.xlsx",
        "beta/budget archive/rare-7f3a.txt",
        "excluded/budget-hidden.pdf",
    ] {
        fixture.file(path);
    }
    let other = Fixture::new();
    other.file("budget-second-root.txt");
    let skipped = fixture.0.join("excluded");
    let missing = fixture.0.join("missing");
    let provider = FolderProvider::new(
        vec![
            fixture.0.join("beta"),
            fixture.0.clone(),
            other.0.clone(),
            missing.clone(),
            skipped,
        ],
        &["**/excluded/**".into()],
    )
    .unwrap();
    provider.initialize().await.unwrap();
    let status = provider.status();
    assert_eq!(
        status
            .roots
            .iter()
            .filter(|root| root.state == RootState::Ready)
            .count(),
        2
    );
    assert!(status.roots.iter().any(|root| root.skipped == 1));
    // A missing nested root is still reported even though its parent was indexed.
    assert!(status
        .roots
        .iter()
        .any(|root| root.root == missing && root.state == RootState::Unavailable));

    let all = provider.search(query("BuDgEt", 0, 100)).await.unwrap();
    assert_eq!(all.total_count, Some(6));
    assert!(!all.partial);
    let paths: Vec<_> = all
        .results
        .iter()
        .map(|result| result.path.clone())
        .collect();
    assert_eq!(paths.iter().collect::<BTreeSet<_>>().len(), 6);
    assert!(paths.contains(&other.0.join("budget-second-root.txt")));
    for offset in [0, 2, 4, 6, usize::MAX] {
        let page = provider.search(query("BuDgEt", offset, 2)).await.unwrap();
        assert_eq!(page.total_count, Some(6));
        assert_eq!(page.partial, offset < 4);
        let expected: Vec<_> = paths.iter().skip(offset).take(2).collect();
        assert_eq!(
            page.results.iter().map(|row| &row.path).collect::<Vec<_>>(),
            expected
        );
    }
    let count = provider.search(query("budget", 0, 0)).await.unwrap();
    assert_eq!(count.total_count, Some(6));
    assert!(count.results.is_empty() && count.partial);
    for (text, expected) in [
        (
            "ext:PDF budget",
            vec![
                "alpha/Budget Draft.pdf",
                "beta/Budget Draft.pdf",
                "beta/予算 budget.pdf",
            ],
        ),
        (
            "file: ext:.PDF;xlsx budget",
            vec![
                "beta/Annual BUDGET.xlsx",
                "alpha/Budget Draft.pdf",
                "beta/Budget Draft.pdf",
                "beta/予算 budget.pdf",
            ],
        ),
        ("folder: budget", vec!["beta/budget archive"]),
        ("folder: ext:pdf;xlsx", vec![]),
        (
            "\"budget draft\"",
            vec!["alpha/Budget Draft.pdf", "beta/Budget Draft.pdf"],
        ),
        ("\"beta\\budget draft.pdf\"", vec!["beta/Budget Draft.pdf"]),
        ("rare-7f3a", vec!["beta/budget archive/rare-7f3a.txt"]),
        ("no-match-67e2", vec![]),
    ] {
        let found = provider.search(query(text, 0, 100)).await.unwrap();
        assert_eq!(found.total_count, Some(expected.len()), "{text}");
        assert_eq!(
            found
                .results
                .iter()
                .map(|row| relative(&row.path, &fixture.0))
                .collect::<Vec<_>>(),
            expected,
            "{text}"
        );
    }
    for invalid in [
        "content:secret",
        "ext:",
        "ext:pdf;",
        "ext:pdf;;xlsx",
        "ext:pdf;*.xlsx",
        "budget | archive",
        "!budget",
        "<budget archive>",
        "budget*",
        "case:budget",
        "regex:budget",
        "custom-macro:",
        "size:bananas",
        "type:sandwich",
        "sort:sideways",
        "modified:whenever",
        "\"budget",
    ] {
        assert!(
            matches!(
                provider.search(query(invalid, 0, 100)).await,
                Err(VelocityError::InvalidQuery(_))
            ),
            "{invalid}"
        );
    }
}

#[tokio::test]
async fn warm_snapshot_search_uses_only_indexed_names() {
    let fixture = Fixture::new();
    fixture.file("old-search-name.txt");
    let provider = FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap();
    provider.initialize().await.unwrap();
    provider.pause_indexing().await.unwrap();
    fs::rename(
        fixture.0.join("old-search-name.txt"),
        fixture.0.join("new-search-name.txt"),
    )
    .unwrap();
    let page = provider.search(query("old-search", 0, 10)).await.unwrap();
    assert_eq!(page.results[0].path, fixture.0.join("old-search-name.txt"));
    assert_eq!(page.results[0].size, Some("old-search-name.txt".len() as u64));
    assert!(page.results[0].modified.is_some());
    provider.resume_indexing().await.unwrap();
    assert_eq!(
        provider
            .search(query("old-search", 0, 10))
            .await
            .unwrap()
            .total_count,
        Some(0)
    );
    assert_eq!(
        provider
            .search(query("new-search", 0, 10))
            .await
            .unwrap()
            .total_count,
        Some(1)
    );
}

#[tokio::test]
#[ignore = "requires a Windows fixture created with tools/search-fixture.ps1"]
async fn windows_fixture_matches_manifest() {
    let manifest_path =
        std::env::var_os("VELOCITY_FIXTURE_MANIFEST").expect("set VELOCITY_FIXTURE_MANIFEST");
    let json = fs::read_to_string(manifest_path).unwrap();
    let manifest: Value = serde_json::from_str(json.trim_start_matches('\u{feff}')).unwrap();
    let root = PathBuf::from(manifest["root"].as_str().unwrap());
    let provider = FolderProvider::new(vec![root.clone()], &["**/excluded/**".into()]).unwrap();
    provider.initialize().await.unwrap();
    let entries: BTreeMap<_, _> = manifest["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["path"].as_str().unwrap().to_owned(),
                row["type"] == "directory",
            )
        })
        .collect();
    let result = provider.search(query("", 0, usize::MAX)).await.unwrap();
    assert_eq!(result.total_count, Some(entries.len()));
    assert_eq!(
        result
            .results
            .iter()
            .map(|row| (relative(&row.path, &root), row.is_directory))
            .collect::<BTreeMap<_, _>>(),
        entries
    );
    for case in manifest["queries"].as_array().unwrap() {
        let text = case["query"].as_str().unwrap();
        let expected: BTreeSet<_> = case["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap().to_owned())
            .collect();
        let result = provider.search(query(text, 0, 100)).await.unwrap();
        assert_eq!(result.total_count, Some(expected.len()), "{text}");
        assert_eq!(
            result
                .results
                .iter()
                .map(|row| relative(&row.path, &root))
                .collect::<BTreeSet<_>>(),
            expected,
            "{text}"
        );
    }
    let duplicate = provider.search(query("予算-budget", 0, 100)).await.unwrap();
    assert_eq!(duplicate.total_count, Some(2));
    for row in duplicate.results {
        assert_eq!(
            fs::read_to_string(&row.path).unwrap(),
            relative(&row.path, &root)
        );
    }
}

fn names(page: &velocity_core::index_provider::SearchResults) -> Vec<&str> {
    page.results.iter().map(|row| row.name.as_str()).collect()
}

fn set_time(path: &Path, seconds: u64) {
    fs::File::options().write(true).open(path).unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
}

#[tokio::test]
async fn every_ranking_keeps_one_global_order_across_pages() {
    let fixture = Fixture::new();
    for index in 0..40_u64 {
        let name = format!("{}/{}-{index}.txt", index % 7, ["my report", "report", "annual report", "prereport"][index as usize % 4]);
        fixture.file(&name);
        let path = fixture.0.join(&name);
        fs::write(&path, vec![b'x'; (index as usize * 37) % 11 * 100]).unwrap();
        // Several files share a date, so ties have to be stable too.
        set_time(&path, 1_700_000_000 + (index * 7 % 5) * 1000);
    }
    let provider = FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap();
    provider.initialize().await.unwrap();
    for rank in Ranking::ALL {
        let mut request = query("report", 0, 100);
        request.rank = rank;
        let all = provider.search(request.clone()).await.unwrap();
        assert_eq!(all.total_count, Some(40));
        let mut paged = Vec::new();
        for offset in (0..42).step_by(3) {
            (request.offset, request.max_results) = (offset, 3);
            let page = provider.search(request.clone()).await.unwrap();
            assert_eq!(page.snapshot_revision, all.snapshot_revision);
            assert_eq!(page.partial, offset + 3 < 40);
            paged.extend(page.results.into_iter().map(|row| row.path));
        }
        assert_eq!(paged, all.results.iter().map(|row| row.path.clone()).collect::<Vec<_>>(), "{rank:?}");
        let ordered = |key: fn(&velocity_core::SearchResult) -> u64| all.results.windows(2).all(|pair| key(&pair[0]) >= key(&pair[1]));
        match rank {
            Ranking::Newest => assert!(ordered(|row| row.modified.unwrap())),
            Ranking::Size => assert!(ordered(|row| row.size.unwrap())),
            Ranking::Name => assert!(all.results.windows(2).all(|pair| pair[0].name <= pair[1].name)),
            Ranking::Relevance => {
                assert!(all.results[..10].iter().all(|row| row.name.starts_with("report")));
                assert!(all.results[30..].iter().all(|row| row.name.starts_with("prereport")));
            }
        }
        let typed = provider.search(query(&format!("report sort:{}", rank.name()), 0, 100)).await.unwrap();
        assert_eq!(names(&typed), names(&all));
    }
}

#[tokio::test]
async fn filters_by_kind_size_and_several_folders() {
    let fixture = Fixture::new();
    for (name, size) in [("a/photo.JPG", 2048), ("b/clip.mp4", 5000), ("c/letter.pdf", 0), ("c/table.xlsx", 1024), ("a/jpg", 10)] {
        fixture.file(name);
        fs::write(fixture.0.join(name), vec![b'x'; size]).unwrap();
    }
    let provider = FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap();
    provider.initialize().await.unwrap();
    for (text, expected) in [
        ("type:image", vec!["photo.JPG"]),
        ("type:image;video", vec!["clip.mp4", "photo.JPG"]),
        ("type:folder", vec!["a", "b", "c"]),
        ("type:document", vec!["letter.pdf"]),
        ("size:empty", vec!["letter.pdf"]),
        ("size:>1kb", vec!["clip.mp4", "photo.JPG"]),
        ("size:1kb", vec!["table.xlsx"]),
        ("modified:today type:spreadsheet", vec!["table.xlsx"]),
        ("modified:<2001-01-01", vec![]),
    ] {
        let page = provider.search(query(text, 0, 20)).await.unwrap();
        assert_eq!(names(&page), expected, "{text}");
        assert_eq!(page.total_count, Some(expected.len()));
    }
    let mut request = query("", 0, 20);
    request.roots = vec![fixture.0.join("a"), fixture.0.join("b")];
    assert_eq!(names(&provider.search(request.clone()).await.unwrap()), ["clip.mp4", "jpg", "photo.JPG"]);
    request.scope = Some(fixture.0.join("b"));
    assert_eq!(names(&provider.search(request).await.unwrap()), ["clip.mp4"]);
    let mut request = query("content:anything", 0, 20);
    assert!(matches!(provider.search(request.clone()).await, Err(VelocityError::InvalidQuery(_))));
    request.only = Some(Arc::new(vec![fixture.0.join("c/letter.pdf"), fixture.0.join("missing.txt"), fixture.0.join("a/PHOTO.jpg")]));
    assert_eq!(names(&provider.search(request.clone()).await.unwrap()), ["letter.pdf", "photo.JPG"]);
    // Files that are only similar follow the others, closest first, on every page.
    request.only = Some(Arc::new(["a/photo.JPG", "c/letter.pdf", "b/clip.mp4", "c/table.xlsx"].map(|path| fixture.0.join(path)).into()));
    request.close = 3;
    for rank in [Ranking::Newest, Ranking::Relevance] {
        request.rank = rank;
        let mut seen = Vec::new();
        for offset in 0..4 {
            (request.offset, request.max_results) = (offset, 1);
            seen.extend(provider.search(request.clone()).await.unwrap().results.into_iter().map(|row| row.path));
        }
        assert_eq!(&seen, &**request.only.as_ref().unwrap(), "{rank:?}");
    }
}

#[cfg(windows)]
#[tokio::test]
async fn writes_move_files_up_without_a_new_snapshot() {
    let fixture = Fixture::new();
    for (name, seconds) in [("note-a.txt", 1_600_000_000), ("note-b.txt", 1_600_001_000), ("other.txt", 1_600_002_000)] {
        fixture.file(name);
        set_time(&fixture.0.join(name), seconds);
    }
    let provider = Arc::new(FolderProvider::new(vec![fixture.0.clone()], &[]).unwrap());
    let monitor = provider.start_monitor();
    wait_for(async || provider.status().searchable && !provider.status().scanning).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let mut request = query("note", 0, 10);
    request.rank = Ranking::Newest;
    let before = provider.search(request.clone()).await.unwrap();
    assert_eq!(names(&before), ["note-b.txt", "note-a.txt"]);
    let status = provider.status();
    fs::write(fixture.0.join("other.txt"), "changed").unwrap();
    wait_for(async || provider.status().metadata_revision != status.metadata_revision).await;
    let same = provider.search(request.clone()).await.unwrap();
    assert_eq!(same.snapshot_revision, before.snapshot_revision, "an unrelated write must not reload the list");
    fs::write(fixture.0.join("note-a.txt"), "a longer note").unwrap();
    wait_for(async || names(&provider.search(request.clone()).await.unwrap()) == ["note-a.txt", "note-b.txt"]).await;
    let after = provider.search(request).await.unwrap();
    assert_ne!(after.snapshot_revision, before.snapshot_revision);
    assert_eq!(after.results[0].size, Some(13));
    assert_eq!(provider.status().revision, status.revision, "a write must not rebuild the list");
    provider.shutdown().await.unwrap();
    monitor.await.unwrap();
}
