use std::{fs, io::Write, path::Path, time::Duration};

use slint::{
    platform::{Key, WindowEvent},
    ComponentHandle, Model, Weak,
};
use velocity_core::VelocityResult;

use super::{failure, on_ui};
use crate::{ArchiveWindow, PreviewKind, SearchBar};

pub(super) async fn verify(search: &Weak<SearchBar>, stage: &Path) -> VelocityResult<()> {
    let project = stage.join("healthy").join("archive-project");
    fs::create_dir(&project)?;
    let archive = project.join("phase-eight-release.zip");
    write_zip(&archive, "docs/setup.md", b"Phase eight setup notes")?;
    let archives = on_ui(search, |ui| {
        ui.invoke_search_archive_members();
        ui.invoke_restore_search("phase-eight-release".into(), 0);
        crate::archives::acceptance_window()
    })
    .await?;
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
    wait(&archives, "ZIP folder and empty directory", |ui| {
        ui.get_browsing() && !ui.get_busy() && ui.get_rows().row_count() == 2
    })
    .await?;
    on_ui(&archives, |ui| {
        let empty = ui
            .get_rows()
            .iter()
            .position(|row| row.name == "empty")
            .unwrap();
        ui.invoke_enter_row(empty as i32);
    })
    .await?;
    wait(&archives, "empty archive folder", |ui| {
        ui.get_crumbs()
            .row_data(1)
            .is_some_and(|crumb| crumb == "empty")
            && ui.get_rows().row_count() == 0
    })
    .await?;
    on_ui(&archives, |ui| {
        ui.invoke_choose_crumb(0);
        let docs = ui
            .get_rows()
            .iter()
            .position(|row| row.name == "docs")
            .unwrap();
        ui.invoke_enter_row(docs as i32);
        ui.invoke_filter("setup".into());
        ui.set_selected(0);
        ui.invoke_reveal_selection();
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Space.into(),
        });
        ui.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Space.into(),
        });
    })
    .await?;
    wait(&archives, "Space preview for selected member", |ui| {
        ui.get_preview_ready()
            && ui.get_preview_data().kind == PreviewKind::Text
            && ui
                .get_preview_data()
                .text
                .contains("Phase eight setup notes")
    })
    .await?;
    let folder = project.clone();
    let added = on_ui(&archives, move |ui| {
        ui.invoke_show_projects();
        let saved = crate::archives::acceptance_add_project(folder);
        ui.invoke_open_project(0);
        ui.invoke_filter("setup".into());
        saved
    })
    .await?;
    if !added {
        return Err(failure("Project ZIP member search opt-in was not saved"));
    }
    wait(&archives, "labeled ZIP member search result", |ui| {
        !ui.get_busy()
            && ui.get_rows().row_data(0).is_some_and(|row| {
                row.name == "phase-eight-release.zip › docs/setup.md" && row.note == "ZIP member"
            })
    })
    .await?;
    println!(
        "{}",
        on_ui(&archives, |ui| ui.get_status().to_string()).await?
    );
    on_ui(&archives, |ui| ui.invoke_enter_row(0)).await?;
    wait(
        &archives,
        "exact member selected from project search",
        |ui| {
            ui.get_browsing()
                && !ui.get_busy()
                && ui.get_selected() == 0
                && ui
                    .get_crumbs()
                    .row_data(1)
                    .is_some_and(|crumb| crumb == "docs")
        },
    )
    .await?;
    on_ui(&archives, |ui| {
        ui.invoke_show_projects();
        ui.invoke_open_project(0);
        ui.invoke_filter("setup".into());
    })
    .await?;
    wait(
        &archives,
        "index populated before archive replacement",
        |ui| !ui.get_busy() && ui.get_rows().row_count() == 1,
    )
    .await?;
    fs::remove_file(&archive)?;
    write_zip(
        &archive,
        "docs/installation-guide.md",
        b"Updated installation notes",
    )?;
    on_ui(&archives, |ui| ui.invoke_refresh()).await?;
    wait(
        &archives,
        "old member removed after archive replacement",
        |ui| {
            !ui.get_busy()
                && ui.get_rows().row_count() == 0
                && ui.get_status().contains("1 members")
        },
    )
    .await?;
    on_ui(&archives, |ui| ui.invoke_filter("installation".into())).await?;
    wait(&archives, "new member found", |ui| {
        !ui.get_busy()
            && ui
                .get_rows()
                .row_data(0)
                .is_some_and(|row| row.name.ends_with("docs/installation-guide.md"))
    })
    .await?;
    on_ui(&archives, |ui| ui.invoke_remove_project()).await?;
    wait(&archives, "project removed from archive search", |ui| {
        ui.get_projects().row_count() == 0
    })
    .await?;
    println!("Archive breadcrumbs, empty folder, filter, Space preview, labeled search hit, refresh and opt-out passed");
    Ok(())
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

async fn wait(
    ui: &Weak<ArchiveWindow>,
    what: &str,
    condition: impl Fn(&ArchiveWindow) -> bool + Send + Sync + 'static,
) -> VelocityResult<()> {
    let condition = std::sync::Arc::new(condition);
    tokio::time::timeout(Duration::from_secs(12), async {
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
