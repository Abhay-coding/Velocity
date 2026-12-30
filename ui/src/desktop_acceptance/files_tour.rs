//! Drives the file manager in the real app, checks the result on disk and saves pictures.
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use slint::{
    platform::{PointerEventButton, WindowEvent},
    ComponentHandle, LogicalSize, Model, Weak,
};
use tokio::time::sleep;
use velocity_core::VelocityResult;

use super::{failure, on_ui, ui_wait};
use crate::{workspace::rehearse, BatchDialog, BarDesk, CommandState, CopyFinder, FileCommand, FileDesk, PackDialog, PlaceDesk, RecycleShotDesk, SearchBar, SettingsDesk, TagDesk, Theme, TourDesk, WelcomeDesk};

/// Runs a command by its name, as from the palette.
fn command(ui: &SearchBar, name: &str) {
    let palette = ui.global::<CommandState>();
    palette.invoke_show(0);
    palette.set_query(name.into());
    palette.invoke_filter(name.into());
    palette.invoke_choose(0);
}

fn press(ui: &SearchBar, key: slint::platform::Key) {
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

struct Tour<'a> {
    ui: &'a Weak<SearchBar>,
    root: PathBuf,
    shots: PathBuf,
}

fn ensure(ok: bool, message: &str) -> VelocityResult<()> {
    ok.then_some(()).ok_or_else(|| failure(message))
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) -> VelocityResult<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        ensure(Instant::now() < deadline, &format!("Waited too long for {what}"))?;
        sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

