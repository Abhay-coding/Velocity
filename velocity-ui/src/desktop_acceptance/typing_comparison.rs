use std::{path::Path, sync::atomic::Ordering};

use windows_sys::Win32::{
    Foundation::FILETIME,
    System::Threading::{GetCurrentProcess, GetProcessTimes},
};

use super::*;

const DELAYS_MS: [u64; 3] = [150, 30, 0];
const QUERY: &str = "report-needle";
const OLD_QUERY: &str = "rare-tag-0000997";

#[derive(Clone, Copy)]
enum Edit {
    Typing,
    Paste,
    Backspace,
}

impl Edit {
    fn label(self) -> &'static str {
        match self {
            Self::Typing => "typing",
            Self::Paste => "paste",
            Self::Backspace => "backspace",
        }
    }
}

impl Run {
    pub(super) async fn compare_typing(
        self: Arc<Self>,
        ui: &Weak<SearchBar>,
        root: &Path,
    ) -> VelocityResult<()> {
        if let Some(directory) = std::env::var_os("VELOCITY_TYPING_RECORD_DIR") {
            return self.record_typing(ui, Path::new(&directory)).await;
        }
        for trial in 0..=self.trials {
            for (index, edit) in [Edit::Typing, Edit::Paste, Edit::Backspace]
                .into_iter()
                .enumerate()
            {
                for slot in 0..DELAYS_MS.len() {
                    let delay = DELAYS_MS[(trial + index + slot) % DELAYS_MS.len()];
                    self.debounce_ms.store(delay, Ordering::Relaxed);
                    self.measure_edit(ui, edit, delay, trial).await?;
                }
            }
        }
        self.verify_rapid_enter(ui, root).await
    }

    async fn record_typing(&self, ui: &Weak<SearchBar>, directory: &Path) -> VelocityResult<()> {
        fs::create_dir_all(directory)?;
        for delay in DELAYS_MS {
            self.debounce_ms.store(delay, Ordering::Relaxed);
            on_ui(ui, |ui| replace_query(&ui, OLD_QUERY)).await?;
            ui_wait_for_name(ui, "rare-tag-0000997.pdf").await?;
            let started = on_ui(ui, |ui| {
                replace_query(&ui, QUERY);
                Instant::now()
            })
            .await?;
            for frame in 0..=12 {
                tokio::time::sleep_until((started + Duration::from_millis(frame * 30)).into())
                    .await;
                let (elapsed, width, height, rgba) = on_ui(ui, move |ui| {
                    let elapsed = started.elapsed().as_millis();
                    let snapshot = ui.window().take_snapshot()?;
                    Ok::<_, VelocityError>((
                        elapsed,
                        snapshot.width(),
                        snapshot.height(),
                        snapshot.as_bytes().to_vec(),
                    ))
                })
                .await??;
                fs::write(
                    directory.join(format!(
                        "{delay}-{frame:02}-{elapsed}-{width}x{height}.rgba"
                    )),
                    rgba,
                )?;
            }
        }
        Ok(())
    }

    async fn measure_edit(
        self: &Arc<Self>,
        ui: &Weak<SearchBar>,
        edit: Edit,
        delay: u64,
        trial: usize,
    ) -> VelocityResult<()> {
        on_ui(ui, |ui| replace_query(&ui, "")).await?;
        sleep(Duration::from_millis(45)).await;
        let cpu_at_start = process_cpu_ticks()?;

        let final_edit = match edit {
            Edit::Typing => {
                let (prefix, last) = QUERY.split_at(QUERY.len() - 1);
                for ch in prefix.chars() {
                    on_ui(ui, move |ui| key(&ui, ch)).await?;
                    let interval = if ch == 't' { 35 } else { 18 };
                    sleep(Duration::from_millis(interval)).await;
                }
                slint::SharedString::from(last)
            }
            // A single insertion models pasted text without touching the user's clipboard.
            Edit::Paste => QUERY.into(),
            Edit::Backspace => {
                on_ui(ui, |ui| key(&ui, "report-needlex")).await?;
                sleep(Duration::from_millis(35)).await;
                Key::Backspace.into()
            }
        };

        // Arm the observer in the same UI turn as the final edit.
        let run = self.clone();
        on_ui(ui, move |ui| {
            *run.observation.lock().unwrap() = Observation {
                started: Some(Instant::now()),
                blank_started_at: run
                    .last_frame_blank
                    .load(Ordering::Relaxed)
                    .then_some(Duration::ZERO),
                ..Observation::default()
            };
            key(&ui, final_edit);
        })
        .await?;
        wait_for("the final query to paint", || {
            self.observation.lock().unwrap().first_frame.is_some()
        })
        .await?;
        let cpu_us = (process_cpu_ticks()? - cpu_at_start) / 10;
        let observed = std::mem::take(&mut *self.observation.lock().unwrap());
        let (paint, _, metadata_deferred) = observed.first_frame.unwrap();
        if observed.stale_frames != 0 || !metadata_deferred {
            return Err(failure(
                "Typing painted stale results or loaded metadata eagerly",
            ));
        }
        let blank = observed
            .blank_started_at
            .map_or(0, |start| paint.saturating_sub(start).as_micros());
        if trial != 0 {
            println!("typing edit={} delay_ms={delay} trial={trial} paint_us={} blank_us={blank} cpu_us={cpu_us}", edit.label(), paint.as_micros());
        }
        Ok(())
    }

    async fn verify_rapid_enter(&self, ui: &Weak<SearchBar>, root: &Path) -> VelocityResult<()> {
        let expected = root.join("group-0000").join(EXPECTED);
        for delay in DELAYS_MS {
            self.debounce_ms.store(delay, Ordering::Relaxed);
            on_ui(ui, |ui| replace_query(&ui, OLD_QUERY)).await?;
            ui_wait_for_name(ui, "rare-tag-0000997.pdf").await?;
            controls::take_opened();
            on_ui(ui, |ui| {
                replace_query(&ui, QUERY);
                key(&ui, Key::Return);
            })
            .await?;
            ui_wait_for_name(ui, EXPECTED).await?;
            if controls::take_opened() != [expected.clone()] {
                return Err(failure(
                    "Rapid Enter did not open exactly the current query result",
                ));
            }
            on_ui(ui, |ui| {
                replace_query(&ui, OLD_QUERY);
                key(&ui, Key::Return);
                replace_query(&ui, QUERY);
            })
            .await?;
            ui_wait_for_name(ui, EXPECTED).await?;
            if !controls::take_opened().is_empty() {
                return Err(failure("A later edit failed to cancel a queued open"));
            }
            println!("rapid_enter delay_ms={delay} correct_open=1 wrong_opens=0 superseded_open=0");
        }
        Ok(())
    }
}

fn replace_query(ui: &SearchBar, text: &str) {
    ui.invoke_focus_search();
    key(ui, Key::Control);
    key(ui, "a");
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    if text.is_empty() {
        key(ui, Key::Backspace);
    } else {
        key(ui, text);
    }
}

async fn ui_wait_for_name(ui: &Weak<SearchBar>, name: &'static str) -> VelocityResult<()> {
    timeout(Duration::from_secs(5), async {
        while !on_ui(ui, move |ui| ui.get_detail().name == name).await? {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, VelocityError>(())
    })
    .await
    .map_err(|_| failure(&format!("Timed out waiting for {name}")))?
}

fn process_cpu_ticks() -> VelocityResult<u64> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    Ok(ticks(kernel) + ticks(user))
}
