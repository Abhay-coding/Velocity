//! The search box above the files. Results take the place of the folder until the search ends.

use std::{io, path::Path, sync::atomic::Ordering};

use velocity_core::{
    index_provider::{Ranking, SearchKind, SearchQuery, SearchResults},
    IndexProvider,
};

use super::{model, Browser, ReadRequest};
use crate::WorkspaceWindow;

const MOST: usize = 1_000;

pub(super) fn query(text: String, scope: Option<&Path>) -> SearchQuery {
    SearchQuery { rank: Ranking::Newest, kind: SearchKind::All, scope: scope.map(Path::to_path_buf), ..SearchQuery::new(text, MOST) }
}

/// What the index already knows about a search in one folder. `None` when it has no answer.
pub(super) async fn known(index: &dyn IndexProvider, request: &ReadRequest) -> Option<SearchResults> {
    let folder = request.view.location.path()?;
    if !request.view.searching || request.view.query.trim().is_empty() {
        return None;
    }
    let found = index.search(query(request.view.query.clone(), Some(folder))).await.ok()?;
    found.results.iter().any(|result| result.suggested_name.is_empty()).then_some(found)
}

/// Whether the text is only words, which can be looked up in the folders themselves as well.
fn only_words(text: &str) -> bool {
    !text.contains([':', '"', '/', '\\', '*', '?', '|', '<', '>']) && !text.split_whitespace().any(|word| word.starts_with(['-', '!']))
}

/// Reads the folders below, because the index leaves out some that only programs use.
/// `known` is on screen meanwhile. A whole drive is only read when the index has nothing.
pub(super) fn list(request: &ReadRequest, known: Option<model::Listing>, publish: impl Fn(Vec<model::Entry>)) -> io::Result<model::Listing> {
    let Some(known) = known else { return model::list_progressive(request, publish) };
    let drive = request.view.location.path().is_some_and(|path| path.parent().is_none());
    if drive || !only_words(&request.view.query) {
        return Ok(known);
    }
    publish(known.entries.clone());
    let shown = known.entries.len();
    let mut listing = model::list_progressive(request, |entries| {
        if entries.len() > shown {
            publish(entries);
        }
    })?;
    if listing.partial && !request.cancelled.load(Ordering::Acquire) {
        let found: std::collections::HashSet<_> = listing.entries.iter().map(|entry| entry.path.clone()).collect();
        listing.entries.extend(known.entries.into_iter().filter(|entry| !found.contains(&entry.path)));
        model::sort(&mut listing.entries, request.descending, &request.layout);
    }
    Ok(listing)
}

impl Browser {
    /// Leaves the keyboard where it is, because the user is still typing.
    pub(super) fn search_here(&self, ui: &WorkspaceWindow, text: String, everywhere: bool) {
        let slot = self.edit(ui, |state| {
            let tab = state.active_mut()?;
            let before = tab.active().view().location.clone();
            let pane = tab.active_mut();
            if !pane.search(text, everywhere) {
                return None;
            }
            if before != pane.view().location {
                pane.apply_folder_view();
            }
            Some(tab.active)
        });
        if let Some(slot) = slot {
            self.present(ui, Some(slot));
        }
    }
}
