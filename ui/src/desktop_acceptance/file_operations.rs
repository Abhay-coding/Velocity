use super::{command_palette::wait, failure, on_ui};
use crate::{SearchBar, WorkspaceWindow};
use slint::{Model, Weak};
use std::{fs, path::Path};
use velocity_core::VelocityResult;

pub(super) async fn verify(
    search: &Weak<SearchBar>,
    workspace: &Weak<WorkspaceWindow>,
    stage: &Path,
) -> VelocityResult<()> {
    let root = stage.join("healthy").join("phase-eight-operations");
    let source = root.join("source");
    let dest = root.join("destination");
    fs::create_dir_all(&source)?;
    fs::create_dir_all(&dest)?;
    let path = source.join("résumé-evidence.txt");
    fs::write(&path, b"Workspace transfer evidence")?;
    on_ui(search, |ui| ui.invoke_show_browsing_workspace()).await?;
    let address = source.to_string_lossy().into_owned();
    on_ui(workspace, move |ui| {
        if !ui.get_split() {
            ui.invoke_toggle_split();
        }
        ui.invoke_activate_pane(0);
        ui.invoke_enter_address(address.into());
    })
    .await?;
    wait(workspace, "source pane loaded for file operations", |ui| {
        !ui.get_first().loading
            && ui
                .get_first()
                .rows
                .iter()
                .any(|row| row.name == "résumé-evidence.txt")
    })
    .await?;
    let address = dest.to_string_lossy().into_owned();
    on_ui(workspace, move |ui| {
        ui.invoke_activate_pane(1);
        ui.invoke_enter_address(address.into());
    })
    .await?;
    wait(
        workspace,
        "destination pane loaded for file operations",
        |ui| {
            !ui.get_second().loading
                && ui
                    .get_second()
                    .location
                    .ends_with("phase-eight-operations\\destination")
        },
    )
    .await?;
    on_ui(workspace, |ui| {
        ui.invoke_activate_pane(0);
        let index = ui
            .get_first()
            .rows
            .iter()
            .position(|row| row.name == "résumé-evidence.txt")
            .unwrap();
        ui.invoke_select_row(index as i32);
        ui.invoke_transfer_selection(false, false);
    })
    .await?;
    wait(workspace, "copy completed", |ui| {
        !ui.get_transfer_busy() && ui.get_action_notice().contains("1 completed")
    })
    .await?;
    let copied = dest.join(path.file_name().unwrap());
    if fs::read(&copied)? != fs::read(&path)? {
        return Err(failure("Cross-pane copy changed the file data"));
    }
    on_ui(workspace, |ui| ui.invoke_reverse_transfer(false)).await?;
    wait(workspace, "copy undone", |ui| {
        !ui.get_transfer_busy() && ui.get_action_notice() == "1 undone"
    })
    .await?;
    if copied.exists() || !path.exists() {
        return Err(failure("Undo left the copied file or removed its source"));
    }
    on_ui(workspace, |ui| ui.invoke_reverse_transfer(true)).await?;
    wait(workspace, "copy redone", |ui| {
        !ui.get_transfer_busy() && ui.get_action_notice() == "1 redone"
    })
    .await?;
    if fs::read(&copied)? != b"Workspace transfer evidence" {
        return Err(failure("Redo did not restore identical content"));
    }
    println!("Workspace copied a Unicode filename to the other pane, then undid and redid it");
    verify_extract(workspace, &source, &dest).await?;
    verify_document(search, &root).await?;
    Ok(())
}

async fn verify_extract(
    workspace: &Weak<WorkspaceWindow>,
    source: &Path,
    dest: &Path,
) -> VelocityResult<()> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(fs::File::create(source.join("transfer-fixture.zip"))?);
    let zip_error = |error: zip::result::ZipError| failure(&error.to_string());
    zip.start_file("member.txt", zip::write::SimpleFileOptions::default())
        .map_err(zip_error)?;
    zip.write_all(b"expected archive content")?;
    zip.finish().map_err(zip_error)?;
    on_ui(workspace, |ui| {
        ui.invoke_activate_pane(0);
        ui.invoke_refresh();
    })
    .await?;
    wait(workspace, "archive fixture listed in source pane", |ui| {
        !ui.get_first().loading
            && ui
                .get_first()
                .rows
                .iter()
                .any(|row| row.name == "transfer-fixture.zip")
    })
    .await?;
    let archive = on_ui(workspace, |ui| {
        let index = ui
            .get_first()
            .rows
            .iter()
            .position(|row| row.name == "transfer-fixture.zip")
            .unwrap();
        ui.invoke_open_row(index as i32);
        crate::archives::acceptance_window()
    })
    .await?;
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        loop {
            let started = on_ui(&archive, |ui| {
                if ui.get_busy()
                    || ui.get_workspace_destination().is_empty()
                    || ui.get_rows().row_count() != 1
                {
                    return false;
                }
                ui.set_selected(0);
                ui.invoke_extract_to_workspace(0, "".into());
                true
            })
            .await?;
            if started {
                return Ok::<_, velocity_core::VelocityError>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(35)).await;
        }
    })
    .await
    .map_err(|_| failure("Archive was not ready to extract into the other pane"))??;
    let output = dest.join("member.txt");
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        loop {
            if on_ui(&archive, |ui| {
                !ui.get_busy() && ui.get_status().starts_with("Extracted one file")
            })
            .await?
            {
                return Ok::<_, velocity_core::VelocityError>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(35)).await;
        }
    })
    .await
    .map_err(|_| failure("Archive member extraction did not complete"))??;
    if fs::read(&output)? != b"expected archive content" {
        return Err(failure("The extracted member data did not match"));
    }
    on_ui(workspace, |ui| ui.invoke_reverse_transfer(false)).await?;
    wait(workspace, "extraction undone", |ui| {
        !ui.get_transfer_busy() && ui.get_action_notice() == "1 undone"
    })
    .await?;
    if output.exists() {
        return Err(failure("Undo left the extracted member in the destination"));
    }
    on_ui(&archive, |ui| {
        use slint::ComponentHandle;
        let _ = ui.hide();
    })
    .await?;
    println!("Workspace extracted the selected ZIP member into the other pane and undid it");
    Ok(())
}

async fn verify_document(search: &Weak<SearchBar>, folder: &Path) -> VelocityResult<()> {
    let pdf = folder.join("phase-eight-document.pdf");
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let stream = "0.2 0.4 0.7 rg 15 15 130 140 re f";
    let body = format!(
        "<< /Length {} >>\nstream\n{stream}\nendstream",
        stream.len()
    );
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 160 170] /Contents 4 0 R >>",
        body.as_str(),
    ];
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let xref = bytes.len();
    bytes.extend(b"xref\n0 5\n0000000000 65535 f \n");
    for offset in offsets {
        bytes.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    bytes.extend(format!("trailer\n<< /Root 1 0 R /Size 5 >>\nstartxref\n{xref}\n%%EOF\n").bytes());
    fs::write(&pdf, bytes)?;
    let result = tokio::task::spawn_blocking(move || {
        crate::preview::load(
            &pdf,
            2 * 1024 * 1024,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .is_some_and(|preview| preview.thumbnail(192).is_some())
    })
    .await
    .map_err(|error| failure(&error.to_string()))?;
    if !result {
        return Err(failure(
            "The isolated Windows PDF renderer did not return a first page",
        ));
    }
    on_ui(search, |ui| ui.invoke_focus_search()).await?;
    println!("The isolated Windows document worker rendered a PDF first page");
    Ok(())
}
