//! Connects the window and the tray with the state and the worker. Runs on the UI thread only
//! and never waits for the network or the disk.

use crate::events::{Ctl, Notice};
use crate::gen_ui::{AppWindow, ConnState, DeviceRow, FolderRow, SyncState, Tray};
use crate::selection::Rules;
use crate::shell;
use crate::state::{AppState, Conn, Folder, FolderState, Shared, TrayKind, TrayState, conn_label};
use crate::statelog;
use crate::tree::{Load, Tree, format_size};
use crate::worker::{Command, PAUSED, Reply, Selection};
use serde_json::json;
use slint::winit_030::WinitWindowAccessor;
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// Changes of a selection that are not applied yet.
struct Edit {
    /// What was saved when the changes began.
    baseline: Rules,
    rules: Rules,
}

/// The number of the connection, and what Syncthing knew in the folder.
type Stamp = (u64, (u64, u64));

pub struct Ui {
    pub window: AppWindow,
    tray: RefCell<Option<Tray>>,
    tray_state: RefCell<TrayState>,
    shared: Arc<Shared>,
    commands: Sender<Command>,
    ctl: Sender<Ctl>,
    folders: Rc<VecModel<FolderRow>>,
    devices: Rc<VecModel<DeviceRow>>,
    tree: Rc<Tree>,
    /// The chosen folder and whether it was paused when its tree was requested.
    current: RefCell<Option<(String, bool)>>,
    saved: RefCell<Option<Selection>>,
    edits: RefCell<HashMap<String, Edit>>,
    /// The folder and the rules that are being saved.
    applying: RefCell<Option<(String, Rules)>>,
    /// The connection and the content of the folder when its top level was requested.
    root_stamp: Cell<Option<Stamp>>,
    /// The selection was saved since the folder was paused.
    saved_in_pause: Cell<bool>,
    /// The connection that the window has last seen.
    seen_connect: Cell<u64>,
}

