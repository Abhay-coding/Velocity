use super::{command_palette::wait, failure, on_ui};
use crate::{FileDesk, RecycleShotDesk, SearchBar, SettingsDesk, Theme, WorkspaceWindow};
use slint::{
    platform::{PointerEventButton, WindowEvent},
    ComponentHandle, LogicalPosition, Model, Weak,
};
use std::{fs, path::Path, time::Duration};
use velocity_core::VelocityResult;

/// Throws one disposable file in the real window, where another window can really come to the front.
pub(super) async fn verify(
    search: &Weak<SearchBar>,
    workspace: &Weak<WorkspaceWindow>,
    stage: &Path,
) -> VelocityResult<()> {
    let folder = stage.join("healthy").join("recycle-shot");
    let path = folder.join("disposable page.txt");
    fs::create_dir_all(&folder)?;
    fs::write(&path, b"disposable")?;
    let address = folder.to_string_lossy().into_owned();
    on_ui(search, |ui| ui.invoke_show_browsing_workspace()).await?;
    on_ui(workspace, move |ui| {
        ui.global::<SettingsDesk>().invoke_turn("recycle-shot".into(), true);
        ui.invoke_select_arrangement(0);
        ui.invoke_activate_pane(0);
        ui.invoke_enter_address(address.into());
    })
    .await?;
    wait(workspace, "the Recycle Shot folder", |ui| {
        !ui.get_first().loading
            && ui.get_first().location.ends_with("recycle-shot")
            && ui.get_first().rows.row_count() == 1
    })
    .await?;
    if on_ui(workspace, |ui| ui.global::<Theme>().get_reduce_motion() || ui.global::<Theme>().get_high_contrast()).await? {
        println!("Recycle Shot was not thrown, because Windows asks for less motion or more contrast");
        return Ok(());
    }

    // A hand on the court, and Cancel while the ball is in the air.
    open(workspace).await?;
    for step in 0..5 {
        on_ui(workspace, move |ui| {
            let size = ui.window().size().to_logical(ui.window().scale_factor());
            let position = LogicalPosition::new(size.width / 2. - 90. + step as f32 * 6., size.height / 2. + 60. - step as f32 * 28.);
            let button = PointerEventButton::Left;
            ui.window().dispatch_event(WindowEvent::PointerMoved { position });
            match step {
                0 => ui.window().dispatch_event(WindowEvent::PointerPressed { position, button }),
                4 => ui.window().dispatch_event(WindowEvent::PointerReleased { position, button }),
                _ => {}
            }
        })
        .await?;
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    if !on_ui(workspace, |ui| ui.global::<RecycleShotDesk>().get_flying()).await? {
        return Err(failure("A swipe on the court did not throw the page"));
    }
    on_ui(workspace, |ui| ui.global::<RecycleShotDesk>().invoke_action(0)).await?;
    untouched(workspace, &path, "Cancel").await?;

    // Another window takes the front during a throw that would have scored.
    open(workspace).await?;
    aim(workspace, 0.).await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    on_ui(workspace, |ui| ui.window().set_minimized(true)).await?;
    wait(workspace, "the throw to stop behind another window", |ui| !ui.global::<RecycleShotDesk>().get_open()).await?;
    on_ui(workspace, |ui| ui.window().set_minimized(false)).await?;
    in_front(workspace).await?;
    untouched(workspace, &path, "Losing the focus").await?;

    open(workspace).await?;
    aim(workspace, 18.).await?;
    if let Err(error) = wait(workspace, "a miss", |ui| ui.global::<RecycleShotDesk>().get_message().starts_with("Missed")).await {
        return Err(failure(&format!("{error}. {}", state(workspace).await?)));
    }
    if !path.is_file() || !on_ui(workspace, |ui| ui.global::<FileDesk>().get_question().is_empty()).await? {
        return Err(failure("A miss did something to the file"));
    }
    aim(workspace, 0.).await?;
    wait(workspace, "a score", |ui| !ui.global::<RecycleShotDesk>().get_open()).await?;
    if on_ui(workspace, |ui| ui.global::<FileDesk>().get_question_button()).await? != "Move to Recycle Bin" || !path.is_file() {
        return Err(failure("A score did not ask before recycling"));
    }
    on_ui(workspace, |ui| ui.global::<FileDesk>().invoke_answer(true)).await?;
    let gone = path.clone();
    if let Err(error) = wait(workspace, "the recycled page", move |ui| !gone.exists() && !ui.get_transfer_busy()).await {
        let told = on_ui(workspace, |ui| {
            let desk = ui.global::<FileDesk>();
            let jobs: Vec<_> = desk.get_transfers().iter().map(|job| format!("{}: {}", job.title, job.detail)).collect();
            format!("question {:?}, notice {:?}, jobs {jobs:?}", desk.get_question(), ui.get_action_notice())
        })
        .await?;
        return Err(failure(&format!("{error}. {told}")));
    }
    on_ui(workspace, |ui| ui.invoke_reverse_transfer(false)).await?;
    let back = path.clone();
    wait(workspace, "the restored page", move |ui| back.is_file() && !ui.get_transfer_busy()).await?;
    if fs::read(&path)? != b"disposable" {
        return Err(failure("Undo restored something else"));
    }
    println!("Recycle Shot: swipe, cancel, lost focus and miss left the file alone; a score recycled it once and Undo restored it");
    Ok(())
}

async fn open(workspace: &Weak<WorkspaceWindow>) -> VelocityResult<()> {
    on_ui(workspace, |ui| {
        ui.invoke_pick_row(0, false, false);
        ui.global::<RecycleShotDesk>().invoke_start();
    })
    .await?;
    wait(workspace, "the reviewed page", |ui| ui.global::<RecycleShotDesk>().get_ready()).await?;
    in_front(workspace).await
}

/// Windows may keep a program that was started in the background from taking the front.
async fn in_front(workspace: &Weak<WorkspaceWindow>) -> VelocityResult<()> {
    let mut seen = String::new();
    for _ in 0..30 {
        let found = on_ui(workspace, |ui| {
            let own = crate::window_placement::window_handle(ui.window()).map(|hwnd| hwnd as usize);
            let front = crate::window_placement::foreground_window();
            if own == Some(front) {
                return None;
            }
            // The two windows share their input for a moment, which allows the change. No key is sent.
            use windows_sys::Win32::{
                System::Threading::{AttachThreadInput, GetCurrentThreadId},
                UI::WindowsAndMessaging::GetWindowThreadProcessId,
            };
            unsafe {
                let (here, there) = (GetCurrentThreadId(), GetWindowThreadProcessId(front as _, std::ptr::null_mut()));
                let joined = there != 0 && AttachThreadInput(here, there, 1) != 0;
                crate::window_placement::raise(ui.window());
                if joined {
                    AttachThreadInput(here, there, 0);
                }
            }
            Some(format!("own {own:?}, in front {front}, visible {}", ui.window().is_visible()))
        })
        .await?;
        let Some(found) = found else { return Ok(()) };
        seen = found;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(failure(&format!("Velocity was not in front, so a throw could not be checked: {seen}")))
}

async fn aim(workspace: &Weak<WorkspaceWindow>, off: f32) -> VelocityResult<()> {
    on_ui(workspace, move |ui| {
        let desk = ui.global::<RecycleShotDesk>();
        desk.set_aim(desk.get_target() as f32 - off);
        desk.invoke_action(1);
    })
    .await
}

async fn untouched(workspace: &Weak<WorkspaceWindow>, path: &Path, what: &str) -> VelocityResult<()> {
    let quiet = on_ui(workspace, |ui| {
        let desk = ui.global::<RecycleShotDesk>();
        !desk.get_open() && !desk.get_flying() && ui.global::<FileDesk>().get_question().is_empty() && !ui.get_transfer_busy()
    })
    .await?;
    if quiet && path.is_file() {
        return Ok(());
    }
    Err(failure(&format!("{what} did not stop the throw. {}", state(workspace).await?)))
}

async fn state(workspace: &Weak<WorkspaceWindow>) -> VelocityResult<String> {
    on_ui(workspace, |ui| {
        let desk = ui.global::<RecycleShotDesk>();
        let own = crate::window_placement::window_handle(ui.window()).map(|hwnd| hwnd as usize);
        format!(
            "open {}, flying {}, ball {:.0} {:.0}, message {:?}, question {:?}, notice {:?}, busy {}, own {own:?}, in front {}",
            desk.get_open(), desk.get_flying(), desk.get_ball_x(), desk.get_ball_y(), desk.get_message(),
            ui.global::<FileDesk>().get_question(), ui.get_action_notice(), ui.get_transfer_busy(), crate::window_placement::foreground_window()
        )
    })
    .await
}
