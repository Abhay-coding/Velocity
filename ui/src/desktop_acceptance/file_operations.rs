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
    verify_picker(workspace, &source, &path).await?;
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

async fn verify_picker(workspace: &Weak<WorkspaceWindow>, folder: &Path, file: &Path) -> VelocityResult<()> {
    use slint::ComponentHandle;
    let path = file.to_owned();
    let (send, received) = tokio::sync::oneshot::channel();
    on_ui(workspace, move |ui| {
        crate::file_picker::open(ui.window(), "Choose a fixture file", false, Box::new(move |result| {
            let _ = send.send(result);
        }));
        crate::file_picker::fixture_go(&path);
    }).await?;
    let receive = async |received: tokio::sync::oneshot::Receiver<Result<Option<std::path::PathBuf>, String>>| {
        tokio::time::timeout(std::time::Duration::from_secs(6), received).await
            .map_err(|_| failure("The Velocity picker timed out"))?
            .map_err(|_| failure("The Velocity picker closed without answering"))?
            .map_err(|error| failure(&error))
    };
    if receive(received).await?.as_deref() != Some(file) {
        return Err(failure("The Velocity picker returned a different file"));
    }
    let path = folder.to_owned();
    let (send, received) = tokio::sync::oneshot::channel();
    on_ui(workspace, move |ui| {
        crate::file_picker::open(ui.window(), "Choose a fixture folder", true, Box::new(move |result| {
            let _ = send.send(result);
        }));
        crate::file_picker::fixture_go(&path);
    }).await?;
    let path = folder.to_owned();
    super::command_palette::wait(workspace, "Velocity folder picker listing", move |_| {
        crate::file_picker::fixture_choose_folder(&path)
    }).await?;
    if receive(received).await?.as_deref() != Some(folder) {
        return Err(failure("The Velocity picker returned a different folder"));
    }
    let (send, received) = tokio::sync::oneshot::channel();
    on_ui(workspace, move |ui| {
        crate::file_picker::open(ui.window(), "Cancel the picker", false, Box::new(move |result| {
            let _ = send.send(result);
        }));
        crate::file_picker::fixture_cancel();
    }).await?;
    if receive(received).await?.is_some() {
        return Err(failure("Cancel unexpectedly selected an item"));
    }
    println!("Velocity picker returned the requested Unicode file and folder, and Cancel returned no selection");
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
    on_ui(workspace, |ui| {
        let index = ui.get_first().rows.iter().position(|row| row.name == "transfer-fixture.zip").unwrap();
        ui.invoke_open_row(index as i32);
    })
    .await?;
    wait(workspace, "archive opened in the source pane", |ui| {
        !ui.get_first().loading && ui.get_first().archive.ready && ui.get_first().rows.row_count() == 1
    })
    .await?;
    on_ui(workspace, |ui| {
        ui.invoke_pick_row(0, false, false);
        ui.invoke_file_command(crate::FileCommand::Copy);
    })
    .await?;
    wait(workspace, "archive member copied", |ui| ui.get_action_notice().contains("1 item copied")).await?;
    on_ui(workspace, |ui| {
        ui.invoke_activate_pane(1);
        ui.invoke_file_command(crate::FileCommand::Paste);
    })
    .await?;
    let output = dest.join("member.txt");
    wait(workspace, "archive member pasted", |ui| !ui.get_transfer_busy() && ui.get_action_notice().starts_with("1 completed")).await?;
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
    on_ui(workspace, |ui| ui.invoke_activate_pane(0)).await?;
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
        crate::preview::verify_pdf_delete_sharing(&pdf)
    })
    .await
    .map_err(|error| failure(&error.to_string()))?;
    result.map_err(|error| failure(&format!("The PDF preview blocked file operations or failed to render: {error:#}")))?;
    on_ui(search, |ui| ui.invoke_focus_search()).await?;
    println!("The PDF worker rendered a page without blocking delete access to the original or its folder");
    Ok(())
}
