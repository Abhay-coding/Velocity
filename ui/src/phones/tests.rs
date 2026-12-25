use super::*;

fn phone(name: &str) -> (tempfile::TempDir, pretend::Phone) {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join("Internal storage/DCIM/Camera")).unwrap();
    fs::write(folder.path().join("Internal storage/DCIM/Camera/one.jpg"), vec![7u8; 10_000]).unwrap();
    fs::write(folder.path().join("Internal storage/DCIM/two.txt"), "two").unwrap();
    let phone = pretend::connect(name, folder.path());
    (folder, phone)
}

#[test]
fn places_on_a_phone_read_like_file_explorer() {
    let place = root("My phone").join("Internal storage").join("DCIM");
    assert_eq!(display(&place), r"This PC\My phone\Internal storage\DCIM");
    assert_eq!(typed(&display(&place)), Some(place.clone()));
    assert_eq!(typed(r"This PC\My phone\"), Some(root("My phone")));
    for wrong in ["This PC", r"This PC\", r"This PC\C:\x", r"This PC\My phone\..\x", r"C:\This PC\x"] {
        assert_eq!(typed(wrong), None, "{wrong}");
    }
    assert_eq!(trail(&place), [root("My phone"), root("My phone").join("Internal storage"), place.clone()]);
    assert_eq!(above(&place), Some(root("My phone").join("Internal storage")));
    assert_eq!(above(&root("My phone")), None);
    assert!(is_phone(&place) && !is_phone(Path::new(r"C:\phone:\x")));
    assert!(!place.is_absolute());
}

#[test]
fn names_that_windows_refuses_are_changed_and_stay_apart() {
    let named = |name: &str| Item { name: name.into(), ..Item::default() };
    let mut items: Vec<_> = ["a:b.jpg", "a?b.jpg", "A_B.jpg", "CON", "end. ", "..", "fine.txt"].map(named).into();
    safe_names(&mut items);
    let names: Vec<_> = items.iter().map(|item| item.name.as_str()).collect();
    assert_eq!(names[..3], ["a_b.jpg", "a_b (2).jpg", "A_B (3).jpg"]);
    assert_eq!(names[6], "fine.txt");
    assert!(names.iter().all(|name| valid_filename(name)), "{names:?}");
}

#[test]
fn a_file_arrives_whole_or_not_at_all() {
    let (_folder, cable) = phone("Whole");
    let to = tempfile::tempdir().unwrap();
    let place = root("Whole").join("Internal storage").join("DCIM");
    let found = walk(&place, &AtomicBool::new(false)).unwrap();
    assert_eq!(found.len(), 4);
    let photo = found.iter().find(|found| found.item.name == "one.jpg").unwrap();
    let target = to.path().join("one.jpg");
    fetch(photo, &target, &Switches::default()).unwrap();
    assert_eq!(fs::read(&target).unwrap(), vec![7u8; 10_000]);
    let time = target.metadata().unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(Some(time), photo.item.modified);
    // A file that is there is never written over.
    assert_eq!(fetch(photo, &target, &Switches::default()).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(target.metadata().unwrap().len(), 10_000);

    let short = Found { path: photo.path.clone(), item: Item { size: Some(10_001), ..photo.item.clone() } };
    let other = to.path().join("other.jpg");
    assert_eq!(fetch(&short, &other, &Switches::default()).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    assert!(!other.exists());

    cable.pull_after(5000);
    let switches = Switches::default();
    assert!(lost(&fetch(photo, &other, &switches).unwrap_err()));
    assert!(!other.exists());
    assert_eq!(switches.progress.copied.load(Ordering::Relaxed), 0);
    assert!(lost(&list(&place, &AtomicBool::new(false), &mut |_| {}).unwrap_err()));
}

#[test]
fn copies_for_other_apps_are_made_again_after_a_change() {
    let (folder, _cable) = phone("Held");
    let place = root("Held").join("Internal storage").join("DCIM").join("two.txt");
    let first = hold(&place, &Switches::default(), 100).unwrap();
    assert!(Arc::ptr_eq(&first, &hold(&place, &Switches::default(), 100).unwrap()));
    assert!(fs::write(&first.path, "x").is_err(), "Other apps can only read the copy");
    fs::remove_file(&first.path).unwrap();
    fs::write(&first.path, "changed by an app").unwrap();
    let second = hold(&place, &Switches::default(), 100).unwrap();
    assert_eq!(fs::read(&second.path).unwrap(), b"two");
    assert!(hold(&place.with_file_name("Camera").join("one.jpg"), &Switches::default(), 100).is_err());
    assert_eq!(fs::read(folder.path().join("Internal storage/DCIM/two.txt")).unwrap(), b"two");
}

/// Reads the camera folder of a connected phone and copies some of it. Prints counts and times, never names.
#[test]
#[ignore = "needs a connected phone"]
fn a_real_phone_is_read_and_copied_from() {
    use std::time::Instant;
    let never = AtomicBool::new(false);
    let phone = connected().into_iter().find(|(_, id)| id.is_some()).expect("Connect a phone").0;
    let time = Instant::now();
    let stores = list(&root(&phone), &never, &mut |_| {}).unwrap();
    println!("{} storages in {:?}, room {}", stores.len(), time.elapsed(), room(&root(&phone).join(&stores[0].name)).is_some());
    let camera = root(&phone).join(&stores[0].name).join("DCIM").join("Camera");
    let time = Instant::now();
    let mut parts = Vec::new();
    let items = list(&camera, &never, &mut |items| parts.push((items.len(), time.elapsed().as_millis()))).unwrap();
    println!("{} items in {:?}, early {:?}", items.len(), time.elapsed(), &parts[..parts.len().min(4)]);
    println!("without size {}, without date {}", items.iter().filter(|item| item.size.is_none()).count(), items.iter().filter(|item| item.modified.is_none()).count());
    println!("next to each other in time {}", items.windows(2).filter(|pair| pair[0].modified >= pair[1].modified).count());
    let time = Instant::now();
    assert_eq!(list(&camera, &never, &mut |_| {}).unwrap().len(), items.len());
    println!("again in {:?}", time.elapsed());

    let small: Vec<_> = items.iter().filter(|item| !item.folder && item.size.is_some_and(|size| size < 12 << 20)).take(20).collect();
    let time = Instant::now();
    let pictures: Vec<_> = small.iter().map(|item| thumbnail(&camera.join(&item.name), &never)).collect();
    println!("{} of {} thumbnails in {:?}", pictures.iter().flatten().count(), small.len(), time.elapsed());
    let sizes: Vec<_> = pictures.iter().flatten().filter_map(|bytes| crate::preview::small_picture(bytes, 256)).map(|image| (image.width(), image.height())).collect();
    println!("shown as {sizes:?}");

    let to = tempfile::tempdir().unwrap();
    let time = Instant::now();
    let mut bytes = 0;
    for item in &small {
        let from = Found { path: camera.join(&item.name), item: (*item).clone() };
        let target = to.path().join(&item.name);
        fetch(&from, &target, &Switches::default()).unwrap();
        assert_eq!(target.metadata().unwrap().len(), item.size.unwrap());
        bytes += item.size.unwrap();
    }
    println!("{} files, {bytes} bytes in {:?}", small.len(), time.elapsed());

    // Pictures come between the files of a copy.
    let several: Vec<_> = items.iter().filter(|item| !item.folder && item.size.is_some_and(|size| size < 60 << 20)).skip(20).take(30).collect();
    let switches = Switches::default();
    std::thread::scope(|scope| {
        scope.spawn(|| for item in &several {
            let _ = fetch(&Found { path: camera.join(&item.name), item: (*item).clone() }, &to.path().join(format!("more {}", item.name)), &switches);
        });
        std::thread::sleep(Duration::from_millis(300));
        let time = Instant::now();
        let got = small.iter().take(10).filter(|item| thumbnail(&camera.join(&item.name), &never).is_some()).count();
        println!("{got} of 10 thumbnails during a copy in {:?}, after {} files", time.elapsed(), switches.progress.files.load(Ordering::Relaxed));
        switches.cancel.store(true, Ordering::Release);
    });

    // Browsing goes on while a large file is copied, and that can be canceled.
    if let Some(large) = items.iter().filter(|item| !item.folder && item.size.is_some_and(|size| size > 150 << 20)).min_by_key(|item| item.size) {
        let from = Found { path: camera.join(&large.name), item: large.clone() };
        let (switches, target) = (Switches::default(), to.path().join("large"));
        std::thread::scope(|scope| {
            let copy = scope.spawn(|| fetch(&from, &target, &switches));
            std::thread::sleep(Duration::from_millis(1500));
            let time = Instant::now();
            let there = list(&camera.with_file_name("Camera"), &never, &mut |_| {}).unwrap().len();
            println!("{there} items listed in {:?} during a copy", time.elapsed());
            println!("copied so far {}", switches.progress.copied.load(Ordering::Relaxed));
            let time = Instant::now();
            switches.cancel.store(true, Ordering::Release);
            let ended = copy.join().unwrap();
            println!("canceled {} in {:?}", ended.is_err(), time.elapsed());
        });
        let time = Instant::now();
        println!("first file after a cancel {} in {:?}", fetch(&Found { path: camera.join(&small[0].name), item: small[0].clone() }, &to.path().join("after"), &Switches::default()).is_ok(), time.elapsed());
    }
}

/// Copies for 45 seconds, or as many as VELOCITY_PHONE_SECONDS says. Prints counts and times, never names.
#[test]
#[ignore = "needs a connected phone"]
fn a_long_copy_from_a_real_phone_is_whole() {
    use std::{hash::{DefaultHasher, Hash, Hasher}, time::Instant};
    let never = AtomicBool::new(false);
    let hash = |path: &Path| {
        let mut hash = DefaultHasher::new();
        fs::read(path).unwrap().hash(&mut hash);
        hash.finish()
    };
    let phone = connected().into_iter().find(|(_, id)| id.is_some()).expect("Connect a phone").0;
    let store = list(&root(&phone), &never, &mut |_| {}).unwrap()[0].name.clone();
    let camera = root(&phone).join(store).join("DCIM").join("Camera");
    let files = walk(&camera, &never).unwrap();
    let all: u64 = files.iter().filter_map(|file| file.item.size).sum();
    println!("the folder has {} items, {} MB", files.len(), all >> 20);
    let most = std::env::var("VELOCITY_PHONE_SECONDS").ok().and_then(|text| text.parse().ok()).unwrap_or(45);
    let (to, switches, time) = (tempfile::tempdir().unwrap(), Switches::default(), Instant::now());
    let mut copied = Vec::new();
    for (at, file) in files.iter().filter(|file| !file.item.folder).enumerate() {
        if time.elapsed() > Duration::from_secs(most) {
            break;
        }
        let target = to.path().join(at.to_string());
        fetch(file, &target, &switches).unwrap();
        copied.push((file, target));
    }
    let took = time.elapsed();
    let bytes: u64 = copied.iter().map(|(file, target)| {
        let data = target.metadata().unwrap();
        assert_eq!(Some(data.len()), file.item.size);
        let modified = data.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(Some(modified), file.item.modified);
        data.len()
    }).sum();
    println!("{} files, {} MB in {took:?}, {:.1} MB/s, every size and date right", copied.len(), bytes >> 20, bytes as f64 / 1e6 / took.as_secs_f64());
    let step = (copied.len() / 5).max(1);
    for (file, target) in copied.iter().step_by(step) {
        let again = to.path().join("again");
        fetch(file, &again, &switches).unwrap();
        assert_eq!(hash(target), hash(&again));
        fs::remove_file(again).unwrap();
    }
    println!("the same bytes the second time");
}
