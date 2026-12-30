//! Connects the window and the tray with the state and the workers. Runs on the UI thread only
//! and never waits for the network or the disk.

mod devices;
mod dialogs;
mod files;
mod issues;
mod placement;
mod rows;
mod settings;
mod shares;

use crate::display;
use crate::edit::Origin;
use crate::events::{Ctl, Notice};
use crate::gen_ui::{AppWindow, ChangeRow, Data, DialogKind, Strings, Tray};
use crate::problem::Problem;
use crate::shell;
use crate::state::{ConnState, PauseAction, Shared, TrayKind, short_id};
use crate::statelog;
use crate::tree::size;
use crate::types::{Discovered, Traffic};
use crate::worker::{Command, FileCommand, Reply};
use dialogs::Dialog;
use files::Files;
use rows::Rows;
use serde_json::json;
use slint::winit_030::WinitWindowAccessor;
use slint::{CloseRequestResponse, ComponentHandle, Global, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// How often the rates in the footer are measured, while something is syncing in an open window.
const TRAFFIC_INTERVAL: Duration = Duration::from_secs(3);

pub struct Ui {
    pub window: AppWindow,
    tray: RefCell<Option<Tray>>,
    shared: Arc<Shared>,
    commands: Sender<Command>,
    file_commands: Sender<FileCommand>,
    ctl: Sender<Ctl>,
    rows: Rows,
    files: Files,
    dialog: RefCell<Option<Dialog>>,
    traffic_timer: slint::Timer,
    traffic: Cell<Option<(Instant, Traffic)>>,
    /// The answer about the traffic has not come yet.
    asks_traffic: Cell<bool>,
    /// Pause or Resume is under way.
    pausing: Cell<bool>,
    /// The device that is being changed.
    changing: RefCell<Option<String>>,
    /// How many dialogs were opened so far.
    opened: Cell<u64>,
    /// The number of the dialog whose change of a folder is under way.
    asked: Cell<Option<u64>>,
    nearby_timer: slint::Timer,
    /// The last answer about the local network.
    nearby: RefCell<BTreeMap<String, Discovered>>,
    asks_nearby: Cell<bool>,
    /// Counts how often that page was opened.
    visit: Cell<u64>,
    /// Where the device of the open dialog comes from.
    origin: Cell<Origin>,
    /// The name and the owner with which the fields were filled.
    names: RefCell<(String, String)>,
    settings: RefCell<settings::Shown>,
    /// The message that waits until no dialog is open.
    late: RefCell<SharedString>,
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

/// The window is a part of `Ui`, so its callbacks hold only weak references.
fn with(ui: &Weak<Ui>, task: impl FnOnce(&Rc<Ui>)) {
    if let Some(ui) = ui.upgrade() {
        task(&ui);
    }
}

/// `AVOSKA_LANGUAGE` instead of the language of the system.
fn choose_language() {
    if let Ok(language) = std::env::var("AVOSKA_LANGUAGE")
        && let Err(error) = slint::select_bundled_translation(&language)
    {
        eprintln!("AVOSKA_LANGUAGE: {error}");
    }
}

fn is_wayland(window: &slint::winit_030::winit::window::Window) -> bool {
    use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    let handle = window.display_handle();
    handle.is_ok_and(|handle| matches!(handle.as_raw(), RawDisplayHandle::Wayland(_)))
}

fn joined(one: &str, two: &str) -> SharedString {
    if one.is_empty() { two.into() } else { format!("{one}\n{two}").into() }
}

impl Ui {
    pub fn new(
        shared: Arc<Shared>,
        commands: Sender<Command>,
        file_commands: Sender<FileCommand>,
        ctl: Sender<Ctl>,
    ) -> Result<Rc<Self>, slint::PlatformError> {
        let ui = Rc::new(Self {
            window: AppWindow::new()?,
            tray: RefCell::default(),
            shared,
            commands,
            file_commands,
            ctl,
            rows: Rows::default(),
            files: Files::default(),
            dialog: RefCell::default(),
            traffic_timer: slint::Timer::default(),
            traffic: Cell::default(),
            asks_traffic: Cell::default(),
            pausing: Cell::default(),
            changing: RefCell::default(),
            opened: Cell::default(),
            asked: Cell::default(),
            nearby_timer: slint::Timer::default(),
            nearby: RefCell::default(),
            asks_nearby: Cell::default(),
            visit: Cell::default(),
            origin: Cell::default(),
            names: RefCell::default(),
            settings: RefCell::default(),
            late: RefCell::default(),
            seen_connect: Cell::default(),
        });
        UI.set(Some(ui.clone()));
        ui.fit_first_window();
        choose_language();
        #[cfg(feature = "e2e-hooks")]
        match std::env::var("AVOSKA_E2E_COLOR_SCHEME").as_deref() {
            Ok("dark") => ui.window.set_color_scheme(slint::language::ColorScheme::Dark),
            Ok("light") => ui.window.set_color_scheme(slint::language::ColorScheme::Light),
            _ => {}
        }
        let data = ui.data();
        data.set_folders(ModelRc::from(ui.rows.folders.clone()));
        data.set_devices(ModelRc::from(ui.rows.devices.clone()));
        data.set_requests(ModelRc::from(ui.rows.requests.clone()));
        data.set_declined(ModelRc::from(ui.rows.declined.clone()));
        data.set_nearby(ModelRc::from(ui.rows.nearby.clone()));
        data.set_history(ModelRc::from(ui.rows.history.clone()));
        data.set_tree(ModelRc::from(ui.files.tree.clone()));
        data.set_app_version(env!("CARGO_PKG_VERSION").into());

        let on = |task: fn(&Ui)| {
            let ui = Rc::downgrade(&ui);
            move || with(&ui, |ui| task(ui))
        };
        data.on_retry(on(Self::retry));
        let weak = Rc::downgrade(&ui);
        data.on_pause(move |action| with(&weak, |ui| ui.pause(action)));
        data.on_cursor_moved(|row, column| {
            statelog::log("cursor", || json!({ "row": row, "column": column }));
        });
        data.on_tab_opened(|tab| statelog::log("tab", || json!({ "tab": format!("{tab:?}") })));
        files::connect(&ui, &data);
        dialogs::connect(&ui, &data);
        devices::connect(&ui, &data);
        shares::connect(&ui, &data);
        issues::connect(&ui, &data);
        settings::connect(&ui, &data);
        let weak = Rc::downgrade(&ui);
        ui.window.window().on_close_requested(move || match weak.upgrade() {
            Some(ui) => ui.close_requested(),
            None => CloseRequestResponse::HideWindow,
        });
        Ok(ui)
    }

    fn data(&self) -> Data<'_> {
        Data::get(&self.window)
    }

    fn strings(&self) -> Strings<'_> {
        Strings::get(&self.window)
    }

    fn text(&self, problem: &Problem) -> SharedString {
        self.strings().invoke_message(problem.what, display::line(&problem.detail).into())
    }

    /// Shows the message in the open dialog, or else in the window, until it is dismissed.
    fn show_problem(&self, problem: &Problem) {
        self.data().set_message(self.text(problem));
    }

    /// Shows a problem that the open dialog has not asked for when the dialog is closed.
    fn show_later(&self, problem: &Problem) {
        if self.dialog.borrow().is_none() {
            return self.show_problem(problem);
        }
        let late = joined(&self.late.take(), &self.text(problem));
        self.late.replace(late);
    }

    fn send(&self, command: Command) {
        // The worker only stops together with the application.
        let _ = self.commands.send(command);
    }

    fn send_files(&self, command: FileCommand) {
        let _ = self.file_commands.send(command);
    }

    fn retry(&self) {
        let _ = self.ctl.send(Ctl::RetryNow);
    }

    /// `action` is what the button in the window or the entry in the tray has said. Nothing
    /// happens when that is out of date or when the last click is still being worked on.
    fn pause(&self, action: PauseAction) {
        let command = match action {
            PauseAction::Pause => Command::Pause,
            PauseAction::Resume => Command::Resume,
            PauseAction::None => return,
        };
        if action != self.shared.state().tray().action {
            self.changed(None);
        } else if !self.pausing.replace(true) {
            self.send(command);
        }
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
        self.window.window().with_winit_window(is_wayland).unwrap_or(false)
    }

    fn close_requested(&self) -> CloseRequestResponse {
        if self.tray_ready() {
            self.shared.set_visible(false);
            self.close_dialog();
            self.follow_traffic(false);
            statelog::log("window", || json!({ "state": "hidden" }));
            CloseRequestResponse::HideWindow
        } else {
            self.close_dialog();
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
        tray.on_pause(|action| post(move |ui| ui.pause(action)));
        tray.on_quit(|| post(|ui| ui.quit()));
        tray.show()?;
        Ok(tray)
    }

    /// After a change of the state that the event thread has not made.
    fn follow_tray(&self) {
        if self.shared.is_tray_new() {
            self.update_tray();
        }
    }

    fn update_tray(&self) {
        let state = self.shared.state().tray();
        if let Some(tray) = &*self.tray.borrow() {
            tray.set_kind(state.kind);
            tray.set_connection(state.conn);
            tray.set_action(state.action);
            let text = |text: &str| shell::menu_text(text).into();
            let changes = state.changes.iter().map(|it| ChangeRow {
                file: text(&it.file),
                device: text(&it.device),
                ..it.clone()
            });
            tray.set_changes(Rc::new(changes.collect::<VecModel<_>>()).into());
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
            Notice::Tray => self.update_tray(),
            Notice::Failed(failure) => {
                let strings = self.strings();
                let items = failure.failed_items.try_into().unwrap_or(i32::MAX);
                self.notify(
                    strings.invoke_folder_problem(failure.folder.into()),
                    strings.invoke_folder_error(failure.error.into(), items),
                );
            }
            Notice::Asked { id, request } => {
                let strings = self.strings();
                self.notify(
                    strings.invoke_asked_title(),
                    strings.invoke_asked_text(request.name.into(), short_id(&id).into()),
                );
            }
            Notice::Offered { device, folder } => {
                let strings = self.strings();
                self.notify(
                    strings.invoke_offered_title(),
                    strings.invoke_offered_text(device.into(), folder.into()),
                );
            }
            Notice::Unreachable(problem) => {
                self.notify(self.strings().invoke_unreachable_title(), self.text(&problem));
            }
            Notice::NotSaved(problem) if self.shared.is_visible() => self.show_problem(&problem),
            Notice::NotSaved(problem) => self.notify("Avoska".into(), self.text(&problem)),
        }
    }

    fn notify(&self, title: SharedString, text: SharedString) {
        if self.shared.state().muted {
            return;
        }
        self.send(Command::Notify { title: title.into(), text: text.into() });
    }

    /// Copies the shared state into the window.
    pub fn refresh(&self) {
        let data = self.data();
        let (connected, connects, syncing) = {
            let state = self.shared.state();
            data.set_connection(state.conn);
            data.set_connection_text(self.text(&state.problem));
            self.update_own_id(&state.my_id);
            data.set_own_name(state.my_name.as_str().into());
            let connected = state.conn == ConnState::Connected;
            let version = if connected { state.version.version.as_str() } else { "" };
            data.set_syncthing_version(version.into());
            let tray = state.tray();
            data.set_pause_action(tray.action);
            self.rows.update(&state, |id| self.files.is_dirty(id));
            data.set_banner(rows::banner(&state));
            if self.is_open(DialogKind::ConnectNear) {
                self.rows.update_nearby(&state.nearby(&self.nearby.borrow()));
            }
            (connected, state.connects, tray.kind == TrayKind::Syncing)
        };
        self.follow_traffic(syncing);
        if connected {
            self.follow_dialog();
            let reconnected = self.seen_connect.replace(connects) != connects;
            self.follow_files(reconnected);
            if reconnected && self.is_open(DialogKind::Settings) {
                // The limits were not known before.
                self.read_settings();
            }
        }
    }

    /// Syncthing reports no rates and no event about them, so this asks, but only while something
    /// is syncing in front of the user.
    fn follow_traffic(&self, syncing: bool) {
        if syncing == self.traffic_timer.running() {
            return;
        }
        if syncing {
            self.ask_traffic();
            let ask = || {
                if let Some(ui) = UI.with_borrow(Clone::clone) {
                    ui.ask_traffic();
                }
            };
            self.traffic_timer.start(slint::TimerMode::Repeated, TRAFFIC_INTERVAL, ask);
        } else {
            self.traffic_timer.stop();
            self.traffic.take();
            self.data().set_has_rates(false);
        }
    }

    fn ask_traffic(&self) {
        if !self.asks_traffic.replace(true) {
            self.send(Command::ReadTraffic);
        }
    }

    fn measured(&self, traffic: Traffic) {
        if !self.traffic_timer.running() {
            return;
        }
        let now = Instant::now();
        let Some((then, before)) = self.traffic.replace(Some((now, traffic))) else { return };
        let seconds = now.duration_since(then).as_secs_f64().max(0.1);
        // The totals start again with Syncthing.
        let rate =
            |now: u64, before: u64| size((now.saturating_sub(before) as f64 / seconds) as u64);
        let data = self.data();
        data.set_rate_in(rate(traffic.in_bytes_total, before.in_bytes_total));
        data.set_rate_out(rate(traffic.out_bytes_total, before.out_bytes_total));
        data.set_has_rates(true);
    }

    pub fn on_reply(&self, reply: Reply) {
        match reply {
            Reply::Browsed { folder, request, entries } => self.browsed(&folder, request, entries),
            Reply::Ignores { folder, selection } => self.selection_loaded(&folder, selection),
            Reply::Applied { folder, selection, error } => self.applied(&folder, selection, error),
            Reply::Paused(done) => {
                self.pausing.set(false);
                statelog::log("paused", || json!({ "ok": done.is_ok() }));
                self.changed(None);
                if let Err(problem) = done {
                    self.show_later(&problem);
                }
            }
            Reply::FolderAdded(done) => self.folder_added(done),
            Reply::FolderChanged { change, done, .. } => self.folder_changed(&change, done),
            Reply::OfferAnswered { offer, answer, done } => {
                self.offer_answered(&offer, &answer, done);
            }
            Reply::Nearby { visit, found } => self.nearby_found(visit, found),
            Reply::IdChecked { text, id } => self.id_checked(&text, id),
            Reply::DeviceChanged { id, change, done } => self.device_changed(&id, &change, done),
            Reply::Traffic(traffic) => {
                self.asks_traffic.set(false);
                if let Some(traffic) = traffic {
                    self.measured(traffic);
                }
            }
            Reply::Conflict { copy, versions } => self.versions_read(&copy, versions),
            Reply::ConflictsDismissed(done) => self.conflicts_hidden(done),
            Reply::Failures { folder, items } => self.failures_read(&folder, items),
            Reply::FolderChecked(done) => self.folder_checked(done),
            Reply::Settings { dialog, settings } => self.settings_read(dialog, &settings),
            Reply::SettingsChanged { settings, saved, problem } => {
                self.settings_changed(&settings, &saved, problem);
            }
        }
    }

    /// After a change of the configuration, which is in the state by now.
    fn changed(&self, problem: Option<Problem>) {
        if self.shared.is_visible() {
            self.refresh();
        }
        if let Some(problem) = problem {
            self.show_problem(&problem);
        }
    }
}