thread_local! {
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

/// Runs the closure on the UI thread.
pub fn post(task: impl FnOnce(&Rc<Ui>) + Send + 'static) {
    // An error means that the event loop has ended, and the application with it.
    let _ = slint::invoke_from_event_loop(move || {
        let ui = UI.with_borrow(Clone::clone);
        if let Some(ui) = ui {
            task(&ui);
        }
    });
}

impl Ui {
    pub fn new(
        shared: Arc<Shared>,
        commands: Sender<Command>,
        ctl: Sender<Ctl>,
    ) -> Result<Rc<Self>, slint::PlatformError> {
        let tray_state = shared.state().tray();
        let ui = Rc::new(Self {
            window: AppWindow::new()?,
            tray: RefCell::default(),
            tray_state: RefCell::new(tray_state),
            shared,
            commands,
            ctl,
            folders: Rc::default(),
            devices: Rc::default(),
            tree: Rc::default(),
            current: RefCell::default(),
            saved: RefCell::default(),
            edits: RefCell::default(),
            applying: RefCell::default(),
            root_stamp: Cell::default(),
            saved_in_pause: Cell::default(),
            seen_connect: Cell::default(),
        });
        UI.set(Some(ui.clone()));
        let window = &ui.window;
        window.set_folders(ModelRc::from(ui.folders.clone()));
        window.set_devices(ModelRc::from(ui.devices.clone()));
        window.set_tree(ModelRc::from(ui.tree.clone()));
        window.set_app_version(env!("CARGO_PKG_VERSION").into());

        // The window is a part of `ui`, so its callbacks hold only weak references.
        let on = |task: fn(&Rc<Self>)| {
            let ui = Rc::downgrade(&ui);
            move || {
                if let Some(ui) = ui.upgrade() {
                    task(&ui);
                }
            }
        };
        window.on_apply_selection(on(|ui| ui.apply_selection()));
        window.on_discard_selection(on(|ui| ui.discard_selection()));
        window.on_add_folder(on(Self::add_folder));
        window.on_retry(on(|ui| ui.retry()));
        window.on_refresh_tree(on(|ui| ui.reload_tree()));
        let weak = Rc::downgrade(&ui);
        window.on_select_folder(move |row| {
            if let Some(ui) = weak.upgrade()
                && let Some(folder) = ui.folders.row_data(row as usize)
            {
                ui.select_folder(&folder.id);
            }
        });
        let weak = Rc::downgrade(&ui);
        window.on_tree_toggle_expand(move |row| {
            if let Some(ui) = weak.upgrade() {
                let load = ui.tree.toggle_expand(row as usize);
                ui.browse(load);
                ui.log_tree();
            }
        });
        let weak = Rc::downgrade(&ui);
        window.on_tree_toggle_check(move |row| {
            if let Some(ui) = weak.upgrade()
                && ui.tree.toggle_check(row as usize)
            {
                ui.selection_edited(row);
            }
        });
        let tree = ui.tree.clone();
        window.on_tree_parent_row(move |row| tree.parent_row(row as usize));
        window.on_tree_moved(|row| statelog::log("row", || json!({ "row": row })));
        window.on_tree_focused(|focus| statelog::log("tree-focus", || json!({ "focus": focus })));
        let commands = ui.commands.clone();
        window.on_pause(move |paused| drop(commands.send(Command::PauseAll(paused))));
        let commands = ui.commands.clone();
        window.on_autostart_toggled(move |on| drop(commands.send(Command::SetAutostart(on))));
        let weak = Rc::downgrade(&ui);
        window.window().on_close_requested(move || match weak.upgrade() {
            Some(ui) => ui.close_requested(),
            None => CloseRequestResponse::HideWindow,
        });
        Ok(ui)
    }

    fn send(&self, command: Command) {
        // The worker only stops together with the application.
        let _ = self.commands.send(command);
    }

    fn retry(&self) {
        let _ = self.ctl.send(Ctl::RetryNow);
    }

    // Window and tray

    /// Shows the window and brings it up to date.
    pub fn show(&self) {
        // First visible, then the copy: a change in between is sent again, not lost.
        self.shared.set_visible(true);
        self.refresh();
        if self.on_wayland() {
            // A Wayland client can neither restore its minimized window nor learn that it is
            // minimized or bring it to the front. A new window is always in view.
            let _ = self.window.hide();
        }
        if let Err(error) = self.window.show() {
            eprintln!("cannot show the window: {error}");
        }
        self.window.window().set_minimized(false);
        self.window.window().with_winit_window(|window| window.focus_window());
        if self.shared.client().is_none() {
            self.retry();
        }
        statelog::log("window", || json!({ "state": "shown" }));
    }

    fn on_wayland(&self) -> bool {
        use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
        let is_wayland = |window: &slint::winit_030::winit::window::Window| {
            let handle = window.display_handle();
            handle.is_ok_and(|handle| matches!(handle.as_raw(), RawDisplayHandle::Wayland(_)))
        };
        self.window.window().with_winit_window(is_wayland).unwrap_or(false)
    }

    fn close_requested(&self) -> CloseRequestResponse {
        if self.tray_ready() {
            self.shared.set_visible(false);
            statelog::log("window", || json!({ "state": "hidden" }));
            CloseRequestResponse::HideWindow
        } else {
            // Without a tray icon a hidden window would be out of reach.
            self.window.window().set_minimized(true);
            statelog::log("window", || json!({ "state": "minimized" }));
            CloseRequestResponse::KeepWindowShown
        }
    }

    /// Creates or removes the tray icon to match the desktop. True when there is an icon.
    pub fn tray_ready(&self) -> bool {
        if !shell::tray_host_present() {
            self.tray.take();
            return false;
        }
        if self.tray.borrow().is_none() {
            match self.create_tray() {
                Ok(tray) => drop(self.tray.replace(Some(tray))),
                Err(error) => eprintln!("cannot create the tray icon: {error}"),
            }
            self.update_tray();
        }
        self.tray.borrow().is_some()
    }

    fn create_tray(&self) -> Result<Tray, slint::PlatformError> {
        let tray = Tray::new()?;
        tray.on_open(|| post(|ui| ui.show()));
        let commands = self.commands.clone();
        tray.on_pause(move |paused| drop(commands.send(Command::PauseAll(paused))));
        tray.on_quit(|| post(|ui| ui.quit()));
        tray.show()?;
        Ok(tray)
    }

    fn update_tray(&self) {
        let state = self.tray_state.borrow();
        if let Some(tray) = &*self.tray.borrow() {
            tray.set_state(match state.kind {
                TrayKind::Offline => 0,
                TrayKind::Idle => 1,
                TrayKind::Syncing => 2,
                TrayKind::Paused => 3,
                TrayKind::Error => 4,
            });
            tray.set_status(state.text.as_str().into());
            tray.set_paused(state.paused);
            tray.set_connected(state.kind != TrayKind::Offline);
        }
    }

    /// Starts in the tray. At login the tray host can come up later than this application; if
    /// none comes, the window is minimized instead.
    pub fn start_hidden(self: &Rc<Self>, mut waits: impl Iterator<Item = u64> + 'static) {
        if self.tray_ready() {
            statelog::log("window", || json!({ "state": "hidden" }));
            return;
        }
        let ui = self.clone();
        match waits.next() {
            Some(seconds) => slint::Timer::single_shot(Duration::from_secs(seconds), move || {
                // The window can be open by now, after a second launch.
                if !ui.shared.is_visible() {
                    ui.start_hidden(waits);
                }
            }),
            None => {
                self.show();
                self.window.window().set_minimized(true);
            }
        }
    }

    fn quit(&self) {
        self.tray.take();
        let _ = self.ctl.send(Ctl::Quit);
        let _ = slint::quit_event_loop();
    }

    // Updates from the other threads

    pub fn on_notice(&self, notice: Notice) {
        match notice {
            Notice::Changed if self.shared.is_visible() => self.refresh(),
            Notice::Changed => {}
            Notice::Tray(state) => {
                self.tray_state.replace(state);
                self.update_tray();
            }
            Notice::Failed { title, text } => self.send(Command::Notify { title, text }),
        }
    }

    /// Copies the shared state into the window.
    pub fn refresh(&self) {
        let window = &self.window;
        let edits = self.edits.borrow();
        let (folders, devices, connected, connects) = {
            let state = self.shared.state();
            window.set_connection(conn_state(state.conn));
            window.set_connection_title(conn_label(state.conn).into());
            window.set_connection_text(state.conn_text.as_str().into());
            window.set_own_id(state.my_id.as_str().into());
            window.set_syncthing_version(state.version.version.as_str().into());
            let tray = state.tray();
            window.set_paused(tray.paused);
            window.set_status(tray.text.into());
            let folders = folder_rows(&state, |id| edits.contains_key(id));
            (folders, device_rows(&state), state.conn == Conn::Connected, state.connects)
        };
        drop(edits);
        update_rows(&self.folders, folders);
        update_rows(&self.devices, devices);
        if connected {
            let reconnected = self.seen_connect.replace(connects) != connects;
            self.follow_current_folder(reconnected);
            self.fill_empty_tree();
        }
    }

    /// Keeps the chosen folder chosen when the list has changed.
    fn follow_current_folder(&self, reconnected: bool) {
        let current = self.current.borrow().clone();
        let find = |id: &str| self.folders.iter().position(|row| row.id == id);
        match current {
            Some((id, was_paused)) => match find(&id) {
                Some(row) => {
                    self.window.set_current_folder(row as i32);
                    let folder = self.folders.row_data(row);
                    let paused = folder.is_some_and(|row| row.state == SyncState::Paused);
                    if paused != was_paused {
                        self.select_folder(&id);
                    } else if reconnected && !paused {
                        self.reload_tree();
                    }
                }
                None => {
                    self.current.take();
                    self.saved.take();
                    self.edits.borrow_mut().remove(&id);
                    self.tree.clear();
                    self.window.set_current_folder(-1);
                }
            },
            None => {
                if let Some(first) = self.folders.row_data(0) {
                    self.select_folder(&first.id);
                }
            }
        }
    }

    pub fn on_reply(&self, reply: Reply) {
        let is_current = |folder: &str| {
            self.current.borrow().as_ref().is_some_and(|(current, _)| current == folder)
        };
        match reply {
            Reply::Browsed { folder, request, entries } => {
                if !is_current(&folder) {
                    return;
                }
                let error = entries.as_ref().err().cloned();
                let current = self.window.get_current_row().max(0) as usize;
                if let Some(row) = self.tree.loaded(request, entries.map_err(drop), current) {
                    self.window.set_current_row(row as i32);
                    // The error of a directory that is gone or closed by now is of no interest.
                    if let Some(error) = error {
                        self.window.set_message(error.into());
                    }
                }
                self.show_placeholder();
                self.log_tree();
                if self.shared.is_visible() {
                    // The content can have changed since the request.
                    self.fill_empty_tree();
                }
            }
            Reply::Ignores { folder, selection } => {
                if is_current(&folder) {
                    self.selection_loaded(&folder, selection);
                }
            }
            Reply::Applied { folder, selection, error } => {
                let applied = self.applying.take();
                let saved = error.is_none();
                // The checkboxes can have changed since; then something is left to apply.
                let mut edits = self.edits.borrow_mut();
                if let Some(edit) = edits.get_mut(&folder) {
                    if saved && let Some((_, rules)) = applied {
                        edit.baseline = rules;
                    }
                    if edit.rules == edit.baseline {
                        edits.remove(&folder);
                    }
                }
                drop(edits);
                if is_current(&folder) {
                    self.saved_in_pause.set(saved);
                }
                if let Some(error) = error {
                    self.window.set_message(error.into());
                }
                if is_current(&folder) {
                    self.selection_loaded(&folder, selection);
                }
                self.show_dirty();
                statelog::log("applied", || json!({ "folder": folder, "ok": saved }));
            }
            Reply::Done(Ok(())) => {}
            Reply::Done(Err(error)) => self.window.set_message(error.into()),
            Reply::Autostart(state) => {
                self.window.set_autostart_known(true);
                match state {
                    Ok(on) => {
                        self.window.set_autostart(on);
                        statelog::log("autostart", || json!({ "on": on }));
                    }
                    Err(error) => self.window.set_message(error.into()),
                }
            }
        }
    }

    // The tree and its selection

    fn current_folder(&self) -> Option<String> {
        self.current.borrow().as_ref().map(|(id, _)| id.clone())
    }

    fn select_folder(&self, id: &str) {
        let Some(row) = self.folders.iter().position(|row| row.id == id) else { return };
        let paused = self.folders.row_data(row).is_some_and(|row| row.state == SyncState::Paused);
        if self
            .current
            .borrow()
            .as_ref()
            .is_some_and(|(current, was)| current == id && *was == paused)
        {
            return;
        }
        self.current.replace(Some((id.to_owned(), paused)));
        self.saved_in_pause.set(false);
        self.saved.take();
        self.tree.clear();
        self.window.set_current_folder(row as i32);
        self.window.set_current_row(0);
        self.window.set_tree_notice("".into());
        self.window.set_block_wins(false);
        self.show_placeholder();
        self.show_dirty();
        if !paused {
            self.send(Command::LoadIgnores { folder: id.to_owned() });
        }
        statelog::log("selected", || json!({ "folder": id, "paused": paused }));
    }

    fn selection_loaded(&self, folder: &str, selection: Selection) {
        let mut edits = self.edits.borrow_mut();
        if selection.locked.is_none()
            && edits.get(folder).is_some_and(|edit| edit.baseline != selection.rules)
        {
            edits.remove(folder);
            if self.window.get_message().is_empty() {
                let text = "The selection was changed somewhere else and has been loaded again.";
                self.window.set_message(text.into());
            }
        }
        let rules = edits.get(folder).map_or(&selection.rules, |edit| &edit.rules).clone();
        drop(edits);
        let notice = match &selection.locked {
            Some(reason) => format!("The checkboxes cannot be used. {reason}"),
            None if selection.block_wins => {
                "This folder has ignore patterns that were added after the checkboxes, so the \
                 checkboxes win over them. Apply puts your patterns first."
                    .into()
            }
            None if selection.user_patterns => {
                "This folder has its own ignore patterns; they take \
                 precedence over the checkboxes."
                    .into()
            }
            None => String::new(),
        };
        self.window.set_tree_notice(notice.into());
        self.window.set_block_wins(selection.block_wins);
        let locked = selection.locked.is_some();
        if self.is_paused() {
            // Syncthing cannot list a paused folder; it is loaded when it is resumed.
        } else if self.tree.is_started() {
            self.tree.set_rules(rules, selection.escape, locked);
        } else {
            let load = self.tree.start(rules, selection.escape, locked);
            self.browse(Some(load));
        }
        self.saved.replace(Some(selection));
        self.show_placeholder();
        self.show_dirty();
    }

    fn browse(&self, load: Option<Load>) {
        if let (Some(folder), Some(Load { prefix, request })) = (self.current_folder(), load) {
            if prefix.is_empty() {
                self.root_stamp.set(self.content_stamp(&folder));
            }
            self.send(Command::Browse { folder, prefix, request });
        }
    }

    fn content_stamp(&self, folder: &str) -> Option<Stamp> {
        let state = self.shared.state();
        state.folders.get(folder).map(|folder| (state.connects, folder.content_stamp()))
    }

    /// An empty top level can have content by now, for example after the first scan, and a failed
    /// one can work again. Asks once for every change of the content or the connection.
    fn fill_empty_tree(&self) {
        let Some(folder) = self.current_folder() else { return };
        if (self.tree.root_is_empty() || self.tree.root_has_failed())
            && !self.tree.is_reloading()
            && self.content_stamp(&folder) != self.root_stamp.get()
        {
            self.reload_tree();
        }
    }

    /// Loads the ignore file and all that is open in the tree again. Open directories stay open.
    fn reload_tree(&self) {
        let Some(folder) = self.current_folder().filter(|_| !self.is_paused()) else { return };
        self.send(Command::LoadIgnores { folder });
        for load in self.tree.reload() {
            self.browse(Some(load));
        }
        self.show_placeholder();
    }

    fn is_paused(&self) -> bool {
        self.current.borrow().as_ref().is_some_and(|(_, paused)| *paused)
    }

    fn show_placeholder(&self) {
        let text = if self.is_paused() && self.saved_in_pause.get() {
            "This folder is paused. The selection is saved and is used when the folder is resumed."
        } else if self.is_paused() {
            PAUSED
        } else if self.tree.root_has_failed() {
            "The content could not be loaded."
        } else if !self.tree.is_open() {
            "Loading..."
        } else if self.tree.row_count() == 0 {
            "This folder is empty."
        } else {
            ""
        };
        self.window.set_tree_placeholder(text.into());
    }

    fn selection_edited(&self, row: i32) {
        let (Some(folder), Some(saved)) = (self.current_folder(), &*self.saved.borrow()) else {
            return;
        };
        let rules = self.tree.rules();
        let mut edits = self.edits.borrow_mut();
        let baseline = saved.rules.clone();
        // While these changes are being saved, going back to the old rules is a change too.
        let applying = self.applying.borrow().as_ref().is_some_and(|(it, _)| *it == folder);
        if rules == baseline && !applying {
            edits.remove(&folder);
        } else {
            edits.insert(folder, Edit { baseline, rules });
        }
        drop(edits);
        self.show_dirty();
        statelog::log("check", || {
            let check = self.tree.row_data(row as usize).map(|row| row.check);
            json!({ "row": row, "check": check, "dirty": self.window.get_selection_dirty() })
        });
    }

    fn show_dirty(&self) {
        let current = self.current_folder().unwrap_or_default();
        let edits = self.edits.borrow();
        self.window.set_selection_dirty(edits.contains_key(&current));
        self.window.set_applying(self.applying.borrow().is_some());
        for (at, mut row) in self.folders.iter().enumerate() {
            let dirty = edits.contains_key(row.id.as_str());
            if row.dirty != dirty {
                row.dirty = dirty;
                self.folders.set_row_data(at, row);
            }
        }
    }

    fn apply_selection(&self) {
        let Some(folder) = self.current_folder() else { return };
        if self.applying.borrow().is_some() {
            return;
        }
        // Without changes this only moves the block behind the patterns of the user.
        let (baseline, rules) = match (self.edits.borrow().get(&folder), &*self.saved.borrow()) {
            (Some(edit), _) => (edit.baseline.clone(), edit.rules.clone()),
            (None, Some(saved)) if saved.block_wins => (saved.rules.clone(), saved.rules.clone()),
            _ => return,
        };
        self.applying.replace(Some((folder.clone(), rules.clone())));
        self.send(Command::Apply { folder, baseline, rules });
        self.show_dirty();
    }

    fn discard_selection(&self) {
        let Some(folder) = self.current_folder() else { return };
        self.edits.borrow_mut().remove(&folder);
        if let Some(saved) = &*self.saved.borrow() {
            self.tree.set_rules(saved.rules.clone(), saved.escape, saved.locked.is_some());
        }
        self.show_dirty();
    }

    fn log_tree(&self) {
        statelog::log("tree", || json!({ "rows": self.tree.row_count() }));
    }

    // Adding a folder

    fn add_folder(self: &Rc<Self>) {
        let ui = self.clone();
        let picked = pick_folder(&self.window);
        let task = slint::spawn_local(async move {
            let Some(path) = picked.await else { return };
            // A replacement character would name another directory.
            let Some(text) = path.to_str().map(str::to_owned) else {
                ui.window.set_message("The path of this folder is not valid Unicode text.".into());
                return;
            };
            let name = ui.window.get_new_folder_name();
            let label = match name.trim() {
                "" => path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned(),
                name => name.to_owned(),
            };
            ui.window.set_new_folder_name("".into());
            ui.send(Command::AddFolder { label, path: text });
        });
        if let Err(error) = task {
            eprintln!("cannot open the folder dialog: {error}");
        }
    }
}

fn pick_folder(window: &AppWindow) -> impl Future<Output = Option<std::path::PathBuf>> + 'static {
    #[cfg(feature = "e2e-hooks")]
    let preset = std::env::var_os("AVOSKA_E2E_PICK_FOLDER").map(std::path::PathBuf::from);
    #[cfg(not(feature = "e2e-hooks"))]
    let preset: Option<std::path::PathBuf> = None;
    let handle = window.window().window_handle();
    async move {
        if preset.is_some() {
            return preset;
        }
        let dialog = rfd::AsyncFileDialog::new().set_title("Folder to sync").set_parent(&handle);
        dialog.pick_folder().await.map(|folder| folder.path().to_owned())
    }
}

