use std::collections::BTreeMap;

use super::*;

const KINDS: [&str; 4] = ["zip", "7z", "rar", "tar"];

/// One thing inside a test archive.
#[derive(Clone, Copy)]
enum Item<'a> {
    File(&'a str, &'a [u8]),
    Folder(&'a str),
    Link(&'a str, &'a str),
}
use Item::*;

const WHEN: u64 = 1_600_000_000;

pub(crate) fn pack_files(kind: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    pack(kind, &files.iter().map(|&(name, data)| File(name, data)).collect::<Vec<_>>())
}

fn pack(kind: &str, items: &[Item<'_>]) -> Vec<u8> {
    match kind {
        "zip" => pack_zip(items),
        "7z" => pack_seven(items),
        "rar" => pack_rar(items),
        _ => pack_tar(items),
    }
}

fn pack_zip(items: &[Item<'_>]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for item in items {
        match *item {
            File(name, data) => {
                zip.start_file(name, options).unwrap();
                zip.write_all(data).unwrap();
            }
            Folder(name) => zip.add_directory(name, options).unwrap(),
            Link(name, target) => zip.add_symlink(name, target, options).unwrap(),
        }
    }
    zip.finish().unwrap().into_inner()
}

fn pack_seven(items: &[Item<'_>]) -> Vec<u8> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let mut seven = ArchiveWriter::new(io::Cursor::new(Vec::new())).unwrap();
    for item in items {
        let (entry, data) = match *item {
            File(name, data) => (ArchiveEntry::new_file(name), Some(data)),
            Folder(name) => (ArchiveEntry::new_directory(name), None),
            Link(name, target) => {
                let mut entry = ArchiveEntry::new_file(name);
                entry.has_windows_attributes = true;
                entry.windows_attributes = 0o120777 << 16 | 0x8000;
                (entry, Some(target.as_bytes()))
            }
        };
        seven.push_archive_entry(entry, data).unwrap();
    }
    seven.finish().unwrap().into_inner()
}

fn pack_rar(items: &[Item<'_>]) -> Vec<u8> {
    let mut rar = rars::Builder::new(rars::ArchiveVersion::Rar50).allow_duplicate_names(true);
    let when = Some(rars::Timestamp::from_unix_seconds(WHEN as i64));
    for item in items {
        match *item {
            File(name, data) => rar.add_bytes(name.into(), data.into(), when, None),
            Folder(name) => rar.add_directory(name.into(), when, None),
            Link(name, target) => rar.add_unix_symlink(name.into(), target.into(), false, when, None),
        }
        .unwrap();
    }
    rar.to_bytes().unwrap()
}

fn pack_tar(items: &[Item<'_>]) -> Vec<u8> {
    let mut tar = Vec::new();
    for item in items {
        let (name, data, link, flag) = match *item {
            File(name, data) => (name, data, "", b'0'),
            Folder(name) => (name, &[][..], "", b'5'),
            Link(name, target) => (name, &[][..], target, b'2'),
        };
        let mut head = [0; 512];
        let mut put = |at: usize, text: &[u8]| head[at..at + text.len()].copy_from_slice(text);
        put(0, name.as_bytes());
        put(100, b"0000644\0");
        put(108, b"0000000\0");
        put(116, b"0000000\0");
        put(124, format!("{:011o}\0", data.len()).as_bytes());
        put(136, format!("{WHEN:011o}\0").as_bytes());
        put(148, b"        ");
        put(156, &[flag]);
        put(157, link.as_bytes());
        put(257, b"ustar\x0000");
        let sum: u32 = head.iter().map(|&byte| u32::from(byte)).sum();
        head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        tar.extend(head);
        tar.extend(data);
        tar.resize(tar.len().next_multiple_of(512), 0);
    }
    tar.resize(tar.len() + 1024, 0);
    tar
}

/// Data that no format can make smaller.
fn noise(length: usize) -> Vec<u8> {
    let mut seed = 0x9e37_79b9u32;
    std::iter::repeat_with(|| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as u8
    })
    .take(length)
    .collect()
}

struct Room {
    root: tempfile::TempDir,
    archive: PathBuf,
    /// The folder that files are allowed to reach.
    to: PathBuf,
    switches: Switches,
}

impl Room {
    fn new(kind: &str, data: &[u8]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let (archive, to) = (root.path().join(format!("holiday.{kind}")), root.path().join("inner/to"));
        fs::write(&archive, data).unwrap();
        fs::create_dir_all(&to).unwrap();
        Self { archive, to, switches: Switches::default(), root }
    }

    fn go(&self, shape: Shape, conflict: Conflict) -> (Outcome, Placed) {
        let plan = forecast(&self.archive, Some((&self.to, shape)), &self.switches);
        let mut outcome = unpack(&self.archive, &self.to, shape, plan.ok().and_then(|plan| plan.needed), &self.switches).unwrap();
        let mut placed = Placed::default();
        let control = TransferControl::new(&self.switches.cancel);
        if let Some(unpacked) = outcome.unpacked.take() {
            unpacked.place(conflict, &control, &mut placed).unwrap();
        }
        self.clean();
        (outcome, placed)
    }

    /// Nothing may ever appear outside the chosen folder, and no hidden folder may stay.
    fn clean(&self) {
        let names = |folder: &Path| {
            let mut names: Vec<_> = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        };
        assert_eq!(names(self.root.path()).len(), 2, "{:?}", names(self.root.path()));
        assert_eq!(names(&self.root.path().join("inner")), ["to"]);
        let left = names(&self.to);
        assert!(left.iter().all(|name| !name.starts_with(".velocity")), "{left:?}");
    }

    fn tree(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        let mut found = BTreeMap::new();
        let mut open = vec![self.to.clone()];
        while let Some(folder) = open.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(&self.to).unwrap().to_str().unwrap().replace('\\', "/");
                assert!(!path.is_symlink());
                if path.is_dir() {
                    open.push(path);
                    found.insert(name, None);
                } else {
                    found.insert(name, Some(fs::read(path).unwrap()));
                }
            }
        }
        found
    }

    fn names(&self) -> Vec<String> {
        self.tree().into_keys().collect()
    }
}

fn reasons(outcome: &Outcome) -> Vec<String> {
    outcome.problems.iter().map(|problem| format!("{}: {}", problem.source.file_name().unwrap_or_default().to_string_lossy(), problem.reason)).collect()
}

#[test]
fn chosen_names_land_side_by_side() {
    let pick = Pick::new(["docs/a.txt".into(), "old/A.txt".into(), "docs/sub".into()]);
    assert_eq!(pick.place("docs/a.txt").as_deref(), Some("a.txt"));
    assert_eq!(pick.place("old/A.txt").as_deref(), Some("A (2).txt"));
    assert_eq!(pick.place("docs/sub/deep/x").as_deref(), Some("sub/deep/x"));
    assert_eq!(pick.place("docs/sub").as_deref(), Some("sub"));
    assert_eq!((pick.place("docs/subway"), pick.place("docs")), (None, None));
}

#[test]
fn every_format_unpacks_names_folders_and_dates() {
    let long = noise(2_800_000);
    for kind in KINDS {
        let special = "trip/été 日本.txt";
        let items = [Folder("trip/"), File("trip/a/one.txt", b"one"), File(special, b"two"), File("trip/none.txt", b""), File("trip/long.bin", &long), Folder("trip/empty/")];
        let room = Room::new(kind, &pack(kind, &items));
        fs::write(mark_of(&room.archive), b"[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        let (outcome, placed) = room.go(Shape::Smart, Conflict::KeepBoth);
        assert!(outcome.failure.is_none() && outcome.problems.is_empty(), "{kind}: {:?} {:?}", outcome.failure, reasons(&outcome));
        let tree = room.tree();
        assert_eq!(tree.len(), 7, "{kind}: {:?}", room.names());
        assert_eq!(tree["trip/long.bin"].as_deref(), Some(&long[..]), "{kind}");
        assert_eq!(tree[special].as_deref(), Some(&b"two"[..]), "{kind}");
        assert_eq!(tree["trip/none.txt"].as_deref(), Some(&b""[..]), "{kind}");
        assert_eq!(tree["trip/empty"], None, "{kind}");
        assert_eq!(placed.arrived, [room.to.join("trip")], "{kind}: one folder goes straight in");
        assert_eq!(room.switches.progress.files.load(Ordering::Relaxed), 4, "{kind}");
        let file = room.to.join("trip/a/one.txt");
        assert!(fs::read_to_string(mark_of(&file)).unwrap().contains("ZoneId=3"), "{kind}");
        if matches!(kind, "rar" | "tar") {
            assert_eq!(file.metadata().unwrap().modified().unwrap(), UNIX_EPOCH + Duration::from_secs(WHEN), "{kind}");
        }
        let outcome = test(&room.archive, None, &Switches::default());
        assert!(outcome.failure.is_none() && outcome.problems.is_empty(), "{kind}");
    }
}

#[test]
fn several_items_get_a_folder_unless_told_otherwise() {
    let items = [File("a.txt", b"a"), File("b.txt", b"b")];
    for (shape, expected) in [
        (Shape::Smart, &["holiday", "holiday/a.txt", "holiday/b.txt"][..]),
        (Shape::Folder, &["holiday", "holiday/a.txt", "holiday/b.txt"]),
        (Shape::Here, &["a.txt", "b.txt"]),
    ] {
        let room = Room::new("zip", &pack("zip", &items));
        room.go(shape, Conflict::KeepBoth);
        assert_eq!(room.names(), expected);
    }
    for (name, expected) in [("a.b.zip", "a.b"), ("x.tar.gz", "x"), ("film.part01.rar", "film"), ("con.zip", "Archive"), ("...zip", "Archive")] {
        assert_eq!(stem(Path::new(name)), expected);
    }
}

#[test]
fn names_that_lead_elsewhere_are_refused_in_every_format() {
    let bad = [
        "../out.txt", "..\\out.txt", "a/../../out.txt", "/out.txt", "\\out.txt", "\\\\server\\share\\out.txt", "C:/out.txt", "C:out.txt",
        "good.txt:hidden", "con", "a/NUL.txt", "com1.log", "name.", "name ", "a/ /b", "line\nbreak", "what?.txt", "turn\u{202e}txt.exe",
    ];
    for kind in KINDS {
        for name in bad {
            let Ok(data) = std::panic::catch_unwind(|| pack(kind, &[File(name, b"bad"), File("fine.txt", b"fine")])) else {
                println!("{kind} cannot hold {name:?}");
                continue;
            };
            let room = Room::new(kind, &data);
            let (outcome, _) = room.go(Shape::Here, Conflict::KeepBoth);
            assert_eq!(room.names(), ["fine.txt"], "{kind} {name:?} {:?}", outcome.failure);
            assert_eq!(outcome.problems.len(), 1, "{kind} {name:?}: {:?}", reasons(&outcome));
        }
        let deep = vec!["d"; 200].join("/");
        if kind != "tar" {
            let room = Room::new(kind, &pack(kind, &[File(&deep, b"deep"), File("fine.txt", b"fine")]));
            let (outcome, _) = room.go(Shape::Here, Conflict::KeepBoth);
            assert_eq!((room.names(), outcome.problems.len()), (vec!["fine.txt".to_owned()], 1), "{kind}");
        }
    }
}

#[test]
fn links_are_never_made_or_followed() {
    for kind in KINDS {
        let items = [Link("door", ".."), File("door/out.txt", b"through"), Link("win", "C:\\Windows"), File("fine.txt", b"fine")];
        let room = Room::new(kind, &pack(kind, &items));
        let (outcome, _) = room.go(Shape::Here, Conflict::KeepBoth);
        assert_eq!(room.names(), ["door", "door/out.txt", "fine.txt"], "{kind}: {:?}", outcome.failure);
        assert_eq!(outcome.problems.iter().filter(|problem| problem.reason.contains("Links")).count(), 2, "{kind}: {:?}", reasons(&outcome));
    }
}

#[test]
fn repeated_names_never_replace_each_other() {
    for kind in ["7z", "rar", "tar"] {
        let items = [File("a.txt", b"first"), File("A.TXT", b"second"), File("a.txt/b", b"third"), File("fine.txt", b"fine")];
        let room = Room::new(kind, &pack(kind, &items));
        let (outcome, _) = room.go(Shape::Here, Conflict::KeepBoth);
        assert_eq!(room.tree()["a.txt"].as_deref(), Some(&b"first"[..]), "{kind}");
        assert_eq!((room.names().len(), outcome.problems.len()), (2, 2), "{kind}: {:?} {:?}", outcome.failure, reasons(&outcome));
    }
}

#[test]
fn existing_files_stay_unless_replacing_was_chosen() {
    let data = pack("zip", &[File("trip/a.txt", b"new a"), File("trip/b.txt", b"new b")]);
    let old = |room: &Room| {
        fs::create_dir(room.to.join("trip")).unwrap();
        fs::write(room.to.join("trip/a.txt"), b"old a").unwrap();
        fs::write(room.to.join("trip/mine.txt"), b"mine").unwrap();
    };
    let room = Room::new("zip", &data);
    old(&room);
    assert_eq!(forecast(&room.archive, Some((&room.to, Shape::Smart)), &room.switches).unwrap().taken, 1);
    let (_, placed) = room.go(Shape::Smart, Conflict::KeepBoth);
    assert_eq!(room.names(), ["trip", "trip (2)", "trip (2)/a.txt", "trip (2)/b.txt", "trip/a.txt", "trip/mine.txt"]);
    assert_eq!((placed.skipped, placed.receipts.len()), (0, 1));

    let room = Room::new("zip", &data);
    old(&room);
    let (_, placed) = room.go(Shape::Smart, Conflict::Skip);
    assert_eq!(room.tree()["trip/a.txt"].as_deref(), Some(&b"old a"[..]));
    assert_eq!(room.tree()["trip/b.txt"].as_deref(), Some(&b"new b"[..]));
    assert_eq!((placed.skipped, placed.receipts.len()), (1, 1));

    let room = Room::new("zip", &data);
    old(&room);
    let outcome = unpack(&room.archive, &room.to, Shape::Smart, None, &room.switches).unwrap();
    let control = TransferControl { set_aside: |path, _, _| Ok(fs::rename(path, path.with_extension("aside"))?), ..TransferControl::new(&room.switches.cancel) };
    outcome.unpacked.as_ref().unwrap().place(Conflict::Replace, &control, &mut Placed::default()).unwrap();
    assert_eq!(room.tree()["trip/a.txt"].as_deref(), Some(&b"new a"[..]));
    assert_eq!(fs::read(room.to.join("trip/a.aside")).unwrap(), b"old a");
    assert_eq!(fs::read(room.to.join("trip/mine.txt")).unwrap(), b"mine");
}

#[test]
fn undo_takes_back_only_what_was_extracted() {
    let room = Room::new("zip", &pack("zip", &[File("trip/a.txt", b"a"), Folder("trip/empty/")]));
    let (_, mut placed) = room.go(Shape::Smart, Conflict::KeepBoth);
    placed.receipts[0].toggle().unwrap();
    assert!(!room.to.join("trip").exists());
    placed.receipts[0].toggle().unwrap();
    // The receipt keeps its own hidden folder for the next undo.
    let names: Vec<_> = room.names().into_iter().filter(|name| !name.starts_with(".velocity-undo-")).collect();
    assert_eq!(names, ["trip", "trip/a.txt", "trip/empty"]);
    fs::write(room.to.join("trip/later.txt"), b"my own work").unwrap();
    let error = placed.receipts[0].toggle().unwrap_err();
    assert!(error.to_string().contains("changed"), "{error:#}");
    assert!(room.to.join("trip/later.txt").exists());
}

#[test]
fn archives_that_grow_enormously_wait_for_a_yes() {
    let zeros = vec![0; 8 << 20];
    for kind in ["zip", "7z", "rar"] {
        let room = Room::new(kind, &pack(kind, &[File("zeros.bin", &zeros)]));
        let (cancel, question) = (room.switches.cancel.clone(), room.switches.progress.clone());
        std::thread::scope(|scope| {
            let work = scope.spawn(|| room.go(Shape::Here, Conflict::KeepBoth));
            let limit = std::time::Instant::now() + Duration::from_secs(20);
            while !matches!(*question.question.lock().unwrap(), Question::Huge(_)) {
                assert!(std::time::Instant::now() < limit && !work.is_finished(), "{kind} never asked");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(room.switches.pause.load(Ordering::Acquire));
            cancel.store(true, Ordering::Release);
            work.join().unwrap();
        });
        assert!(room.names().is_empty(), "{kind}");

        let room = Room::new(kind, &fs::read(&room.archive).unwrap());
        *room.switches.progress.question.lock().unwrap() = Question::Accepted;
        room.go(Shape::Here, Conflict::KeepBoth);
        assert_eq!(room.tree()["zeros.bin"].as_deref(), Some(&zeros[..]), "{kind}");
    }
}

#[test]
fn work_with_a_time_limit_ends_and_never_asks() {
    let zeros = vec![0; 8 << 20];
    for kind in ["zip", "7z", "rar"] {
        let mut room = Room::new(kind, &pack(kind, &[File("zeros.bin", &zeros)]));
        room.switches.until = Some(std::time::Instant::now() + Duration::from_secs(60));
        let (outcome, _) = room.go(Shape::Here, Conflict::KeepBoth);
        assert!(room.names().is_empty() && (outcome.failure.is_some() || !outcome.problems.is_empty()), "{kind}");
        assert!(!room.switches.pause.load(Ordering::Acquire), "{kind}");
    }
    for kind in ["zip", "7z", "rar", "tar"] {
        let mut room = Room::new(kind, &pack(kind, &[File("a.txt", b"a")]));
        room.switches.until = Some(std::time::Instant::now());
        assert!(unpack(&room.archive, &room.to, Shape::Here, Some(1), &room.switches).unwrap().failure.is_some(), "{kind}");
        assert!(room.names().is_empty(), "{kind}");
    }
}

#[test]
fn passing_over_a_huge_packed_file_can_be_stopped() {
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    packed.write_all(&pack("tar", &[File("zeros.bin", &vec![0; 8 << 20]), File("b.txt", b"b")])).unwrap();
    let room = Room::new("tar.gz", &packed.finish().unwrap());
    let open = || {
        let mut stream = crate::archives::system_reader::Stream::open(std::slice::from_ref(&room.archive), crate::archives::formats::Format::Stream).unwrap();
        stream.entry().unwrap().unwrap();
        stream
    };
    let mut asked = 0;
    let stopped = open().skip(|| {
        asked += 1;
        asked == 3
    });
    assert!(stopped.is_err() && asked == 3);
    let mut stream = open();
    stream.skip(|| false).unwrap();
    assert_eq!(stream.entry().unwrap().unwrap().name.as_deref(), Some("b.txt"));
}

#[test]
fn a_size_that_is_not_true_is_noticed() {
    let mut data = pack("zip", &[File("lie.bin", &[7; 5000]), File("fine.txt", b"fine")]);
    let real = 5000u32.to_le_bytes();
    let places: Vec<_> = (0..data.len() - 4).filter(|&at| data[at..at + 4] == real).collect();
    assert!(places.len() >= 2);
    for said in [10u32, 1 << 30] {
        for &at in &places {
            data[at..at + 4].copy_from_slice(&said.to_le_bytes());
        }
        let room = Room::new("zip", &data);
        *room.switches.progress.question.lock().unwrap() = Question::Accepted;
        let (outcome, _) = room.go(Shape::Here, Conflict::KeepBoth);
        assert_eq!(room.names(), ["fine.txt"]);
        assert!(outcome.problems[0].reason.starts_with("Damaged"), "{:?}", reasons(&outcome));
    }
}

#[test]
fn one_damaged_file_does_not_stop_the_others() {
    let noise = noise(40_000);
    for kind in ["zip", "7z", "rar"] {
        let mut data = pack(kind, &[File("one.bin", &noise), File("two.bin", &noise[1..]), File("three.bin", &noise[2..])]);
        let at = data.len() / 2;
        data[at..at + 8].iter_mut().for_each(|byte| *byte ^= 0xff);
        let room = Room::new(kind, &data);
        let (outcome, _) = room.go(Shape::Here, Conflict::KeepBoth);
        assert_eq!(room.names(), ["one.bin", "three.bin"], "{kind}: {:?}", outcome.failure);
        assert_eq!(reasons(&outcome).len(), 1, "{kind}: {:?}", reasons(&outcome));
        let tested = test(&room.archive, None, &Switches::default());
        assert_eq!(tested.problems.len(), 1, "{kind}");
    }
}

/// Breaks archives at random places. Whatever happens, it has to end and stay in its folder.
#[test]
fn random_damage_never_breaks_out_or_hangs() {
    let text = b"The quick brown fox jumps over the lazy dog. ".repeat(60);
    let items = [Folder("trip/"), File("trip/a.txt", &text), File("trip/b.txt", b"short"), Link("trip/link", "a.txt"), File("c.bin", &text[5..])];
    let kinds = KINDS.map(|kind| (kind, pack(kind, &items)));
    let rounds = std::env::var("VELOCITY_DAMAGE_ROUNDS").ok().and_then(|rounds| rounds.parse().ok()).unwrap_or(60u64);
    std::thread::scope(|scope| {
        for (kind, data) in &kinds {
            scope.spawn(move || {
                let mut seed = 0x9e37_79b9_7f4a_7c15u64;
                let mut next = |below: usize| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed >> 16) as usize % below
                };
                for round in 0..rounds {
                    let mut data = data.clone();
                    for _ in 0..1 + next(4) {
                        let at = next(data.len());
                        data[at] = next(256) as u8;
                    }
                    if round % 8 == 0 {
                        data.truncate(next(data.len()));
                    }
                    let room = Room::new(kind, &data);
                    // Nobody is there to answer.
                    *room.switches.progress.question.lock().unwrap() = Question::Accepted;
                    let started = std::time::Instant::now();
                    room.go(Shape::Here, Conflict::KeepBoth);
                    assert!(started.elapsed() < Duration::from_secs(20), "{kind} round {round} took {:?}", started.elapsed());
                    test(&room.archive, None, &room.switches);
                }
            });
        }
    });
}

#[test]
fn locked_files_are_named_and_the_rest_arrives() {
    let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("secret.txt", options.with_aes_encryption(zip::AesMode::Aes256, "key")).unwrap();
    zip.write_all(b"secret").unwrap();
    zip.start_file("open.txt", options).unwrap();
    zip.write_all(b"open").unwrap();
    let room = Room::new("zip", &zip.finish().unwrap().into_inner());
    let (outcome, _) = room.go(Shape::Here, Conflict::KeepBoth);
    assert_eq!(room.names(), ["open.txt"]);
    assert_eq!(reasons(&outcome), ["secret.txt: Needs a password"]);
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlComputeCrc32(start: u32, data: *const u8, length: u32) -> u32;
}

#[test]
#[ignore = "checks a folder of large archives. VELOCITY_ARCHIVE_SET names it, with a list of checksums per set"]
fn a_folder_of_real_archives_unpacks_right() {
    let set = PathBuf::from(std::env::var_os("VELOCITY_ARCHIVE_SET").unwrap());
    let only = std::env::var("VELOCITY_ARCHIVE_ONLY").unwrap_or_default();
    let mut names: Vec<_> = fs::read_dir(set.join("set")).unwrap().map(|entry| entry.unwrap().path()).collect();
    names.sort();
    for archive in names.iter().filter(|path| path.to_string_lossy().contains(&only)) {
        let name = archive.file_name().unwrap().to_string_lossy();
        let list = ["small", "big", "files"].into_iter().find(|list| name.contains(list)).unwrap_or("program");
        let list = fs::read_to_string(set.join(format!("{}.txt", if list == "files" { "small" } else { list }))).unwrap();
        let to = tempfile::tempdir_in(&set).unwrap();
        let switches = Switches::default();
        let started = std::time::Instant::now();
        let plan = forecast(archive, None, &switches);
        let result = plan.and_then(|plan| unpack(archive, to.path(), Shape::Here, plan.needed, &switches));
        let took = started.elapsed();
        let (mut right, mut wrong, mut extra) = (0, 0, 0);
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                println!("{name}: {error:#}");
                continue;
            }
        };
        if let Some(unpacked) = &outcome.unpacked {
            unpacked.place(Conflict::KeepBoth, &TransferControl::new(&switches.cancel), &mut Placed::default()).unwrap();
            // Windows scans every new file when it is opened first, so several are read at once.
            let lines: Vec<_> = list.lines().collect();
            let check = |line: &&str| {
                let mut parts = line.splitn(3, ' ');
                let (sum, _, name) = (parts.next().unwrap(), parts.next(), parts.next().unwrap());
                let data = fs::read(to.path().join(name)).ok()?;
                let hash = unsafe { RtlComputeCrc32(0, data.as_ptr(), data.len() as u32) };
                Some(format!("{hash:08x}") == sum)
            };
            std::thread::scope(|scope| {
                let workers: Vec<_> = lines.chunks(lines.len().div_ceil(8)).map(|lines| scope.spawn(move || lines.iter().filter_map(check).collect::<Vec<_>>())).collect();
                for good in workers.into_iter().flat_map(|worker| worker.join().unwrap()) {
                    if good { right += 1 } else { wrong += 1 }
                }
            });
            let mut open = vec![to.path().to_owned()];
            while let Some(folder) = open.pop() {
                for entry in fs::read_dir(folder).unwrap().flatten().filter(|entry| !entry.file_name().to_string_lossy().starts_with(".velocity")) {
                    if entry.path().is_dir() { open.push(entry.path()) } else { extra += 1 }
                }
            }
        }
        println!(
            "{name}: {right} of {} right, {wrong} wrong, {extra} files, {} problems, {:.2} s{}{}",
            list.lines().count(),
            outcome.problems.len(),
            took.as_secs_f64(),
            outcome.problems.first().map(|problem| format!(" · {}: {}", problem.source.file_name().unwrap().to_string_lossy(), problem.reason)).unwrap_or_default(),
            outcome.failure.map(|error| format!(" · {error:#}")).unwrap_or_default()
        );
        assert_eq!((wrong, extra), (0, right), "{name}");
    }
}

