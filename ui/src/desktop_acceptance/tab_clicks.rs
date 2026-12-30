use super::{command_palette::wait, failure, on_ui};
use crate::WorkspaceWindow;
use slint::{ComponentHandle, Model, Weak};
use std::{mem::size_of, path::Path, time::Duration};
use velocity_core::VelocityResult;
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ClientToScreen,
    UI::{
        Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT},
        WindowsAndMessaging::{GetAncestor, GetCursorPos, SetCursorPos, WindowFromPoint, GA_ROOT},
    },
};

/// Clicks with the real mouse, but only where this window lies on top.
fn click(window: HWND, x: i32, y: i32) -> VelocityResult<()> {
    let press = |flags| INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: flags, ..Default::default() } } };
    unsafe {
        let mut at = POINT { x, y };
        ClientToScreen(window, &mut at);
        if GetAncestor(WindowFromPoint(at), GA_ROOT) != window {
            return Err(failure("Another window covers the tabs"));
        }
        SetCursorPos(at.x, at.y);
        let clicks = [press(MOUSEEVENTF_LEFTDOWN), press(MOUSEEVENTF_LEFTUP)];
        if SendInput(2, clicks.as_ptr(), size_of::<INPUT>() as i32) != 2 {
            return Err(failure("Windows refused the mouse click"));
        }
    }
    Ok(())
}

/// Goes to the search page and back, then changes the tab with the real mouse.
pub(super) async fn verify(workspace: &Weak<WorkspaceWindow>, stage: &Path) -> VelocityResult<()> {
    let folder = stage.to_string_lossy().into_owned();
    on_ui(workspace, move |ui| {
        ui.invoke_show_browsing_workspace();
        ui.invoke_new_tab();
        ui.invoke_enter_address(folder.into());
        ui.invoke_new_tab();
    })
    .await?;
    wait(workspace, "two tabs", |ui| ui.get_browsing() && ui.get_tabs().row_count() > 1 && !ui.get_first().loading).await?;
    let last = on_ui(workspace, |ui| ui.get_active_tab()).await?;
    on_ui(workspace, |ui| ui.invoke_return_to_search()).await?;
    wait(workspace, "the search page", |ui| !ui.get_browsing()).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    on_ui(workspace, |ui| ui.invoke_begin_browsing()).await?;
    wait(workspace, "the tabs again", |ui| ui.get_browsing()).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut before = POINT::default();
    unsafe { GetCursorPos(&mut before) };
    let clicked = on_ui(workspace, |ui| {
        let window = crate::window_placement::window_handle(ui.window()).ok_or_else(|| failure("The window has no handle"))?;
        let scale = ui.window().scale_factor();
        click(window, ((ui.get_sidebar_space() + 60.) * scale) as i32, (22. * scale) as i32)
    })
    .await?;
    let changed = match clicked {
        Ok(()) => wait(workspace, "another tab after a real click", move |ui| ui.get_active_tab() != last).await,
        Err(error) => Err(error),
    };
    unsafe { SetCursorPos(before.x, before.y) };
    changed?;
    println!("Tabs: a real mouse click changed the tab after a visit to the search page");
    Ok(())
}
