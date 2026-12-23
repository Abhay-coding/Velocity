//! Uses search in the real app the way a person would, checks it and saves pictures.
use std::path::{Path, PathBuf};
use std::time::Duration;

use slint::{ComponentHandle, LogicalSize, Model, Weak};
use tokio::time::sleep;
use velocity_core::VelocityResult;

use super::{enter_query, failure, on_ui, ui_wait};
use crate::SearchBar;

async fn capture(ui: &Weak<SearchBar>, folder: &Path, name: &str) -> VelocityResult<()> {
    sleep(Duration::from_millis(400)).await;
    let path = folder.join(format!("{name}.png"));
    on_ui(ui, move |ui| {
        let Ok(picture) = ui.window().take_snapshot() else { return false };
        image::save_buffer(path, picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).is_ok()
    }).await?.then_some(()).ok_or_else(|| failure(&format!("Could not capture {name}")))
}

fn names(ui: &SearchBar) -> Vec<String> {
    ui.get_search_results().iter().map(|row| row.name.to_string()).collect()
}

fn labels(model: slint::ModelRc<crate::QueryAction>) -> Vec<String> {
    model.iter().map(|item| item.label.to_string()).collect()
}

async fn look(ui: &Weak<SearchBar>, text: &'static str) -> VelocityResult<()> {
    on_ui(ui, move |ui| enter_query(&ui, text)).await?;
    ui_wait(ui, text, |ui| !ui.get_searching() && !ui.get_result_summary().is_empty()).await?;
    let shown = on_ui(ui, |ui| (labels(ui.get_visual_filter_actions()).into_iter().chain(labels(ui.get_query_filters())).collect::<Vec<_>>(), labels(ui.get_search_suggestions()), names(&ui))).await?;
    println!("{text}\n  filters {:?}\n  suggestions {:?}\n  results {:?}", shown.0, shown.1, shown.2);
    Ok(())
}