fn conn_state(conn: Conn) -> ConnState {
    match conn {
        Conn::Connecting => ConnState::Connecting,
        Conn::Connected => ConnState::Connected,
        Conn::NotFound => ConnState::NotFound,
        Conn::NotRunning => ConnState::NotRunning,
        Conn::AuthFailed => ConnState::AuthFailed,
        Conn::Unsupported => ConnState::Unsupported,
    }
}

fn folder_rows(state: &AppState, is_dirty: impl Fn(&str) -> bool) -> Vec<FolderRow> {
    let mut folders: Vec<(&String, &Folder)> = state.folders.iter().collect();
    folders.sort_by_cached_key(|(id, folder)| (folder.label.to_lowercase(), (*id).clone()));
    let row = |(id, folder): (&String, &Folder)| {
        let sync = folder.state();
        FolderRow {
            id: id.as_str().into(),
            label: folder.label.as_str().into(),
            path: folder.path.as_str().into(),
            state: match sync {
                FolderState::Unknown => SyncState::Unknown,
                FolderState::Idle => SyncState::Idle,
                FolderState::Scanning => SyncState::Scanning,
                FolderState::Syncing => SyncState::Syncing,
                FolderState::Paused => SyncState::Paused,
                FolderState::Error => SyncState::Error,
            },
            percent: folder.percent(),
            detail: folder_detail(folder, sync).into(),
            dirty: is_dirty(id),
        }
    };
    folders.into_iter().map(row).collect()
}

