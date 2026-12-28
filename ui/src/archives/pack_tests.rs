use std::{collections::BTreeMap, process::Command, time::Instant};

use super::*;
use crate::archives::unpack::Shape;

struct Room {
    root: tempfile::TempDir,
    switches: Switches,
}

/// Every name with its content. None is a folder.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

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

fn text(length: usize) -> Vec<u8> {
    (0u32..).flat_map(|number| format!("line {number} of {}\n", number.wrapping_mul(2_654_435_761) % 977).into_bytes()).take(length).collect()
}

impl Room {
    /// A folder with everything that can be special about files.
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let trip = root.path().join("from/Trip");
        fs::create_dir_all(trip.join("empty")).unwrap();
        fs::create_dir_all(trip.join("días/東京")).unwrap();
        fs::create_dir_all(root.path().join("to")).unwrap();
        fs::write(trip.join("none.txt"), "").unwrap();
        fs::write(trip.join("note.txt"), "short").unwrap();
        fs::write(trip.join("días/東京/фото 😀.txt"), text(300_000)).unwrap();
        fs::write(trip.join("large.log"), text(5_300_001)).unwrap();
        fs::write(trip.join("large.bin"), noise(3 << 20)).unwrap();
        fs::write(trip.join("photo.jpg"), noise(90_000)).unwrap();
        fs::write(trip.join(format!("{}.md", "long name ".repeat(12))), text(70_000)).unwrap();
        fs::write(root.path().join("from/single.txt"), text(1 << 20)).unwrap();
        Self { root, switches: Switches::default() }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn sources(&self) -> Vec<PathBuf> {
        vec![self.at("from/Trip"), self.at("from/single.txt")]
    }

    fn create(&self, recipe: &Recipe) -> (Result<Made>, Vec<Problem>) {
        let mut problems = Vec::new();
        let plan = plan_for(&self.sources(), &self.switches, &mut problems).unwrap();
        (create(plan, recipe, &self.at("to"), &self.switches, &mut problems), problems)
    }

    fn unpack(&self, archive: &Path, secret: &Secret) -> Tree {
        let out = tempfile::tempdir_in(self.root.path()).unwrap();
        let switches = Switches { secret: secret.clone(), ..Switches::default() };
        let mut outcome = unpack::unpack(archive, out.path(), Shape::Here, None, &switches).unwrap();
        assert!(outcome.failure.is_none() && outcome.problems.is_empty(), "{:?} {:?}", outcome.failure, outcome.problems);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let unpacked = outcome.unpacked.take().unwrap();
        unpacked.place(file_jobs::Conflict::Skip, &file_jobs::TransferControl::new(&cancel), &mut unpack::Placed::default()).unwrap();
        drop(unpacked);
        tree(out.path())
    }
}

fn tree(root: &Path) -> Tree {
    let mut found = Tree::new();
    let mut waiting = vec![root.to_owned()];
    while let Some(folder) = waiting.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let data = path.is_file().then(|| fs::read(&path).unwrap());
            if data.is_none() {
                waiting.push(path);
            }
            found.insert(name, data);
        }
    }
    found
}

fn same(a: &Tree, b: &Tree, what: &str) {
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>(), "{what}");
    for (name, data) in a {
        assert!(data == &b[name], "{what}: {name}");
    }
}

fn left_over(folder: &Path) -> Vec<String> {
    fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect()
}

const SEVEN: &str = r"C:\Program Files\7-Zip\7z.exe";

