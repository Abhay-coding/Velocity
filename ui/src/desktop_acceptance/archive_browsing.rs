use std::{fs, io::Write, path::Path, time::Duration};

use slint::{ComponentHandle, Model, Weak};
use velocity_core::VelocityResult;

use super::{failure, on_ui};
use crate::SearchBar;

pub(super) async fn verify(search: &Weak<SearchBar>, stage: &Path) -> VelocityResult<()> {
    let project = stage.join("healthy").join("archive-project");
    fs::create_dir(&project)?;
    let archive = project.join("phase-eight-release.zip");
    write_zip(&archive, "docs/setup.md", b"Phase eight setup notes")?;
    on_ui(search, |ui| ui.invoke_restore_search("phase-eight-release".into(), 0)).await?;
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let opened = on_ui(search, |ui| {
                let Some(row) = ui
                    .get_search_results()
                    .iter()
                    .find(|row| row.name == "phase-eight-release.zip")
                else {
                    return false;
                };
                ui.invoke_result_opened(row.id);
                true
            })
            .await?;
            if opened {
                return Ok::<_, velocity_core::VelocityError>(());
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .map_err(|_| failure("Could not find the archive in compact search"))??;
    wait_tab(search, "ZIP folder and empty directory", |ui| names(ui) == ["docs", "empty"]).await?;
    enter(search, "empty").await?;
    wait_tab(search, "empty archive folder", |ui| {
        !ui.get_first().loading && ui.get_first().location.ends_with("release.zip\\empty") && ui.get_first().rows.row_count() == 0
    })
    .await?;
    on_ui(search, |ui| ui.invoke_go_up()).await?;
    wait_tab(search, "archive root", |ui| names(ui) == ["docs", "empty"]).await?;
    enter(search, "docs").await?;
    wait_tab(search, "archive folder", |ui| names(ui) == ["setup.md"]).await?;
    on_ui(search, |ui| {
        ui.invoke_pick_row(0, false, false);
        ui.invoke_show_quick_look(true);
    })
    .await?;
    wait_tab(search, "full preview for selected member", |ui| {
        ui.get_preview_ready() && ui.get_preview_data().text.contains("Phase eight setup notes")
    })
    .await?;
    on_ui(search, |ui| ui.invoke_show_quick_look(false)).await?;
    // SAFETY: the check runs on its own thread before anything else reads this name.
    std::env::set_var("VELOCITY_ARCHIVE_FOLDER", &project);
    on_ui(search, |ui| {
        ui.invoke_show_home();
        ui.invoke_archives_action(9, 0);
        ui.invoke_restore_search("setup".into(), 0);
    })
    .await?;
    wait(search, "file in an archive among the results", |ui| {
        !ui.get_searching()
            && ui.get_archives_enabled()
            && ui.get_search_results().iter().any(|row| row.name == "phase-eight-release.zip › setup.md" && !row.is_directory)
    })
    .await?;
    println!("{}", on_ui(search, |ui| ui.get_archives_status().to_string()).await?);
    on_ui(search, |ui| {
        let id = ui.get_search_results().iter().find(|row| row.name.ends_with("› setup.md")).unwrap().id;
        ui.invoke_result_opened_folder(id);
    })
    .await?;
    wait_tab(search, "exact file selected from the results", |ui| {
        names(ui) == ["setup.md"] && ui.get_first().selected == 0 && ui.get_first().location.ends_with("release.zip\\docs")
    })
    .await?;
    fs::remove_file(&archive)?;
    write_zip(&archive, "docs/installation-guide.md", b"Updated installation notes")?;
    on_ui(search, |ui| {
        ui.invoke_show_home();
        ui.invoke_restore_search("installation-guide".into(), 0);
    })
    .await?;
    wait(search, "new name after the archive was replaced", |ui| {
        ui.get_search_results().iter().any(|row| row.name == "phase-eight-release.zip › installation-guide.md")
    })
    .await?;
    on_ui(search, |ui| ui.invoke_restore_search("setup".into(), 0)).await?;
    wait(search, "old name gone after the archive was replaced", |ui| {
        !ui.get_searching() && !ui.get_search_results().iter().any(|row| row.name.ends_with("› setup.md"))
    })
    .await?;
    on_ui(search, |ui| {
        ui.invoke_archives_action(3, 0);
        ui.invoke_restore_search("installation-guide".into(), 0);
    })
    .await?;
    wait(search, "no names after archive search was turned off", |ui| {
        !ui.get_searching() && !ui.get_archives_enabled() && ui.get_search_results().row_count() == 0
    })
    .await?;
    println!("Archive folders, empty folder, full preview, names in the main search, refresh and turning it off passed");
    Ok(())
}

fn names(ui: &SearchBar) -> Vec<String> {
    let pane = ui.get_first();
    if pane.loading || !pane.archive.ready { vec![] } else { pane.rows.iter().map(|row| row.name.to_string()).collect() }
}

async fn enter(search: &Weak<SearchBar>, name: &'static str) -> VelocityResult<()> {
    on_ui(search, move |ui| ui.invoke_open_row(names(&ui).iter().position(|row| row == name).unwrap() as i32)).await
}

fn write_zip(path: &Path, name: &str, bytes: &[u8]) -> VelocityResult<()> {
    let mut zip = zip::ZipWriter::new(fs::File::create(path)?);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.add_directory("empty/", options)
        .map_err(|error| failure(&error.to_string()))?;
    zip.start_file(name, options)
        .map_err(|error| failure(&error.to_string()))?;
    zip.write_all(bytes)?;
    zip.finish().map_err(|error| failure(&error.to_string()))?;
    Ok(())
}

async fn wait_tab(ui: &Weak<SearchBar>, what: &str, condition: impl Fn(&SearchBar) -> bool + Send + Sync + 'static) -> VelocityResult<()> {
    wait(ui, what, condition).await
}

async fn wait<T: ComponentHandle + 'static>(
    ui: &Weak<T>,
    what: &str,
    condition: impl Fn(&T) -> bool + Send + Sync + 'static,
) -> VelocityResult<()> {
    let condition = std::sync::Arc::new(condition);
    tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            let condition = condition.clone();
            if on_ui(ui, move |ui| condition(&ui)).await? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .map_err(|_| failure(&format!("Timed out waiting for {what}")))?
}