impl Tour<'_> {
    async fn shot(&self, name: &str) -> VelocityResult<()> {
        // A window behind others only moves its animations on when it is drawn.
        on_ui(self.ui, |ui| ui.window().take_snapshot().is_ok()).await?;
        sleep(Duration::from_millis(400)).await;
        let path = self.shots.join(format!("{name}.png"));
        on_ui(self.ui, move |ui| {
            let Ok(picture) = ui.window().take_snapshot() else { return false };
            image::save_buffer(path, picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).is_ok()
        })
        .await?
        .then_some(())
        .ok_or_else(|| failure(&format!("Could not capture {name}")))
    }

    /// A real click, for menus that only the pointer opens.
    async fn click(&self, x: f32, y: f32) -> VelocityResult<()> {
        on_ui(self.ui, move |ui| {
            let (position, button) = (slint::LogicalPosition::new(x, y), PointerEventButton::Left);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed { position, button },
                WindowEvent::PointerReleased { position, button },
            ] {
                let _ = ui.window().dispatch_event_with_result(event);
            }
        })
        .await
    }

    async fn go(&self, folder: PathBuf) -> VelocityResult<()> {
        let place = folder.to_string_lossy().into_owned();
        let wanted = place.clone();
        on_ui(self.ui, move |ui| ui.invoke_enter_address(place.into())).await?;
        ui_wait(self.ui, "the folder", move |ui| {
            let pane = if ui.get_active_pane() == 1 { ui.get_second() } else { ui.get_first() };
            pane.location == wanted.as_str() && !pane.loading
        })
        .await
    }

    async fn pick(&self, name: &str) -> VelocityResult<()> {
        let wanted = name.to_owned();
        let there = wanted.clone();
        ui_wait(self.ui, &format!("{name} in the list"), move |ui| {
            let pane = if ui.get_active_pane() == 1 { ui.get_second() } else { ui.get_first() };
            pane.rows.iter().any(|row| row.name == there.as_str())
        })
        .await?;
        let found = on_ui(self.ui, move |ui| {
            let pane = if ui.get_active_pane() == 1 { ui.get_second() } else { ui.get_first() };
            let row = pane.rows.iter().position(|row| row.name == wanted.as_str());
            if let Some(row) = row {
                ui.invoke_pick_row(row as i32, false, false);
            }
            row.is_some()
        })
        .await?;
        ensure(found, &format!("{name} is not listed"))
    }

    /// Holds files over the window, moving until the wanted target is below. Then drops them, or leaves.
    async fn drag(&self, files: Vec<PathBuf>, own: bool, wanted: (i32, i32, i32), shot: &str, drop: bool) -> VelocityResult<String> {
        let (enter, held) = (files.clone(), files.clone());
        on_ui(self.ui, move |ui| rehearse::enter(&ui, enter, own)).await?;
        let mut spot = None;
        let (width, height) = on_ui(self.ui, |ui| {
            let size = ui.window().size().to_logical(ui.window().scale_factor());
            (size.width, size.height)
        })
        .await?;
        let mut y = 40.;
        while spot.is_none() && y < height {
            spot = on_ui(self.ui, move |ui| {
                let desk = ui.global::<FileDesk>();
                let mut x = 30.;
                while x < width {
                    rehearse::over(&ui, x, y);
                    if (desk.get_drop_kind(), desk.get_drop_slot(), desk.get_drop_index()) == wanted {
                        return Some((x + 20., y + 5.));
                    }
                    x += 60.;
                }
                None
            })
            .await?;
            y += 10.;
        }
        let Some((x, y)) = spot else { return Err(failure(&format!("No drop target {wanted:?}"))) };
        on_ui(self.ui, move |ui| rehearse::over(&ui, x, y)).await?;
        let hint = on_ui(self.ui, |ui| ui.global::<FileDesk>().get_drop_hint().to_string()).await?;
        if !shot.is_empty() {
            self.shot(shot).await?;
        }
        on_ui(self.ui, move |ui| if drop { rehearse::drop_files(&ui, held, x, y) } else { rehearse::leave(&ui) }).await?;
        Ok(hint)
    }

    async fn row(&self, name: &str) -> VelocityResult<i32> {
        let wanted = name.to_owned();
        on_ui(self.ui, move |ui| ui.get_first().rows.iter().position(|row| row.name == wanted.as_str()))
            .await?
            .map(|row| row as i32)
            .ok_or_else(|| failure(&format!("{name} is not listed")))
    }

    async fn dragging(&self) -> VelocityResult<()> {
        let work = self.root.join("Work");
        std::fs::create_dir_all(work.join("Archive"))?;
        std::fs::create_dir_all(work.join("Clients"))?;
        for name in ["Budget 2026.xlsx", "Meeting notes.md", "Site plan.pdf", "Invoice 114.pdf", "Team photo.jpg"] {
            std::fs::write(work.join(name), format!("Contents of {name}"))?;
        }
        self.go(work.clone()).await?;
        let target = self.row("Clients").await?;
        let hint = self.drag(vec![work.join("Site plan.pdf")], true, (1, 0, target), "drag-to-folder", true).await?;
        ensure(hint == "Move Site plan.pdf to Clients", &hint)?;
        until("the move", || work.join("Clients/Site plan.pdf").exists() && !work.join("Site plan.pdf").exists()).await?;

        // From another app, out of the temporary folder: always a copy, even after the source is deleted.
        sleep(Duration::from_millis(600)).await;
        let foreign = self.root.join("from another app.txt");
        std::fs::write(&foreign, "foreign")?;
        let target = self.row("Archive").await?;
        let hint = self.drag(vec![foreign.clone()], false, (1, 0, target), "", true).await?;
        ensure(hint.starts_with("Copy "), &hint)?;
        std::fs::remove_file(&foreign)?;
        until("the copy", || std::fs::read(work.join("Archive/from another app.txt")).is_ok_and(|text| text == b"foreign")).await?;

        // Nothing may happen when a folder is held over itself.
        sleep(Duration::from_millis(600)).await;
        let target = self.row("Clients").await?;
        let hint = self.drag(vec![work.join("Clients")], true, (1, 0, target), "", true).await?;
        ensure(hint.is_empty() && work.join("Clients").is_dir(), "A folder was dropped into itself")?;

        // Resting on a tab opens it.
        on_ui(self.ui, |ui| ui.invoke_duplicate_tab()).await?;
        self.go(work.join("Archive")).await?;
        let (first, now) = on_ui(self.ui, |ui| (ui.get_tabs().row_data(0).unwrap().id, ui.get_active_tab())).await?;
        ensure(first != now, "The second tab did not open")?;
        let hint = self.drag(vec![work.join("Invoice 114.pdf")], true, (3, 0, first), "drag-to-tab", false).await?;
        ensure(hint.is_empty(), "Its own folder is no target")?;
        Ok(())
    }

    async fn recycle_bin(&self) -> VelocityResult<()> {
        let folder = self.root.join("Deleted from here");
        std::fs::create_dir_all(&folder)?;
        let names = ["velocity-tour report.txt", "velocity-tour photo.jpg", "velocity-tour old.txt"];
        let files: Vec<_> = names.iter().map(|name| folder.join(name)).collect();
        for file in &files {
            std::fs::write(file, "tour")?;
        }
        rehearse::recycle(files.clone());
        ensure(files.iter().all(|file| !file.exists()), "The files did not leave")?;
        on_ui(self.ui, |ui| ui.invoke_enter_address("shell:RecycleBinFolder".into())).await?;
        ui_wait(self.ui, "the Recycle Bin", |ui| ui.get_first().bin && !ui.get_first().loading).await?;
        on_ui(self.ui, |ui| ui.invoke_apply_filter("velocity-tour".into(), false)).await?;
        ui_wait(self.ui, "deleted files", |ui| !ui.get_first().loading && ui.get_first().rows.row_count() >= 3).await?;
        self.pick(names[0]).await?;
        self.shot("recycle-bin").await?;
        // The old name is taken, so the restored file gets another one.
        std::fs::write(&files[0], "newer")?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().invoke_bin_action(0)).await?;
        until("the restored file", || folder.join("velocity-tour report (2).txt").exists()).await?;
        ensure(std::fs::read(&files[0])? == b"newer", "Restoring replaced a file")?;
        for (name, yes) in [(names[1], false), (names[1], true), (names[2], true)] {
            ui_wait(self.ui, "the list", |ui| !ui.get_first().loading && !ui.get_transfer_busy() && ui.get_first().rows.row_count() > 0).await?;
            self.pick(name).await?;
            on_ui(self.ui, |ui| ui.global::<FileDesk>().invoke_bin_action(1)).await?;
            ui_wait(self.ui, "the question", |ui| !ui.global::<FileDesk>().get_question().is_empty()).await?;
            if !yes {
                self.shot("recycle-bin-question").await?;
            }
            let before = on_ui(self.ui, |ui| ui.get_first().rows.row_count()).await?;
            on_ui(self.ui, move |ui| ui.global::<FileDesk>().invoke_answer(yes)).await?;
            if yes {
                ui_wait(self.ui, "the deletion", move |ui| !ui.get_first().loading && ui.get_first().rows.row_count() < before).await?;
            } else {
                sleep(Duration::from_millis(300)).await;
                ensure(on_ui(self.ui, |ui| ui.get_first().rows.row_count()).await? == before, "Cancel deleted something")?;
            }
        }
        Ok(())
    }

    async fn views(&self) -> VelocityResult<()> {
        let photos = self.root.join("Photos");
        for (name, bytes) in [("Raw files/Camera one", 5_000_000), ("Raw files/Camera two", 3_000_000), ("Edited", 1_500_000)] {
            std::fs::create_dir_all(photos.join(name))?;
            std::fs::write(photos.join(name).join("data.bin"), vec![1u8; bytes])?;
        }
        std::fs::create_dir_all(photos.join("Empty"))?;
        self.go(photos.clone()).await?;
        on_ui(self.ui, |ui| ui.invoke_change_view(0, 4)).await?;
        ui_wait(self.ui, "pictures", |ui| ui.get_first().thumbnails.iter().filter(|picture| picture.size().width > 0).count() >= 12).await?;
        self.shot("thumbnails").await?;
        let revision = on_ui(self.ui, |ui| ui.get_first().revision).await?;
        on_ui(self.ui, |ui| ui.invoke_change_view(6, 300)).await?;
        sleep(Duration::from_secs(2)).await;
        let (kept, tile) = on_ui(self.ui, |ui| (ui.get_first().revision, ui.get_first().view.tile)).await?;
        ensure(kept == revision && tile == 300, "A new thumbnail size read the folder again")?;
        self.click(659., 101.).await?;
        self.shot("thumbnails-large").await?;
        self.click(659., 101.).await?;
        on_ui(self.ui, |ui| ui.invoke_change_view(6, 5000)).await?;
        ensure(on_ui(self.ui, |ui| ui.get_first().view.tile).await? == 320, "The size has no upper limit")?;
        on_ui(self.ui, |ui| ui.invoke_change_view(6, 112)).await?;
        ui_wait(self.ui, "a picture for all 22 photos and documents", |ui| {
            ui.get_first().thumbnails.iter().filter(|picture| picture.size().width > 0).count() == 22
        })
        .await?;
        self.shot("thumbnails-small").await?;
        for (mode, name) in [(1, "grid"), (2, "list")] {
            on_ui(self.ui, move |ui| ui.invoke_change_view(0, mode)).await?;
            ui_wait(self.ui, "the view", move |ui| ui.get_first().view.mode == mode && !ui.get_first().loading).await?;
            sleep(Duration::from_secs(2)).await;
            self.shot(&format!("view-{name}")).await?;
        }
        on_ui(self.ui, |ui| ui.invoke_change_view(0, 0)).await?;
        on_ui(self.ui, |ui| ui.invoke_change_view(7, 1)).await?;
        ui_wait(self.ui, "folder sizes", |ui| {
            ui.get_first().rows.iter().any(|row| row.name == "Raw files" && row.size == crate::format_bytes(8_000_000).as_str())
        })
        .await?;
        self.shot("folder-sizes").await?;
        self.click(659., 101.).await?;
        self.shot("view-menu").await?;
        self.click(659., 101.).await?;
        on_ui(self.ui, |ui| ui.invoke_change_view(7, 0)).await?;
        Ok(())
    }

    async fn mark_all(&self) -> VelocityResult<()> {
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::SelectAll)).await
    }

    async fn batch_rename(&self) -> VelocityResult<()> {
        let trip = self.root.join("Trip");
        std::fs::create_dir_all(&trip)?;
        for name in ["DSC_0410.jpg", "DSC_0411.jpg", "DSC_0412.jpg", "DSC_0413.jpg", "DSC_0414.jpg", "Packing list.txt", "Route.pdf"] {
            std::fs::write(trip.join(name), name)?;
        }
        std::fs::write(trip.join("Taken.md"), "stays")?;
        self.go(trip.clone()).await?;
        self.mark_all().await?;
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Rename)).await?;
        ui_wait(self.ui, "the names", |ui| !ui.global::<BatchDialog>().get_reading()).await?;
        let set = |pattern: &'static str, find: &'static str, replace: &'static str| {
            on_ui(self.ui, move |ui| {
                let dialog = ui.global::<BatchDialog>();
                dialog.set_pattern(pattern.into());
                dialog.set_find(find.into());
                dialog.set_replace(replace.into());
                dialog.set_digits(2);
                dialog.invoke_edited();
            })
        };
        set("Coast trip {n}", "", "").await?;
        ui_wait(self.ui, "the preview", |ui| ui.global::<BatchDialog>().get_changes() == 8).await?;
        self.shot("batch-rename").await?;
        set("same", "", "").await?;
        ui_wait(self.ui, "conflicts", |ui| ui.global::<BatchDialog>().get_problems() == 5).await?;
        self.shot("batch-rename-conflicts").await?;
        set("{name}", "DSC_", "Beach ").await?;
        ui_wait(self.ui, "the preview", |ui| ui.global::<BatchDialog>().get_changes() == 5).await?;
        on_ui(self.ui, |ui| {
            ui.global::<BatchDialog>().set_open(false);
            ui.global::<BatchDialog>().invoke_apply();
        })
        .await?;
        until("the new names", || trip.join("Beach 0414.jpg").exists() && !trip.join("DSC_0410.jpg").exists()).await?;
        ui_wait(self.ui, "the job", |ui| !ui.global::<FileDesk>().get_job_running()).await?;
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Undo)).await?;
        until("the old names", || trip.join("DSC_0414.jpg").exists() && !trip.join("Beach 0410.jpg").exists()).await?;
        ensure(std::fs::read(trip.join("DSC_0412.jpg"))? == b"DSC_0412.jpg", "Undo mixed up files")?;

        let many = self.root.join("Many");
        std::fs::create_dir_all(&many)?;
        for number in 0..2000 {
            std::fs::write(many.join(format!("scan {number}.txt")), number.to_string())?;
        }
        self.go(many.clone()).await?;
        self.mark_all().await?;
        let started = Instant::now();
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Rename)).await?;
        ui_wait(self.ui, "2,000 names", |ui| !ui.global::<BatchDialog>().get_reading()).await?;
        let read = started.elapsed();
        let started = Instant::now();
        set("Page {n}", "", "").await?;
        ui_wait(self.ui, "the preview", |ui| ui.global::<BatchDialog>().get_changes() == 2000).await?;
        let preview = started.elapsed();
        let started = Instant::now();
        on_ui(self.ui, |ui| {
            ui.global::<BatchDialog>().set_open(false);
            ui.global::<BatchDialog>().invoke_apply();
        })
        .await?;
        let mut slowest = Duration::ZERO;
        loop {
            let asked = Instant::now();
            let busy = on_ui(self.ui, |ui| ui.global::<FileDesk>().get_job_running()).await?;
            slowest = slowest.max(asked.elapsed());
            if !busy {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        let renamed = std::fs::read_dir(&many)?.flatten().filter(|file| file.file_name().to_string_lossy().starts_with("Page ")).count();
        ensure(renamed == 2000, &format!("{renamed} of 2000 renamed"))?;
        println!("2,000 files: read {read:?}, preview {preview:?}, renamed {:?}, longest wait for the window {slowest:?}", started.elapsed());
        Ok(())
    }

    async fn identical_files(&self) -> VelocityResult<()> {
        let folder = self.root.join("Library");
        std::fs::create_dir_all(folder.join("Backup/2025"))?;
        std::fs::create_dir_all(folder.join("Phone"))?;
        let photo = std::fs::read(self.root.join("Photos/Alps at dawn.jpg"))?;
        let report = std::fs::read(self.root.join("Photos/Quarterly report.pdf"))?;
        for name in ["Alps.jpg", "Backup/2025/Alps.jpg", "Phone/IMG_2201.jpg"] {
            std::fs::write(folder.join(name), &photo)?;
            sleep(Duration::from_millis(20)).await;
        }
        for name in ["Report.pdf", "Backup/Report final.pdf"] {
            std::fs::write(folder.join(name), &report)?;
        }
        let mut other = photo.clone();
        *other.last_mut().unwrap() ^= 1;
        std::fs::write(folder.join("Alps edited.jpg"), other)?;
        self.go(folder.clone()).await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().invoke_find_copies()).await?;
        ui_wait(self.ui, "the comparison", |ui| !ui.global::<CopyFinder>().get_working()).await?;
        let rows = on_ui(self.ui, |ui| ui.global::<CopyFinder>().get_rows().row_count()).await?;
        ensure(rows == 7, &format!("{rows} rows instead of 7"))?;
        on_ui(self.ui, |ui| ui.global::<CopyFinder>().invoke_choose(1)).await?;
        ensure(on_ui(self.ui, |ui| ui.global::<CopyFinder>().get_chosen()).await? == 3, "One copy of each must stay")?;
        self.shot("identical-files").await?;
        on_ui(self.ui, |ui| ui.global::<CopyFinder>().invoke_clean()).await?;
        ui_wait(self.ui, "the question", |ui| !ui.global::<FileDesk>().get_question().is_empty()).await?;
        self.shot("identical-files-question").await?;
        // The answer stays no, so the tour leaves nothing in the Recycle Bin.
        on_ui(self.ui, |ui| ui.global::<FileDesk>().invoke_answer(false)).await?;
        sleep(Duration::from_millis(300)).await;
        ensure(folder.join("Phone/IMG_2201.jpg").exists() && folder.join("Backup/2025/Alps.jpg").exists(), "Cancel removed a file")?;
        on_ui(self.ui, |ui| {
            ui.global::<CopyFinder>().set_open(false);
            ui.global::<CopyFinder>().invoke_dismissed();
        })
        .await
    }

    async fn place(&self, name: &str) -> VelocityResult<i32> {
        let wanted = name.to_owned();
        ui_wait(self.ui, &format!("{name} in the sidebar"), move |ui| ui.get_places().iter().any(|place| place.name == wanted.as_str())).await?;
        let wanted = name.to_owned();
        Ok(on_ui(self.ui, move |ui| ui.get_places().iter().position(|place| place.name == wanted.as_str())).await?.unwrap_or(0) as i32)
    }

    async fn tags(&self) -> VelocityResult<()> {
        let desk = self.root.join("Studio");
        std::fs::create_dir_all(desk.join("Contracts"))?;
        for name in ["Budget.xlsx", "Contracts/Lease.pdf", "Logo draft.png", "Meeting notes.md", "Press kit.zip"] {
            std::fs::write(desk.join(name), name)?;
        }
        self.go(desk.clone()).await?;
        // One tag on everything, then a new one on a single file.
        self.mark_all().await?;
        on_ui(self.ui, |ui| command(&ui, "Edit tags")).await?;
        on_ui(self.ui, |ui| ui.global::<TagDesk>().invoke_toggle(1)).await?;
        on_ui(self.ui, |ui| ui.global::<TagDesk>().set_open(false)).await?;
        self.pick("Meeting notes.md").await?;
        on_ui(self.ui, |ui| {
            command(&ui, "Edit tags");
            let desk = ui.global::<TagDesk>();
            desk.set_name("Client".into());
            desk.set_color(6);
        })
        .await?;
        on_ui(self.ui, |ui| ui.global::<TagDesk>().invoke_save()).await?;
        self.shot("tags-dialog").await?;
        on_ui(self.ui, |ui| ui.global::<TagDesk>().set_open(false)).await?;
        let names = on_ui(self.ui, |ui| ui.get_first().rows.iter().map(|row| row.tag_names.to_string()).collect::<Vec<_>>()).await?;
        ensure(names.iter().filter(|names| *names == "In progress").count() == 4, &format!("Tags on rows: {names:?}"))?;
        ensure(names.iter().any(|names| names == "In progress, Client"), "The new tag is missing")?;
        self.shot("tags-details").await?;

        // A tag stays with a file that is renamed, also through undo.
        self.pick("Meeting notes.md").await?;
        on_ui(self.ui, |ui| {
            ui.invoke_file_command(FileCommand::Rename);
            ui.set_rename_text("Kickoff notes.md".into());
            ui.invoke_finish_rename(true);
        })
        .await?;
        until("the rename", || desk.join("Kickoff notes.md").exists()).await?;
        ui_wait(self.ui, "the renamed row", |ui| ui.get_first().rows.iter().any(|row| row.name == "Kickoff notes.md" && row.tag_names == "In progress, Client")).await?;

        let client = self.place("Client").await?;
        on_ui(self.ui, move |ui| ui.invoke_open_place(client)).await?;
        ui_wait(self.ui, "the tag", |ui| ui.get_first().title == "Client" && !ui.get_first().loading).await?;
        let rows = on_ui(self.ui, |ui| ui.get_first().rows.row_count()).await?;
        ensure(rows == 1, &format!("{rows} items with the new tag"))?;
        let busy = self.place("In progress").await?;
        on_ui(self.ui, move |ui| ui.invoke_open_place(busy)).await?;
        ui_wait(self.ui, "the tag", |ui| ui.get_first().title == "In progress" && ui.get_first().rows.row_count() == 5).await?;
        // Deleted outside Velocity: the row says so and offers nothing to do.
        std::fs::remove_file(desk.join("Press kit.zip"))?;
        on_ui(self.ui, |ui| ui.invoke_refresh()).await?;
        ui_wait(self.ui, "the missing item", |ui| ui.get_first().rows.iter().any(|row| row.parent.starts_with("Not found"))).await?;
        self.shot("tag-view").await
    }

    /// The Settings page. Starting with Windows is left alone, because it changes this PC.
    async fn settings(&self) -> VelocityResult<()> {
        on_ui(self.ui, |ui| command(&ui, "Settings")).await?;
        self.shot("settings").await?;
        on_ui(self.ui, |ui| ui.global::<SettingsDesk>().invoke_choose_theme(1)).await?;
        self.shot("settings-light").await?;
        let light = on_ui(self.ui, |ui| (ui.get_dark(), ui.global::<Theme>().get_dark(), ui.global::<SettingsDesk>().get_theme())).await?;
        ensure(light == (false, false, 1), &format!("Light theme: {light:?}"))?;
        on_ui(self.ui, |ui| ui.global::<SettingsDesk>().invoke_choose_theme(2)).await?;
        ensure(on_ui(self.ui, |ui| ui.get_dark()).await?, "Dark theme was not used")?;
        // Every page, then glass and larger text.
        for (page, name) in [(1, "browsing"), (2, "search"), (3, "commands"), (4, "windows")] {
            on_ui(self.ui, move |ui| ui.global::<SettingsDesk>().set_page(page)).await?;
            self.shot(&format!("settings-{name}")).await?;
        }
        on_ui(self.ui, |ui| {
            let desk = ui.global::<SettingsDesk>();
            desk.set_page(0);
            desk.invoke_choose_text_size(2);
            desk.invoke_turn("glass".into(), true);
        })
        .await?;
        let look = on_ui(self.ui, |ui| (ui.global::<Theme>().get_text_scale(), ui.global::<Theme>().get_frosted(), ui.global::<SettingsDesk>().get_glass_ready())).await?;
        ensure(look.0 >= 1.25 && look.1 == look.2, &format!("Text size and glass: {look:?}"))?;
        self.shot("settings-glass").await?;
        // The files through the glass, in both themes.
        on_ui(self.ui, |ui| {
            let desk = ui.global::<SettingsDesk>();
            desk.invoke_choose_text_size(0);
            desk.set_open(false);
        })
        .await?;
        for (theme, name) in [(2, "glass"), (1, "glass-light")] {
            on_ui(self.ui, move |ui| ui.global::<SettingsDesk>().invoke_choose_theme(theme)).await?;
            sleep(Duration::from_millis(900)).await;
            self.shot(name).await?;
        }
        on_ui(self.ui, |ui| {
            let desk = ui.global::<SettingsDesk>();
            desk.invoke_choose_theme(2);
            desk.set_open(true);
            desk.invoke_turn("glass".into(), false);
        })
        .await?;
        on_ui(self.ui, |ui| ui.global::<SettingsDesk>().invoke_choose_accent(true)).await?;
        ensure(on_ui(self.ui, |ui| ui.global::<Theme>().get_windows_accent()).await?, "The Windows accent was not used")?;
        self.shot("settings-accent").await?;
        on_ui(self.ui, |ui| {
            ui.global::<SettingsDesk>().invoke_choose_accent(false);
            ui.window().set_size(LogicalSize::new(560., 480.));
        })
        .await?;
        self.shot("settings-narrow").await?;
        on_ui(self.ui, |ui| {
            ui.global::<Theme>().set_windows_text_scale(1.6);
            ui.window().set_size(LogicalSize::new(1180., 760.));
        })
        .await?;
        self.shot("settings-large-text").await?;
        on_ui(self.ui, |ui| {
            ui.global::<Theme>().set_windows_text_scale(1.);
            press(&ui, slint::platform::Key::Escape);
        })
        .await?;
        sleep(Duration::from_millis(60)).await;
        ensure(!on_ui(self.ui, |ui| ui.global::<SettingsDesk>().get_open()).await?, "Escape does not close Settings")?;
        on_ui(self.ui, |ui| {
            ui.set_browsing(false);
            ui.invoke_show_home();
        })
        .await?;
        self.shot("home").await?;
        on_ui(self.ui, |ui| ui.set_dark(false)).await?;
        self.shot("home-light").await?;
        on_ui(self.ui, |ui| {
            ui.set_dark(true);
            ui.set_browsing(true);
        })
        .await
    }

    /// Two folders beside each other, tabs that share one, the View menu and the file tools.
    async fn panes(&self) -> VelocityResult<()> {
        let (drafts, final_) = (self.root.join("Drafts"), self.root.join("Final"));
        for (folder, names) in [(&drafts, ["Brochure.pdf", "Cover.png", "Notes.txt"]), (&final_, ["Annual report.pdf", "Logo.svg", "Prices.xlsx"])] {
            std::fs::create_dir_all(folder)?;
            for name in names {
                std::fs::write(folder.join(name), name)?;
            }
        }
        self.go(drafts.clone()).await?;
        on_ui(self.ui, |ui| ui.invoke_duplicate_tab()).await?;
        self.go(final_.clone()).await?;
        let tabs = |ui: SearchBar| ui.get_tabs().iter().map(|tab| if tab.pair.is_empty() { tab.name.to_string() } else { tab.pair.to_string() }).collect::<Vec<_>>();
        let first = on_ui(self.ui, |ui| ui.get_tabs().iter().find(|tab| tab.name == "Drafts").unwrap().id).await?;
        on_ui(self.ui, move |ui| ui.invoke_join_tab(first)).await?;
        ui_wait(self.ui, "both folders", |ui| ui.get_split() && ui.get_first().rows.row_count() == 3 && ui.get_second().rows.row_count() == 3).await?;
        let names = on_ui(self.ui, tabs).await?;
        ensure(names.iter().any(|name| name == "Final  |  Drafts"), &format!("Tabs: {names:?}"))?;
        self.pick("Cover.png").await?;
        self.shot("split").await?;
        on_ui(self.ui, |ui| ui.set_transfer_panel(true)).await?;
        self.shot("file-tools").await?;
        on_ui(self.ui, |ui| ui.set_organize_panel(true)).await?;
        self.shot("file-tools-organize").await?;
        on_ui(self.ui, |ui| ui.invoke_plan_organize(1, "txt".into())).await?;
        ui_wait(self.ui, "the plan", |ui| ui.get_rename_plan().row_count() == 1).await?;
        self.shot("file-tools-plan").await?;
        on_ui(self.ui, |ui| ui.invoke_apply_rename(true)).await?;
        until("the move", || final_.join("Notes.txt").exists() && !drafts.join("Notes.txt").exists()).await?;
        on_ui(self.ui, |ui| {
            ui.set_organize_panel(false);
            ui.window().set_size(LogicalSize::new(700., 760.));
        })
        .await?;
        self.shot("file-tools-narrow").await?;
        on_ui(self.ui, |ui| {
            ui.set_transfer_panel(false);
            ui.window().set_size(LogicalSize::new(1180., 760.));
            ui.invoke_toggle_split();
        })
        .await?;
        let names = on_ui(self.ui, tabs).await?;
        ensure(names.iter().any(|name| name == "Final") && names.iter().any(|name| name == "Drafts"), &format!("Tabs after: {names:?}"))?;
        // A right click on the open tab.
        on_ui(self.ui, |ui| {
            let (position, button) = (slint::LogicalPosition::new(78., 697.), PointerEventButton::Right);
            for event in [WindowEvent::PointerMoved { position }, WindowEvent::PointerPressed { position, button }, WindowEvent::PointerReleased { position, button }] {
                let _ = ui.window().dispatch_event_with_result(event);
            }
        })
        .await?;
        self.shot("tab-menu").await?;
        on_ui(self.ui, |ui| press(&ui, slint::platform::Key::Escape)).await
    }

    async fn properties(&self) -> VelocityResult<()> {
        let folder = self.root.join("Client project");
        for (name, bytes) in [("Photos/Terrace.jpg", 4_200_000), ("Photos/Garden.jpg", 3_100_000), ("Film/Walk through.mp4", 9_000_000), ("Contract.pdf", 640_000), ("Notes.txt", 5_200), ("Backup.zip", 2_400_000)] {
            std::fs::create_dir_all(folder.join(name).parent().unwrap())?;
            std::fs::write(folder.join(name), vec![7u8; bytes])?;
        }
        let file = folder.join("Contract.pdf");
        std::fs::write(folder.join("Contract.pdf:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://files.example.com/contract.pdf\r\n")?;
        self.go(folder.clone()).await?;
        self.pick("Contract.pdf").await?;
        on_ui(self.ui, |ui| command(&ui, "Properties")).await?;
        let wait = |what: &'static str, ready: fn(&crate::PropertiesWindow) -> bool| ui_wait(self.ui, what, move |_| crate::properties::window().is_some_and(|window| ready(&window)));
        wait("the file", |window| window.get_blocked() && window.get_about().row_count() >= 2).await?;
        self.side_shot("properties-file").await?;
        on_ui(self.ui, |_| {
            let window = crate::properties::window().unwrap();
            window.invoke_set_attribute(0, true);
            window.invoke_unblock();
        })
        .await?;
        ensure(std::fs::metadata(&file)?.permissions().readonly() && !folder.join("Contract.pdf:Zone.Identifier").exists(), "The attribute or the mark is wrong")?;
        on_ui(self.ui, |_| crate::properties::window().unwrap().invoke_set_attribute(0, false)).await?;
        for (page, name) in [(1, "details"), (2, "verify"), (3, "access")] {
            on_ui(self.ui, move |_| {
                let window = crate::properties::window().unwrap();
                window.set_page(page);
                window.invoke_show_page(page);
            })
            .await?;
            wait("the page", |window| !window.get_loading()).await?;
            if page == 2 {
                on_ui(self.ui, |_| {
                    let window = crate::properties::window().unwrap();
                    window.set_expected(window.get_sums().row_data(0).unwrap().value);
                    window.invoke_compare("".into());
                })
                .await?;
                wait("the comparison", |window| window.get_match() == 1).await?;
            }
            self.side_shot(&format!("properties-{name}")).await?;
        }
        // The folder itself, an app of Windows, several items and a drive, in both themes.
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("explorer.exe");
        let (all, several) = (folder.clone(), vec![file.clone(), folder.join("Photos"), folder.join("Backup.zip")]);
        for (paths, page, dark, name) in [(vec![all], 0, true, "folder"), (vec![system.clone()], 1, false, "app"), (vec![system], 2, true, "signed"), (several, 0, false, "several"), (vec!["C:\\".into()], 0, true, "drive")] {
            on_ui(self.ui, move |_| {
                crate::properties::open(paths, dark, |_| {});
                let window = crate::properties::window().unwrap();
                window.set_page(page);
                window.invoke_show_page(page);
            })
            .await?;
            wait("the answer", |window| !window.get_counting() && !window.get_loading() && window.get_has_picture() | (window.get_kind() == 3)).await?;
            self.side_shot(&format!("properties-{name}")).await?;
        }
        on_ui(self.ui, |_| crate::properties::window().unwrap().invoke_dismiss()).await
    }

    /// Every page of the tour with its example, in each look and size.
    async fn tour(&self) -> VelocityResult<()> {
        on_ui(self.ui, |ui| ui.global::<SettingsDesk>().invoke_tour()).await?;
        ensure(on_ui(self.ui, |ui| ui.global::<TourDesk>().get_open()).await?, "The tour does not open")?;
        for page in 0..6 {
            sleep(Duration::from_millis(400)).await;
            ensure(on_ui(self.ui, |ui| ui.global::<TourDesk>().get_page()).await? == page, "The keys do not turn the page")?;
            // The examples play by themselves until somebody touches them.
            sleep(Duration::from_millis(2600)).await;
            self.shot(&format!("tour-{}", page + 1)).await?;
            on_ui(self.ui, |ui| press(&ui, slint::platform::Key::RightArrow)).await?;
        }
        // Each example again, this time by hand.
        on_ui(self.ui, |ui| {
            let desk = ui.global::<TourDesk>();
            desk.invoke_turn_to(2);
            for group in 0..3 {
                if !desk.get_ticked().row_data(group).unwrap_or_default() {
                    desk.invoke_tick(group as i32);
                }
            }
            desk.invoke_clean();
        })
        .await?;
        ensure(on_ui(self.ui, |ui| ui.global::<TourDesk>().get_freed() > 5.).await?, "Clean frees nothing")?;
        self.shot("tour-cleaned").await?;
        let sides = |ui: SearchBar| (ui.global::<TourDesk>().get_left().row_count(), ui.global::<TourDesk>().get_right().row_count());
        on_ui(self.ui, |ui| ui.global::<TourDesk>().invoke_turn_to(4)).await?;
        let before = on_ui(self.ui, sides).await?;
        on_ui(self.ui, |ui| ui.global::<TourDesk>().invoke_move_file(0, 0)).await?;
        ensure(on_ui(self.ui, sides).await? == (before.0 - 1, before.1 + 1), "The file does not move")?;
        on_ui(self.ui, |ui| ui.global::<TourDesk>().invoke_undo()).await?;
        ensure(on_ui(self.ui, sides).await? == before, "Undo does not bring the file back")?;
        for scene in 0..6 {
            on_ui(self.ui, move |ui| {
                ui.global::<TourDesk>().invoke_turn_to(5);
                ui.global::<TourDesk>().set_scene(scene);
            })
            .await?;
            sleep(Duration::from_millis(1200)).await;
            self.shot(&format!("tour-more-{}", scene + 1)).await?;
        }
        for (name, theme, size, width, height) in [("light", 1, 0, 1180., 760.), ("narrow", 2, 0, 560., 480.), ("large", 2, 3, 1180., 760.)] {
            on_ui(self.ui, move |ui| {
                let sheet = ui.global::<SettingsDesk>();
                sheet.invoke_choose_theme(theme);
                sheet.invoke_choose_text_size(size);
                ui.window().set_size(LogicalSize::new(width, height));
            })
            .await?;
            for page in 0..6 {
                on_ui(self.ui, move |ui| ui.global::<TourDesk>().invoke_turn_to(page)).await?;
                sleep(Duration::from_millis(1800)).await;
                self.shot(&format!("tour-{}-{name}", page + 1)).await?;
            }
        }
        on_ui(self.ui, |ui| {
            let sheet = ui.global::<SettingsDesk>();
            sheet.invoke_choose_theme(2);
            sheet.invoke_choose_text_size(0);
            ui.window().set_size(LogicalSize::new(1180., 760.));
            press(&ui, slint::platform::Key::Escape);
        })
        .await?;
        sleep(Duration::from_millis(60)).await;
        ensure(on_ui(self.ui, |ui| !ui.global::<TourDesk>().get_open() && !ui.global::<WelcomeDesk>().get_open()).await?, "Escape does not close the tour")
    }

    /// The question on the first start. The answer changes nothing in a test.
    async fn welcome(&self) -> VelocityResult<()> {
        on_ui(self.ui, |ui| {
            ui.global::<WelcomeDesk>().set_open(true);
            ui.global::<WelcomeDesk>().set_ready(true);
        })
        .await?;
        self.shot("welcome").await?;
        on_ui(self.ui, |ui| ui.global::<SettingsDesk>().invoke_choose_theme(1)).await?;
        self.shot("welcome-light").await?;
        on_ui(self.ui, |ui| ui.window().set_size(LogicalSize::new(560., 480.))).await?;
        self.shot("welcome-narrow").await?;
        on_ui(self.ui, |ui| ui.window().set_size(LogicalSize::new(420., 360.))).await?;
        self.shot("welcome-smallest").await?;
        on_ui(self.ui, |ui| {
            ui.window().set_size(LogicalSize::new(1180., 760.));
            ui.global::<WelcomeDesk>().set_carried(true);
        })
        .await?;
        sleep(Duration::from_millis(600)).await;
        self.shot("welcome-carried").await?;
        ensure(!on_ui(self.ui, |ui| ui.global::<WelcomeDesk>().get_done()).await?, "The picture answers the question")?;
        on_ui(self.ui, |ui| {
            ui.global::<SettingsDesk>().invoke_choose_theme(2);
            ui.window().set_size(LogicalSize::new(1180., 760.));
            // Starting with Windows would be real.
            ui.global::<WelcomeDesk>().set_ready(false);
            ui.global::<WelcomeDesk>().invoke_answer(true);
        })
        .await?;
        ensure(on_ui(self.ui, |ui| ui.global::<WelcomeDesk>().get_done() && ui.global::<WelcomeDesk>().get_open()).await?, "Yes shows no result")?;
        self.shot("welcome-done").await?;
        on_ui(self.ui, |ui| press(&ui, slint::platform::Key::Escape)).await?;
        sleep(Duration::from_millis(60)).await;
        ensure(!on_ui(self.ui, |ui| ui.global::<WelcomeDesk>().get_open()).await?, "Escape does not close the question")?;
        on_ui(self.ui, |ui| {
            ui.global::<WelcomeDesk>().set_done(false);
            ui.global::<WelcomeDesk>().set_open(true);
        })
        .await?;
        sleep(Duration::from_millis(60)).await;
        on_ui(self.ui, |ui| press(&ui, slint::platform::Key::Escape)).await?;
        sleep(Duration::from_millis(60)).await;
        ensure(on_ui(self.ui, |ui| !ui.global::<WelcomeDesk>().get_open() && crate::options::welcomed()).await?, "Escape does not mean not now")
    }

    /// Clean up on a made-up PC.
    async fn clean_up(&self) -> VelocityResult<()> {
        let pc = std::fs::canonicalize(&self.root)?;
        let pc = PathBuf::from(pc.to_string_lossy().trim_start_matches(r"\\?\")).join("PC");
        let profile = pc.join(r"Users\Sam");
        let (local, roaming) = (profile.join(r"AppData\Local"), profile.join(r"AppData\Roaming"));
        let old = std::time::SystemTime::now() - Duration::from_secs(9 * 86_400);
        let made = |path: PathBuf, bytes: usize| -> VelocityResult<PathBuf> {
            use std::os::windows::fs::FileTimesExt;
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, vec![1u8; bytes])?;
            std::fs::File::options().write(true).open(&path)?.set_times(std::fs::FileTimes::new().set_created(old).set_modified(old))?;
            Ok(path)
        };
        let letter = made(profile.join(r"Documents\Letter.docx"), 40_000)?;
        let temp = made(local.join(r"Temp\Installer\setup.cab"), 48_000_000)?;
        made(local.join(r"Temp\log.tmp"), 900_000)?;
        std::fs::write(local.join(r"Temp\today.tmp"), "new")?;
        made(local.join(r"D3DSCache\a1\shader.bin"), 21_000_000)?;
        let chrome = local.join(r"Google\Chrome\User Data\Default");
        let sign_in = made(chrome.join("Login Data"), 10_000)?;
        made(chrome.join("Preferences"), 10)?;
        made(roaming.join(r"Spotify\prefs"), 10)?;
        made(local.join(r"Spotify\Browser\Cache\f_1"), 17_000_000)?;
        made(local.join(r"npm-cache\_cacache\content\aa"), 33_000_000)?;
        made(local.join(r"pip\cache\http\b"), 6_000_000)?;
        made(local.join(r"CrashDumps\app.dmp"), 12_000_000)?;
        made(pc.join(r"Windows\Temp\old.log"), 3_000_000)?;
        // Many small ones, so that the progress can be seen.
        for index in 0..900 {
            made(local.join(format!(r"Yarn\Cache\p{index}")), 4_000)?;
        }
        let places = crate::cleanup::Places {
            low: profile.join(r"AppData\LocalLow"),
            windows: pc.join("Windows"),
            program_data: pc.join("ProgramData"),
            system: vec![pc.join("Program Files")],
            personal: vec![profile.join("Documents")],
            recycle_bin: false,
            local: local.clone(),
            roaming,
            profile,
        };
        let window = on_ui(self.ui, move |_| crate::cleanup::pretend(places).map(|window| window.as_weak())).await?.ok_or_else(|| failure("No window"))?;
        let wait = |what: &'static str, ready: fn(&crate::CleanupWindow) -> bool| {
            let window = window.clone();
            ui_wait(self.ui, what, move |_| window.upgrade().is_some_and(|window| ready(&window)))
        };
        let act = |act: fn(&crate::CleanupWindow)| {
            let window = window.clone();
            on_ui(self.ui, move |_| act(&window.unwrap()))
        };
        wait("the look", |window| window.get_stage() == 1 && window.get_rows().row_count() > 6).await?;
        ensure(temp.exists(), "The look removed something")?;
        self.picture_of(&window, "clean-up").await?;
        act(|window| {
            let row = window.get_rows().iter().find(|row| row.title == "Leftovers of apps").unwrap();
            window.invoke_expand(row.index);
        })
        .await?;
        self.picture_of(&window, "clean-up-files").await?;
        // Crash files are off at first. The other choice stays off.
        act(|window| {
            let rows = window.get_rows();
            window.invoke_turn(rows.iter().find(|row| row.title == "pip").unwrap().index, false);
            window.set_dark(false);
            window.set_asking(true);
        })
        .await?;
        self.picture_of(&window, "clean-up-question").await?;
        act(|window| {
            window.set_asking(false);
            window.window().set_size(LogicalSize::new(470., 560.));
        })
        .await?;
        self.picture_of(&window, "clean-up-narrow").await?;
        act(|window| {
            window.set_dark(true);
            window.window().set_size(LogicalSize::new(640., 690.));
            window.invoke_clean();
        })
        .await?;
        wait("the clean-up", |window| window.get_stage() == 3).await?;
        self.picture_of(&window, "clean-up-done").await?;
        ensure(!temp.exists() && local.join(r"Temp\today.tmp").exists() && letter.exists() && sign_in.exists(), "The wrong files were removed")?;
        ensure(local.join(r"pip\cache\http\b").exists() && local.join(r"CrashDumps\app.dmp").exists() && pc.join(r"Windows\Temp\old.log").exists(), "Something was cleaned that was off")?;
        act(|window| window.invoke_look()).await?;
        wait("the second look", |window| window.get_stage() == 1).await?;
        self.picture_of(&window, "clean-up-again").await?;
        act(|window| window.invoke_dismiss()).await
    }

    async fn picture_of(&self, window: &slint::Weak<crate::CleanupWindow>, name: &str) -> VelocityResult<()> {
        sleep(Duration::from_millis(450)).await;
        let (path, window) = (self.shots.join(format!("{name}.png")), window.clone());
        on_ui(self.ui, move |_| {
            let picture = window.upgrade().and_then(|window| window.window().take_snapshot().ok());
            picture.is_some_and(|picture| image::save_buffer(path, picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).is_ok())
        })
        .await?
        .then_some(())
        .ok_or_else(|| failure(&format!("Could not capture {name}")))
    }

    /// A picture of the Properties window.
    async fn side_shot(&self, name: &str) -> VelocityResult<()> {
        sleep(Duration::from_millis(450)).await;
        let path = self.shots.join(format!("{name}.png"));
        on_ui(self.ui, move |_| {
            let picture = crate::properties::window().and_then(|window| window.window().take_snapshot().ok());
            picture.is_some_and(|picture| image::save_buffer(path, picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).is_ok())
        })
        .await?
        .then_some(())
        .ok_or_else(|| failure(&format!("Could not capture {name}")))
    }

    /// The question before a delete, which Escape answers with no.
    async fn delete_question(&self) -> VelocityResult<()> {
        let folder = self.root.join("Reports");
        let long = "Quarterly overview of every project with all of its open questions and the answers from the last meeting.pdf";
        std::fs::create_dir_all(&folder)?;
        for name in [long, "Notes.txt"] {
            std::fs::write(folder.join(name), "draft")?;
        }
        self.go(folder.clone()).await?;
        for (name, picture, dark) in [("Notes.txt", "delete-dark", true), (long, "delete-light", false)] {
            self.pick(name).await?;
            on_ui(self.ui, move |ui| {
                ui.global::<Theme>().set_dark(dark);
                ui.invoke_file_command(FileCommand::Delete);
            })
            .await?;
            ui_wait(self.ui, "the reviewed file", |ui| ui.get_confirm_recycle() && ui.get_recycle_ready()).await?;
            self.shot(picture).await?;
            on_ui(self.ui, |ui| ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() })).await?;
            ui_wait(self.ui, "the closed question", |ui| !ui.get_confirm_recycle()).await?;
            ensure(folder.join(name).is_file(), "Escape did not keep the file")?;
        }
        on_ui(self.ui, |ui| ui.global::<Theme>().set_dark(true)).await
    }

    /// Recycle Shot from the first look to a score, with a file that is never recycled.
    async fn shot_game(&self) -> VelocityResult<()> {
        let folder = self.root.join("Studio");
        std::fs::create_dir_all(&folder)?;
        std::fs::write(folder.join("Draft plan.pdf"), "draft")?;
        self.go(folder).await?;
        self.pick("Draft plan.pdf").await?;
        on_ui(self.ui, |ui| {
            ui.global::<SettingsDesk>().invoke_turn("recycle-shot".into(), true);
            ui.global::<RecycleShotDesk>().invoke_start();
        })
        .await?;
        ui_wait(self.ui, "the reviewed file", |ui| ui.global::<RecycleShotDesk>().get_ready()).await?;
        self.shot("shot-ready").await?;
        on_ui(self.ui, |ui| {
            let desk = ui.global::<RecycleShotDesk>();
            desk.invoke_swipe(0, 110., 180.);
            // The first pull that will score.
            for x in 0..60 {
                desk.invoke_swipe(1, 110. - x as f32 * 0.5, 235.);
                if desk.get_lined_up() {
                    break;
                }
            }
        })
        .await?;
        ensure(on_ui(self.ui, |ui| ui.global::<RecycleShotDesk>().get_lined_up()).await?, "No pull would score")?;
        self.shot("shot-pull").await?;
        let light = |on: bool| on_ui(self.ui, move |ui| ui.global::<Theme>().set_dark(!on));
        light(true).await?;
        self.shot("shot-light").await?;
        light(false).await?;
        // Pictures take longer than a throw, so these two are set up and nothing moves in them.
        on_ui(self.ui, |ui| {
            let desk = ui.global::<RecycleShotDesk>();
            desk.invoke_swipe(3, 0., 0.);
            desk.set_crumpled(true);
            desk.set_ball_x(desk.get_bin_x());
            desk.set_ball_y(181.);
            desk.set_sway(4.);
            desk.set_cheer("Swish!".into());
            desk.set_scored(true);
        })
        .await?;
        on_ui(self.ui, |ui| ui.window().take_snapshot().is_ok()).await?;
        sleep(Duration::from_millis(90)).await;
        let path = self.shots.join("shot-score.png");
        on_ui(self.ui, move |ui| ui.window().take_snapshot().is_ok_and(|picture| image::save_buffer(path, picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).is_ok())).await?;
        on_ui(self.ui, |ui| ui.global::<RecycleShotDesk>().invoke_action(0)).await?;
        ensure(self.root.join("Studio").join("Draft plan.pdf").is_file(), "The file is gone")
    }

    async fn toolbar(&self) -> VelocityResult<()> {
        let folder = self.root.join("Studio");
        std::fs::create_dir_all(&folder)?;
        std::fs::write(folder.join("Brief.txt"), "brief")?;
        self.go(folder.clone()).await?;
        self.pick("Brief.txt").await?;
        self.shot("toolbar-default").await?;
        on_ui(self.ui, |ui| command(&ui, "Customize toolbar")).await?;
        on_ui(self.ui, |ui| {
            let desk = ui.global::<BarDesk>();
            desk.invoke_add("tags".into());
            desk.invoke_add("terminal".into());
            // Terminal moves to the front, and the first divider goes.
            for index in (1..desk.get_items().row_count()).rev() {
                desk.invoke_change(index as i32, 0);
            }
            desk.invoke_change(2, 2);
        })
        .await?;
        self.shot("toolbar-customize").await?;
        let ids = on_ui(self.ui, |ui| ui.global::<BarDesk>().get_items().iter().map(|item| item.id.to_string()).collect::<Vec<_>>()).await?;
        ensure(ids[..3] == ["terminal", "new_folder", "cut"] && ids.last().is_some_and(|id| id == "tags"), &format!("Toolbar: {ids:?}"))?;
        on_ui(self.ui, |ui| ui.global::<BarDesk>().set_open(false)).await?;
        self.shot("toolbar-custom").await?;
        // A narrow window keeps the first commands as icons.
        on_ui(self.ui, |ui| ui.window().set_size(LogicalSize::new(620., 620.))).await?;
        self.shot("toolbar-narrow").await?;
        // The app draws its own title bar, so the window must not grow with every size it is given.
        for (width, height) in [(900., 620.), (1180., 760.), (1180., 760.)] {
            on_ui(self.ui, move |ui| ui.window().set_size(LogicalSize::new(width, height))).await?;
            sleep(Duration::from_millis(300)).await;
            let (size, scale) = on_ui(self.ui, |ui| (ui.window().size(), ui.window().scale_factor())).await?;
            let wrong = (size.width as f32 / scale - width).abs().max((size.height as f32 / scale - height).abs());
            ensure(wrong < 1.5, &format!("Asked for {width} x {height}, got {size:?} at {scale}"))?;
        }
        self.click(1146., 101.).await?;
        self.shot("more-menu").await?;
        self.click(700., 500.).await?;

        // A new key for an everyday command works at once, and the old one stops.
        on_ui(self.ui, |ui| {
            command(&ui, "Keyboard shortcuts");
            let palette = ui.global::<CommandState>();
            palette.set_query("New folder".into());
            palette.invoke_filter("New folder".into());
        })
        .await?;
        self.shot("shortcut-list").await?;
        on_ui(self.ui, |ui| ui.global::<CommandState>().invoke_choose(0)).await?;
        self.shot("shortcut-capture").await?;
        let (old, new) = on_ui(self.ui, |ui| {
            let palette = ui.global::<CommandState>();
            palette.invoke_key_input(slint::platform::Key::F7.into(), false, false, false, false);
            let old = palette.invoke_key_input("N".into(), true, false, true, false);
            (old, palette.invoke_key_input(slint::platform::Key::F7.into(), false, false, false, false))
        })
        .await?;
        ensure(!old && new, "The new shortcut was not used")?;
        until("the new folder", || folder.join("New folder").is_dir()).await?;
        on_ui(self.ui, |ui| {
            ui.invoke_finish_rename(false);
            ui.global::<BarDesk>().invoke_reset();
            command(&ui, "Keyboard shortcuts");
            let palette = ui.global::<CommandState>();
            palette.set_query("Restore all".into());
            palette.invoke_filter("Restore all".into());
            palette.invoke_choose(0);
            palette.set_open(false);
        })
        .await?;
        let back = on_ui(self.ui, |ui| ui.global::<BarDesk>().get_items().row_count()).await?;
        ensure(back == 14, "The default toolbar did not come back")
    }

    /// Waits for something in the window and returns how long it took, and the longest time the window was busy.
    async fn timed(&self, what: &str, ready: impl Fn(&SearchBar) -> bool + Clone + Send + 'static) -> VelocityResult<(Duration, Duration)> {
        let (started, mut slowest) = (Instant::now(), Duration::ZERO);
        loop {
            let (asked, ready) = (Instant::now(), ready.clone());
            let done = on_ui(self.ui, move |ui| ready(&ui)).await?;
            slowest = slowest.max(asked.elapsed());
            if done {
                return Ok((started.elapsed(), slowest));
            }
            ensure(started.elapsed() < Duration::from_secs(60), &format!("Waited too long for {what}"))?;
            sleep(Duration::from_millis(5)).await;
        }
    }

    /// Presses, moves in small steps as a hand does, and stays down.
    async fn draw_box(&self, from: (f32, f32), to: (f32, f32)) -> VelocityResult<()> {
        let send = |x: f32, y: f32, press: bool| {
            on_ui(self.ui, move |ui| {
                let (position, button) = (slint::LogicalPosition::new(x, y), PointerEventButton::Left);
                let _ = ui.window().dispatch_event_with_result(WindowEvent::PointerMoved { position });
                if press {
                    let _ = ui.window().dispatch_event_with_result(WindowEvent::PointerPressed { position, button });
                }
            })
        };
        send(from.0, from.1, true).await?;
        for step in 1..=20 {
            let part = step as f32 / 20.;
            send(from.0 + (to.0 - from.0) * part, from.1 + (to.1 - from.1) * part, false).await?;
            sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }

    async fn release(&self, x: f32, y: f32) -> VelocityResult<()> {
        on_ui(self.ui, move |ui| {
            let _ = ui.window().dispatch_event_with_result(WindowEvent::PointerReleased { position: slint::LogicalPosition::new(x, y), button: PointerEventButton::Left });
        })
        .await
    }

    async fn everyday(&self) -> VelocityResult<()> {
        let folder = self.root.join("Studio plans");
        std::fs::create_dir_all(folder.join("Drawings"))?;
        for name in ["Budget 2026.xlsx", "Floor plan.pdf", "Garden.jpg", "Invoice 114.pdf", "Letter.docx", "Meeting notes.md", "Paint list.txt", "Quote.pdf", "Setup.exe", "Site photo.jpg", "Timeline.xlsx", "Window sizes.csv"] {
            std::fs::write(folder.join(name), format!("Contents of {name}"))?;
        }
        self.go(folder.clone()).await?;
        on_ui(self.ui, |ui| {
            ui.invoke_change_view(0, 0);
            ui.invoke_change_view(1, 0);
        })
        .await?;
        ui_wait(self.ui, "the names", |ui| !ui.get_first().loading && ui.get_first().view.sort == 0).await?;
        let count = |ui: &SearchBar| ui.get_first().rows.iter().filter(|row| row.marked).count();
        self.draw_box((880., 640.), (420., 380.)).await?;
        self.shot("box-details").await?;
        let some = on_ui(self.ui, move |ui| count(&ui)).await?;
        ensure((3..12).contains(&some), &format!("The box took {some}"))?;
        on_ui(self.ui, |ui| ui.set_dark(false)).await?;
        self.shot("box-light").await?;
        self.release(420., 380.).await?;
        ensure(on_ui(self.ui, move |ui| count(&ui)).await? == some, "Letting go changed the selection")?;
        on_ui(self.ui, |ui| {
            ui.set_dark(true);
            ui.invoke_change_view(0, 1);
        })
        .await?;
        ui_wait(self.ui, "the tiles", |ui| ui.get_first().view.mode == 1).await?;
        sleep(Duration::from_millis(300)).await;
        self.draw_box((1150., 690.), (560., 330.)).await?;
        self.shot("box-tiles").await?;
        ensure(on_ui(self.ui, move |ui| count(&ui)).await? > 1, "The box took no tiles")?;
        self.release(560., 330.).await?;

        on_ui(self.ui, |ui| {
            ui.invoke_change_view(0, 0);
            ui.invoke_change_view(8, 1);
            ui.invoke_change_view(1, 6);
        })
        .await?;
        ui_wait(self.ui, "the creation dates", |ui| !ui.get_first().loading && ui.get_first().view.sort == 6 && ui.get_first().view.created).await?;
        self.shot("date-created").await?;
        on_ui(self.ui, |ui| {
            ui.invoke_change_view(8, 0);
            ui.invoke_change_view(1, 0);
        })
        .await?;
        ui_wait(self.ui, "the names", |ui| !ui.get_first().loading && ui.get_first().view.sort == 0).await?;

        for (name, shot) in [("Setup.exe", "menu-program"), ("Drawings", "menu-folder")] {
            self.pick(name).await?;
            on_ui(self.ui, |ui| {
                ui.invoke_focus_list();
                press(&ui, slint::platform::Key::Menu);
            })
            .await?;
            self.shot(shot).await?;
            on_ui(self.ui, |ui| press(&ui, slint::platform::Key::Escape)).await?;
        }
        self.pick("Quote.pdf").await?;
        on_ui(self.ui, |ui| command(&ui, "Create shortcut")).await?;
        until("the shortcut", || folder.join("Quote.pdf - Shortcut.lnk").exists()).await?;
        ui_wait(self.ui, "the shortcut in the list", |ui| ui.get_first().rows.iter().any(|row| row.name == "Quote.pdf - Shortcut")).await?;
        self.shot("shortcut-made").await?;
        self.pick("Quote.pdf").await?;
        on_ui(self.ui, |ui| ui.invoke_recycle_selection()).await?;
        until("the deletion", || !folder.join("Quote.pdf").exists()).await?;
        ui_wait(self.ui, "the end of the deletion", |ui| !ui.get_transfer_busy() && !ui.get_first().loading).await?;
        self.shot("deleted").await?;
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Undo)).await?;
        until("the restored file", || std::fs::read(folder.join("Quote.pdf")).is_ok_and(|text| text == b"Contents of Quote.pdf")).await?;
        ui_wait(self.ui, "the end of the undo", |ui| !ui.get_transfer_busy() && !ui.get_first().loading).await?;
        self.shot("deletion-undone").await
    }

    async fn large_folder(&self) -> VelocityResult<()> {
        const FILES: usize = 30_000;
        const SOME: usize = 3_000;
        let (many, target) = (self.root.join("Thirty thousand"), self.root.join("Copies"));
        std::fs::create_dir_all(&many)?;
        std::fs::create_dir_all(&target)?;
        for number in 0..FILES {
            std::fs::write(many.join(format!("Record {number:05}.txt")), "x")?;
        }
        let place = many.to_string_lossy().into_owned();
        on_ui(self.ui, move |ui| ui.invoke_enter_address(place.into())).await?;
        let opened = self.timed("the large folder", |ui| ui.get_first().rows.row_count() == FILES && !ui.get_first().loading).await?;
        println!("{FILES} files: opened in {:?}, longest wait for the window {:?}", opened.0, opened.1);
        let started = Instant::now();
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::SelectAll)).await?;
        println!("{FILES} files: selected in {:?}", started.elapsed());
        self.shot("large-folder").await?;
        // A box over everything, and back again.
        on_ui(self.ui, |ui| ui.invoke_pick_row(-1, false, false)).await?;
        self.draw_box((900., 420.), (860., 470.)).await?;
        let few = on_ui(self.ui, |ui| ui.get_first().rows.iter().filter(|row| row.marked).count()).await?;
        ensure((1..5).contains(&few), &format!("The small box took {few}"))?;
        let (drawn, back, marked) = on_ui(self.ui, |ui| {
            let desk = ui.global::<crate::BoxDesk>();
            let reach = |bottom: f32| crate::BoxReach { top: 0., bottom, left: 0., right: 40., line: 36., heading: 0., columns: 1, cell: 0., down: true };
            let started = Instant::now();
            desk.invoke_reached(reach(2_000_000.));
            let drawn = started.elapsed();
            let marked = ui.get_first().rows.iter().filter(|row| row.marked).count();
            let started = Instant::now();
            desk.invoke_reached(reach(100.));
            (drawn, started.elapsed(), marked)
        })
        .await?;
        println!("{FILES} files: a box over all in {drawn:?}, back in {back:?}");
        ensure(marked == FILES, &format!("The box took {marked}"))?;
        self.release(860., 470.).await?;
        on_ui(self.ui, |ui| ui.invoke_apply_filter("2999".into(), false)).await?;
        let filtered = self.timed("the filter", |ui| ui.get_first().rows.row_count() == 13 && !ui.get_first().loading).await?;
        println!("{FILES} files: filtered in {:?}, longest wait {:?}", filtered.0, filtered.1);

        // Thousands of files are copied and then taken back with one undo.
        for number in SOME..FILES {
            std::fs::remove_file(many.join(format!("Record {number:05}.txt")))?;
        }
        on_ui(self.ui, |ui| ui.invoke_clear_filter()).await?;
        on_ui(self.ui, |ui| ui.invoke_refresh()).await?;
        self.timed("the shorter list", |ui| ui.get_first().rows.row_count() == SOME && !ui.get_first().loading).await?;
        // Copied to the other pane, so the clipboard of the user stays as it is.
        on_ui(self.ui, |ui| {
            ui.invoke_toggle_split();
            ui.invoke_activate_pane(1);
        })
        .await?;
        self.go(target.clone()).await?;
        on_ui(self.ui, |ui| {
            ui.invoke_activate_pane(0);
            ui.invoke_file_command(FileCommand::SelectAll);
            ui.invoke_transfer_selection(false, false);
        })
        .await?;
        let count = |folder: &Path| std::fs::read_dir(folder).map_or(0, |items| items.flatten().filter(|item| !item.file_name().to_string_lossy().starts_with(".velocity-")).count());
        let (started, mut slowest) = (Instant::now(), Duration::ZERO);
        while count(&target) < SOME || on_ui(self.ui, |ui| ui.global::<FileDesk>().get_job_running()).await? {
            let asked = Instant::now();
            on_ui(self.ui, |ui| ui.get_active_tab()).await?;
            slowest = slowest.max(asked.elapsed());
            if started.elapsed() > Duration::from_secs(60) {
                let notice = on_ui(self.ui, |ui| ui.get_action_notice().to_string()).await?;
                return Err(failure(&format!("{} of {SOME} copied. {notice}", count(&target))));
            }
            sleep(Duration::from_millis(20)).await;
        }
        println!("{SOME} files: copied in {:?}, longest wait {slowest:?}", started.elapsed());
        self.shot("thousands-copied").await?;
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Undo)).await?;
        let undone = Instant::now();
        while count(&target) > 0 {
            ensure(undone.elapsed() < Duration::from_secs(70), &format!("{} left after undo", count(&target)))?;
            sleep(Duration::from_millis(20)).await;
        }
        println!("{SOME} files: undone in {:?}", undone.elapsed());
        ensure(count(&many) == SOME, "The originals changed")
    }

    /// Hours of use in a minute: folders, views, tabs, themes and dialogs, over and over. Memory must settle.
    async fn long_session(&self) -> VelocityResult<()> {
        let (small, large) = (self.root.join("Pictures of a day"), self.root.join("Archive of a year"));
        std::fs::create_dir_all(&small)?;
        std::fs::create_dir_all(&large)?;
        for at in 0..40_u32 {
            image::RgbImage::from_fn(900, 600, |x, y| image::Rgb([(x / 4) as u8, (y / 3) as u8, (at * 6) as u8]))
                .save(small.join(format!("Picture {at}.png")))
                .map_err(|error| std::io::Error::other(error.to_string()))?;
        }
        for at in 0..3000 {
            std::fs::write(large.join(format!("Report {at}.txt")), "")?;
        }
        // The window answers this often. A long gap is what a person feels as a hang.
        let longest = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watch = {
            let (longest, ended, ui) = (longest.clone(), ended.clone(), self.ui.clone());
            tokio::spawn(async move {
                while !ended.load(std::sync::atomic::Ordering::Relaxed) {
                    let asked = Instant::now();
                    if on_ui(&ui, |_| ()).await.is_err() {
                        break;
                    }
                    longest.fetch_max(asked.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
                    sleep(Duration::from_millis(5)).await;
                }
            })
        };
        let tabs = on_ui(self.ui, |ui| ui.get_tabs().row_count()).await?;
        let mut sizes = Vec::new();
        for round in 0..60 {
            self.go(small.clone()).await?;
            on_ui(self.ui, move |ui| {
                ui.invoke_change_view(0, [0, 1, 4][round % 3]);
                ui.set_dark(round % 2 == 0);
            })
            .await?;
            ui_wait(self.ui, "the pictures", |ui| ui.get_first().rows.row_count() == 40).await.map_err(|error| failure(&format!("Round {round}: {error}")))?;
            self.pick("Picture 3.png").await?;
            on_ui(self.ui, |ui| {
                ui.invoke_duplicate_tab();
                ui.global::<SettingsDesk>().invoke_show();
            })
            .await?;
            self.go(large.clone()).await?;
            on_ui(self.ui, |ui| {
                ui.global::<SettingsDesk>().set_open(false);
                command(&ui, "Properties");
            })
            .await?;
            sleep(Duration::from_millis(60)).await;
            on_ui(self.ui, |ui| ui.invoke_close_tab(ui.get_active_tab())).await?;
            sleep(Duration::from_millis(40)).await;
            if round % 10 == 9 {
                sleep(Duration::from_millis(500)).await;
                sizes.push(super::folder_views::private_bytes().unwrap_or_default() / (1 << 20));
            }
        }
        ended.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = watch.await;
        let stall = longest.load(std::sync::atomic::Ordering::Relaxed);
        println!("DBG long session: memory {sizes:?} MB, longest wait {stall} ms");
        on_ui(self.ui, |ui| {
            ui.set_dark(true);
            ui.invoke_change_view(0, 0);
        })
        .await?;
        ensure(on_ui(self.ui, |ui| ui.get_tabs().row_count()).await? == tabs, "Tabs were left over")?;
        // The first rounds fill the caches.
        ensure(sizes[5] <= sizes[1] + 25, &format!("Memory keeps growing: {sizes:?}"))
    }

    async fn hard_places(&self) -> VelocityResult<()> {
        let tool = |name: &str, args: &[&std::ffi::OsStr]| std::process::Command::new(name).args(args).output().is_ok_and(|output| output.status.success());
        let locked = self.root.join("No access");
        std::fs::create_dir_all(&locked)?;
        ensure(tool("icacls", &[locked.as_os_str(), "/deny".as_ref(), "*S-1-1-0:(RD)".as_ref()]), "Could not deny access")?;
        let place = locked.to_string_lossy().into_owned();
        on_ui(self.ui, move |ui| ui.invoke_enter_address(place.into())).await?;
        let shown = ui_wait(self.ui, "the refusal", |ui| ui.get_first().problem.contains("denied")).await;
        let picture = self.shot("no-access").await;
        ensure(tool("icacls", &[locked.as_os_str(), "/remove:d".as_ref(), "*S-1-1-0".as_ref()]), "Could not restore access")?;
        shown?;
        picture?;

        let disk = self.root.join("Travel drive");
        std::fs::create_dir_all(&disk)?;
        std::fs::write(disk.join("Itinerary.txt"), "plan")?;
        let drive = (b'G'..=b'Y')
            .rev()
            .map(|letter| format!("{}:", char::from(letter)))
            .find(|drive| !Path::new(&format!("{drive}\\")).exists())
            .ok_or_else(|| failure("No drive letter is free"))?;
        ensure(tool("subst", &[drive.as_ref(), disk.as_os_str()]), "Could not add a drive")?;
        let opened = async {
            self.go(PathBuf::from(format!("{drive}\\"))).await?;
            self.pick("Itinerary.txt").await
        }
        .await;
        ensure(tool("subst", &[drive.as_ref(), "/D".as_ref()]), "Could not remove the drive")?;
        opened?;
        on_ui(self.ui, |ui| ui.invoke_refresh()).await?;
        ui_wait(self.ui, "the lost drive", |ui| !ui.get_first().problem.is_empty()).await?;
        self.shot("lost-drive").await?;
        // Deleting what is still listed fails with a message, and the window keeps working.
        on_ui(self.ui, |ui| ui.invoke_recycle_selection()).await?;
        sleep(Duration::from_millis(600)).await;
        ensure(disk.join("Itinerary.txt").exists(), "A file on a lost drive changed")?;
        self.go(disk.clone()).await?;
        self.pick("Itinerary.txt").await
    }

    async fn hidden_items(&self) -> VelocityResult<()> {
        let folder = self.root.join("Project");
        for name in [".cache", "Drafts"] {
            std::fs::create_dir_all(folder.join(name))?;
        }
        for name in ["Budget.xlsx", "Notes.txt", "~$Budget.xlsx"] {
            std::fs::write(folder.join(name), name)?;
        }
        for name in [".cache", "~$Budget.xlsx"] {
            crate::archives::unpack::hide(&folder.join(name));
        }
        if on_ui(self.ui, |ui| ui.global::<BarDesk>().get_hidden_items()).await? {
            on_ui(self.ui, |ui| command(&ui, "Show or hide hidden items")).await?;
        }
        self.go(folder).await?;
        ui_wait(self.ui, "the two plain files and the folder", |ui| ui.get_first().rows.row_count() == 3).await?;
        self.click(659., 101.).await?;
        self.shot("hidden-menu").await?;
        on_ui(self.ui, |ui| ui.global::<BarDesk>().invoke_run("hidden_items".into())).await?;
        ui_wait(self.ui, "the hidden items", |ui| ui.get_first().rows.row_count() == 5).await?;
        self.click(700., 600.).await?;
        self.shot("hidden-shown").await?;
        on_ui(self.ui, |ui| ui.global::<BarDesk>().invoke_run("hidden_items".into())).await
    }

    /// Every kind of file, in every size.
    async fn icons(&self) -> VelocityResult<()> {
        let folder = self.root.join("All kinds");
        std::fs::create_dir_all(folder.join("Client work"))?;
        for name in ["Budget.xlsx", "Contract.docx", "Launch plan.pptx", "Notes.txt", "Song.mp3", "main.rs", "Backup.zip", "Invoice.pdf", "Clip.mp4"] {
            std::fs::write(folder.join(name), name)?;
        }
        for (at, (width, height)) in [(1600, 900), (500, 1100), (1200, 1200)].into_iter().enumerate() {
            image::RgbImage::from_fn(width, height, |x, y| image::Rgb([(x * 200 / width) as u8, (y * 160 / height) as u8 + 60, 90 + at as u8 * 60]))
                .save(folder.join(format!("Screenshot 2026-12-25 14573{at}.png")))
                .map_err(|error| std::io::Error::other(error.to_string()))?;
        }
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default());
        for (name, app) in [("Notepad", "System32/notepad.exe"), ("Paint tools", "System32/mspaint.exe"), ("File Explorer", "explorer.exe"), ("Registry", "regedit.exe")] {
            crate::preview::shell_picture::make_shortcut(&folder.join(format!("{name}.lnk")), &system.join(app), None);
        }
        self.go(folder).await?;
        for (name, mode, tile) in [("details", 0, 0), ("medium", 1, 0), ("large", 4, 176), ("extra-large", 4, 272)] {
            on_ui(self.ui, move |ui| {
                if tile > 0 {
                    ui.invoke_change_view(6, tile);
                }
                ui.invoke_change_view(0, mode);
            })
            .await?;
            sleep(Duration::from_millis(1500)).await;
            self.shot(&format!("icons-{name}")).await?;
        }
        on_ui(self.ui, |ui| ui.invoke_change_view(6, 176)).await?;
        self.click(659., 101.).await?;
        self.shot("icons-menu").await?;
        self.click(659., 101.).await?;
        on_ui(self.ui, |ui| ui.set_dark(false)).await?;
        sleep(Duration::from_millis(500)).await;
        self.shot("icons-light").await?;
        on_ui(self.ui, |ui| ui.set_dark(true)).await?;
        for (name, mode) in [("this-pc", 0), ("this-pc-large", 4)] {
            on_ui(self.ui, |ui| ui.invoke_enter_address("This PC".into())).await?;
            on_ui(self.ui, move |ui| ui.invoke_change_view(0, mode)).await?;
            ui_wait(self.ui, "the drives", |ui| ui.get_first().computer && ui.get_first().rows.iter().any(|row| row.used > 0.)).await?;
            sleep(Duration::from_millis(500)).await;
            self.shot(name).await?;
        }
        let empty = self.root.join("New project");
        std::fs::create_dir_all(empty.join(".settings"))?;
        crate::archives::unpack::hide(&empty.join(".settings"));
        if on_ui(self.ui, |ui| ui.global::<BarDesk>().get_hidden_items()).await? {
            on_ui(self.ui, |ui| command(&ui, "Show or hide hidden items")).await?;
        }
        self.go(empty).await?;
        ui_wait(self.ui, "the empty folder", |ui| ui.get_first().rows.row_count() == 0 && ui.get_first().hidden == 1).await?;
        self.shot("empty-folder").await?;
        on_ui(self.ui, |ui| {
            ui.set_dark(true);
            ui.invoke_change_view(0, 0);
        })
        .await
    }

    /// Resting the pointer on a button says what it does.
    async fn hints(&self) -> VelocityResult<()> {
        let folder = self.root.join("Studio");
        std::fs::create_dir_all(&folder)?;
        self.go(folder).await?;
        let point = |x: f32, y: f32| {
            on_ui(self.ui, move |ui| {
                let _ = ui.window().dispatch_event_with_result(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y) });
            })
        };
        // Everything below the button, where only the hint can change the picture.
        let below = |y: f32| {
            on_ui(self.ui, move |ui| {
                let picture = ui.window().take_snapshot().ok()?;
                let row = ((y + 17.) * ui.window().scale_factor()) as usize * picture.width() as usize * 4;
                Some(picture.as_bytes()[row..].to_vec())
            })
        };
        for (name, x, y) in [
            ("new-tab", 468., 21.), ("tabs", 500., 21.),
            ("back", 265., 63.), ("forward-off", 302., 63.), ("up", 339., 63.), ("refresh", 376., 63.),
            ("search", 1010., 63.), ("filter", 1145., 63.),
            ("copy-off", 418., 101.), ("sort", 593., 101.), ("more", 1146., 101.),
        ] {
            point(700., 500.).await?;
            sleep(Duration::from_millis(250)).await;
            let before = below(y).await?;
            point(x, y).await?;
            sleep(Duration::from_millis(900)).await;
            self.shot(&format!("hint-{name}")).await?;
            ensure(below(y).await? != before, &format!("No text appeared for {name}"))?;
        }
        point(700., 500.).await
    }

    async fn favorites(&self) -> VelocityResult<()> {
        let folder = self.root.join("Studio");
        std::fs::create_dir_all(folder.join("Contracts"))?;
        std::fs::create_dir_all(folder.join("Archive 2025"))?;
        for name in ["Contracts", "Archive 2025"] {
            self.go(folder.clone()).await?;
            self.pick(name).await?;
            on_ui(self.ui, |ui| command(&ui, "Add or remove favorite")).await?;
            self.place(name).await?;
        }
        let second = self.place("Archive 2025").await?;
        on_ui(self.ui, move |ui| ui.global::<PlaceDesk>().invoke_open_menu(second, 120., 420.)).await?;
        self.shot("favorite-menu").await?;
        on_ui(self.ui, move |ui| {
            ui.global::<PlaceDesk>().set_menu(-1);
            ui.global::<PlaceDesk>().invoke_act(second, 1);
        })
        .await?;
        ui_wait(self.ui, "the new order", move |ui| ui.get_places().row_data(second as usize - 1).is_some_and(|place| place.name == "Archive 2025")).await?;
        on_ui(self.ui, move |ui| ui.global::<PlaceDesk>().set_renaming(second - 1)).await?;
        self.shot("favorite-rename").await?;
        on_ui(self.ui, move |ui| {
            let desk = ui.global::<PlaceDesk>();
            desk.set_renaming(-1);
            desk.set_new_name("Old projects".into());
            desk.invoke_renamed(second - 1);
        })
        .await?;
        let renamed = self.place("Old projects").await?;
        ensure(folder.join("Archive 2025").exists(), "Renaming a favorite must not rename the folder")?;
        on_ui(self.ui, move |ui| ui.global::<PlaceDesk>().invoke_act(renamed, 3)).await?;
        ui_wait(self.ui, "the removal", |ui| !ui.get_places().iter().any(|place| place.name == "Old projects")).await?;
        ensure(folder.join("Archive 2025").exists(), "Removing a favorite must not remove the folder")
    }

    /// The first start leaves tabs behind. The second must bring them back by itself.
    /// Opens the right-click menu for a file and runs one of its entries.
    async fn choose(&self, file: &str, label: &str, shot: &str) -> VelocityResult<()> {
        let wanted = file.to_owned();
        let listed = move |ui: &SearchBar| !ui.get_first().loading && ui.get_first().rows.iter().any(|row| row.name == wanted.as_str());
        ui_wait(self.ui, "the archive in the list", listed).await?;
        self.pick(file).await?;
        on_ui(self.ui, |ui| {
            ui.invoke_focus_list();
            press(&ui, slint::platform::Key::Menu);
        })
        .await?;
        if !shot.is_empty() {
            self.shot(shot).await?;
            let more = on_ui(self.ui, |ui| ui.get_explorer_submenu()).await?;
            ensure(more >= 0, "The menu has no archive options")?;
            on_ui(self.ui, move |ui| {
                for _ in ui.get_explorer_tools()..more {
                    press(&ui, slint::platform::Key::DownArrow);
                }
                press(&ui, slint::platform::Key::RightArrow);
            })
            .await?;
            self.shot(&format!("{shot}-options")).await?;
        }
        // The menu takes the keys once it is drawn.
        sleep(Duration::from_millis(250)).await;
        let wanted = label.to_owned();
        let levels = if shot.is_empty() { 1 } else { 2 };
        let found = on_ui(self.ui, move |ui| {
            let row = ui.get_explorer_commands().iter().position(|row| row.label == wanted.as_str() && row.enabled);
            for _ in 0..levels {
                press(&ui, slint::platform::Key::Escape);
            }
            if let Some(row) = row {
                ui.invoke_run_context(row as i32);
            }
            row.is_some()
        })
        .await?;
        ensure(found, &format!("The menu has no {label}"))
    }

    async fn job(&self, what: &str, state: i32, text: &'static str) -> VelocityResult<i32> {
        ui_wait(self.ui, what, move |ui| {
            ui.global::<FileDesk>().get_transfers().row_data(0).is_some_and(|job| job.state == state && job.detail.contains(text))
        })
        .await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().get_transfers().row_data(0).unwrap().id).await
    }

    /// Files in archives among the results of the main search.
    async fn found(&self) -> VelocityResult<()> {
        let folder = self.root.join("Travel");
        std::fs::create_dir_all(&folder)?;
        let mut zip = zip::ZipWriter::new(std::fs::File::create(folder.join("Summer trip with everyone 2025 complete.zip"))?);
        for (name, text) in [("Hotel/Harbour booking.txt", "Two nights by the harbour.\nBreakfast is included."), ("Hotel/Harbour map.md", "# The way to the harbour"), ("Beach.txt", "sand")] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).map_err(|error| failure(&error.to_string()))?;
            std::io::Write::write_all(&mut zip, text.as_bytes())?;
        }
        zip.finish().map_err(|error| failure(&error.to_string()))?;
        std::fs::write(folder.join("Harbour tickets.txt"), "Pier 4")?;
        std::env::set_var("VELOCITY_ARCHIVE_FOLDER", &folder);
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default());
        crate::preview::shell_picture::make_shortcut(&folder.join("Lighthouse editor.lnk"), &system.join("System32/notepad.exe"), None);
        on_ui(self.ui, |ui| {
            ui.invoke_show_home();
            ui.invoke_restore_search("lighthouse".into(), 0);
        })
        .await?;
        ui_wait(self.ui, "the icon of the app in the results", |ui| {
            !ui.get_searching() && ui.get_search_results().row_count() == 1 && ui.get_result_icons().iter().any(|own| own.picture.size().width > 0)
        })
        .await?;
        self.shot("found-app").await?;
        on_ui(self.ui, |ui| {
            ui.invoke_show_home();
            ui.invoke_restore_search("harbour".into(), 0);
            ui.invoke_show_filter("archives".into(), "Inside archives".into());
        })
        .await?;
        ui_wait(self.ui, "the plain file only", |ui| !ui.get_searching() && ui.get_search_results().row_count() == 1).await?;
        self.shot("found-off").await?;
        on_ui(self.ui, |ui| ui.invoke_archives_action(9, 0)).await?;
        ui_wait(self.ui, "the files in the archive", |ui| !ui.get_searching() && ui.get_search_results().row_count() == 3 && ui.get_archives_status().starts_with("3 files in 1 archive · ")).await?;
        self.shot("found").await?;
        on_ui(self.ui, |ui| ui.set_dark(false)).await?;
        self.shot("found-light").await?;
        on_ui(self.ui, |ui| ui.window().set_size(LogicalSize::new(560., 520.))).await?;
        self.shot("found-narrow").await?;
        on_ui(self.ui, |ui| {
            ui.window().set_size(LogicalSize::new(1180., 760.));
            ui.set_dark(true);
            ui.invoke_show_filter("archives".into(), "Inside archives".into());
        })
        .await?;
        on_ui(self.ui, |ui| ui.invoke_focus_search()).await?;
        for _ in 0..4 {
            if on_ui(self.ui, |ui| ui.get_detail().name.ends_with("› Harbour booking.txt")).await? { break; }
            on_ui(self.ui, |ui| press(&ui, slint::platform::Key::DownArrow)).await?;
            sleep(Duration::from_millis(100)).await;
        }
        let chosen = on_ui(self.ui, |ui| ui.get_detail().name.to_string()).await?;
        ensure(chosen == "Summer tri…ete.zip › Harbour booking.txt", &chosen)?;
        on_ui(self.ui, |ui| { ui.set_preview_enabled(true); ui.invoke_toggle_command_preview(); }).await?;
        ui_wait(self.ui, "the preview", |ui| ui.get_quick_ready() && ui.get_quick_preview().text.contains("Breakfast is included")).await?;
        ensure(on_ui(self.ui, |ui| ui.get_detail().archived && ui.get_quick_open()).await?, "The preview is not shown")?;
        self.shot("found-preview").await?;
        on_ui(self.ui, |ui| ui.invoke_toggle_command_preview()).await?;
        on_ui(self.ui, |ui| press(&ui, slint::platform::Key::Menu)).await?;
        self.shot("found-menu").await?;
        on_ui(self.ui, |ui| press(&ui, slint::platform::Key::Escape)).await?;
        on_ui(self.ui, |ui| ui.invoke_archives_action(3, 0)).await?;
        ui_wait(self.ui, "only the plain file again", |ui| !ui.get_searching() && ui.get_search_results().row_count() == 1).await?;
        Ok(())
    }

    /// Uses a folder that acts like a phone, with drawn pictures.
    async fn phones(&self) -> VelocityResult<()> {
        let (phone, away) = (self.root.join("Phone"), self.root.join("From the phone"));
        let camera = phone.join("Internal storage/DCIM/Camera");
        for folder in ["Internal storage/Download", "Internal storage/Music", "Internal storage/Pictures", "Internal storage/DCIM/Screenshots"] {
            std::fs::create_dir_all(phone.join(folder))?;
        }
        std::fs::create_dir_all(&camera)?;
        std::fs::create_dir_all(&away)?;
        for at in 0..24u32 {
            let (width, height) = if at % 3 == 0 { (360, 640) } else { (640, 360) };
            let picture = image::RgbImage::from_fn(width, height, |x, y| {
                let hill = height * 2 / 3 + ((x as f32 / 70. + at as f32).sin() * 30.) as u32;
                let sky = (y * 120 / height) as u8;
                if y > hill { image::Rgb([40 + (at * 5) as u8, 90 + sky / 2, 70]) } else { image::Rgb([90 + sky, 120 + (at * 4) as u8, 235 - sky / 2]) }
            });
            let path = camera.join(format!("20251224_10{at:02}00.png"));
            picture.save(&path).map_err(|error| failure(&error.to_string()))?;
            super::date_at(&path, at.into())?;
        }
        let names = |folder: &Path| std::fs::read_dir(folder).into_iter().flatten().count();
        crate::phones::pretend::connect("Demo phone", &phone);

        on_ui(self.ui, |ui| ui.invoke_enter_address("This PC".into())).await?;
        ui_wait(self.ui, "the phone in This PC", |ui| ui.get_first().rows.iter().any(|row| row.name == "Demo phone")).await?;
        self.shot("phone-this-pc").await?;
        self.go(r"This PC\Demo phone\Internal storage".into()).await?;
        ensure(on_ui(self.ui, |ui| ui.get_first().phone.chosen).await? == 0, "Something is selected in a new folder")?;
        self.shot("phone-storage").await?;
        self.go(r"This PC\Demo phone\Internal storage\DCIM\Camera".into()).await?;
        self.pick("20251224_100100.png").await?;
        sleep(Duration::from_secs(1)).await;
        self.shot("phone-camera").await?;
        on_ui(self.ui, |ui| ui.invoke_change_view(0, 4)).await?;
        ui_wait(self.ui, "pictures from the phone", |ui| ui.get_first().thumbnails.iter().filter(|picture| picture.size().width > 0).count() >= 12).await?;
        self.shot("phone-pictures").await?;
        on_ui(self.ui, |ui| ui.set_dark(false)).await?;
        self.shot("phone-pictures-light").await?;
        on_ui(self.ui, |ui| ui.set_dark(true)).await?;
        on_ui(self.ui, |ui| ui.invoke_change_view(0, 0)).await?;

        // Into a folder beside it, and into File Explorer.
        std::fs::create_dir_all(away.join("Here"))?;
        on_ui(self.ui, |ui| {
            ui.invoke_toggle_split();
            ui.invoke_activate_pane(1);
        })
        .await?;
        self.go(away.clone()).await?;
        on_ui(self.ui, |ui| {
            ui.invoke_activate_pane(0);
            ui.invoke_file_command(FileCommand::SelectAll);
        })
        .await?;
        self.shot("phone-split").await?;
        on_ui(self.ui, |ui| rehearse::take_from_archive(&ui)).await?;
        let hint = self.drag(vec![phone.clone()], true, (1, 1, 0), "phone-drag-out", true).await?;
        ensure(hint == "Copy 24 items to Here", &hint)?;
        self.job("the dragged pictures", 5, "24 files copied from the phone").await?;
        ensure(names(&away.join("Here")) == 24 && names(&camera) == 24, "Not every picture arrived")?;
        self.shot("phone-copied").await?;
        let outside = self.root.join("Outside the phone");
        std::fs::create_dir_all(&outside)?;
        let explorer = outside.clone();
        on_ui(self.ui, move |ui| rehearse::drag_outside(&ui, explorer)).await?;
        until("the pictures in File Explorer", || {
            names(&outside) == 24 && std::fs::read_dir(&outside).into_iter().flatten().flatten().all(|file| {
                std::fs::read(file.path()).ok() == std::fs::read(camera.join(file.file_name())).ok()
            })
        })
        .await?;
        on_ui(self.ui, |ui| ui.invoke_toggle_split()).await?;
        Ok(())
    }

    async fn archives(&self) -> VelocityResult<()> {
        let folder = self.root.join("Archives");
        std::fs::create_dir_all(&folder)?;
        let names = |folder: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
            names.retain(|name| !name.starts_with(".velocity-undo-"));
            names.sort();
            names
        };
        let pack = |name: &str, files: &[(&str, u64)]| -> VelocityResult<()> {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(folder.join(name))?);
            for (name, length) in files {
                let options = zip::write::SimpleFileOptions::default().large_file(true);
                zip.start_file(*name, options).map_err(|error| failure(&error.to_string()))?;
                std::io::copy(&mut std::io::Read::take(std::io::repeat(b'a'), *length), &mut zip)?;
            }
            zip.finish().map_err(|error| failure(&error.to_string()))?;
            Ok(())
        };
        pack("Summer trip.zip", &[("Beach.txt", 500), ("Hotel/Booking.txt", 900), ("Hotel/Map.txt", 700)])?;
        pack("Old backup.zip", &[("disk.img", 3000 << 20)])?;
        std::fs::write(folder.join("Broken.zip"), b"PK\x03\x04 and nothing else")?;
        self.go(folder.clone()).await?;

        self.choose("Summer trip.zip", "Extract", "archive-menu").await?;
        self.job("the extraction", 5, "3 files extracted").await?;
        ensure(names(&folder.join("Summer trip")) == ["Beach.txt", "Hotel"], "The files are not in their folder")?;
        let shown = |ui: &SearchBar| ui.get_first().rows.iter().any(|row| row.name == "Summer trip" && row.folder);
        ui_wait(self.ui, "the new folder", shown).await?;
        self.shot("archive-extracted").await?;

        self.choose("Summer trip.zip", "Extract", "").await?;
        let id = self.job("the question about names", 4, "").await?;
        self.shot("archive-name-taken").await?;
        on_ui(self.ui, move |ui| ui.global::<FileDesk>().invoke_transfer_action(id, 4)).await?;
        self.job("both folders", 5, "3 files extracted").await?;
        ensure(folder.join("Summer trip (2)/Hotel/Map.txt").exists(), "Keep both did not keep both")?;
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Undo)).await?;
        until("the undo", || !folder.join("Summer trip (2)").exists()).await?;

        self.choose("Old backup.zip", "Extract here", "").await?;
        let id = self.job("the question about size", 8, "100 times").await?;
        self.shot("archive-huge").await?;
        ensure(!folder.join("disk.img").exists(), "It went on without an answer")?;
        on_ui(self.ui, move |ui| ui.global::<FileDesk>().invoke_transfer_action(id, 8)).await?;
        ui_wait(self.ui, "the progress", |ui| ui.global::<FileDesk>().get_transfers().row_data(0).is_some_and(|job| job.portion > 0.1)).await?;
        // Paused, so it cannot finish before the cancel.
        on_ui(self.ui, move |ui| ui.global::<FileDesk>().invoke_transfer_action(id, 0)).await?;
        self.shot("archive-progress").await?;
        let asked = Instant::now();
        on_ui(self.ui, move |ui| ui.global::<FileDesk>().invoke_transfer_action(id, 1)).await?;
        until("the cancel", || !names(&folder).iter().any(|name| name.starts_with(".velocity-extract-"))).await?;
        println!("Canceled in {:?}", asked.elapsed());
        ensure(!folder.join("disk.img").exists(), "Cancel left a file")?;

        self.choose("Summer trip.zip", "Test archive", "").await?;
        self.job("the test", 5, "No problems found in 3 files").await?;
        self.choose("Broken.zip", "Extract", "").await?;
        self.job("the broken archive", 6, "1 problem").await?;
        self.shot("archive-tested").await?;
        on_ui(self.ui, |ui| ui.set_dark(false)).await?;
        self.shot("archive-tested-light").await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().set_transfers_open(false)).await?;
        self.choose("Summer trip.zip", "Test archive", "archive-menu-light").await?;
        self.job("the second test", 5, "No problems found in 3 files").await?;
        on_ui(self.ui, |ui| ui.set_dark(true)).await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().set_transfers_open(false)).await?;

        // The archive opens in the same pane, like a folder.
        self.inside("Summer trip.zip", &["Hotel", "Beach.txt"]).await?;
        self.pick("Hotel").await?;
        self.shot("archive-tab").await?;
        on_ui(self.ui, |ui| ui.set_dark(false)).await?;
        self.shot("archive-tab-light").await?;
        on_ui(self.ui, |ui| ui.set_dark(true)).await?;
        self.inside("Hotel", &["Booking.txt", "Map.txt"]).await?;
        on_ui(self.ui, |ui| {
            ui.invoke_file_command(FileCommand::SelectAll);
            ui.invoke_prepare_context(0);
        })
        .await?;
        self.shot("archive-tab-chosen").await?;

        // Files from a folder can be dropped into the archive, and its files into a folder.
        let away = self.root.join("Unpacked");
        std::fs::create_dir_all(away.join("Here"))?;
        std::fs::write(away.join("Ticket.txt"), "seat 12")?;
        on_ui(self.ui, |ui| {
            ui.invoke_toggle_split();
            ui.invoke_activate_pane(1);
        })
        .await?;
        self.go(away.clone()).await?;
        self.shot("archive-split").await?;
        let hint = self.drag(vec![away.join("Ticket.txt")], true, (2, 0, -1), "archive-drop", true).await?;
        ensure(hint == "Add Ticket.txt to Hotel", &hint)?;
        self.listed(&["Booking.txt", "Map.txt", "Ticket.txt"]).await?;
        on_ui(self.ui, |ui| {
            ui.invoke_activate_pane(0);
            ui.invoke_file_command(FileCommand::SelectAll);
        })
        .await?;
        let archive = folder.join("Summer trip.zip");
        on_ui(self.ui, |ui| rehearse::take_from_archive(&ui)).await?;
        let hint = self.drag(vec![archive], true, (1, 1, 0), "archive-drag-out", true).await?;
        ensure(hint == "Copy 3 items to Here", &hint)?;
        until("the dragged files", || names(&away.join("Here")) == ["Booking.txt", "Map.txt", "Ticket.txt"]).await?;
        on_ui(self.ui, |ui| ui.invoke_toggle_split()).await?;

        // File Explorer gets the real files, unpacked as they are released.
        on_ui(self.ui, |ui| ui.invoke_go_up()).await?;
        self.listed(&["Hotel", "Beach.txt"]).await?;
        let outside = self.root.join("Outside");
        std::fs::create_dir_all(&outside)?;
        let folder_of_explorer = outside.clone();
        on_ui(self.ui, move |ui| {
            ui.invoke_file_command(FileCommand::SelectAll);
            rehearse::drag_outside(&ui, folder_of_explorer);
        })
        .await?;
        until("the files in File Explorer", || {
            names(&outside) == ["Beach.txt", "Hotel"]
                && std::fs::read(outside.join("Hotel/Ticket.txt")).is_ok_and(|text| text == b"seat 12")
                && std::fs::read(outside.join("Beach.txt")).is_ok_and(|text| text == [b'a'; 500])
        })
        .await?;

        // A locked archive with hidden names.
        let secret = crate::archives::Secret::new("Sun flower 7");
        crate::archives::pack::tour(&folder, "Hotel plans", &away.join("Ticket.txt"), secret).map_err(|error| failure(&error.to_string()))?;
        self.go(folder.clone()).await?;
        self.pick("Hotel plans.7z").await?;
        on_ui(self.ui, |ui| ui.invoke_open_row(ui.get_first().selected)).await?;
        ui_wait(self.ui, "the password question", |ui| ui.get_first().archive.lock == 1).await?;
        self.shot("archive-locked").await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().invoke_archive_unlock(0, "moon".into())).await?;
        ui_wait(self.ui, "the wrong password", |ui| ui.get_first().archive.lock == 3).await?;
        on_ui(self.ui, |ui| ui.set_dark(false)).await?;
        self.shot("archive-locked-wrong-light").await?;
        on_ui(self.ui, |ui| {
            ui.set_dark(true);
            ui.global::<FileDesk>().invoke_archive_unlock(0, "Sun flower 7".into());
        })
        .await?;
        self.listed(&["Ticket.txt"]).await?;
        self.crowd(&folder).await
    }

    /// 100,000 files open quickly and scroll as smoothly as a small folder.
    async fn crowd(&self, folder: &Path) -> VelocityResult<()> {
        for (name, count) in [("Handful.zip", 60), ("Crowd.zip", 100_000)] {
            let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(folder.join(name))?));
            for number in 0..count {
                let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
                zip.start_file(format!("Photo {number:06}.jpg"), options).map_err(|error| failure(&error.to_string()))?;
            }
            zip.finish().map_err(|error| failure(&error.to_string()))?;
        }
        // A few frames at a time, so the window stays awake.
        let frames = async |rows: i32| -> VelocityResult<(Duration, Duration)> {
            let mut times = Vec::new();
            for part in 0..8 {
                times.extend(
                    on_ui(self.ui, move |ui| {
                        (0..5)
                            .map(|step| {
                                let frame = Instant::now();
                                ui.invoke_reveal_row(0, ((part * 5 + step) * 2477) % rows);
                                let _ = ui.window().take_snapshot();
                                frame.elapsed()
                            })
                            .collect::<Vec<_>>()
                    })
                    .await?,
                );
            }
            times.sort();
            Ok((times[times.len() / 2], times[times.len() - 1]))
        };
        self.go(folder.join("Handful.zip")).await?;
        ui_wait(self.ui, "60 files", |ui| ui.get_first().rows.row_count() == 60).await?;
        let small = frames(60).await?;
        let started = Instant::now();
        self.go(folder.join("Crowd.zip")).await?;
        ui_wait(self.ui, "100,000 files", |ui| ui.get_first().rows.row_count() == 100_000).await?;
        let opened = started.elapsed();
        let large = frames(100_000).await?;
        self.shot("archive-crowd").await?;
        println!("100,000 files opened in {opened:?}. A drawn frame takes {:?} usually and {:?} at most, against {:?} and {:?} with 60 files", large.0, large.1, small.0, small.1);
        ensure(large.0 < small.0 * 3 / 2, "Scrolling a large archive is slow")?;
        self.go(folder.to_owned()).await
    }

    async fn listed(&self, wanted: &'static [&'static str]) -> VelocityResult<()> {
        ui_wait(self.ui, &format!("{wanted:?}"), move |ui| {
            let pane = ui.get_first();
            !pane.loading && pane.rows.iter().map(|row| row.name).eq(wanted.iter().map(|name| slint::SharedString::from(*name)))
        })
        .await
    }

    /// Opens a row of the first pane and waits for what lies in it.
    async fn inside(&self, name: &str, wanted: &'static [&'static str]) -> VelocityResult<()> {
        self.pick(name).await?;
        on_ui(self.ui, |ui| ui.invoke_open_row(ui.get_first().selected)).await?;
        self.listed(wanted).await
    }

    /// Only looks at the sheet. Turning the menu on would change File Explorer on this PC.
    async fn explorer_menu(&self) -> VelocityResult<()> {
        for (name, dark) in [("explorer-menu", true), ("explorer-menu-light", false)] {
            on_ui(self.ui, move |ui| {
                ui.set_dark(dark);
                ui.global::<crate::ExplorerMenu>().invoke_show();
            })
            .await?;
            self.shot(name).await?;
            let open = on_ui(self.ui, |ui| {
                press(&ui, slint::platform::Key::Escape);
                ui.global::<crate::ExplorerMenu>().get_open()
            })
            .await?;
            ensure(!open, "Escape did not close the sheet")?;
        }
        on_ui(self.ui, |ui| ui.set_dark(true)).await
    }

    async fn compressing(&self) -> VelocityResult<()> {
        let folder = self.root.join("Packing");
        let trip = folder.join("velocity-tour trip");
        std::fs::create_dir_all(trip.join("Hotel"))?;
        std::fs::write(trip.join("Beach.txt"), "sand and water, ".repeat(9000))?;
        std::fs::write(trip.join("Hotel/Booking.txt"), "one room, two beds, ".repeat(4000))?;
        std::fs::write(folder.join("Letter.txt"), "Dear reader")?;
        std::fs::write(folder.join("Budget.csv"), "food,12\ntravel,80\n".repeat(500))?;
        self.go(folder.clone()).await?;

        // One click, for a folder.
        self.choose("velocity-tour trip", "Compress to ZIP", "pack-menu").await?;
        self.job("the new ZIP", 5, "Created velocity-tour trip.zip · 2 files").await?;
        ensure(folder.join("velocity-tour trip.zip").exists(), "There is no ZIP")?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().set_transfers_open(true)).await?;
        self.shot("pack-done").await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().set_transfers_open(false)).await?;

        // The dialog, with a mistake first.
        self.choose("velocity-tour trip", "Compress with options…", "").await?;
        ui_wait(self.ui, "the dialog", |ui| ui.global::<PackDialog>().get_open()).await?;
        self.shot("pack-dialog").await?;
        on_ui(self.ui, |ui| {
            let dialog = ui.global::<PackDialog>();
            dialog.set_name("Trip locked.7z".into());
            dialog.set_format(1);
            dialog.set_effort(2);
            dialog.set_hide_names(true);
            dialog.set_split(5);
            dialog.set_password("Sun flower 7".into());
            dialog.set_repeat("Sun flower 8".into());
            press(&ui, slint::platform::Key::Return);
        })
        .await?;
        ensure(on_ui(self.ui, |ui| ui.global::<PackDialog>().get_open()).await?, "It started with two passwords")?;
        self.shot("pack-dialog-problem").await?;
        on_ui(self.ui, |ui| {
            ui.global::<PackDialog>().set_problem("".into());
            ui.global::<PackDialog>().set_repeat("Sun flower 7".into());
            ui.set_dark(false);
        })
        .await?;
        self.shot("pack-dialog-light").await?;
        on_ui(self.ui, |ui| {
            ui.set_dark(true);
            ui.global::<PackDialog>().set_split(0);
            press(&ui, slint::platform::Key::Return);
        })
        .await?;
        self.job("the locked archive", 5, "Created Trip locked.7z").await?;
        let closed = on_ui(self.ui, |ui| !ui.global::<PackDialog>().get_open() && ui.global::<PackDialog>().get_password().is_empty()).await?;
        ensure(closed && folder.join("Trip locked.7z").exists(), "The dialog kept its password")?;

        // Undo takes the archive away again. The originals of the first one go to the Recycle Bin.
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Undo)).await?;
        until("the undo", || !folder.join("Trip locked.7z").exists()).await?;
        let id = on_ui(self.ui, |ui| ui.global::<FileDesk>().get_transfers().iter().find(|job| job.title.contains("trip.zip")).map(|job| (job.id, job.originals))).await?;
        let (id, offered) = id.ok_or_else(|| failure("The first job is gone"))?;
        ensure(offered, "The originals were not offered")?;
        on_ui(self.ui, move |ui| ui.global::<FileDesk>().invoke_transfer_action(id, 9)).await?;
        self.job("the originals in the Recycle Bin", 5, "1 sent to the Windows Recycle Bin").await?;
        ensure(!trip.exists() && folder.join("velocity-tour trip.zip").exists(), "The wrong files left")?;
        on_ui(self.ui, |ui| ui.invoke_enter_address("shell:RecycleBinFolder".into())).await?;
        ui_wait(self.ui, "the Recycle Bin", |ui| ui.get_first().bin && !ui.get_first().loading).await?;
        on_ui(self.ui, |ui| ui.invoke_apply_filter("velocity-tour trip".into(), false)).await?;
        ui_wait(self.ui, "the deleted folder", |ui| !ui.get_first().loading && ui.get_first().rows.row_count() == 1).await?;
        self.pick("velocity-tour trip").await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().invoke_bin_action(1)).await?;
        ui_wait(self.ui, "the question", |ui| !ui.global::<FileDesk>().get_question().is_empty()).await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().invoke_answer(true)).await?;
        ui_wait(self.ui, "the deletion", |ui| !ui.get_first().loading && ui.get_first().rows.row_count() == 0).await?;
        self.go(folder.clone()).await?;

        // Changes inside the open ZIP.
        self.inside("velocity-tour trip.zip", &["velocity-tour trip"]).await?;
        self.inside("velocity-tour trip", &["Hotel", "Beach.txt"]).await?;
        let rename = |name: &'static str| {
            on_ui(self.ui, move |ui| {
                ui.set_rename_text(name.into());
                ui.invoke_finish_rename(true);
                ui.get_action_notice().to_string()
            })
        };
        self.pick("Beach.txt").await?;
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Rename)).await?;
        self.shot("zip-rename").await?;
        let notice = rename("a/b").await?;
        ensure(notice == "Windows cannot use this name", &notice)?;
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Rename)).await?;
        rename("Beach day.txt").await?;
        self.listed(&["Hotel", "Beach day.txt"]).await?;

        let files = [folder.join("Letter.txt"), folder.join("Budget.csv")];
        let hint = self.drag(files.to_vec(), false, (2, 0, -1), "zip-drop", true).await?;
        ensure(hint == "Add 2 items to velocity-tour trip", &hint)?;
        self.listed(&["Hotel", "Beach day.txt", "Budget.csv", "Letter.txt"]).await?;
        self.drag(vec![files[0].clone()], false, (2, 0, -1), "", true).await?;
        ui_wait(self.ui, "the question about the taken name", |ui| ui.global::<FileDesk>().get_question_other() == "Keep both").await?;
        self.shot("zip-name-taken").await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().invoke_answer_other()).await?;
        self.listed(&["Hotel", "Beach day.txt", "Budget.csv", "Letter (2).txt", "Letter.txt"]).await?;
        self.pick("Hotel").await?;
        on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::Delete)).await?;
        self.shot("zip-delete").await?;
        on_ui(self.ui, |ui| ui.global::<FileDesk>().invoke_answer(true)).await?;
        self.listed(&["Beach day.txt", "Budget.csv", "Letter (2).txt", "Letter.txt"]).await?;
        on_ui(self.ui, |ui| ui.set_dark(false)).await?;
        self.shot("zip-changed-light").await?;
        on_ui(self.ui, |ui| ui.set_dark(true)).await?;
        let backups = std::fs::read_dir(&folder)?.flatten().filter(|entry| entry.file_name().to_string_lossy().starts_with("Velocity ZIP backup")).count();
        ensure(backups == 1, "The first version was not kept once")?;
        let left = std::fs::read_dir(&folder)?.flatten().filter(|entry| entry.file_name().to_string_lossy().starts_with(".velocity-zip")).count();
        ensure(left == 0, "A hidden folder stayed")
    }

    async fn leave_session(&self) -> VelocityResult<()> {
        for name in ["Photos", "Studio", "Library"] {
            let folder = self.root.join(name);
            std::fs::create_dir_all(&folder)?;
            on_ui(self.ui, |ui| ui.invoke_duplicate_tab()).await?;
            self.go(folder).await?;
        }
        on_ui(self.ui, |ui| ui.invoke_toggle_split()).await?;
        // Long enough for the regular save. The next start reads what it wrote.
        sleep(Duration::from_secs(5)).await;
        Ok(())
    }
}

