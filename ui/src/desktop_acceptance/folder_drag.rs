use super::{command_palette::wait, failure, on_ui};
use crate::{workspace::rehearse, FileDesk, SearchBar, Theme, WorkspaceWindow};
use slint::{ComponentHandle, Model, Weak};
use std::{fs, path::Path, time::Duration};
use velocity_core::VelocityResult;

/// Drags one disposable file with the window's real drop handler: down three folders, away again, and into the drawer.
pub(super) async fn verify(search: &Weak<SearchBar>, workspace: &Weak<WorkspaceWindow>, stage: &Path) -> VelocityResult<()> {
    let folder = stage.join("healthy").join("folder-drag");
    let page = folder.join("page.txt");
    let deep = folder.join("Box").join("Letters").join("Old");
    fs::create_dir_all(&deep)?;
    fs::write(deep.join("first.txt"), b"first")?;
    fs::write(&page, b"disposable")?;
    let address = folder.to_string_lossy().into_owned();
    on_ui(search, |ui| ui.invoke_show_browsing_workspace()).await?;
    on_ui(workspace, move |ui| {
        ui.invoke_select_arrangement(0);
        ui.invoke_activate_pane(0);
        ui.invoke_enter_address(address.into());
    })
    .await?;
    wait(workspace, "the folder to drag in", |ui| {
        !ui.get_first().loading && ui.get_first().location.ends_with("folder-drag") && ui.get_first().rows.row_count() == 2
    })
    .await?;
    on_ui(workspace, |ui| ui.invoke_change_view(0, 1)).await?;
    wait(workspace, "the tiles", |ui| ui.get_first().view.mode == 1).await?;
    if !on_ui(workspace, |ui| ui.global::<Theme>().get_cascade_folders()).await? {
        return Err(failure("Folders do not open during a drag in this profile"));
    }

    // Leaving in the middle closes everything and touches nothing.
    let held = page.clone();
    on_ui(workspace, move |ui| rehearse::enter(&ui, vec![held], true)).await?;
    down_to_the_last(workspace).await?;
    on_ui(workspace, |ui| rehearse::leave(&ui)).await?;
    wait(workspace, "the lists to close", |ui| {
        let desk = ui.global::<FileDesk>();
        desk.get_cascade_panels().row_count() + desk.get_cascade_leaving().row_count() == 0 && !desk.get_dropping()
    })
    .await?;
    if !page.is_file() || on_ui(workspace, |ui| ui.global::<FileDesk>().get_shelf_open()).await? {
        return Err(failure("A drag that left the window did something"));
    }

    let held = page.clone();
    on_ui(workspace, move |ui| rehearse::enter(&ui, vec![held], true)).await?;
    let (x, y) = down_to_the_last(workspace).await?;
    on_ui(workspace, move |ui| rehearse::drop_files(&ui, Vec::new(), x, y)).await?;
    let (gone, there) = (page.clone(), deep.join("page.txt"));
    wait(workspace, "the file three folders down", move |ui| !gone.exists() && there.is_file() && !ui.get_transfer_busy()).await?;
    on_ui(workspace, |ui| ui.invoke_reverse_transfer(false)).await?;
    let back = page.clone();
    wait(workspace, "the file back", move |ui| back.is_file() && !ui.get_transfer_busy() && ui.get_first().rows.row_count() == 2).await?;

    // The drawer comes up for the drag and takes the file in.
    let before = on_ui(workspace, |ui| ui.global::<FileDesk>().get_shelf_rows().row_count()).await?;
    let held = page.clone();
    on_ui(workspace, move |ui| rehearse::enter(&ui, vec![held], true)).await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let (x, y) = on_ui(workspace, |ui| {
        let size = ui.window().size().to_logical(ui.window().scale_factor());
        (1..40).map(|step| (size.width * 0.6, size.height - step as f32 * 6.)).find(|&(x, y)| {
            rehearse::over(&ui, x, y);
            let desk = ui.global::<FileDesk>();
            desk.get_drop_kind() == 5 && desk.get_drop_ok()
        })
    })
    .await?
    .ok_or_else(|| failure("The drawer did not come up for the drag"))?;
    on_ui(workspace, move |ui| rehearse::drop_files(&ui, Vec::new(), x, y)).await?;
    wait(workspace, "the card in the drawer", move |ui| {
        let desk = ui.global::<FileDesk>();
        desk.get_shelf_open() && desk.get_shelf_rows().row_count() == before + 1
    })
    .await?;
    on_ui(workspace, |ui| ui.global::<FileDesk>().invoke_shelf_action(7, 0)).await?;
    wait(workspace, "the drawer put away", |ui| {
        let desk = ui.global::<FileDesk>();
        !desk.get_shelf_open() && desk.get_shelf_rows().row_count() == 0
    })
    .await?;
    if fs::read(&page)? != b"disposable" {
        return Err(failure("The drawer changed the file"));
    }
    on_ui(workspace, |ui| ui.invoke_change_view(0, 0)).await?;
    println!("Folder drag: leaving touched nothing, a drop three folders down moved the file once and Undo returned it; the drawer took and released it");
    Ok(())
}

/// Rests on the folder and on every row on the way, and returns the place of the last list.
async fn down_to_the_last(workspace: &Weak<WorkspaceWindow>) -> VelocityResult<(f32, f32)> {
    let found = on_ui(workspace, |ui| {
        let size = ui.window().size().to_logical(ui.window().scale_factor());
        let places = (8..60).flat_map(|y| (12..60).map(move |x| (x as f32 * 20., y as f32 * 10.)));
        places.filter(|(x, y)| *x < size.width && *y < size.height).any(|(x, y)| {
            rehearse::over(&ui, x, y);
            let desk = ui.global::<FileDesk>();
            let row = ui.get_first().rows.row_data(desk.get_drop_index().max(0) as usize);
            desk.get_drop_kind() == 1 && desk.get_drop_ok() && row.is_some_and(|row| row.name == "Box")
        })
    })
    .await?;
    if !found {
        return Err(failure("The drag did not find the folder"));
    }
    for (depth, name) in ["Letters", "Old", "first.txt"].into_iter().enumerate() {
        wait(workspace, "the next folder list", move |ui| {
            ui.global::<FileDesk>().get_cascade_panels().row_data(depth).is_some_and(|panel| panel.rows.iter().any(|row| row.name == name))
        })
        .await?;
        let place = on_ui(workspace, move |ui| {
            let desk = ui.global::<FileDesk>();
            let panel = desk.get_cascade_panels().row_data(depth).unwrap();
            let row = panel.rows.iter().position(|row| row.name == name).unwrap();
            let (x, y) = (panel.x + 60., panel.y + 4. + row as f32 * 26. + 13.);
            rehearse::over(&ui, x, y);
            (x, y, desk.get_drop_ok())
        })
        .await?;
        if !place.2 {
            return Err(failure(&format!("{name} did not take the drag")));
        }
        if depth == 2 {
            let landing = on_ui(workspace, |ui| {
                let panel = ui.global::<FileDesk>().get_cascade_panels().row_data(2).unwrap();
                panel.target && panel.rows.iter().any(|row| row.landing && row.name == "page.txt")
            })
            .await?;
            return if landing { Ok((place.0, place.1)) } else { Err(failure("The list did not show where the file lands")) };
        }
    }
    unreachable!()
}