/// Another program has to agree. Computers without it skip this part.
fn seven_agrees(archive: &Path, password: &str, expected: &Tree) {
    if !Path::new(SEVEN).exists() {
        return;
    }
    let out = tempfile::tempdir().unwrap();
    let run = |archive: &Path, to: &Path| {
        let mut command = Command::new(SEVEN);
        command.arg("x").arg(archive).arg(format!("-o{}", to.display())).arg("-y");
        if !password.is_empty() {
            command.arg(format!("-p{password}"));
        }
        if archive.extension().is_some_and(|ext| ext == "zst" || ext == "tar") {
            eprintln!("7-Zip extracting {}", archive.display());
        }
        let done = command.output().unwrap();
        assert!(done.status.success(), "{}: {}", archive.display(), String::from_utf8_lossy(&done.stderr));
        assert!(!String::from_utf8_lossy(&done.stdout).contains("Warning"), "{}: {}", archive.display(), String::from_utf8_lossy(&done.stdout));
    };
    run(archive, out.path());
    let tar = fs::read_dir(out.path()).unwrap().map(|entry| entry.unwrap().path()).find(|path| path.extension().is_some_and(|ext| ext == "tar"));
    let deeper = tempfile::tempdir().unwrap();
    match tar {
        Some(tar) => {
            run(&tar, deeper.path());
            same(expected, &tree(deeper.path()), "7-Zip");
        }
        None => same(expected, &tree(out.path()), "7-Zip"),
    }
}

fn round(container: Container) {
    let room = Room::new();
    let expected = tree(&room.at("from"));
    for effort in [Effort::Fast, Effort::Balanced, Effort::Smallest] {
        for (password, part) in [("", None), ("Password 1", None), ("Password 1", Some(1_500_000)), ("", Some(1_500_000))] {
            if container == Container::TarZst && (!password.is_empty() || part.is_some()) {
                continue;
            }
            let what = format!("{container:?} {effort:?} {password:?} {part:?}");
            let secret = Secret::new(password);
            let recipe = Recipe { name: "Trip".into(), container, effort, secret: secret.clone(), hide_names: part.is_none(), part };
            if container == Container::TarZst {
                eprintln!("{what}: creating and verifying archive");
            }
            let (made, problems) = room.create(&recipe);
            let made = made.unwrap_or_else(|error| panic!("{what}: {error:#}"));
            assert!(problems.is_empty(), "{what}: {problems:?}");
            assert_eq!(made.count, 8, "{what}");
            assert_eq!(made.files.len() > 1, part.is_some(), "{what}");
            assert_eq!(left_over(&room.at("to")).len(), made.files.len(), "{what}: nothing else stays");
            assert_eq!(room.switches.progress.copied.swap(0, Ordering::Relaxed), room.at_bytes(), "{what}: progress");
            room.switches.progress.checked.store(0, Ordering::Relaxed);
            if container == Container::TarZst {
                eprintln!("{what}: checking Velocity extraction");
            }
            same(&expected, &room.unpack(&made.files[0], &secret), &what);
            if effort != Effort::Smallest || part.is_none() {
                seven_agrees(&made.files[0], password, &expected);
            }
            for file in made.files {
                fs::remove_file(file).unwrap();
            }
        }
    }
}

impl Room {
    fn at_bytes(&self) -> u64 {
        tree(&self.at("from")).values().flatten().map(|data| data.len() as u64).sum()
    }
}

#[test]
fn new_zip_files_open_everywhere() {
    round(Container::Zip);
}

#[test]
fn new_seven_zip_files_open_everywhere() {
    round(Container::SevenZip);
}

#[test]
fn new_tar_files_open_everywhere() {
    round(Container::TarZst);
}

#[test]
fn files_that_cannot_be_read_are_left_out_and_named() {
    use std::os::windows::fs::OpenOptionsExt;
    let room = Room::new();
    let _small = fs::OpenOptions::new().read(true).share_mode(0).open(room.at("from/Trip/note.txt")).unwrap();
    let _large = fs::OpenOptions::new().read(true).share_mode(0).open(room.at("from/Trip/large.log")).unwrap();
    for container in [Container::Zip, Container::SevenZip, Container::TarZst] {
        let (made, problems) = room.create(&Recipe { name: "Some".into(), container, ..Recipe::default() });
        let made = made.unwrap();
        let mut names: Vec<_> = problems.iter().map(|problem| problem.source.file_name().unwrap().to_str().unwrap()).collect();
        names.sort_unstable();
        assert_eq!(names, ["large.log", "note.txt"], "{container:?}");
        assert_eq!(made.count, 6, "{container:?}");
        let found = room.unpack(&made.files[0], &Secret::default());
        assert!(found.contains_key("Trip/large.bin") && !found.contains_key("Trip/note.txt"), "{container:?}");
        assert_eq!(room.switches.progress.copied.swap(0, Ordering::Relaxed), total(&room), "{container:?}");
    }
}

