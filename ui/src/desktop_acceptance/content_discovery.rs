use std::{fs, os::windows::fs::OpenOptionsExt, path::Path, sync::Arc, time::Duration};

use slint::{
    platform::{Key, WindowEvent},
    ComponentHandle, Model, Weak,
};
use velocity_core::{VelocityError, VelocityResult};

use super::{failure, on_ui, take_opened};
use crate::{DiscoveryWindow, SearchBar};

pub(super) async fn verify(search: &Weak<SearchBar>, stage: &Path) -> VelocityResult<()> {
    let folder = stage.join("healthy").join("phase-nine");
    fs::create_dir(&folder)?;
    let target = folder.join("transition note.txt");
    let alias = folder.join("alias.txt");
    fs::write(
        &target,
        "Preparation\nRelocate the PostgreSQL cluster during maintenance.\nWait for approval.",
    )?;
    fs::write(
        folder.join("distractor.txt"),
        "Database backup verified after maintenance.",
    )?;
    fs::write(
        stage.join("healthy").join("outside scope.txt"),
        "Relocate the PostgreSQL cluster during maintenance.",
    )?;
    let scope = folder.clone();
    let ui = on_ui(search, move |ui| {
        ui.invoke_find_in_files();
        crate::discovery::acceptance_scope(scope)
    })
    .await?;
    on_ui(&ui, |ui| {
        ui.invoke_search("PostgreSQL cluster".into(), false, "".into())
    })
    .await?;
    wait(&ui, "remembered phrase and correct line", |ui| {
        !ui.get_busy()
            && ui.get_rows().row_count() == 1
            && ui.get_rows().row_data(0).is_some_and(|row| {
                row.title == "transition note.txt"
                    && row.detail.starts_with("Line 2")
                    && row.snippet.contains("PostgreSQL cluster")
            })
    })
    .await?;
    println!("{}", on_ui(&ui, |ui| ui.get_status().to_string()).await?);
    let _ = take_opened();
    on_ui(&ui, |ui| {
        ui.invoke_focus_query();
        for key in [Key::DownArrow, Key::Return] {
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        }
    })
    .await?;
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if take_opened().contains(&target) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
    })
    .await
    .map_err(|_| failure("Enter did not open the exact content match"))?;

    let lock = lock_after_open(&target).await?;
    wait(&ui, "snippet removed when file cannot be read", |ui| {
        ui.get_rows().row_count() == 0 && ui.get_status().contains("unavailable")
    })
    .await?;
    drop(lock);
    on_ui(&ui, |ui| {
        ui.invoke_change_mode(2);
        ui.invoke_search(
            "the note about moving the database".into(),
            false,
            "".into(),
        );
    })
    .await?;
    wait(&ui, "held-out wording ranks correct document", |ui| {
        !ui.get_busy()
            && ui.get_rows().row_count() == 1
            && ui
                .get_rows()
                .row_data(0)
                .is_some_and(|row| row.title == "transition note.txt")
    })
    .await?;

    fs::hard_link(&target, &alias)?;
    fs::copy(&target, folder.join("copy.txt"))?;
    on_ui(&ui, |ui| {
        ui.invoke_change_mode(3);
        ui.invoke_search("transition".into(), false, "".into());
    })
    .await?;
    wait(&ui, "verified duplicate group and hard link", |ui| {
        !ui.get_busy()
            && ui.get_rows().row_count() == 3
            && ui
                .get_rows()
                .iter()
                .any(|row| row.detail.contains("Hard link"))
            && ui
                .get_rows()
                .iter()
                .any(|row| row.detail.contains("Verified copy"))
    })
    .await?;
    on_ui(&ui, |ui| {
        ui.invoke_change_mode(4);
        ui.invoke_scan_catalog();
    })
    .await?;
    wait(&ui, "catalog capture", |ui| {
        !ui.get_busy()
            && ui
                .get_rows()
                .iter()
                .any(|row| row.title == "transition note.txt" && row.openable)
    })
    .await?;
    fs::remove_file(&target)?;
    on_ui(&ui, |ui| {
        ui.invoke_search("transition".into(), false, "".into())
    })
    .await?;
    wait(&ui, "offline catalog result has no open action", |ui| {
        !ui.get_busy()
            && ui.get_rows().row_count() == 1
            && ui
                .get_rows()
                .row_data(0)
                .is_some_and(|row| !row.openable && row.detail.contains("Offline"))
    })
    .await?;
    on_ui(&ui, |ui| {
        ui.invoke_forget_catalog();
        ui.invoke_remove_scope(0);
    })
    .await?;
    wait(&ui, "catalog and opt-in scope cleared", |ui| {
        ui.get_rows().row_count() == 0 && ui.get_folders().row_count() == 0
    })
    .await?;
    println!("Remembered phrase, keyboard open, access recheck, related match, duplicate verification and clearing the catalog passed");
    Ok(())
}

async fn lock_after_open(path: &Path) -> VelocityResult<fs::File> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(file) = fs::OpenOptions::new().read(true).share_mode(0).open(path) {
                return file;
            }
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
    })
    .await
    .map_err(|_| failure("Could not lock the isolated text fixture"))
}

async fn wait(
    ui: &Weak<DiscoveryWindow>,
    description: &str,
    test: impl Fn(&DiscoveryWindow) -> bool + Send + Sync + 'static,
) -> VelocityResult<()> {
    let test = Arc::new(test);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let test = test.clone();
            if on_ui(ui, move |ui| test(&ui)).await? {
                return Ok::<_, VelocityError>(());
            }
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
    })
    .await
    .map_err(|_| failure(&format!("Timed out waiting for {description}")))?
}
