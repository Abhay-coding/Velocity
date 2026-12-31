use slint::{
    platform::{Key, WindowEvent},
    ComponentHandle, LogicalSize, Model, Weak,
};
use std::{
    fs,
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime},
};
use velocity_core::VelocityResult;
use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_OFFLINE};

use crate::{
    workspace::THUMBNAIL_REQUESTS, CommandState, PreviewKind, SearchBar, Theme, WorkspaceWindow,
};

use super::{command_palette::wait, date_at, failure, on_ui};

static FRAMES: Mutex<Option<Vec<Instant>>> = Mutex::new(None);
static HOLD_LISTING: AtomicBool = AtomicBool::new(false);
static LISTING_STARTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn record_workspace_frame() {
    if let Some(frames) = FRAMES.lock().unwrap().as_mut() {
        frames.push(Instant::now());
    }
}

pub(crate) fn hold_slow_listing(path: &Path, cancelled: &AtomicBool) {
    if path.file_name() != Some(std::ffi::OsStr::new("workspace-slow-location"))
        || !HOLD_LISTING.load(Ordering::Acquire)
    {
        return;
    }
    LISTING_STARTED.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(6);
    while HOLD_LISTING.load(Ordering::Acquire)
        && !cancelled.load(Ordering::Acquire)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(super) async fn verify(
    search: &Weak<SearchBar>,
    ui: &Weak<WorkspaceWindow>,
    stage: &Path,
) -> VelocityResult<()> {
    let project = stage.join("healthy").join("phase-seven-views");
    let assets = project.join("Assets");
    fs::create_dir_all(&assets)?;
    fs::create_dir_all(project.join("Sibling"))?;
    let png = assets.join("image-001.png");
    image::RgbImage::from_pixel(32, 20, image::Rgb([79, 124, 180]))
        .save(&png)
        .map_err(|error| failure(&error.to_string()))?;
    for index in 2..=80 {
        if index == 2 {
            image::RgbImage::from_pixel(32, 20, image::Rgb([79, 124, 180]))
                .save(assets.join("image-002.webp"))
                .map_err(|error| failure(&error.to_string()))?;
            continue;
        }
        fs::copy(&png, assets.join(format!("image-{index:03}.png")))?;
    }
    let offline = assets.join("image-000.png");
    fs::copy(&png, &offline)?;
    for index in 0..=80 {
        let kind = if index == 2 { "webp" } else { "png" };
        date_at(&assets.join(format!("image-{index:03}.{kind}")), index)?;
    }
    let wide: Vec<_> = offline.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_OFFLINE) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let pdf = project.join("workspace-project report.pdf");
    fs::write(&pdf, b"%PDF-1.4\n% Fixture identified by filename\n")?;
    let note = project.join("workspace-project notes.txt");
    fs::write(&note, "Neighboring notes for the workspace benchmark")?;
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    fs::OpenOptions::new()
        .write(true)
        .open(&note)?
        .set_times(fs::FileTimes::new().set_modified(old))?;

    on_ui(search, |ui| ui.invoke_show_browsing_workspace()).await?;
    let (project_name, original) = on_ui(ui, {
        let path = project.to_string_lossy().into_owned();
        move |ui| {
            let size = ui.window().size();
            ui.window().set_size(LogicalSize::new(1040., 620.).to_physical(ui.window().scale_factor()));
            ui.invoke_enter_address(path.as_str().into());
            (path, size)
        }
    })
    .await?;
    wait(ui, "workspace places and Projects fixture", |ui| {
        ui.get_items().row_count() == 4
            && ui.get_places().iter().any(|row| row.name == "This PC")
            && ui.get_places().iter().any(|row| row.name == "Downloads")
            && ui.get_places().iter().any(|row| row.name == "Recycle Bin")
    })
    .await?;
    on_ui(ui, |ui| {
        ui.invoke_focus_list();
        if !ui.get_places_wide() {
            press(&ui, Key::F9);
        }
        ui.invoke_resize_places(132.);
    })
    .await?;
    wait(ui, "open Places rail at the test scale", |ui| {
        ui.get_places_wide()
    })
    .await?;
    let rail = on_ui(ui, |ui| ui.get_places_visible_width()).await?;
    on_ui(ui, |ui| ui.invoke_resize_places(208.)).await?;
    wait(ui, "resized places sidebar", move |ui| {
        ui.get_places_visible_width() >= rail + 15.
    })
    .await?;
    on_ui(ui, |ui| {
        ui.invoke_focus_list();
        press(&ui, Key::F9);
    })
    .await?;
    wait(ui, "collapsed places sidebar", |ui| !ui.get_places_wide()).await?;
    on_ui(ui, |ui| press(&ui, Key::F9)).await?;
    wait(ui, "places reopened by keyboard", |ui| ui.get_places_wide()).await?;
    verify_appearance(ui).await?;
    verify_sidebar_and_language(ui).await?;
    verify_saved_folder_tools(ui, &project, &assets).await?;

    on_ui(ui, |ui| {
        let pc = ui
            .get_places()
            .iter()
            .position(|row| row.name == "This PC")
            .unwrap();
        ui.invoke_open_place(pc as i32);
    })
    .await?;
    wait(ui, "This PC shows drives and devices", |ui| {
        ui.get_first().computer && !ui.get_first().loading && ui.get_items().row_count() > 0
    })
    .await?;
    on_ui(ui, {
        let path = project_name.clone();
        move |ui| ui.invoke_enter_address(path.into())
    })
    .await?;
    wait(ui, "Projects after opening This PC", |ui| {
        ui.get_items().row_count() == 4
    })
    .await?;

    on_ui(ui, |ui| {
        let index = ui
            .get_items()
            .iter()
            .position(|row| row.name == "Assets")
            .unwrap();
        ui.invoke_select_row(index as i32);
        let command = ui.global::<CommandState>();
        command.invoke_show(1);
        let index = command
            .get_rows()
            .iter()
            .position(|row| row.label == "Calculate folder size")
            .unwrap();
        command.invoke_choose(index as i32);
    })
    .await?;
    wait(ui, "folder size reported on demand", |ui| {
        ui.get_action_notice().starts_with("Assets · ") && ui.get_action_notice().contains("KB")
    })
    .await?;
    on_ui(ui, |ui| ui.invoke_open_row(ui.get_selected_row())).await?;
    wait(ui, "the image folder", |ui| {
        ui.get_items().row_count() == 81
    })
    .await?;
    THUMBNAIL_REQUESTS.lock().unwrap().clear();
    let started = Instant::now();
    on_ui(ui, |ui| ui.invoke_change_view(0, 1)).await?;
    wait(ui, "first visible grid thumbnail", |ui| {
        let view = ui.get_first();
        view.view.mode == 1
            && view
                .thumbnails
                .row_data(1)
                .is_some_and(|image| image.size().width > 0)
    })
    .await?;
    let first_tile_ms = started.elapsed().as_millis();
    tokio::time::sleep(Duration::from_millis(250)).await;
    let outside = assets.join("image-080.png");
    if THUMBNAIL_REQUESTS.lock().unwrap().contains(&outside) {
        return Err(failure("Grid read thumbnails before they became visible"));
    }
    if on_ui(ui, |ui| {
        ui.get_first()
            .thumbnails
            .row_data(0)
            .is_some_and(|image| image.size().width > 0)
    })
    .await?
    {
        return Err(failure("Grid read content from the file marked offline"));
    }
    on_ui(ui, |ui| {
        ui.invoke_select_row(1);
        ui.invoke_focus_list();
        press(&ui, Key::RightArrow);
    })
    .await?;
    wait(ui, "visible WebP thumbnail", |ui| {
        let view = ui.get_first();
        view.selected == 2
            && view
                .rows
                .row_data(2)
                .is_some_and(|row| row.name == "image-002.webp")
            && view
                .thumbnails
                .row_data(2)
                .is_some_and(|image| image.size().width > 0)
    })
    .await?;
    on_ui(ui, |ui| ui.invoke_restore_scroll(20_000.)).await?;
    wait(ui, "a newly visible thumbnail at the bottom", |ui| {
        ui.get_first()
            .thumbnails
            .row_data(80)
            .is_some_and(|image| image.size().width > 0)
    })
    .await?;
    println!("Workspace grid first visible thumbnail in {first_tile_ms} ms, with lazy loading and an offline image fallback");
    verify_scroll_frames(ui).await?;

    on_ui(ui, |ui| ui.invoke_change_view(0, 3)).await?;
    wait(ui, "column view loaded sibling folders", |ui| {
        ui.get_first()
            .siblings
            .iter()
            .any(|row| row.name == "Sibling")
    })
    .await?;
    on_ui(ui, |ui| {
        let index = ui
            .get_first()
            .siblings
            .iter()
            .position(|row| row.name == "Sibling")
            .unwrap();
        ui.invoke_open_sibling(0, index as i32);
    })
    .await?;
    wait(ui, "column navigation moved to the sibling folder", |ui| {
        ui.get_location().ends_with("Sibling")
    })
    .await?;
    on_ui(ui, {
        let path = project_name.clone();
        move |ui| {
            ui.invoke_enter_address(path.into());
            ui.invoke_change_view(0, 2);
        }
    })
    .await?;
    wait(ui, "compact folder listing", |ui| {
        ui.get_items().row_count() == 4 && ui.get_first().view.mode == 2
    })
    .await?;

    verify_navigation(ui, &project_name).await?;
    verify_slow_listing(ui, stage, &project_name).await?;
    measure_tab_memory(ui, stage).await?;
    on_ui(ui, move |ui| {
        ui.window().set_size(original);
        while let Some(tab) = ui.get_tabs().row_data(0) {
            let final_tab = ui.get_tabs().row_count() == 1;
            ui.invoke_close_tab(tab.id);
            if final_tab {
                break;
            }
        }
    })
    .await?;
    Ok(())
}