/// More than one block at a time: programs, files that are larger than a block, and many small ones.
#[test]
fn seven_zip_blocks_packed_side_by_side_are_whole() {
    use std::os::windows::fs::OpenOptionsExt;
    let room = Room::new();
    let from = room.at("from/Trip");
    // Real machine code, so the filter for programs has something to do.
    let mut program = vec![0; 17 << 20];
    File::open(std::env::current_exe().unwrap()).unwrap().read_exact(&mut program).unwrap();
    for (name, size) in [("one.exe", 17 << 20), ("two.DLL", 3 << 20), ("three.dll", 100_001)] {
        fs::write(from.join(name), &program[..size]).unwrap();
    }
    fs::write(from.join("first.csv"), text(5 << 20)).unwrap();
    fs::write(from.join("second.csv"), text(17 << 20)).unwrap();
    for number in 0..2500 {
        fs::write(from.join(format!("días/{number}.txt")), text(number * 7)).unwrap();
    }
    let expected = tree(&room.at("from"));
    let secret = Secret::new("Password 1");
    let recipe = Recipe { name: "Blocks".into(), container: Container::SevenZip, effort: Effort::Fast, secret: secret.clone(), hide_names: true, part: None };
    let (made, problems) = room.create(&recipe);
    let made = made.unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    same(&expected, &room.unpack(&made.files[0], &secret), "all");
    seven_agrees(&made.files[0], "Password 1", &expected);
    room.switches.progress.copied.store(0, Ordering::Relaxed);

    let locked = ["one.exe", "second.csv", "días/1200.txt", "días/2499.txt"];
    let _held: Vec<_> = locked.iter().map(|name| fs::OpenOptions::new().read(true).share_mode(0).open(from.join(name)).unwrap()).collect();
    let (made, problems) = room.create(&Recipe { secret: Secret::default(), hide_names: false, ..recipe });
    assert_eq!(problems.len(), locked.len(), "{problems:?}");
    let mut rest = expected;
    rest.retain(|name, _| !locked.iter().any(|locked| name.ends_with(locked)));
    same(&rest, &room.unpack(&made.unwrap().files[0], &Secret::default()), "without the locked files");
    assert_eq!(room.switches.progress.copied.load(Ordering::Relaxed), total(&room));
}

/// Counted from the listing, because the locked files cannot be read.
fn total(room: &Room) -> u64 {
    plan_for(&room.sources(), &Switches::default(), &mut vec![]).unwrap().bytes
}

#[test]
fn a_taken_name_never_loses_anything() {
    let room = Room::new();
    fs::write(room.at("to/Trip.zip"), "mine").unwrap();
    let recipe = Recipe { name: "Trip".into(), ..Recipe::default() };
    let made = room.create(&recipe).0.unwrap();
    assert_eq!(made.files, [room.at("to/Trip (2).zip")]);
    assert_eq!(fs::read(room.at("to/Trip.zip")).unwrap(), b"mine");
    // Parts of an older, longer set would be taken for ours.
    fs::write(room.at("to/Trip.zip.004"), "old").unwrap();
    let split = Recipe { part: Some(4 << 20), ..recipe };
    let made = room.create(&split).0.unwrap();
    assert!(made.files.iter().all(|file| !file.ends_with("Trip.zip.001")), "{:?}", made.files);
}

