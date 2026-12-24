//! Lets a script see and use the small window for File Explorer, also in a process of its own.
use std::{cell::RefCell, fs, path::PathBuf, time::Duration};

use slint::{ComponentHandle, Model as _, Timer, TimerMode};

use crate::{FileDesk, JobsWindow, PackDialog};

thread_local! {
    static CLOCK: Timer = Timer::default();
    static LAST: RefCell<String> = RefCell::default();
}

/// Writes what the window shows to `state.txt`, a picture for each `shot`, and follows the lines of `do.txt`.
pub(crate) fn watch_jobs(ui: &JobsWindow) {
    let Some(folder) = std::env::var_os("VELOCITY_JOBS_WATCH").map(PathBuf::from) else { return };
    let weak = ui.as_weak();
    CLOCK.with(|clock| {
        clock.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let Some(ui) = weak.upgrade() else { return };
            let (files, dialog) = (ui.global::<FileDesk>(), ui.global::<PackDialog>());
            let state = format!(
                "{} open={} dialog={} leaving={} question={}\n{}",
                std::process::id(),
                ui.window().is_visible(),
                if dialog.get_open() { dialog.get_title() } else { "".into() },
                ui.get_leaving(),
                files.get_question(),
                files.get_transfers().iter().map(|job| format!("{} {} {} | {} | {}\n", job.id, job.state, job.title, job.detail, job.problems)).collect::<String>()
            );
            LAST.with_borrow_mut(|last| {
                if *last != state {
                    let _ = fs::write(folder.join("state.txt"), &state);
                    if let Ok(mut log) = fs::OpenOptions::new().append(true).create(true).open(folder.join("log.txt")) {
                        let _ = std::io::Write::write_all(&mut log, state.as_bytes());
                    }
                    *last = state;
                }
            });
            let wanted = folder.join("do.txt");
            let Ok(text) = fs::read_to_string(&wanted) else { return };
            let _ = fs::remove_file(wanted);
            let id = files.get_transfers().iter().next().map_or(0, |job| job.id);
            for line in text.lines() {
                let (order, value) = line.split_once(' ').unwrap_or((line, ""));
                match order {
                    "unlock" => files.invoke_transfer_unlock(id, value.into()),
                    "action" => files.invoke_transfer_action(id, value.parse().unwrap_or(-1)),
                    "name" => dialog.set_name(value.into()),
                    "create" => {
                        if dialog.invoke_create() {
                            dialog.set_open(false);
                        }
                    }
                    "answer" => files.invoke_answer(value == "yes"),
                    "close" => ui.invoke_leave(),
                    "dark" => ui.set_dark(value == "yes"),
                    "shot" => {
                        if let Ok(picture) = ui.window().take_snapshot() {
                            let _ = image::save_buffer(folder.join(value), picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8);
                        }
                    }
                    _ => {}
                }
            }
        });
    });
}