/// Runs in a fresh process, before anything else is opened.
pub(super) async fn verify_session(ui: &Weak<SearchBar>, shots: &Path) -> VelocityResult<()> {
    ui_wait(ui, "the reopened tabs", |ui| ui.get_browsing() && !ui.get_first().loading).await?;
    let tabs = on_ui(ui, |ui| ui.get_tabs().iter().map(|tab| tab.name.to_string()).collect::<Vec<_>>()).await?;
    ensure(tabs.ends_with(&["Photos".into(), "Studio".into(), "Library".into()]), &format!("Reopened {tabs:?}"))?;
    ensure(on_ui(ui, |ui| ui.get_split()).await?, "The split view did not come back")?;
    let tour = Tour { ui, root: PathBuf::new(), shots: shots.to_owned() };
    tour.shot("session-restored").await?;
    println!("Reopened {tabs:?}");
    Ok(())
}

pub(super) async fn verify(ui: &Weak<SearchBar>, root: &Path) -> VelocityResult<()> {
    let shots = PathBuf::from(std::env::var_os("VELOCITY_PREVIEW_SHOTS").ok_or_else(|| failure("No picture folder"))?);
    std::fs::create_dir_all(&shots)?;
    let tour = Tour { ui, root: root.to_owned(), shots };
    let only = std::env::var("VELOCITY_FILES_ONLY").unwrap_or_default();
    if only == "session_restored" {
        return verify_session(ui, &tour.shots).await;
    }
    on_ui(ui, |ui| {
        ui.window().set_size(LogicalSize::new(1180., 760.));
        ui.set_dark(true);
        ui.invoke_open_home_folder("Downloads".into());
    })
    .await?;
    ui_wait(ui, "a folder tab", |ui| ui.get_browsing() && !ui.get_first().loading).await?;
    sleep(Duration::from_millis(400)).await;
    macro_rules! stage {
        ($name:ident) => {
            if only.is_empty() || only.split(',').any(|name| name == stringify!($name)) {
                let started = Instant::now();
                tour.$name().await?;
                println!("{} passed in {:?}", stringify!($name), started.elapsed());
            }
        };
    }
    stage!(dragging);
    stage!(recycle_bin);
    stage!(views);
    stage!(batch_rename);
    stage!(identical_files);
    stage!(tags);
    stage!(favorites);
    stage!(hidden_items);
    stage!(hints);
    stage!(icons);
    stage!(toolbar);
    stage!(delete_question);
    stage!(shot_game);
    stage!(tour);
    stage!(welcome);
    stage!(clean_up);
    stage!(panes);
    stage!(properties);
    stage!(settings);
    stage!(archives);
    stage!(compressing);
    stage!(phones);
    stage!(explorer_menu);
    stage!(found);
    stage!(hard_places);
    stage!(large_folder);
    stage!(everyday);
    stage!(long_session);
    if only.contains("leave_session") {
        tour.leave_session().await?;
    }
    Ok(())
}
