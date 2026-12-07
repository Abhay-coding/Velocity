use std::{
    io,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex},
};

use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::{runtime::Handle, sync::Semaphore};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

use crate::{open_path, OpenError, WorkspaceTab, WorkspaceWindow};

mod model;
use model::{Pane, ReadRequest, Workspace};

#[derive(Clone)]
pub(crate) struct Browser {
    state: Arc<Mutex<Workspace>>,
    runtime: Handle,
    slots: Arc<Semaphore>,
}

impl Browser {
    pub(crate) fn new(ui: &WorkspaceWindow, runtime: Handle) -> Self {
        let browser = Self {
            state: Arc::default(),
            runtime,
            slots: Arc::new(Semaphore::new(4)),
        };
        browser.wire(ui);
        let state = browser.state.clone();
        ui.window().on_close_requested(move || {
            state.lock().unwrap().close_all();
            slint::CloseRequestResponse::HideWindow
        });
        browser
    }

    pub(crate) fn open_tab(&self, ui: &WorkspaceWindow, path: PathBuf, dark: bool) {
        {
            let mut workspace = self.state.lock().unwrap();
            save_scroll(ui, &mut workspace);
            workspace.new_tab(path);
        }
        ui.set_dark(dark);
        self.begin_read(ui);
        if let Err(error) = ui.show() {
            tracing::error!(%error, "Could not show the browsing workspace");
        } else if let Some(hwnd) = crate::window_placement::window_handle(ui.window()) {
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
            }
        }
        ui.invoke_focus_list();
    }

    fn begin_read(&self, ui: &WorkspaceWindow) {
        let request = {
            let mut state = self.state.lock().unwrap();
            let Some(tab) = state.active_mut() else {
                return;
            };
            let request = tab.pane.read(tab.id);
            show_active(ui, &state);
            request
        };
        self.load(ui, request);
    }

    fn load(&self, ui: &WorkspaceWindow, request: ReadRequest) {
        let (weak, state, slots) = (ui.as_weak(), self.state.clone(), self.slots.clone());
        self.runtime.spawn(async move {
            let Ok(slot) = slots.acquire_owned().await else {
                return;
            };
            if request.cancelled.load(Ordering::Acquire) {
                return;
            }
            let key = request.key;
            let listing = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                model::list(&request)
            })
            .await
            .unwrap_or_else(|error| Err(io::Error::other(error)));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let mut state = state.lock().unwrap();
                if state.complete(key, listing) {
                    show_active(&ui, &state);
                }
            });
        });
    }

    fn navigate(&self, ui: &WorkspaceWindow, update: impl FnOnce(&mut Pane) -> bool) {
        let changed = {
            let mut state = self.state.lock().unwrap();
            save_scroll(ui, &mut state);
            state.active_mut().is_some_and(|tab| update(&mut tab.pane))
        };
        if changed {
            self.begin_read(ui);
            ui.invoke_focus_list();
        }
    }

    fn wire(&self, ui: &WorkspaceWindow) {
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.on_new_tab(move || {
            let Some(ui) = weak.upgrade() else { return };
            let path = this
                .state
                .lock()
                .unwrap()
                .active()
                .map(|tab| tab.pane.location().to_path_buf());
            if let Some(path) = path {
                this.open_tab(&ui, path, ui.get_dark());
            }
        });
        let (weak, state) = (ui.as_weak(), self.state.clone());
        ui.on_activate_tab(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let mut state = state.lock().unwrap();
            save_scroll(&ui, &mut state);
            state.activate(id);
            show_active(&ui, &state);
            ui.invoke_focus_list();
        });
        let (weak, state) = (ui.as_weak(), self.state.clone());
        ui.on_cycle_tab(move |backwards| {
            let Some(ui) = weak.upgrade() else { return };
            let mut state = state.lock().unwrap();
            save_scroll(&ui, &mut state);
            state.cycle(backwards);
            show_active(&ui, &state);
            ui.invoke_focus_list();
        });
        let (weak, state) = (ui.as_weak(), self.state.clone());
        ui.on_close_tab(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let mut state = state.lock().unwrap();
            save_scroll(&ui, &mut state);
            state.close(id);
            if state.active().is_some() {
                show_active(&ui, &state);
                ui.invoke_focus_list();
            } else {
                let _ = ui.hide();
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.on_go_back(move || {
            if let Some(ui) = weak.upgrade() {
                this.navigate(&ui, Pane::back);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.on_go_forward(move || {
            if let Some(ui) = weak.upgrade() {
                this.navigate(&ui, Pane::forward);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.on_go_up(move || {
            if let Some(ui) = weak.upgrade() {
                this.navigate(&ui, |pane| {
                    let Some(parent) = pane.location().parent().filter(|path| path.is_absolute())
                    else {
                        return false;
                    };
                    pane.visit(parent.to_path_buf());
                    true
                });
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.on_refresh(move || {
            if let Some(ui) = weak.upgrade() {
                this.navigate(&ui, |_| true);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.on_enter_address(move |address| {
            let Some(ui) = weak.upgrade() else { return };
            let path = PathBuf::from(address.trim());
            if path.is_absolute() {
                ui.invoke_show_address(display(&path).into());
                this.navigate(&ui, |pane| {
                    pane.visit(path);
                    true
                });
            } else {
                ui.set_problem("Enter an absolute folder path".into());
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.on_change_sort(move || {
            if let Some(ui) = weak.upgrade() {
                this.navigate(&ui, |pane| {
                    pane.descending = !pane.descending;
                    true
                });
            }
        });
        let (weak, state) = (ui.as_weak(), self.state.clone());
        ui.on_select_row(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(tab) = state.lock().unwrap().active_mut() {
                tab.pane.select(index as usize);
                update_selection(&ui, &tab.pane);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.on_open_row(move |index| {
            if let Some(ui) = weak.upgrade() {
                this.open_row(&ui, index as usize);
            }
        });
    }

    fn open_row(&self, ui: &WorkspaceWindow, index: usize) {
        let target = self.state.lock().unwrap().active().and_then(|tab| {
            let entry = tab.pane.entries.get(index)?;
            Some((tab.pane.key(tab.id), entry.path.clone(), entry.row.folder))
        });
        let Some((key, path, folder)) = target else {
            return;
        };
        if folder {
            self.navigate(ui, |pane| {
                pane.visit(path);
                true
            });
            return;
        }
        let (weak, state) = (ui.as_weak(), self.state.clone());
        self.runtime.spawn_blocking(move || {
            let problem = match open_from_worker(&path) {
                Ok(()) => return,
                Err(OpenError::Missing) => "This item is no longer available".into(),
                Err(OpenError::Other(error)) => error,
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if state
                    .lock()
                    .unwrap()
                    .active()
                    .is_some_and(|tab| tab.pane.key(tab.id) == key)
                {
                    ui.set_problem(problem.into());
                }
            });
        });
    }
}

fn open_from_worker(path: &Path) -> Result<(), OpenError> {
    // Shell extensions can require an STA. Balance the apartment on this worker.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }
        .map_err(|error| OpenError::Other(error.to_string()))?;
    let result = open_path(path);
    unsafe {
        CoUninitialize();
    }
    result
}

fn save_scroll(ui: &WorkspaceWindow, state: &mut Workspace) {
    if let Some(tab) = state
        .active_mut()
        .filter(|tab| !tab.pane.loading() && tab.pane.problem.is_empty())
    {
        tab.pane.set_scroll(ui.invoke_list_scroll());
    }
}

fn show_active(ui: &WorkspaceWindow, state: &Workspace) {
    let Some(tab) = state.active() else { return };
    let pane = &tab.pane;
    ui.set_tabs(ModelRc::new(VecModel::from(
        state
            .tabs
            .iter()
            .map(|tab| {
                let path = tab.pane.location();
                let name = path.file_name().unwrap_or(path.as_os_str());
                WorkspaceTab {
                    id: tab.id,
                    name: name.to_string_lossy().into_owned().into(),
                    address: display(path).into(),
                }
            })
            .collect::<Vec<_>>(),
    )));
    let location = display(pane.location());
    if ui.get_active_tab() != tab.id || ui.get_location() != location.as_str() {
        ui.set_location(location.as_str().into());
        ui.invoke_show_address(location.into());
    }
    ui.set_active_tab(tab.id);
    if let Some(index) = state
        .tabs
        .iter()
        .position(|candidate| candidate.id == tab.id)
    {
        ui.invoke_reveal_tab(index as i32);
    }
    ui.set_can_back(pane.can_back());
    ui.set_can_forward(pane.can_forward());
    ui.set_can_up(pane.location().parent().is_some_and(Path::is_absolute));
    ui.set_descending(pane.descending);
    ui.set_problem(pane.problem.as_str().into());
    ui.set_loading(pane.loading());
    ui.set_items(ModelRc::new(VecModel::from(
        pane.entries
            .iter()
            .map(|entry| entry.row.clone())
            .collect::<Vec<_>>(),
    )));
    ui.invoke_restore_scroll(pane.scroll());
    update_selection(ui, pane);
}

fn update_selection(ui: &WorkspaceWindow, pane: &Pane) {
    let selected = pane.selected();
    ui.set_selected_row(selected.map_or(-1, |index| index as i32));
    let status = if pane.loading() {
        "Current folder · Reading items…".into()
    } else {
        let count = pane.entries.len();
        let selection = selected.map_or_else(String::new, |index| {
            format!(" · Selected {}", pane.entries[index].row.name)
        });
        let partial = if pane.partial {
            " · Partial listing"
        } else {
            ""
        };
        format!(
            "Current folder · {count} {}{partial}{selection}",
            if count == 1 { "item" } else { "items" }
        )
    };
    ui.set_status(status.into());
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
