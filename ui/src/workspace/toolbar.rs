//! The row of commands above the files. Its content and order belong to the user.
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{Action, Browser, Target, WorkspaceWindow};
use crate::{BarDesk, BarItem};

const DIVIDER: &str = "divider";
const SPACE: &str = "space";
const SORT: &str = "sort";
const VIEW: &str = "view";

const DEFAULT: [&str; 14] = [
    "new_folder", DIVIDER, "cut", "copy", "paste", "rename", "delete", DIVIDER, SORT, VIEW, "split", "reveal", SPACE, "preview",
];

fn action(id: &str) -> Option<Action> {
    Action::ALL.into_iter().find(|action| action.id() == id)
}

fn known(id: &str) -> bool {
    [DIVIDER, SPACE, SORT, VIEW].contains(&id) || action(id).is_some()
}

/// Dividers and spaces can be used more than once.
fn repeats(id: &str) -> bool {
    id == DIVIDER || id == SPACE
}

fn default() -> Vec<String> {
    DEFAULT.map(str::to_owned).to_vec()
}

/// The saved toolbar without unknown and repeated commands.
fn clean(saved: Vec<String>) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for id in saved {
        if known(&id) && (repeats(&id) || !items.contains(&id)) {
            items.push(id);
        }
    }
    items
}

fn change(items: &mut Vec<String>, index: usize, how: i32) {
    if index >= items.len() {
        return;
    }
    match how {
        0 if index > 0 => items.swap(index, index - 1),
        1 if index + 1 < items.len() => items.swap(index, index + 1),
        2 => {
            items.remove(index);
        }
        _ => {}
    }
}

impl Browser {
    pub(super) fn wire_toolbar(&self, ui: &WorkspaceWindow) {
        macro_rules! handle {
            ($event:ident, |$owner:ident, $window:ident $(, $arg:ident)*| $body:block) => {{
                let ($owner, weak) = (self.clone(), ui.as_weak());
                ui.global::<BarDesk>().$event(move |$($arg),*| {
                    let Some($window) = weak.upgrade() else { return };
                    $body
                });
            }};
        }
        handle!(on_run, |this, ui, id| {
            if let Some(action) = action(&id) {
                this.run_command(&ui, Target::Action(action));
            }
        });
        handle!(on_change, |this, ui, index, how| {
            let mut items = this.toolbar();
            change(&mut items, index as usize, how);
            this.save_toolbar(&ui, Some(items));
        });
        handle!(on_add, |this, ui, id| {
            let mut items = this.toolbar();
            items.push(id.to_string());
            this.save_toolbar(&ui, Some(clean(items)));
        });
        handle!(on_reset, |this, ui| {
            this.save_toolbar(&ui, None);
        });
        handle!(on_customize, |_this, ui| {
            ui.global::<BarDesk>().set_message("".into());
            ui.global::<BarDesk>().set_open(true);
        });
        self.paint_toolbar(ui);
    }

    fn toolbar(&self) -> Vec<String> {
        self.commands.toolbar().map_or_else(default, clean)
    }

    fn save_toolbar(&self, ui: &WorkspaceWindow, items: Option<Vec<String>>) {
        let result = self.commands.set_toolbar(items);
        ui.global::<BarDesk>().set_message(result.err().unwrap_or_default().into());
    }

    fn bar_item(&self, id: &str) -> BarItem {
        let (kind, label) = match id {
            DIVIDER => (1, "Divider"),
            SPACE => (2, "Flexible space"),
            SORT => (3, "Sort"),
            VIEW => (4, "View"),
            _ => (0, action(id).map_or("", Action::caption)),
        };
        let mut item = BarItem { id: id.into(), kind, label: label.into(), hint: label.into(), tip: label.into(), icon: id.into(), caption: true, ..BarItem::default() };
        match id {
            SORT => item.tip = "Choose how files are sorted".into(),
            VIEW => item.tip = "Choose how files are shown".into(),
            _ => {}
        }
        if let Some(action) = action(id) {
            let key = self.commands.shortcut_label(action);
            if !key.is_empty() {
                item.hint = format!("{}, {key}", action.name()).into();
            } else {
                item.hint = action.name().into();
            }
            (item.tip, item.key) = (action.name().into(), key);
            item.icon = action.icon().into();
            (item.needs, item.waits) = action.needs();
            item.caption = !matches!(action, Action::Cut | Action::Copy | Action::Paste | Action::Rename | Action::Delete);
        }
        item
    }

    pub(super) fn paint_toolbar(&self, ui: &WorkspaceWindow) {
        ui.global::<crate::TourDesk>().set_undo_key(self.commands.shortcut_label(Action::Undo));
        let ids = self.toolbar();
        let items: Vec<_> = ids.iter().map(|id| self.bar_item(id)).collect();
        let wide: usize = items
            .iter()
            .map(|item| match item.kind {
                1 | 2 => 10,
                _ if item.caption => 45 + item.label.chars().count() * 7,
                _ => 31,
            })
            .sum();
        let mut rest: Vec<String> = vec![SORT.into(), VIEW.into()];
        rest.extend(Action::ALL.into_iter().filter(|action| *action != Action::OpenWorkspace).map(Action::id));
        rest.retain(|id| !ids.iter().any(|used| used == id));
        rest.sort_by_key(|id| self.bar_item(id).label.to_lowercase());
        rest.extend([DIVIDER.into(), SPACE.into()]);
        let unused: Vec<_> = rest.into_iter().map(|id| self.bar_item(&id)).collect();
        let desk = ui.global::<BarDesk>();
        let key = |action| self.commands.shortcut_label(action);
        desk.set_back_key(key(Action::Back));
        desk.set_forward_key(key(Action::Forward));
        desk.set_up_key(key(Action::Up));
        desk.set_refresh_key(key(Action::Refresh));
        desk.set_address_key(key(Action::Address));
        desk.set_filter_key(key(Action::Filter));
        desk.set_hidden_key(key(Action::HiddenItems));
        desk.set_hidden_items(super::hidden::shown());
        desk.set_wide(wide as f32);
        desk.set_spaced(ids.iter().any(|id| id == SPACE));
        desk.set_items(ModelRc::new(VecModel::from(items)));
        desk.set_unused(ModelRc::new(VecModel::from(unused)));
    }
}

#[test]
fn a_toolbar_keeps_only_known_commands_in_the_chosen_order() {
    let saved = ["copy", "divider", "launch_rocket", "copy", "divider", "view", "sort"].map(str::to_owned).to_vec();
    let mut items = clean(saved);
    assert_eq!(items, ["copy", "divider", "divider", "view", "sort"]);
    change(&mut items, 0, 0);
    change(&mut items, 4, 1);
    change(&mut items, 9, 2);
    assert_eq!(items[0], "copy");
    change(&mut items, 4, 0);
    change(&mut items, 1, 2);
    assert_eq!(items, ["copy", "divider", "sort", "view"]);
    assert_eq!(clean(default()), default(), "Every default command must exist");
}