#[test]
fn a_full_drive_stops_everything_and_harms_no_file() {
    let data = noise(1 << 20);
    let names: Vec<_> = (0..8).map(|number| format!("Film {number}.bin")).collect();
    let items: Vec<_> = names.iter().map(|name| File(name, &data)).collect();
    let mut room = Room::new("zip", &pack("zip", &items));
    let full = room.archive.with_file_name("full.zip");
    fs::rename(&room.archive, &full).unwrap();
    room.archive = full;
    for name in &names {
        fs::write(room.to.join(name), b"my own").unwrap();
    }
    let (outcome, placed) = room.go(Shape::Here, Conflict::Skip);
    let failure = format!("{:#}", outcome.failure.expect("a full drive must be reported"));
    assert!(failure.contains("space"), "{failure}");
    assert!(placed.receipts.is_empty());
    assert_eq!(room.names(), names);
    assert!(names.iter().all(|name| fs::read(room.to.join(name)).unwrap() == b"my own"));
}

#[test]
#[ignore = "adds a drive letter to this PC for a moment"]
fn a_drive_that_disappears_harms_no_file() {
    let subst = |args: &[&str]| assert!(std::process::Command::new("subst").args(args).status().unwrap().success());
    let drive = (b'G'..=b'Y').rev().map(|letter| format!("{}:", char::from(letter))).find(|drive| !Path::new(&format!("{drive}\\")).exists()).unwrap();
    let data = noise(8 << 10);
    let names: Vec<_> = (0..3000).map(|number| format!("Photo {number}.jpg")).collect();
    let items: Vec<_> = names.iter().map(|name| File(name, &data)).collect();
    for kind in ["zip", "7z", "rar"] {
        let room = Room::new(kind, &pack(kind, &items));
        fs::write(room.to.join("Photo 3.jpg"), b"my own").unwrap();
        subst(&[&drive, room.to.to_str().unwrap()]);
        let to = PathBuf::from(format!("{drive}\\"));
        let outcome = std::thread::scope(|scope| {
            let work = scope.spawn(|| unpack(&room.archive, &to, Shape::Here, None, &room.switches));
            std::thread::sleep(std::time::Duration::from_millis(150));
            let early = !work.is_finished();
            subst(&[&drive, "/D"]);
            assert!(early, "{kind} was done before the drive went");
            work.join().unwrap()
        });
        let message = match outcome {
            Ok(outcome) => {
                let control = TransferControl::new(&room.switches.cancel);
                if let Some(unpacked) = &outcome.unpacked {
                    assert!(unpacked.place(Conflict::Replace, &control, &mut Placed::default()).is_err());
                }
                outcome.failure.map(|error| format!("{error:#}")).expect("the lost drive must be reported")
            }
            Err(error) => format!("{error:#}"),
        };
        assert!(message.contains("no longer there"), "{kind}: {message}");
        assert_eq!(fs::read(room.to.join("Photo 3.jpg")).unwrap(), b"my own");
        let shown = fs::read_dir(&room.to).unwrap().flatten().filter(|entry| !entry.file_name().to_string_lossy().starts_with(".velocity-extract-")).count();
        assert_eq!(shown, 1, "{kind} left half a job in sight");
    }
}

