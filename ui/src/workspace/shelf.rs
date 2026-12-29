use slint::{ComponentHandle, Model};

use super::{
    queue::{Kind, Request},
    Browser,
};
use crate::{FileDesk, WorkspaceWindow};

impl Browser {
    pub(super) fn wire_shelf(&self, ui: &WorkspaceWindow) {
        crate::shelf::attach(ui);
        let (weak, browser) = (ui.as_weak(), self.clone());
        ui.global::<FileDesk>()
            .on_shelf_action(move |action, index| {
                let Some(ui) = weak.upgrade() else { return };
                let desk = ui.global::<FileDesk>();
                match action {
                    0 => crate::shelf::refresh(),
                    1 => crate::shelf::add(browser.selected_files(), None),
                    2 => crate::shelf::remove(desk.get_shelf_revision().as_str(), index as usize),
                    3 | 4 => browser.review_shelf(&ui, action == 4),
                    5 => crate::shelf::show(ui.get_dark()),
                    8 => {
                        // A card, or all of them with the front.
                        let entries = crate::shelf::snapshot(desk.get_shelf_revision().as_str()).unwrap_or_default();
                        let rows = desk.get_shelf_rows();
                        let taken = entries.into_iter().enumerate().filter(|&(at, _)| index < 0 || at == index as usize);
                        let paths: Vec<_> = taken.filter(|&(at, _)| rows.row_data(at).is_some_and(|row| !row.unresolved)).filter_map(|(_, entry)| entry.file()).collect();
                        super::drag::begin(&ui, paths);
                    }
                    7 => crate::shelf::clear(desk.get_shelf_revision().as_str()),
                    6 => {
                        if let Some(entry) =
                            crate::shelf::snapshot(desk.get_shelf_revision().as_str())
                                .and_then(|entries| entries.into_iter().nth(index as usize))
                        {
                            browser.reveal(&ui, entry.path);
                        }
                    }
                    _ => {}
                }
            });
    }

    fn review_shelf(&self, ui: &WorkspaceWindow, moving: bool) {
        let desk = ui.global::<FileDesk>();
        let revision = desk.get_shelf_revision();
        let Some(entries) = crate::shelf::snapshot(revision.as_str()) else {
            return;
        };
        let Some(folder) = self.active_folder() else {
            return;
        };
        let target = folder.clone();
        let work = self
            .services
            .runtime
            .spawn_blocking(move || crate::shelf::review(entries, &target, moving));
        let (weak, browser) = (ui.as_weak(), self.clone());
        desk.set_shelf_message("Checking Shelf items…".into());
        let _ = slint::spawn_local(async move {
            let result = work.await;
            let Some(ui) = weak.upgrade() else { return };
            let desk = ui.global::<FileDesk>();
            let reviewed = match result {
                Ok(Ok(reviewed)) => reviewed,
                Ok(Err(error)) => return desk.set_shelf_message(error.to_string().into()),
                Err(_) => return desk.set_shelf_message("Could not check the Shelf".into()),
            };
            if desk.get_shelf_revision() != revision
                || browser.active_folder().as_ref() != Some(&folder)
            {
                return desk.set_shelf_message(
                    "The Shelf or destination changed. Review it again.".into(),
                );
            }
            if !desk.get_question().is_empty() {
                return desk.set_shelf_message(
                    "Finish the current confirmation before transferring Shelf items.".into(),
                );
            }
            desk.set_shelf_message("".into());
            let verb = if moving { "Move" } else { "Copy" };
            let mut prompt = format!(
                "{verb} {} Shelf item(s) to {}?",
                reviewed.sources.len(),
                folder.display()
            );
            if reviewed.unavailable > 0 {
                prompt.push_str(&format!(
                    " {} unavailable or unsupported reference(s) will stay on the Shelf.",
                    reviewed.unavailable
                ));
            }
            if reviewed.settled > 0 {
                prompt.push_str(&format!(" {} already here.", crate::plural(reviewed.settled, "item")));
            }
            browser.offer(&ui, &prompt, verb, move |browser, ui| {
                if ui.global::<FileDesk>().get_shelf_revision() != revision
                    || crate::shelf::snapshot(revision.as_str()).is_none()
                    || browser.active_folder().as_ref() != Some(&folder)
                {
                    ui.set_action_notice(
                        "The Shelf or destination changed. Review it again.".into(),
                    );
                    return;
                }
                let mut paths: Vec<_> = reviewed.sources.keys().cloned().collect();
                paths.sort();
                let kind = if moving { Kind::Move } else { Kind::Copy };
                browser.enqueue(
                    ui,
                    Request {
                        reviewed: Some(std::sync::Arc::new(reviewed.sources)),
                        destination_identity: Some(reviewed.destination),
                        verify: moving || ui.get_verify_copy(),
                        ..Request::new(kind, paths, Some(folder))
                    },
                );
            });
        });
    }
}