fn folder_detail(folder: &Folder, state: FolderState) -> String {
    let missing = || format_size(folder.status.need_bytes);
    match state {
        FolderState::Unknown => "starting".into(),
        FolderState::Scanning => "scanning".into(),
        FolderState::Paused => "paused".into(),
        FolderState::Error => folder.error_text(),
        FolderState::Syncing => format!("syncing {}%, {} left", folder.percent(), missing()),
        FolderState::Idle if folder.status.need_total_items > 0 => {
            format!("waiting for other devices, {} missing", missing())
        }
        FolderState::Idle => "up to date".into(),
    }
}

fn device_rows(state: &AppState) -> Vec<DeviceRow> {
    let mut rows: Vec<DeviceRow> = state
        .devices
        .iter()
        .map(|(id, device)| DeviceRow {
            id: id.as_str().into(),
            name: device.name.as_str().into(),
            connected: device.connected,
            paused: device.paused,
            percent: device.percent(),
        })
        .collect();
    rows.sort_by_cached_key(|row| row.name.to_lowercase());
    rows
}

/// Touches only the rows that differ, so that nothing else is drawn again.
fn update_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    for (at, row) in rows.into_iter().enumerate() {
        if model.row_data(at).as_ref() != Some(&row) {
            model.set_row_data(at, row);
        }
    }
}