#[test]
#[ignore = "measures one archive: VELOCITY_TIMED_ARCHIVE"]
fn time_to_unpack() {
    let archive = PathBuf::from(std::env::var_os("VELOCITY_TIMED_ARCHIVE").unwrap());
    let to = PathBuf::from(std::env::var_os("VELOCITY_TIMED_FOLDER").unwrap());
    let switches = Switches::default();
    let started = std::time::Instant::now();
    let plan = forecast(&archive, Some((&to, Shape::Here)), &switches).unwrap();
    let mut outcome = unpack(&archive, &to, Shape::Here, plan.needed, &switches).unwrap();
    let mut placed = Placed::default();
    outcome.unpacked.take().unwrap().place(Conflict::KeepBoth, &TransferControl::new(&switches.cancel), &mut placed).unwrap();
    println!("TIME {:.3} {}", started.elapsed().as_secs_f64(), peak_memory());
}

/// The most memory this process ever used, in megabytes.
fn peak_memory() -> usize {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut usize, size: u32) -> i32;
    }
    // The first two fields share one word. The peak follows them.
    let mut counters = [0usize; 9];
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), counters.as_mut_ptr(), size_of_val(&counters) as u32) };
    counters[1] >> 20
}

#[test]
#[ignore = "needs a large archive: VELOCITY_LARGE_ARCHIVE"]
fn a_large_archive_needs_little_memory_and_stops_at_once() {
    let archive = PathBuf::from(std::env::var_os("VELOCITY_LARGE_ARCHIVE").unwrap());
    let name = archive.file_name().unwrap().to_string_lossy();
    let to = tempfile::tempdir_in(archive.parent().unwrap()).unwrap();
    for after in [100, 1000, 2500] {
        let switches = Switches::default();
        std::thread::scope(|scope| {
            let work = scope.spawn(|| {
                let plan = forecast(&archive, None, &switches).unwrap();
                drop(unpack(&archive, to.path(), Shape::Here, plan.needed, &switches));
            });
            std::thread::sleep(std::time::Duration::from_millis(after));
            assert!(!work.is_finished());
            let asked = std::time::Instant::now();
            switches.cancel.store(true, Ordering::Release);
            work.join().unwrap();
            println!("{name}: stopped {} ms after cancel, asked at {after} ms", asked.elapsed().as_millis());
            assert!(asked.elapsed().as_millis() < 1000);
        });
        assert_eq!(fs::read_dir(to.path()).unwrap().count(), 0, "cancel left files");
    }
    if std::env::var_os("VELOCITY_CANCEL_ONLY").is_some() {
        return;
    }
    let (switches, started) = (Switches::default(), std::time::Instant::now());
    let plan = forecast(&archive, None, &switches).unwrap();
    let outcome = unpack(&archive, to.path(), Shape::Here, plan.needed, &switches).unwrap();
    assert!(outcome.problems.is_empty() && outcome.failure.is_none());
    println!("{name}: {} GB in {:.1} s, {} MB of memory at most", plan.needed.unwrap() >> 30, started.elapsed().as_secs_f64(), peak_memory());
    assert!(peak_memory() < 300);
}