async fn verify_scroll_frames(ui: &Weak<WorkspaceWindow>) -> VelocityResult<()> {
    *FRAMES.lock().unwrap() = Some(vec![]);
    for step in 0..32 {
        let y = if step < 16 { step } else { 31 - step } as f32 * 56.;
        on_ui(ui, move |ui| ui.invoke_restore_scroll(y)).await?;
        tokio::time::sleep(Duration::from_millis(18)).await;
    }
    report_frames("at a fixed pace")?;
    // The pauses above are longer than a frame, so this asks for the next position as soon as one was drawn.
    *FRAMES.lock().unwrap() = Some(vec![]);
    let (weak, seen) = (ui.clone(), std::cell::Cell::new(0));
    let steps = 180;
    let started = Instant::now();
    on_ui(ui, move |_| {
        let timer = std::rc::Rc::new(slint::Timer::default());
        let own = timer.clone();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(1), move || {
            let drawn = FRAMES.lock().unwrap().as_ref().map_or(usize::MAX, Vec::len);
            if drawn >= steps {
                return own.stop();
            }
            if drawn >= seen.get() {
                seen.set(drawn + 1);
                if let Some(ui) = weak.upgrade() {
                    let step = drawn % 60;
                    ui.invoke_restore_scroll(if step < 30 { step } else { 59 - step } as f32 * 40.);
                    ui.window().request_redraw();
                }
            }
        });
    })
    .await?;
    while FRAMES.lock().unwrap().as_ref().is_some_and(|frames| frames.len() < steps) && started.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    report_frames("as fast as it draws")?;
    for (mode, view) in [(1, "tiles"), (0, "details")] {
        on_ui(ui, move |ui| {
            ui.invoke_change_view(0, mode);
            ui.invoke_restore_scroll(0.);
        })
        .await?;
        tokio::time::sleep(Duration::from_millis(400)).await;
        *FRAMES.lock().unwrap() = Some(vec![]);
        // Down and up again with a quickly turned wheel.
        for notch in 0..40 {
            on_ui(ui, move |ui| {
                let size = ui.window().size().to_logical(ui.window().scale_factor());
                let position = slint::LogicalPosition::new(size.width * 0.6, size.height * 0.6);
                let delta_y = if notch < 20 { -60. } else { 60. };
                ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y });
            })
            .await?;
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        report_frames(&format!("{view} with the wheel"))?;
    }
    on_ui(ui, |ui| ui.invoke_change_view(0, 1)).await
}