#[test]
fn a_stop_leaves_nothing_behind() {
    for container in [Container::Zip, Container::SevenZip, Container::TarZst] {
        let room = Room::new();
        fs::write(room.at("from/Trip/huge.log"), text(60 << 20)).unwrap();
        let cancel = room.switches.cancel.clone();
        let progress = room.switches.progress.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            while progress.copied.load(Ordering::Relaxed) < 9 << 20 && started.elapsed().as_secs() < 30 {
                std::thread::yield_now();
            }
            cancel.store(true, Ordering::Release);
        });
        let (made, _) = room.create(&Recipe { name: "Trip".into(), container, effort: Effort::Smallest, ..Recipe::default() });
        assert_eq!(made.err().map(|error| error.to_string()).as_deref(), Some("Canceled"), "{container:?}");
        assert!(left_over(&room.at("to")).is_empty(), "{container:?}");
    }
}

#[test]
fn bad_requests_say_what_is_wrong() {
    let room = Room::new();
    let fails = |recipe: Recipe| format!("{:#}", room.create(&recipe).0.err().unwrap());
    assert!(fails(Recipe { name: "a/b".into(), ..Recipe::default() }).contains("cannot use the name"));
    assert!(fails(Recipe { name: "a".into(), part: Some(100), ..Recipe::default() }).contains("999 parts"));
    assert!(left_over(&room.at("to")).is_empty());
    let mut problems = Vec::new();
    let plan = plan_for(&[room.at("from/missing.txt")], &room.switches, &mut problems).unwrap();
    assert_eq!((plan.sources.len(), problems.len()), (0, 1));
    assert!(create(plan, &Recipe { name: "a".into(), ..Recipe::default() }, &room.at("to"), &room.switches, &mut problems).is_err());
}

#[test]
fn originals_count_as_unchanged_only_when_they_are() {
    let room = Room::new();
    let print = plan_for(&room.sources(), &room.switches, &mut vec![]).unwrap().print;
    assert!(unchanged(&room.sources(), print, &room.switches));
    fs::write(room.at("from/Trip/new.txt"), "more").unwrap();
    assert!(!unchanged(&room.sources(), print, &room.switches));
    fs::remove_file(room.at("from/Trip/new.txt")).unwrap();
    assert!(unchanged(&room.sources(), print, &room.switches));
    fs::write(room.at("from/Trip/note.txt"), "shor!").unwrap();
    assert!(!unchanged(&room.sources(), print, &room.switches));
}

#[test]
fn equal_names_get_a_number() {
    let taken = ["note.txt", "note (2).txt", ".env"];
    assert_eq!(free_name("Note.txt", |name| taken.contains(&name)), "Note (3).txt");
    assert_eq!(free_name(".env", |name| taken.contains(&name)), ".env (2)");
    assert_eq!(free_name("other", |name| taken.contains(&name)), "other");
    assert!(PACKED.is_sorted());
}

/// Measures a real folder: `VELOCITY_PACK_FROM`, `VELOCITY_PACK_TO`.
#[test]
#[ignore]
fn time_to_pack() {
    let (Some(from), Some(to)) = (std::env::var_os("VELOCITY_PACK_FROM"), std::env::var_os("VELOCITY_PACK_TO")) else { return };
    let only = std::env::var("VELOCITY_PACK_ONLY").unwrap_or_default();
    for container in [Container::Zip, Container::SevenZip, Container::TarZst] {
        for effort in [Effort::Fast, Effort::Balanced, Effort::Smallest] {
            let name = format!("{container:?} {effort:?}");
            if !name.starts_with(&only) {
                continue;
            }
            let switches = Switches::default();
            let started = Instant::now();
            let mut problems = Vec::new();
            let plan = plan_for(&[PathBuf::from(&from)], &switches, &mut problems).unwrap();
            let (files, bytes) = (plan.sources.len(), plan.bytes);
            let made = create(plan, &Recipe { name: name.clone(), container, effort, ..Recipe::default() }, Path::new(&to), &switches, &mut problems).unwrap();
            println!("{name}: {files} items, {} MB to {:.1} MB in {:.1?}, most memory {} MB, {} problems", bytes >> 20, made.size as f64 / f64::from(1 << 20), started.elapsed(), most_memory() >> 20, problems.len());
        }
    }
}

fn most_memory() -> usize {
    use windows_sys::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, std::mem::size_of_val(&counters) as u32) };
    counters.PeakPagefileUsage
}