/// Goes through a folder that `m4/kinds.sh` fills with 7-Zip, WinRAR and Python. "locked" in a name means that the
/// password is needed, "hidden" that the names need it too. The folder "source" has the files.
#[test]
#[ignore = "needs a folder of archives made by other programs. VELOCITY_ARCHIVE_KINDS names it"]
fn archives_of_other_programs_open_in_every_way() {
    let set = PathBuf::from(std::env::var_os("VELOCITY_ARCHIVE_KINDS").unwrap());
    let only = std::env::var("VELOCITY_ARCHIVE_ONLY").unwrap_or_default();
    let source = tree(&set.join("source"));
    let mut names: Vec<_> = fs::read_dir(set.join("kinds")).unwrap().map(|entry| entry.unwrap().path()).collect();
    names.sort();
    let bad = std::sync::atomic::AtomicUsize::new(0);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                while let Some(archive) = names.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    if archive.to_string_lossy().contains(&only) {
                        bad.fetch_add(open_every_way(archive, &source), std::sync::atomic::Ordering::Relaxed);
                    }
                }
            });
        }
    });
    for archive in fs::read_dir(set.join("broken")).unwrap().map(|entry| entry.unwrap().path()) {
        let error = forecast(&archive, None, &Switches::default()).and_then(|_| engines::list(&archive, &Switches::default())).err().map(|error| format!("{error:#}"));
        println!("{} · {error:?}", archive.file_name().unwrap().to_string_lossy());
        assert!(error.is_some_and(|error| error.contains("missing")), "{}", archive.display());
    }
    assert_eq!(bad.into_inner(), 0);
}