pub(super) async fn verify(ui: &Weak<SearchBar>) -> VelocityResult<()> {
    let output = PathBuf::from(std::env::var_os("VELOCITY_SEARCH_TOUR").ok_or_else(|| failure("No picture folder"))?);
    std::fs::create_dir_all(&output)?;
    on_ui(ui, |ui| {
        ui.window().set_size(LogicalSize::new(1280., 780.));
        ui.set_dark(true);
    }).await?;
    ui_wait(ui, "the index", |ui| ui.get_search_locations().row_count() == 1 && !ui.get_index_scanning()).await?;
    capture(ui, &output, "home").await?;

    look(ui, "PDFs in Downloads from last week").await?;
    sleep(Duration::from_millis(3000)).await;
    capture(ui, &output, "request").await?;
    let shorter = on_ui(ui, |ui| ui.get_query_filters().iter().last().map(|chip| chip.expression)).await?;
    let shorter = shorter.ok_or_else(|| failure("The request has no filters"))?;
    on_ui(ui, move |ui| ui.invoke_restore_search(shorter, 0)).await?;
    ui_wait(ui, "every PDF in Downloads", |ui| ui.get_result_summary() == "5 results"
        && ui.get_visual_filter_actions().row_count() == 2 && ui.get_query_text().is_empty()).await?;
    capture(ui, &output, "filter-removed").await?;

    look(ui, "videos larger than 200 MB").await?;
    ui_wait(ui, "two large videos", |ui| ui.get_result_summary() == "2 results").await?;
    look(ui, "inv").await?;
    capture(ui, &output, "suggestions").await?;
    look(ui, "holiday photos").await?;
    look(ui, "presntatoin").await?;
    ui_wait(ui, "a typo finding both presentations", |ui| names(&ui).iter().filter(|name| name.starts_with("Presentation")).count() == 2).await?;
    capture(ui, &output, "typo").await?;

    for (rank, first) in [(0, "Sailing day.jpg"), (3, "Harbour timelapse.mp4"), (2, "Camera firmware.zip")] {
        on_ui(ui, move |ui| ui.invoke_rank_requested(rank)).await?;
        look(ui, "size:>2mb").await?;
        let found = on_ui(ui, |ui| names(&ui).first().cloned().unwrap_or_default()).await?;
        if rank != 0 && found != first { return Err(failure(&format!("Order {rank} starts with {found}"))); }
    }
    on_ui(ui, |ui| ui.invoke_rank_requested(0)).await?;
    look(ui, "invoice").await?;
    for (menu, name) in [(1, "order-menu"), (2, "location-menu")] {
        on_ui(ui, move |ui| ui.invoke_open_search_menu(menu)).await?;
        capture(ui, &output, name).await?;
        on_ui(ui, |ui| ui.invoke_close_search_menu()).await?;
    }

    // A location from the menu narrows every search until it is cleared.
    on_ui(ui, |ui| ui.invoke_location_requested(0)).await?;
    ui_wait(ui, "one location", |ui| ui.get_location_label() == "Files" && ui.get_result_summary() == "4 results").await?;
    on_ui(ui, |ui| ui.invoke_location_requested(-1)).await?;
    ui_wait(ui, "every location", |ui| ui.get_location_label() == "Everywhere").await?;

    // Searches are remembered only when asked for, and only after something was opened.
    on_ui(ui, |ui| ui.invoke_search_history_action(0)).await?;
    for text in ["invoice", "PDFs from last week"] {
        look(ui, text).await?;
        super::take_opened();
        on_ui(ui, |ui| ui.invoke_result_opened(0)).await?;
        super::ui_wait(ui, "the search being remembered", move |ui| ui.get_recent_searches().iter().next().is_some_and(|item| item.expression == text)).await?;
    }
    if super::take_opened().is_empty() { return Err(failure("Nothing was opened")); }
    on_ui(ui, |ui| ui.invoke_show_saved_searches()).await?;
    capture(ui, &output, "recent").await?;
    on_ui(ui, |ui| ui.invoke_close_saved_panel()).await?;

    // Looking inside files is off until someone chooses a folder.
    look(ui, "content:\"payment terms\"").await.ok();
    ui_wait(ui, "help for content search", |ui| ui.get_status_text().contains("Turn on content search")).await?;
    on_ui(ui, |ui| ui.invoke_show_filter("content".into(), "Text inside files".into())).await?;
    capture(ui, &output, "content-off").await?;
    on_ui(ui, |ui| ui.invoke_content_action(9, 0)).await?;
    ui_wait(ui, "the content index", |ui| ui.get_content_enabled() && ui.get_content_status().contains("files ready") && !ui.get_content_status().contains("Reading") && !ui.get_content_status().contains("Starting")).await?;
    look(ui, "files containing payment terms").await?;
    ui_wait(ui, "three files with that phrase and the matching line", |ui| ui.get_result_summary() == "3 results"
        && ui.get_search_results().iter().all(|row| row.match_note.starts_with("Line "))).await?;
    capture(ui, &output, "content").await?;
    look(ui, "content:\"notice period\"").await?;
    ui_wait(ui, "the page of a PDF with that phrase", |ui| ui.get_result_summary() == "1 result"
        && ui.get_search_results().iter().all(|row| row.match_note.starts_with("Page 2 "))).await?;
    capture(ui, &output, "content-pdf").await?;
    look(ui, "content:\"harbour tour\"").await?;
    ui_wait(ui, "the slide with that phrase", |ui| ui.get_result_summary() == "1 result"
        && ui.get_search_results().iter().all(|row| row.match_note.starts_with("Slide 2 "))).await?;
    capture(ui, &output, "content-slide").await?;
    look(ui, "content:\"database migration\"").await?;
    ui_wait(ui, "no literal match", |ui| ui.get_result_summary() == "0 results").await?;
    on_ui(ui, |ui| ui.invoke_content_action(2, 0)).await?;
    ui_wait(ui, "the note that says it differently", |ui| names(&ui).first().is_some_and(|name| name == "Project kickoff.md")
        && ui.get_search_results().iter().next().is_some_and(|row| row.match_note.starts_with("Similar, line "))).await?;
    on_ui(ui, |ui| ui.invoke_show_filter("content".into(), "Text inside files".into())).await?;
    capture(ui, &output, "meaning").await?;
    on_ui(ui, |ui| ui.invoke_content_action(3, 0)).await?;
    ui_wait(ui, "content search turned off", |ui| !ui.get_content_enabled() && ui.get_status_text().contains("Turn on content search")).await?;

    on_ui(ui, |ui| { ui.set_dark(false); }).await?;
    look(ui, "photos from last week").await?;
    on_ui(ui, |ui| ui.invoke_show_filter("type".into(), "Type".into())).await?;
    capture(ui, &output, "light-filters").await?;
    on_ui(ui, |ui| { ui.invoke_restore_search("invoice pdfs larger than 1 MB".into(), 0); ui.window().set_size(LogicalSize::new(560., 520.)); }).await?;
    capture(ui, &output, "narrow").await?;
    on_ui(ui, |ui| ui.window().set_size(LogicalSize::new(900., 640.))).await?;
    capture(ui, &output, "medium").await?;
    println!("Search tour finished");
    Ok(())
}