fn report_frames(pace: &str) -> VelocityResult<()> {
    let frames = FRAMES.lock().unwrap().take().unwrap_or_default();
    let mut gaps = frames
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]).as_secs_f64() * 1_000.)
        .collect::<Vec<_>>();
    gaps.sort_by(f64::total_cmp);
    if gaps.len() < 8 {
        return Err(failure("Too few rendered grid frames to measure scrolling"));
    }
    let percentile = |pct: usize| gaps[(gaps.len() * pct).div_ceil(100) - 1];
    println!(
        "Workspace scrolling {pace} captured {} frame intervals, median {:.1} ms, p95 {:.1} ms, p99 {:.1} ms",
        gaps.len(),
        percentile(50),
        percentile(95),
        percentile(99)
    );
    Ok(())
}

async fn verify_slow_listing(
    ui: &Weak<WorkspaceWindow>,
    stage: &Path,
    project: &str,
) -> VelocityResult<()> {
    let slow = stage.join("workspace-slow-location");
    fs::create_dir_all(&slow)?;
    fs::write(slow.join("slow-file.txt"), "slow read fixture")?;
    let slow_path = slow.to_string_lossy().into_owned();
    LISTING_STARTED.store(false, Ordering::Release);
    HOLD_LISTING.store(true, Ordering::Release);
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            HOLD_LISTING.store(false, Ordering::Release);
        }
    }
    let release = Restore;
    on_ui(ui, move |ui| {
        ui.invoke_duplicate_tab();
        ui.invoke_enter_address(slow_path.into());
    })
    .await?;
    wait(ui, "slow folder read held in a worker", |ui| {
        ui.get_first().loading && LISTING_STARTED.load(Ordering::Acquire)
    })
    .await?;
    let started = Instant::now();
    let project = project.to_owned();
    on_ui(ui, move |ui| {
        ui.invoke_duplicate_tab();
        ui.invoke_enter_address(project.into());
    })
    .await?;
    wait(
        ui,
        "local folder usable while another listing is blocked",
        |ui| {
            ui.get_items().row_count() == 4
                && !ui.get_first().loading
                && HOLD_LISTING.load(Ordering::Acquire)
        },
    )
    .await?;
    println!(
        "Local listing settled in {} ms while another folder read was held",
        started.elapsed().as_millis()
    );
    drop(release);
    Ok(())
}

