use std::process::Command;

use super::*;
use crate::archives::{pack::{create, plan_for, Recipe}, unpack::Shape, Secret};

struct Room {
    root: tempfile::TempDir,
    archive: PathBuf,
    secret: Secret,
}

fn text(seed: u32, length: usize) -> Vec<u8> {
    (seed..).flat_map(|number| format!("{} ", number.wrapping_mul(2_654_435_761) % 9973).into_bytes()).take(length).collect()
}

impl Room {
    /// `Trip/{a.txt, sub/b.txt, sub/c.txt, large.log}` and `note.txt`.
    fn new(password: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        fs::create_dir_all(from.join("Trip/sub")).unwrap();
        fs::write(from.join("Trip/a.txt"), text(1, 5000)).unwrap();
        fs::write(from.join("Trip/sub/b.txt"), text(2, 5000)).unwrap();
        fs::write(from.join("Trip/sub/c.txt"), text(3, 5000)).unwrap();
        fs::write(from.join("Trip/large.log"), text(4, 3 << 20)).unwrap();
        fs::write(from.join("note.txt"), "old").unwrap();
        let secret = Secret::new(password);
        let switches = Switches::default();
        let plan = plan_for(&[from.join("Trip"), from.join("note.txt")], &switches, &mut vec![]).unwrap();
        let made = create(plan, &Recipe { name: "set".into(), secret: secret.clone(), ..Recipe::default() }, root.path(), &switches, &mut vec![]).unwrap();
        Self { archive: made.files[0].clone(), root, secret }
    }

    fn change(&self, change: Change) -> Result<Changed> {
        let mut problems = Vec::new();
        let switches = Switches { secret: self.secret.clone(), ..Switches::default() };
        let done = super::change(&self.archive, &change, &switches, &mut problems);
        assert!(problems.is_empty(), "{problems:?}");
        done
    }

    fn add(&self, name: &str, data: &[u8], inside: &str, replace: bool) -> Result<Changed> {
        let path = self.root.path().join("new").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        let top = self.root.path().join("new").join(name.split('/').next().unwrap());
        self.change(Change::Add { paths: vec![top], inside: inside.into(), replace })
    }

    /// All files with their content, read by unpacking everything.
    fn files(&self) -> Vec<(String, Vec<u8>)> {
        let out = tempfile::tempdir_in(self.root.path()).unwrap();
        let switches = Switches { secret: self.secret.clone(), ..Switches::default() };
        let mut done = unpack::unpack(&self.archive, out.path(), Shape::Here, None, &switches).unwrap();
        assert!(done.failure.is_none() && done.problems.is_empty(), "{:?}", done.problems);
        let unpacked = done.unpacked.take().unwrap();
        unpacked.place(file_jobs::Conflict::Skip, &file_jobs::TransferControl::new(&switches.cancel), &mut unpack::Placed::default()).unwrap();
        drop(unpacked);
        let mut found = Vec::new();
        let mut waiting = vec![out.path().to_owned()];
        while let Some(folder) = waiting.pop() {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(out.path()).unwrap().to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    found.push((format!("{name}/"), vec![]));
                    waiting.push(path);
                } else {
                    found.push((name, fs::read(&path).unwrap()));
                }
            }
        }
        found.sort();
        found
    }

    fn names(&self) -> Vec<String> {
        self.files().into_iter().map(|(name, _)| name).collect()
    }

    fn data(&self, name: &str) -> Vec<u8> {
        self.files().into_iter().find(|(found, _)| found == name).unwrap_or_else(|| panic!("{name}")).1
    }

    /// Another program has to agree. Computers without it skip this part.
    fn seven_agrees(&self, password: &str) {
        let seven = Path::new(r"C:\Program Files\7-Zip\7z.exe");
        if seven.exists() {
            let done = Command::new(seven).arg("t").arg(&self.archive).arg(format!("-p{password}")).output().unwrap();
            let text = String::from_utf8_lossy(&done.stdout).into_owned();
            let fine = !text.contains("Warning:") || text.contains("Warning: The archive is open with offset");
            assert!(done.status.success() && fine, "{text}");
        }
    }
}

