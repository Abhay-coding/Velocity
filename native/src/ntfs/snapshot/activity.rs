use std::{collections::HashSet, path::Path, sync::Arc};

use chrono::{DateTime, Local};
use velocity_core::index_provider::{EventQuery, FileEvent, FileEventKind, Observation};

use super::{
    previous_names::{live_file, unique_links},
    ScopedLink,
};
use crate::{now_unix, Entry};

const MAX_EVENTS: usize = 512;
const WINDOWS_EPOCH: u64 = 116_444_736_000_000_000;

#[derive(Clone, Debug, Default)]
pub(crate) struct Activity {
    from: u64,
    through: u64,
    events: Arc<Vec<ObservedFile>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ObservedFile {
    pub(super) link: ScopedLink,
    event: FileEvent,
}

impl ObservedFile {
    pub(super) fn new(link: &ScopedLink, kind: FileEventKind, timestamp: u64) -> Option<Self> {
        let at = timestamp.checked_sub(WINDOWS_EPOCH)? / 10_000_000;
        Some(Self {
            link: link.clone(),
            event: FileEvent { kind, at },
        })
    }

    pub(super) fn kind(&self) -> FileEventKind {
        self.event.kind
    }
}

impl PartialEq for Activity {
    fn eq(&self, other: &Self) -> bool {
        // The journal can move ahead without changing the events shown by an active query.
        self.from == other.from && self.events == other.events
    }
}

impl Eq for Activity {}

impl Activity {
    pub(crate) fn restart(&mut self) {
        let now = now_unix().unwrap_or_default();
        *self = Self {
            from: now,
            through: now,
            ..Self::default()
        };
    }

    pub(super) fn advance(&mut self, checked_at: Option<u64>) -> bool {
        let through = checked_at.unwrap_or(self.through).max(self.through);
        let advanced = through != self.through;
        self.through = through;
        advanced
    }

    pub(super) fn reconcile(&mut self, links: &[ScopedLink], observed: Vec<ObservedFile>) {
        if self.events.is_empty() && observed.is_empty() {
            return;
        }
        let ids: HashSet<_> = self.events.iter().map(|event| event.link.id).collect();
        let current = unique_links(links, &ids);
        let events = Arc::make_mut(&mut self.events);
        events.retain_mut(|event| {
            let Some(Some(link)) = current.get(&event.link.id) else {
                return false;
            };
            if event.link.parent_id != link.parent_id
                || event.link.entry.parent != link.entry.parent
            {
                return false;
            }
            event.link = (*link).clone();
            true
        });
        for event in observed
            .into_iter()
            .filter(|event| event.event.at >= self.from)
        {
            events.retain(|known| {
                known.link.id != event.link.id || known.event.kind != event.event.kind
            });
            events.push(event);
        }
        if events.len() > MAX_EVENTS {
            events.sort_by_key(|event| event.event.at);
            self.from = events[events.len() - MAX_EVENTS - 1]
                .event
                .at
                .saturating_add(1);
            events.retain(|event| event.event.at >= self.from);
        }
    }

    pub(crate) fn observation(&self, root: &Path) -> Observation {
        Observation {
            root: root.to_owned(),
            from: self.from,
            through: self.through,
        }
    }

    pub(crate) fn matches(
        &self,
        root: &Path,
        serial: u32,
        query: &EventQuery,
    ) -> Vec<(Arc<Entry>, FileEvent)> {
        let today = Local::now().date_naive();
        self.events
            .iter()
            .filter_map(|event| {
                let link = &event.link;
                let qualifies = match (query, event.event.kind) {
                    (EventQuery::RenamedThisSession, FileEventKind::Renamed) => true,
                    (EventQuery::AppearedToday(folder), FileEventKind::Appeared) => {
                        DateTime::from_timestamp(event.event.at as i64, 0)
                            .is_some_and(|date| date.with_timezone(&Local).date_naive() == today)
                            && link.entry.parent.components().any(|part| {
                                part.as_os_str().to_string_lossy().to_lowercase() == *folder
                            })
                    }
                    _ => false,
                };
                (qualifies
                    && event.event.at <= self.through
                    && live_file(root, serial, link.id, link.parent_id, &link.entry))
                .then(|| (link.entry.clone(), event.event))
            })
            .collect()
    }
}