type Tree = BTreeMap<String, Vec<u8>>;

fn tree(root: &Path) -> Tree {
    let mut files = BTreeMap::new();
    let mut open = vec![root.to_owned()];
    while let Some(folder) = open.pop() {
        for entry in fs::read_dir(folder).unwrap().flatten() {
            if entry.path().is_dir() {
                open.push(entry.path());
            } else {
                files.insert(entry.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), fs::read(entry.path()).unwrap());
            }
        }
    }
    files
}

fn open_every_way(archive: &Path, source: &Tree) -> usize {
    let name = archive.file_name().unwrap().to_string_lossy().into_owned();
    if !super::super::recognises(archive) || disc::parts(archive).is_ok_and(|parts| parts[0] != *archive && !name.ends_with(".zip")) {
        return 0;
    }
    let expected = match name.split_once("only-") {
        Some((_, rest)) => {
            let to = |file: &String| if name.ends_with(".cab") { file.clone() } else { super::super::formats::single_name(archive) };
            source.iter().filter(|(file, _)| rest.starts_with(file.as_str())).map(|(name, data)| (to(name), data.clone())).collect()
        }
        None => source.clone(),
    };
    let (locked, hidden) = (name.contains("locked"), name.contains("hidden"));
    let with = |text: &str| Switches { secret: Secret::new(text), ..Switches::default() };
    let mut wrong = Vec::new();
    let mut check = |what: &str, good: bool| if !good { wrong.push(what.to_owned()) };
    let password = if name.contains("ascii") { "Password 1" } else { "Pässwort 1" };
    let right = with(if locked { password } else { "" });
    let fit = |switches: &Switches| engines::fit(archive, switches).map_err(|error| format!("{error:#}"));
    check(&format!("no password {:?}", fit(&with(""))), fit(&with("")) == Ok(if locked { Fit::Needed } else { Fit::Open }));
    check(&format!("password {:?}", fit(&right)), fit(&right) == Ok(Fit::Open));
    if locked {
        for guess in ["wrong", "Passwort 1", "Pässwort 1 ", "a", "b", "c", "d"] {
            check(&format!("{guess} {:?}", fit(&with(guess))), fit(&with(guess)) == Ok(Fit::Wrong));
        }
    }
    // The archive in a tab: the list, and every file by itself.
    check("hidden names", !hidden || super::super::browse::list(archive.to_owned(), &with("")).is_err());
    match super::super::browse::list(archive.to_owned(), &right) {
        Ok(list) => {
            let listed: Vec<_> = list.members.iter().filter(|member| !member.folder).collect();
            check(&format!("list {:?}", listed.iter().map(|member| &member.name).collect::<Vec<_>>()), listed.len() == expected.len() && listed.iter().all(|member| expected.contains_key(&member.name)));
            check("locks", listed.iter().all(|member| member.encrypted == (locked && expected.get(&member.name).is_none_or(|data| !data.is_empty())) || member.size == Some(0)));
            for member in listed {
                let to = tempfile::tempdir().unwrap();
                let result = super::super::browse::take(&list, member, &right, to.path(), u64::MAX);
                let good = result.as_ref().is_ok_and(|path| Some(&fs::read(path).unwrap()) == expected.get(&member.name));
                check(&format!("{} alone {:?}", member.name, result.err().map(|error| format!("{error:#}"))), good);
            }
        }
        Err(error) => check(&format!("list {error:#}"), false),
    }
    // One chosen file, as the Workspace extracts it.
    if let Some((name, data)) = expected.iter().next_back() {
        let to = tempfile::tempdir().unwrap();
        let only = Switches { only: Some(Arc::new(Pick::new([name.clone()]))), ..right.clone() };
        let result = forecast(archive, None, &only).and_then(|plan| unpack(archive, to.path(), Shape::Here, plan.needed, &only));
        match result {
            Ok(outcome) => {
                check(&format!("chosen {:?}", reasons(&outcome)), outcome.problems.is_empty() && outcome.failure.is_none());
                if let Some(unpacked) = &outcome.unpacked {
                    unpacked.place(Conflict::KeepBoth, &TransferControl::new(&only.cancel), &mut Placed::default()).unwrap();
                }
                let mut arrived = tree(to.path());
                arrived.retain(|name, _| !name.starts_with(".velocity"));
                let last = name.rsplit('/').next().unwrap().to_owned();
                check(&format!("only {last}: {:?}", arrived.keys()), arrived == [(last, data.clone())].into());
            }
            Err(error) => check(&format!("chosen {error:#}"), false),
        }
    }
    // Everything at once.
    let to = tempfile::tempdir().unwrap();
    let result = forecast(archive, None, &right).and_then(|plan| unpack(archive, to.path(), Shape::Here, plan.needed, &right));
    match result {
        Ok(outcome) => {
            check(&format!("{:?}", reasons(&outcome)), outcome.problems.is_empty() && outcome.failure.is_none());
            if let Some(unpacked) = &outcome.unpacked {
                unpacked.place(Conflict::KeepBoth, &TransferControl::new(&right.cancel), &mut Placed::default()).unwrap();
            }
            let mut arrived = tree(to.path());
            arrived.retain(|name, _| !name.starts_with(".velocity"));
            check(&format!("files {:?}", arrived.keys()), arrived == expected);
        }
        Err(error) => check(&format!("extract {error:#}"), false),
    }
    let tested = test(archive, None, &right);
    check(&format!("test {:?}", reasons(&tested)), tested.problems.is_empty() && tested.failure.is_none());
    println!("{} {name}{}", if wrong.is_empty() { "ok " } else { "BAD" }, wrong.iter().map(|text| format!("\n      {text}")).collect::<String>());
    usize::from(!wrong.is_empty())
}