#[test]
fn files_can_be_added_renamed_and_deleted() {
    for password in ["", "Password 1"] {
        let room = Room::new(password);
        let before = fs::read(&room.archive).unwrap();
        let all = room.files();

        let done = room.change(Change::Rename { from: "Trip/sub".into(), to: "Trip/días".into() }).unwrap();
        assert_eq!(done.count, 3);
        let backup = done.backup.unwrap();
        assert_eq!(fs::read(&backup).unwrap(), before, "the original stays");
        assert_eq!(room.names(), ["Trip/", "Trip/a.txt", "Trip/días/", "Trip/días/b.txt", "Trip/días/c.txt", "Trip/large.log", "note.txt"]);

        let done = room.change(Change::Delete(vec!["Trip/días/b.txt".into(), "Trip/días/c.txt".into()])).unwrap();
        assert_eq!((done.count, done.backup), (2, None), "one copy of the original is enough");
        assert_eq!(room.names(), ["Trip/", "Trip/a.txt", "Trip/días/", "Trip/large.log", "note.txt"]);

        room.add("note.txt", b"new", "", false).unwrap();
        assert_eq!(room.data("note.txt"), b"old");
        assert_eq!(room.data("note (2).txt"), b"new");
        room.add("note.txt", b"newer", "", true).unwrap();
        assert_eq!(room.data("note.txt"), b"newer");
        room.add("sub/big.bin", &text(9, 2 << 20), "Trip/días", true).unwrap();
        assert_eq!(room.data("Trip/días/sub/big.bin"), text(9, 2 << 20));
        // Everything else is untouched.
        assert_eq!(room.data("Trip/large.log"), all.iter().find(|(name, _)| name == "Trip/large.log").unwrap().1);
        room.seven_agrees(password);

        let left: Vec<_> = fs::read_dir(room.root.path()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(left.len(), 4, "{left:?}");
        let listing = zipfile::read_file(&room.archive).unwrap();
        assert!(listing.entries.iter().all(|entry| entry.folder || entry.encrypted() != password.is_empty()));
    }
}

#[test]
fn a_change_that_fails_leaves_the_archive_alone() {
    let room = Room::new("");
    let before = fs::read(&room.archive).unwrap();
    for (change, reason) in [
        (Change::Rename { from: "Trip/a.txt".into(), to: "Trip/sub".into() }, "already in the archive"),
        (Change::Rename { from: "Trip/a.txt".into(), to: "Trip/con".into() }, "cannot use this name"),
        (Change::Rename { from: "Trip".into(), to: "Trip/Trip".into() }, "into itself"),
        (Change::Rename { from: "gone".into(), to: "other".into() }, "no longer"),
        (Change::Delete(vec!["Tri".into()]), "no longer"),
    ] {
        let error = room.change(change).err().unwrap();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
    let error = room.add("a.txt/x.txt", b"x", "Trip", true).map(|done| done.count);
    assert_eq!(error.unwrap(), 1, "a folder gets a number beside a file with its name");
    let locked = Room::new("Password 1");
    let wrong = Room { secret: Secret::new("no"), archive: locked.archive.clone(), root: tempfile::tempdir().unwrap() };
    assert!(format!("{:#}", wrong.add("x.txt", b"x", "", false).err().unwrap()).contains(unpack::LOCKED));
    let cancel = Switches::default();
    cancel.cancel.store(true, Ordering::Release);
    let fresh = Room::new("");
    assert_eq!(fs::read(&fresh.archive).unwrap().len(), before.len());
    assert!(super::change(&fresh.archive, &Change::Delete(vec!["note.txt".into()]), &cancel, &mut vec![]).is_err());
    assert_eq!(fresh.names().len(), 7);
}

#[test]
fn only_the_case_of_a_name_can_change() {
    let room = Room::new("");
    room.change(Change::Rename { from: "note.txt".into(), to: "Note.TXT".into() }).unwrap();
    assert!(room.names().contains(&"Note.TXT".into()));
}

#[test]
fn archives_of_other_programs_keep_their_details() {
    let room = Room::new("");
    // Data in front, a comment, no sizes in the headers and an old name.
    let mut zip = zip::ZipWriter::new_stream(Vec::new());
    zip.start_file("plain.txt", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(&text(7, 90_000)).unwrap();
    zip.start_file("other.txt", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(b"other").unwrap();
    zip.set_comment("kept").unwrap();
    let mut bytes = b"MZ some program".to_vec();
    bytes.extend(zip.finish().unwrap().into_inner());
    fs::write(&room.archive, bytes).unwrap();
    room.change(Change::Delete(vec!["other.txt".into()])).unwrap();
    assert_eq!(room.data("plain.txt"), text(7, 90_000));
    assert!(fs::read(&room.archive).unwrap().starts_with(b"MZ some program"));
    assert_eq!(zipfile::read_file(&room.archive).unwrap().comment, b"kept");
    room.seven_agrees("");
}

#[test]
fn taken_names_are_counted_in_their_folder() {
    let members = ["Trip/a.txt", "Trip/sub/b.txt", "note.txt"];
    let count = |inside: &str, names: &[&str]| clashes(members.into_iter(), &names.iter().map(PathBuf::from).collect::<Vec<_>>(), inside);
    assert_eq!(count("", &["C:/x/trip", "C:/x/a.txt", "C:/x/NOTE.txt"]), 2);
    assert_eq!(count("Trip", &["C:/x/sub", "C:/x/note.txt"]), 1);
}