pub(super) fn private_bytes() -> Option<usize> {
    use windows::Win32::System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    };
    let mut stats = PROCESS_MEMORY_COUNTERS_EX::default();
    stats.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut stats as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            stats.cb,
        )
    };
    ok.as_bool().then_some(stats.PrivateUsage)
}

async fn measure_tab_memory(ui: &Weak<WorkspaceWindow>, stage: &Path) -> VelocityResult<()> {
    let folder = stage.join("workspace-memory-fixture");
    fs::create_dir_all(&folder)?;
    for index in 0..800 {
        fs::write(folder.join(format!("workspace-{index:04}.txt")), b"")?;
    }
    let folder = folder.to_string_lossy().into_owned();
    on_ui(ui, move |ui| {
        ui.invoke_enter_address(folder.into());
    })
    .await?;
    wait(ui, "warm folder for memory sample", |ui| {
        ui.get_items().row_count() == 800 && !ui.get_first().loading
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let before = private_bytes();
    for _ in 0..8 {
        on_ui(ui, |ui| ui.invoke_duplicate_tab()).await?;
        wait(ui, "cached Projects tab for memory sample", |ui| {
            ui.get_items().row_count() == 800 && !ui.get_first().loading
        })
        .await?;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    if let Some((before, after)) = before.zip(private_bytes()) {
        println!("Workspace private memory delta over 8 cached 800-item tabs: {:.1} KiB/tab (one process sample)", (after as f64 - before as f64) / (8. * 1024.));
    }
    Ok(())
}

async fn verify_sidebar_and_language(ui: &Weak<WorkspaceWindow>) -> VelocityResult<()> {
    let good = on_ui(ui, |ui| {
        let settings = ui.global::<crate::SettingsDesk>();
        let changed = [(1, "es"), (2, "fr"), (0, "en")].into_iter().all(|(choice, language)| {
            settings.invoke_choose_language(choice);
            settings.get_language() == choice && slint::select_bundled_translation(language).is_ok()
        });
        let original = settings.get_sidebar_sections().iter().collect::<Vec<_>>();
        settings.invoke_move_sidebar_section(1, -1);
        let mut expected = original.clone();
        expected.swap(0, 1);
        let moved = settings.get_sidebar_sections().iter().eq(expected);
        settings.invoke_move_sidebar_section(0, 1);
        changed && moved && settings.get_sidebar_sections().iter().eq(original)
    }).await?;
    if !good {
        return Err(failure("The language selector or sidebar section order did not apply"));
    }
    println!("The Spanish and French selectors and sidebar section order passed");
    Ok(())
}

async fn verify_saved_folder_tools(
    ui: &Weak<WorkspaceWindow>,
    project: &Path,
    assets: &Path,
) -> VelocityResult<()> {
    let ready = on_ui(ui, |ui| {
        let sheet = ui.global::<crate::FolderTools>();
        sheet.invoke_show();
        if !sheet.get_open() { return false; }
        sheet.set_name("Test image filter".into());
        sheet.set_query("image-002".into());
        sheet.set_category(2);
        sheet.set_recursive(true);
        sheet.invoke_act(2);
        true
    }).await?;
    if !ready { return Err(failure("The folder filter sheet did not open")); }
    wait(ui, "saved filter write", |ui| !ui.global::<crate::FolderTools>().get_busy()).await?;
    on_ui(ui, |ui| {
        let sheet = ui.global::<crate::FolderTools>();
        sheet.set_query("image-001".into());
        sheet.invoke_act(2);
    }).await?;
    wait(ui, "duplicate filter asks before replacing", |ui| {
        let sheet = ui.global::<crate::FolderTools>();
        !sheet.get_busy() && sheet.get_failed() && sheet.get_update_name() == "Test image filter"
    }).await?;
    on_ui(ui, |ui| ui.global::<crate::FolderTools>().invoke_act(8)).await?;
    wait(ui, "confirmed filter replacement", |ui| {
        let sheet = ui.global::<crate::FolderTools>();
        !sheet.get_busy() && !sheet.get_failed()
    }).await?;
    let ready = on_ui(ui, |ui| {
        let sheet = ui.global::<crate::FolderTools>();
        sheet.set_selected(sheet.get_names().iter().position(|name| name == "Test image filter").map_or(-1, |i| i as i32));
        sheet.invoke_act(3);
        !sheet.get_open()
    }).await?;
    if !ready {
        return Err(failure("The saved folder filter could not be applied"));
    }
    wait(ui, "saved recursive filter finds the nested image", |ui| {
        let pane = ui.get_first();
        !pane.loading && pane.rows.iter().map(|row| row.name.to_string()).eq(["image-001.png".to_owned()])
    }).await?;
    let parent = project.to_string_lossy().into_owned();
    let child = assets.to_string_lossy().into_owned();
    on_ui(ui, |ui| {
        ui.invoke_clear_filter();
        ui.invoke_change_view(0, 5);
        let sheet = ui.global::<crate::FolderTools>();
        sheet.invoke_show();
        sheet.invoke_act(6);
    }).await?;
    wait(ui, "inherited view write", |ui| !ui.global::<crate::FolderTools>().get_busy()).await?;
    on_ui(ui, move |ui| {
        let sheet = ui.global::<crate::FolderTools>();
        sheet.invoke_act(0);
        ui.invoke_change_view(0, 0);
        ui.invoke_enter_address(child.into());
    }).await?;
    wait(ui, "Photos view inherited from the project folder", |ui| {
        let pane = ui.get_first();
        !pane.loading && pane.view.mode == 5 && pane.photo_months.row_count() > 0
    }).await?;
    on_ui(ui, move |ui| {
        ui.invoke_enter_address(parent.into());
        let sheet = ui.global::<crate::FolderTools>();
        sheet.invoke_show();
        sheet.invoke_act(7);
    }).await?;
    wait(ui, "saved view removal", |ui| !ui.global::<crate::FolderTools>().get_busy()).await?;
    on_ui(ui, |ui| {
        let sheet = ui.global::<crate::FolderTools>();
        sheet.set_selected(sheet.get_names().iter().position(|name| name == "Test image filter").map_or(-1, |i| i as i32));
        sheet.invoke_act(4);
    }).await?;
    wait(ui, "saved filter removal", |ui| !ui.global::<crate::FolderTools>().get_busy()).await?;
    on_ui(ui, |ui| {
        let sheet = ui.global::<crate::FolderTools>();
        sheet.invoke_act(0);
        ui.invoke_change_view(0, 0);
    }).await?;
    wait(ui, "project layout restored after saved view check", |ui| {
        let pane = ui.get_first();
        !pane.loading && pane.rows.row_count() == 4 && pane.view.mode == 0
    }).await?;
    println!("Saved recursive filters and inherited folder views passed");
    Ok(())
}

async fn verify_appearance(ui: &Weak<WorkspaceWindow>) -> VelocityResult<()> {
    let good = on_ui(ui, |ui| {
        let theme = ui.global::<Theme>();
        let original_dark = ui.get_dark();
        let contrast = theme.get_high_contrast();
        let motion = theme.get_windows_reduce_motion();
        let use_accent = theme.get_windows_accent();
        theme.set_high_contrast(false);
        theme.set_dark(true);
        let dark = theme.get_canvas();
        theme.set_dark(false);
        let light = theme.get_canvas();
        theme.set_windows_accent(true);
        let accent = theme.get_accent() == theme.get_windows_accent_on_light();
        theme.set_high_contrast(true);
        theme.set_windows_reduce_motion(true);
        let system = theme.get_canvas() == theme.get_system_canvas()
            && theme.get_accent() == theme.get_system_highlight()
            && theme.get_windows_reduce_motion();
        theme.set_windows_accent(use_accent);
        theme.set_high_contrast(contrast);
        theme.set_windows_reduce_motion(motion);
        theme.set_dark(original_dark);
        dark != light && accent && system
    })
    .await?;
    if !good {
        return Err(failure(
            "Workspace light, dark, Windows accent or high contrast tokens did not apply",
        ));
    }
    Ok(())
}

async fn verify_navigation(ui: &Weak<WorkspaceWindow>, project: &str) -> VelocityResult<()> {
    let started = Instant::now();
    on_ui(ui, |ui| {
        ui.invoke_new_search();
        ui.invoke_apply_filter("workspace-project report.pdf".into(), false);
    })
    .await?;
    wait(ui, "the indexed Projects PDF", |ui| {
        ui.get_items().row_count() == 1
            && ui
                .get_items()
                .row_data(0)
                .is_some_and(|row| row.name == "workspace-project report.pdf")
    })
    .await?;
    on_ui(ui, |ui| {
        ui.invoke_select_row(0);
        ui.invoke_toggle_split();
        ui.invoke_show_other();
    })
    .await?;
    let root = project.to_owned();
    wait(ui, "revealed PDF in the containing folder", move |ui| {
        let pane = ui.get_second();
        pane.location == root.as_str()
            && !pane.loading
            && pane
                .rows
                .row_data(pane.selected as usize)
                .is_some_and(|row| row.name == "workspace-project report.pdf")
    })
    .await?;
    on_ui(ui, |ui| {
        ui.invoke_activate_pane(1);
        ui.invoke_change_view(0, 0);
        ui.invoke_change_view(1, 1);
        ui.invoke_change_view(5, 1);
        ui.invoke_change_view(2, 1);
    })
    .await?;
    wait(
        ui,
        "details grouped by type with the Type column shown",
        |ui| {
            ui.get_second().view.grouped
                && ui.get_second().view.kind
                && ui
                    .get_second()
                    .rows
                    .iter()
                    .any(|row| row.group == "PDF file")
        },
    )
    .await?;
    on_ui(ui, |ui| {
        ui.invoke_change_view(2, 0);
    })
    .await?;
    // Files and folders share one order by date, so the old notes sit at one end.
    wait(ui, "files sorted by modification date", |ui| {
        let pane = ui.get_second();
        pane.view.sort == 1
            && !pane.view.grouped
            && !pane.loading
            && ui
                .get_items()
                .row_data(if pane.descending { 3 } else { 0 })
                .is_some_and(|row| row.name == "workspace-project notes.txt")
    })
    .await?;
    on_ui(ui, |ui| {
        ui.invoke_select_row(if ui.get_second().descending { 3 } else { 0 });
        ui.invoke_focus_list();
        if !ui.get_preview_shown() {
            ui.invoke_toggle_preview();
        }
    })
    .await?;
    wait(ui, "the neighboring file preview", |ui| {
        ui.get_preview_ready()
            && ui.get_preview_data().kind == PreviewKind::Text
            && ui.get_preview_data().text.contains("Neighboring notes")
    })
    .await?;
    on_ui(ui, |ui| {
        ui.invoke_toggle_preview();
        ui.invoke_activate_pane(0);
        ui.invoke_focus_list();
    })
    .await?;
    wait(ui, "returned to the original indexed PDF", |ui| {
        ui.get_active_pane() == 0
            && ui.get_first().selected == 0
            && ui
                .get_first()
                .rows
                .row_data(0)
                .is_some_and(|row| row.name == "workspace-project report.pdf")
    })
    .await?;
    println!("Workspace Projects navigation fixture completed in {} ms with the intended PDF, parent and neighboring preview", started.elapsed().as_millis());
    Ok(())
}

fn press(ui: &WorkspaceWindow, key: Key) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}
