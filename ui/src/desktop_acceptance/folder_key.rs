use super::{command_palette::wait, failure, on_ui};
use crate::{default_explorer, SearchBar, WorkspaceWindow};
use slint::{ComponentHandle, Weak};
use std::time::Duration;
use velocity_core::VelocityResult;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetForegroundWindow, IsWindowVisible},
};

/// The windows of File Explorer that are open right now.
fn explorer_windows() -> usize {
    unsafe extern "system" fn count(hwnd: HWND, total: LPARAM) -> i32 {
        let mut class = [0u16; 64];
        let length = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) }.max(0) as usize;
        if String::from_utf16_lossy(&class[..length]) == "CabinetWClass" && unsafe { IsWindowVisible(hwnd) } != 0 {
            unsafe { *(total as *mut usize) += 1 };
        }
        1
    }
    let mut total = 0usize;
    unsafe { EnumWindows(Some(count), (&mut total as *mut usize) as LPARAM) };
    total
}

/// Presses the real Windows+E while Velocity is out of sight. Nothing in Windows is changed for it.
pub(super) async fn verify(search: &Weak<SearchBar>, workspace: &Weak<WorkspaceWindow>) -> VelocityResult<()> {
    let before = explorer_windows();
    on_ui(workspace, |ui| {
        ui.invoke_return_to_search();
        default_explorer::listen(true);
        let _ = ui.window().hide();
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    crate::folder_key::press();
    let in_front = |ui: &WorkspaceWindow| {
        !ui.get_browsing() && ui.window().is_visible() && crate::window_placement::window_handle(ui.window()) == Some(unsafe { GetForegroundWindow() })
    };
    let mut shown = wait(workspace, "Home after Windows+E", in_front).await;
    // Once more at Home, and then from a folder, each time with Velocity itself in front.
    for folder in [false, true] {
        tokio::time::sleep(Duration::from_millis(600)).await;
        if folder {
            on_ui(workspace, |ui| ui.invoke_begin_browsing()).await?;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        crate::folder_key::press();
        // File Explorer takes a moment to come up.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        if explorer_windows() == before && shown.is_ok() {
            shown = wait(workspace, "Home after another Windows+E", in_front).await;
        }
    }
    // With the switch on, the same key goes back to the folder, from Home and from out of sight.
    on_ui(workspace, |ui| ui.global::<crate::SettingsDesk>().invoke_turn("key-continues".into(), true)).await?;
    for hidden in [false, true] {
        if hidden {
            on_ui(workspace, |ui| {
                ui.invoke_return_to_search();
                let _ = ui.window().hide();
            })
            .await?;
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
        crate::folder_key::press();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        if explorer_windows() == before && shown.is_ok() {
            shown = wait(workspace, "the last folder after Windows+E", |ui| {
                ui.get_browsing() && ui.window().is_visible() && crate::window_placement::window_handle(ui.window()) == Some(unsafe { GetForegroundWindow() })
            })
            .await;
        }
    }
    on_ui(workspace, |ui| ui.global::<crate::SettingsDesk>().invoke_turn("key-continues".into(), false)).await?;
    on_ui(search, |_| default_explorer::listen(false)).await?;
    shown?;
    if explorer_windows() > before {
        return Err(failure("File Explorer opened as well"));
    }
    println!("Windows+E: the real keys brought Velocity's Home to the front three times, its last folder twice, and File Explorer stayed closed");
    Ok(())
}
