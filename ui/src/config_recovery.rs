use std::{ffi::OsStr, path::PathBuf, process::Command, time::Duration};

use slint::ComponentHandle;
use velocity_core::{config::Config, VelocityError, VelocityResult};

use crate::{desktop_appearance, folder_setup, ConfigRecovery, Theme};

const TEMPORARY_FOLDER: &str = "--temporary-folder";

pub fn temporary_folder() -> Option<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    (args.next().as_deref() == Some(OsStr::new(TEMPORARY_FOLDER)))
        .then(|| args.next().map(PathBuf::from))
        .flatten()
        .filter(|folder| folder.is_absolute())
}

pub(crate) fn open_temporary_search(ui: &crate::WorkspaceWindow) {
    folder_setup::pick(ui, "Choose a folder for temporary search", true, |ui, selection| {
        let result = selection.and_then(|selected| {
            if let Some(folder) = selected {
                std::env::current_exe().and_then(|exe| Command::new(exe).arg(TEMPORARY_FOLDER).arg(folder).spawn())
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        });
        if let Err(error) = result {
            ui.set_action_notice(format!("Could not open a temporary search · {error}").into());
        }
    });
}

pub fn show(error: VelocityError) -> VelocityResult<()> {
    let exe = std::env::current_exe()?;
    let settings = folder_setup::settings_path("config.toml")?;
    let ui = ConfigRecovery::new()?;
    let weak = ui.as_weak();
    let _appearance = desktop_appearance::watch(move |appearance| {
        if let Some(ui) = weak.upgrade() { appearance.apply(&ui.global::<Theme>()); }
    });
    ui.set_config_path(settings.to_string_lossy().into_owned().into());
    ui.set_diagnostic(error.to_string().into());

    let weak = ui.as_weak();
    ui.on_edit_config(move || {
        let Some(ui) = weak.upgrade() else { return };
        let result = std::env::var_os("SystemRoot")
            .ok_or_else(|| std::io::Error::other("Windows system directory is unavailable"))
            .and_then(|root| {
                Command::new(PathBuf::from(root).join("System32/notepad.exe"))
                    .arg(&settings)
                    .spawn()
            });
        if let Err(err) = result {
            ui.set_action_error(format!("Could not open config.toml for editing: {err}").into());
        }
    });

    let weak = ui.as_weak();
    let application = exe.clone();
    ui.on_retry_config(move || {
        let Some(ui) = weak.upgrade() else { return };
        match Config::load() {
            Ok(_) => relaunch(&ui, &mut Command::new(&application)),
            Err(err) => {
                ui.set_action_error("".into());
                ui.set_diagnostic(err.to_string().into());
            }
        }
    });

    let weak = ui.as_weak();
    ui.on_temporary_search(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_choosing_folder() {
            return;
        }
        ui.set_choosing_folder(true);
        let (weak, application) = (weak.clone(), exe.clone());
        slint::Timer::single_shot(Duration::ZERO, move || {
            let Some(ui) = weak.upgrade() else { return };
            folder_setup::pick(&ui, "Choose a folder to search", true, move |ui, selected| {
                ui.set_choosing_folder(false);
                match selected {
                    Ok(Some(folder)) => relaunch(
                        &ui,
                        Command::new(&application).arg(TEMPORARY_FOLDER).arg(folder),
                    ),
                    Ok(None) => {}
                    Err(err) => {
                        ui.set_action_error(format!("Could not open the folder picker: {err}").into())
                    }
                }
            });
        });
    });
    ui.run()?;
    Ok(())
}

fn relaunch(ui: &ConfigRecovery, command: &mut Command) {
    match command.spawn() {
        Ok(_) => {
            let _ = ui.hide();
        }
        Err(err) => ui.set_action_error(format!("Could not start Velocity: {err}").into()),
    }
}
