//! What the application knows about Syncthing. Pure data: the event thread changes it, the UI
//! thread copies from it, and nobody holds its lock during I/O.

use crate::client::Client;
use crate::display;
pub use crate::gen_ui::{CellState, ConnState, PauseAction, RowState, TrayKind};
use crate::local::{Local, Paused};
use crate::problem::Problem;
use crate::types::*;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

/// What Syncthing itself says about a folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FolderState {
    #[default]
    Unknown,
    Idle,
    Scanning,
    Syncing,
    Paused,
    Error,
}

#[derive(Debug, Clone, Default)]
pub struct Folder {
    pub label: String,
    pub path: String,
    pub paused: bool,
    /// Syncthing's name of the folder type, such as `sendonly`.
    pub kind: String,
    /// The other devices that the folder is shared with.
    pub shares: BTreeMap<String, Share>,
    pub status: FolderStatus,
    /// The status belongs to the running folder, not to the time before a pause.
    fresh: bool,
    /// Stays set through the retries of a failing folder, so that each failure is reported once.
    failing: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Share {
    pub introduced_by: String,
    pub encrypted: bool,
}

impl Folder {
    /// Whether anything can be known about the folder on the device. During a pause it can
    /// change unnoticed.
    fn is_active(&self, device: &str) -> bool {
        !self.paused && self.shares.contains_key(device)
    }

    pub fn state(&self) -> FolderState {
        if self.paused {
            return FolderState::Paused;
        }
        match self.status.state.as_str() {
            "error" => FolderState::Error,
            "scanning" | "scan-waiting" | "cleaning" | "clean-waiting" => FolderState::Scanning,
            "syncing" | "sync-preparing" | "sync-waiting" => FolderState::Syncing,
            "idle" if self.status.pull_errors > 0 => FolderState::Error,
            "idle" => FolderState::Idle,
            _ => FolderState::Unknown,
        }
    }

    pub fn progress(&self) -> Progress {
        Progress {
            global: self.status.global_bytes,
            bytes: self.status.need_bytes,
            items: self.status.need_total_items,
        }
    }

    /// What Syncthing says about a failure, for the window.
    pub fn error(&self) -> String {
        display::line(&self.status.error)
    }

    /// Differs when the content that Syncthing knows has changed.
    pub fn content_stamp(&self) -> (u64, u64) {
        (self.status.global_total_items, self.status.global_bytes)
    }

    fn failure(&self) -> Failure {
        Failure {
            folder: self.label.clone(),
            error: self.error(),
            failed_items: self.status.pull_errors,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Device {
    pub name: String,
    pub paused: bool,
    pub connected: bool,
    pub introduced_by: String,
    /// As Syncthing writes it; nothing when the device was never connected.
    pub last_seen: String,
    /// The answer for each folder that is shared with the device.
    completion: BTreeMap<String, Completion>,
}

impl Device {
    pub fn is_active(&self) -> bool {
        self.connected && !self.paused
    }
}

/// How much of something is missing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    /// The bytes of all of it, and the missing ones.
    pub global: u64,
    pub bytes: u64,
    /// Everything that is left to do: also deletions and empty files, which have no bytes.
    pub items: u64,
}

impl Progress {
    pub fn is_done(&self) -> bool {
        self.bytes == 0 && self.items == 0
    }

    /// 100 only when nothing is left to do.
    pub fn percent(&self) -> i32 {
        if self.is_done() {
            100
        } else if self.bytes == 0 {
            // The number that Syncthing shows for deletions.
            95
        } else {
            let there = self.global.saturating_sub(self.bytes);
            (there as f64 / self.global.max(1) as f64 * 100.0) as i32
        }
    }
}

impl std::iter::Sum for Progress {
    fn sum<I: Iterator<Item = Self>>(parts: I) -> Self {
        parts.fold(Self::default(), |sum, it| Self {
            global: sum.global + it.global,
            bytes: sum.bytes + it.bytes,
            items: sum.items + it.items,
        })
    }
}

/// What is known about one folder on one device.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub state: CellState,
    /// The device says nothing about the folder now, so this is what was known last.
    pub dim: bool,
    /// Of the folder on that device.
    pub progress: Progress,
}

impl Cell {
    /// The device takes part now, and something is missing on it.
    pub fn is_syncing(&self) -> bool {
        self.state == CellState::Shared && !self.dim && !self.progress.is_done()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrayState {
    pub kind: TrayKind,
    pub conn: ConnState,
    pub action: PauseAction,
}

/// A folder has started to fail. For a notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub folder: String,
    /// Without it, items could not be synced.
    pub error: String,
    pub failed_items: u64,
}

/// What the caller has to do after an event was applied.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    ReloadConfig,
    ReloadPending,
    Failed(Failure),
}

#[derive(Debug, Default)]
pub struct AppState {
    pub conn: ConnState,
    pub problem: Problem,
    /// Counts the connections, so that a reconnect is noticed also after the window was hidden.
    pub connects: u64,
    pub my_id: String,
    pub my_name: String,
    pub version: SystemVersion,
    pub folders: BTreeMap<String, Folder>,
    /// All devices but this one.
    pub devices: BTreeMap<String, Device>,
    /// Folders that other devices offer, as (folder, device).
    pub offers: BTreeSet<(String, String)>,
    /// The devices that this application has paused; see `edit`. The file only mirrors this.
    pub paused_here: Paused,
    /// Those of them whose `DevicePaused` has not come yet. An event about a resume that comes
    /// before it is older than the pause.
    pub unconfirmed: BTreeSet<String>,
}

impl AppState {
    /// The devices of this Syncthing that the application has paused.
    pub fn ours(&mut self) -> &mut BTreeSet<String> {
        self.paused_here.entry(self.my_id.clone()).or_default()
    }

    /// Takes over the configuration and keeps what is known about folders and devices that
    /// are still there.
    pub fn set_config(&mut self, config: Config) {
        let mut old = std::mem::take(&mut self.folders);
        for folder in config.folders {
            let mut entry = old.remove(&folder.id).unwrap_or_default();
            entry.label = shown(&folder.label, &folder.id);
            entry.path = folder.path;
            entry.kind = folder.kind;
            entry.paused = folder.paused;
            entry.fresh &= !folder.paused;
            let others = folder.devices.into_iter().filter(|it| it.device_id != self.my_id);
            entry.shares = others
                .map(|it| {
                    let share = Share { introduced_by: it.introduced_by, encrypted: it.encrypted };
                    (it.device_id, share)
                })
                .collect();
            self.folders.insert(folder.id, entry);
        }
        let mut old = std::mem::take(&mut self.devices);
        for device in config.devices {
            let id = device.device_id;
            let name = shown(&device.name, short_id(&id));
            if id == self.my_id {
                self.my_name = name;
                continue;
            }
            let mut entry = old.remove(&id).unwrap_or_default();
            entry.name = name;
            entry.paused = device.paused;
            entry.introduced_by = device.introduced_by;
            entry
                .completion
                .retain(|folder, _| self.folders.get(folder).is_some_and(|it| it.is_active(&id)));
            self.devices.insert(id, entry);
        }
    }

    /// The running folders whose status is not known, or all of them.
    pub fn missing_statuses(&self, all: bool) -> Vec<String> {
        let missing = self.folders.iter().filter(|(_, it)| !it.paused && (all || !it.fresh));
        missing.map(|(id, _)| id.clone()).collect()
    }

    /// The shares of running folders that nothing is known about, or all of them, as
    /// (folder, device).
    pub fn missing_completions(&self, all: bool) -> Vec<(String, String)> {
        let folders = self.folders.iter().filter(|(_, folder)| !folder.paused);
        let pairs = folders.flat_map(|(id, folder)| folder.shares.keys().map(move |it| (id, it)));
        pairs
            .filter(|(folder, device)| {
                self.devices
                    .get(*device)
                    .is_some_and(|it| all || !it.completion.contains_key(*folder))
            })
            .map(|(folder, device)| (folder.clone(), device.clone()))
            .collect()
    }

    pub fn set_folder_status(&mut self, folder: &str, status: FolderStatus) -> Effect {
        let Some(entry) = self.folders.get_mut(folder) else { return Effect::None };
        entry.status = status;
        entry.fresh = !entry.paused;
        Self::folder_changed(entry)
    }

    pub fn set_completion(&mut self, answer: Completion) {
        let is_active = |folder: &Folder| folder.is_active(&answer.device);
        if self.folders.get(&answer.folder).is_some_and(is_active)
            && let Some(device) = self.devices.get_mut(&answer.device)
        {
            device.completion.insert(answer.folder.clone(), answer);
        }
    }

    pub fn set_connections(
        &mut self,
        connections: &BTreeMap<String, Connection>,
        statistics: &BTreeMap<String, DeviceStatistics>,
    ) {
        for (id, device) in &mut self.devices {
            device.connected = connections.get(id).is_some_and(|found| found.connected);
            let seen = statistics.get(id).map_or("", |it| it.last_seen.as_str());
            // The start of the Unix time, in any time zone, stands for never.
            let never = seen.starts_with("1970-01-01") || seen.starts_with("1969-12-31");
            device.last_seen = if never { String::new() } else { seen.to_owned() };
        }
    }

    pub fn set_offers(&mut self, pending: BTreeMap<String, PendingFolder>) {
        let pairs = |(folder, it): (String, PendingFolder)| {
            it.offered_by.into_keys().map(move |device| (folder.clone(), device))
        };
        self.offers = pending.into_iter().flat_map(pairs).collect();
    }

    fn folder_changed(folder: &mut Folder) -> Effect {
        match folder.state() {
            FolderState::Error if !folder.failing => {
                folder.failing = true;
                Effect::Failed(folder.failure())
            }
            FolderState::Idle => {
                folder.failing = false;
                Effect::None
            }
            _ => Effect::None,
        }
    }

    pub fn apply(&mut self, event: &Event) -> Effect {
        let text = |key: &str| event.data[key].as_str().unwrap_or_default();
        match event.kind.as_str() {
            "ConfigSaved" => return Effect::ReloadConfig,
            "PendingFoldersChanged" => return Effect::ReloadPending,
            "StateChanged" => {
                if let Some(folder) = self.folders.get_mut(text("folder")) {
                    folder.status.state = text("to").to_owned();
                    folder.status.error = text("error").to_owned();
                    return Self::folder_changed(folder);
                }
            }
            "FolderSummary" => {
                if let Ok(status) = FolderStatus::deserialize(&event.data["summary"]) {
                    return self.set_folder_status(text("folder"), status);
                }
            }
            "FolderErrors" => {
                if let Some(folder) = self.folders.get_mut(text("folder")) {
                    let errors = event.data["errors"].as_array().map_or(0, Vec::len);
                    folder.status.pull_errors = errors as u64;
                    return Self::folder_changed(folder);
                }
            }
            "FolderCompletion" => {
                if let Ok(completion) = Completion::deserialize(&event.data) {
                    self.set_completion(completion);
                }
            }
            "FolderPaused" | "FolderResumed" => {
                if let Some(folder) = self.folders.get_mut(text("id")) {
                    folder.paused = event.kind == "FolderPaused";
                    folder.fresh = false;
                    for device in self.devices.values_mut() {
                        device.completion.remove(text("id"));
                    }
                }
            }
            "DeviceConnected" | "DeviceDisconnected" => {
                if let Some(device) = self.devices.get_mut(text("id")) {
                    device.connected = event.kind == "DeviceConnected";
                    device.last_seen = event.time.clone();
                }
            }
            "DevicePaused" | "DeviceResumed" => {
                let id = text("device");
                let paused = event.kind == "DevicePaused";
                if let Some(device) = self.devices.get_mut(id) {
                    device.paused = paused;
                }
                let is_older = self.unconfirmed.contains(id);
                if paused {
                    self.unconfirmed.remove(id);
                } else if !is_older {
                    // Whoever pauses the device next, it is not this pause any more.
                    self.ours().remove(id);
                }
            }
            _ => {}
        }
        Effect::None
    }

    // What the window and the tray show

    /// Rows and columns: by name, and those with one name always in the same order.
    pub fn sorted_folders(&self) -> Vec<(&String, &Folder)> {
        let mut folders: Vec<_> = self.folders.iter().collect();
        folders.sort_by_cached_key(|(id, folder)| (folder.label.to_lowercase(), *id));
        folders
    }

    pub fn sorted_devices(&self) -> Vec<(&String, &Device)> {
        let mut devices: Vec<_> = self.devices.iter().collect();
        devices.sort_by_cached_key(|(id, device)| (device.name.to_lowercase(), *id));
        devices
    }

    pub fn cell(&self, folder: (&String, &Folder), device: (&String, &Device)) -> Cell {
        let ((folder_id, folder), (device_id, device)) = (folder, device);
        let known = device.completion.get(folder_id);
        let is_unknown =
            known.is_none_or(|it| !["valid", "paused", "notSharing"].contains(&&*it.remote_state));
        let state = if !folder.shares.contains_key(device_id) {
            if self.offers.contains(&(folder_id.clone(), device_id.clone())) {
                CellState::Offered
            } else {
                CellState::Off
            }
        } else if folder.paused {
            // Syncthing says nothing about it, only that it is shared.
            CellState::Shared
        } else {
            // Without an index from the device it has never shared the folder. With one, the state
            // is unknown only for a moment after each connection; the cell stays dim until then.
            let was_shared = known.is_some_and(|it| it.sequence > 0);
            match known.map_or("", |it| it.remote_state.as_str()) {
                _ if !device.is_active() && was_shared => CellState::Shared,
                _ if !device.is_active() => CellState::WaitingOffline,
                "valid" => CellState::Shared,
                "paused" => CellState::PausedThere,
                "notSharing" => CellState::Waiting,
                _ if was_shared => CellState::Shared,
                _ => CellState::Waiting,
            }
        };
        Cell {
            state,
            dim: folder.paused || !device.is_active() || (state == CellState::Shared && is_unknown),
            progress: known.map_or_else(Progress::default, |it| Progress {
                global: it.global_bytes,
                bytes: it.need_bytes,
                items: it.need_items + it.need_deletes,
            }),
        }
    }

    /// The state of a row, its percentage, and the device that `WaitingDevice` is about.
    pub fn row_state(&self, id: &String, folder: &Folder) -> (RowState, i32, &str) {
        let devices = self.sorted_devices();
        let shares = devices.iter().filter(|(id, _)| folder.shares.contains_key(*id));
        let cells: Vec<_> =
            shares.map(|(at, it)| (it, self.cell((id, folder), (*at, *it)))).collect();
        let missing = folder.status.need_total_items > 0;
        let there = cells.iter().filter(|(_, cell)| cell.is_syncing());
        let state = match folder.state() {
            FolderState::Unknown => RowState::Starting,
            FolderState::Error => RowState::Error,
            FolderState::Paused => RowState::Paused,
            FolderState::Syncing => return (RowState::Syncing, folder.progress().percent(), ""),
            FolderState::Scanning => RowState::Scanning,
            FolderState::Idle if missing && folder.kind == "sendonly" => RowState::Differs,
            FolderState::Idle if missing => {
                let away = cells.iter().find(|(device, _)| !device.is_active());
                match away {
                    Some((device, _)) => return (RowState::WaitingDevice, 100, &device.name),
                    None => RowState::Behind,
                }
            }
            FolderState::Idle => {
                let least = there.map(|(_, cell)| cell.progress.percent()).min();
                let is_waiting = |cell: &Cell| {
                    matches!(cell.state, CellState::Waiting | CellState::WaitingOffline)
                };
                match least {
                    Some(least) => return (RowState::Syncing, least, ""),
                    None if cells.is_empty() => RowState::OnlyHere,
                    None if cells.iter().all(|(_, cell)| is_waiting(cell)) => {
                        RowState::WaitingAnswer
                    }
                    None => RowState::UpToDate,
                }
            }
        };
        (state, 100, "")
    }

    /// Whether no other device takes part because all are paused.
    pub fn all_paused(&self) -> bool {
        !self.devices.is_empty() && self.devices.values().all(|device| device.paused)
    }

    fn pause_action(&self) -> PauseAction {
        if self.conn != ConnState::Connected {
            PauseAction::None
        } else if self.paused_here.get(&self.my_id).is_some_and(|it| !it.is_empty()) {
            PauseAction::Resume
        } else if self.devices.values().any(|device| !device.paused) {
            PauseAction::Pause
        } else {
            // All are paused in Syncthing, where the user can resume them.
            PauseAction::None
        }
    }

    pub fn tray(&self) -> TrayState {
        let rows: Vec<_> = self.folders.iter().map(|(id, it)| self.row_state(id, it).0).collect();
        let kind = if self.conn != ConnState::Connected {
            TrayKind::Offline
        } else if rows.contains(&RowState::Error) {
            TrayKind::Error
        } else if self.all_paused() {
            TrayKind::Paused
        } else if rows.contains(&RowState::Syncing) {
            TrayKind::Syncing
        } else if rows.contains(&RowState::WaitingDevice) || rows.contains(&RowState::Behind) {
            TrayKind::Waiting
        } else {
            TrayKind::Idle
        };
        TrayState { kind, conn: self.conn, action: self.pause_action() }
    }
}

/// The first group of a device ID.
pub fn short_id(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}

/// The name for the window.
fn shown(name: &str, instead: &str) -> String {
    match display::line(name).trim() {
        "" => display::line(instead),
        name => name.to_owned(),
    }
}

/// Everything the threads share.
#[derive(Default)]
pub struct Shared {
    state: Mutex<AppState>,
    local: Mutex<Local>,
    client: Mutex<Option<Client>>,
    visible: AtomicBool,
}

impl Shared {
    pub fn new(local: Local) -> Self {
        let state = AppState { paused_here: local.paused().clone(), ..Default::default() };
        Self { state: Mutex::new(state), local: Mutex::new(local), ..Default::default() }
    }

    /// Never hold the guard across network or file access.
    pub fn state(&self) -> MutexGuard<'_, AppState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Only for `edit`, which holds the guard during requests and takes the one of the state
    /// second. The UI thread must not wait for it.
    pub(crate) fn local(&self) -> MutexGuard<'_, Local> {
        self.local.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The client of the current connection; none while disconnected.
    pub fn client(&self) -> Option<Client> {
        self.client.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    pub fn set_client(&self, client: Option<Client>) {
        *self.client.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = client;
    }

    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::SeqCst)
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(kind: &str, data: serde_json::Value) -> Event {
        Event { id: 1, global_id: 1, kind: kind.into(), time: "2026-01-02".into(), data }
    }

    fn state() -> AppState {
        let mut state =
            AppState { my_id: "ME".into(), conn: ConnState::Connected, ..Default::default() };
        let config = json!({
            "folders": [{"id": "f", "label": "Files", "path": "/f", "devices": [
                {"deviceID": "ME"}, {"deviceID": "OTHER12-X"},
            ]}],
            "devices": [{"deviceID": "ME", "name": "mine"}, {"deviceID": "OTHER12-X", "name": ""}],
        });
        state.set_config(serde_json::from_value(config).unwrap());
        state
    }

    fn changed(to: &str) -> Event {
        event("StateChanged", json!({"folder": "f", "to": to, "error": "disk is gone"}))
    }

    /// Tells the state what the other device says about the folder.
    fn answer(state: &mut AppState, remote: &str, sequence: u64, need: u64) {
        let data = json!({"folder": "f", "device": "OTHER12-X", "remoteState": remote,
            "sequence": sequence, "globalBytes": 100, "needBytes": need});
        state.apply(&event("FolderCompletion", data));
    }

    fn cell(state: &AppState) -> (CellState, bool) {
        let (folders, devices) = (state.sorted_folders(), state.sorted_devices());
        let cell = state.cell(folders[0], devices[0]);
        (cell.state, cell.dim)
    }

    fn row(state: &AppState) -> (RowState, i32, &str) {
        let (id, folder) = state.folders.iter().next().unwrap();
        state.row_state(id, folder)
    }

    fn connect(state: &mut AppState, kind: &str) {
        state.apply(&event(kind, json!({"id": "OTHER12-X"})));
    }

    #[test]
    fn own_device_is_not_listed_and_unnamed_ones_show_their_id() {
        let state = state();
        assert_eq!((state.devices.len(), state.my_name.as_str()), (1, "mine"));
        assert_eq!(state.devices["OTHER12-X"].name, "OTHER12");
        assert_eq!(state.folders["f"].shares.len(), 1);
        assert_eq!(state.missing_statuses(false), ["f"]);
        assert_eq!(state.missing_completions(false), [("f".into(), "OTHER12-X".into())]);
    }

    #[test]
    fn names_from_other_devices_stay_on_one_line() {
        assert_eq!(shown(" two\nlines\u{7} ", "id"), "two lines");
        assert_eq!(shown("\n", "i\u{202e}d"), "id");
    }

    #[test]
    fn a_failing_folder_is_reported_once_until_it_recovers() {
        let mut state = state();
        let failed = Effect::Failed(Failure {
            folder: "Files".into(),
            error: "disk is gone".into(),
            failed_items: 0,
        });
        assert_eq!(state.apply(&changed("error")), failed);
        assert_eq!(state.tray().kind, TrayKind::Error);
        assert_eq!(state.apply(&changed("scanning")), Effect::None);
        assert_eq!(state.apply(&changed("error")), Effect::None);
        assert_eq!(state.apply(&changed("idle")), Effect::None);
        assert_eq!(state.apply(&changed("error")), failed);
    }

    #[test]
    fn pull_errors_count_as_failure_once_the_folder_is_idle() {
        let mut state = state();
        state.apply(&changed("syncing"));
        let errors = json!({"folder": "f", "errors": [{"path": "a", "error": "b"}]});
        assert_eq!(state.apply(&event("FolderErrors", errors)), Effect::None);
        let idle = event("StateChanged", json!({"folder": "f", "to": "idle"}));
        let failure = Failure { folder: "Files".into(), error: String::new(), failed_items: 1 };
        assert_eq!(state.apply(&idle), Effect::Failed(failure));
    }

    #[test]
    fn a_cell_follows_the_answer_of_the_device() {
        let mut state = state();
        assert_eq!(cell(&state), (CellState::WaitingOffline, true));
        connect(&mut state, "DeviceConnected");
        for (remote, sequence, expected) in [
            ("unknown", 0, CellState::Waiting),
            ("notSharing", 0, CellState::Waiting),
            ("valid", 0, CellState::Shared),
            ("paused", 3, CellState::PausedThere),
            ("notSharing", 3, CellState::Waiting),
        ] {
            answer(&mut state, remote, sequence, 0);
            assert_eq!(cell(&state), (expected, false), "{remote} {sequence}");
        }
        // Just connected again: nothing that was known before is taken for a transfer.
        state.apply(&event("StateChanged", json!({"folder": "f", "to": "idle"})));
        answer(&mut state, "unknown", 3, 25);
        assert_eq!(cell(&state), (CellState::Shared, true));
        assert_ne!(row(&state).0, RowState::Syncing);
        assert_eq!(state.tray().kind, TrayKind::Idle);
        answer(&mut state, "valid", 3, 25);
        assert_eq!((cell(&state), row(&state).0), ((CellState::Shared, false), RowState::Syncing));
        connect(&mut state, "DeviceDisconnected");
        assert_eq!(cell(&state), (CellState::Shared, true));
        assert_eq!(state.devices["OTHER12-X"].last_seen, "2026-01-02");

        state.folders.get_mut("f").unwrap().shares.clear();
        assert_eq!(cell(&state).0, CellState::Off);
        let pending = json!({"f": {"offeredBy": {"OTHER12-X": {"label": "x"}}}});
        state.set_offers(serde_json::from_value(pending).unwrap());
        assert_eq!(cell(&state).0, CellState::Offered);
    }

    #[test]
    fn a_row_shows_what_matters_most() {
        let mut state = state();
        assert_eq!(row(&state).0, RowState::Starting);
        state.apply(&event("StateChanged", json!({"folder": "f", "to": "idle"})));
        assert_eq!(row(&state).0, RowState::WaitingAnswer);
        connect(&mut state, "DeviceConnected");
        answer(&mut state, "valid", 1, 0);
        assert_eq!(row(&state).0, RowState::UpToDate);
        answer(&mut state, "valid", 1, 25);
        assert_eq!(row(&state), (RowState::Syncing, 75, ""));
        assert_eq!(state.tray().kind, TrayKind::Syncing);

        state.folders.get_mut("f").unwrap().status.need_total_items = 1;
        assert_eq!(row(&state).0, RowState::Behind);
        connect(&mut state, "DeviceDisconnected");
        assert_eq!(row(&state), (RowState::WaitingDevice, 100, "OTHER12"));
        assert_eq!(state.tray().kind, TrayKind::Waiting);
        state.folders.get_mut("f").unwrap().kind = "sendonly".into();
        assert_eq!(row(&state).0, RowState::Differs);
        state.apply(&event("StateChanged", json!({"folder": "f", "to": "scanning"})));
        assert_eq!(row(&state).0, RowState::Scanning);
        state.apply(&event("FolderPaused", json!({"id": "f"})));
        assert_eq!(row(&state).0, RowState::Paused);
        assert_eq!(cell(&state), (CellState::Shared, true));
    }

    #[test]
    fn a_folder_is_asked_again_after_a_pause() {
        let mut state = state();
        state.set_folder_status("f", FolderStatus::default());
        assert!(state.missing_statuses(false).is_empty());
        let config = |paused: bool| {
            let config = json!({"folders": [{"id": "f", "paused": paused}]});
            serde_json::from_value(config).unwrap()
        };
        state.set_config(config(true));
        assert!(state.missing_statuses(false).is_empty(), "Syncthing has no answer for it");
        state.set_config(config(false));
        assert_eq!(state.missing_statuses(false), ["f"]);
    }

    #[test]
    fn only_a_pause_from_here_can_be_resumed_here() {
        let mut state = state();
        assert_eq!(state.tray().action, PauseAction::Pause);
        state.apply(&event("DevicePaused", json!({"device": "OTHER12-X"})));
        let tray = state.tray();
        assert_eq!((tray.kind, tray.action), (TrayKind::Paused, PauseAction::None));
        state.ours().insert("OTHER12-X".into());
        assert_eq!(state.tray().action, PauseAction::Resume);
        state.conn = ConnState::NotRunning;
        let tray = state.tray();
        assert_eq!((tray.kind, tray.action), (TrayKind::Offline, PauseAction::None));
    }

    #[test]
    fn a_resume_ends_the_pause_from_here() {
        let mut state = state();
        let device = |kind| event(kind, json!({"device": "OTHER12-X"}));
        // The resume is older than the pause from here, whose own event comes after it.
        state.ours().insert("OTHER12-X".into());
        state.unconfirmed.insert("OTHER12-X".into());
        state.apply(&device("DeviceResumed"));
        state.apply(&device("DevicePaused"));
        assert_eq!(state.tray().action, PauseAction::Resume);
        // Now the user resumes and pauses it in Syncthing.
        state.apply(&device("DeviceResumed"));
        state.apply(&device("DevicePaused"));
        assert_eq!(state.tray().action, PauseAction::None);
    }

    #[test]
    fn a_pause_of_the_folder_ends_what_was_known_on_other_devices() {
        let mut state = state();
        connect(&mut state, "DeviceConnected");
        state.set_folder_status("f", FolderStatus::default());
        answer(&mut state, "valid", 3, 25);
        assert!(state.missing_completions(false).is_empty());
        // Both before the configuration is loaded again, and an answer from before the end.
        state.apply(&event("FolderPaused", json!({"id": "f"})));
        answer(&mut state, "valid", 3, 25);
        state.apply(&event("FolderResumed", json!({"id": "f"})));
        assert_eq!(state.missing_completions(false).len(), 1);
        assert_eq!(state.missing_statuses(false), ["f"]);

        state.folders.get_mut("f").unwrap().shares.clear();
        answer(&mut state, "valid", 3, 25);
        assert!(state.devices["OTHER12-X"].completion.is_empty(), "it is not shared any more");
    }

    #[test]
    fn progress_is_100_only_when_nothing_is_left() {
        let percent = |global, bytes, items| Progress { global, bytes, items }.percent();
        assert_eq!(percent(1_000_000, 1, 1), 99);
        assert_eq!(percent(0, 0, 0), 100);
        assert_eq!(percent(100, 100, 1), 0);
        assert_eq!(percent(100, 0, 3), 95);
        assert_eq!(percent(0, 0, 1), 95);
    }

    #[test]
    fn deletions_and_empty_files_are_not_up_to_date() {
        for missing in ["needDeletes", "needItems"] {
            let mut state = state();
            connect(&mut state, "DeviceConnected");
            state.apply(&event("StateChanged", json!({"folder": "f", "to": "idle"})));
            let data = json!({"folder": "f", "device": "OTHER12-X", "remoteState": "valid",
                "sequence": 1, "globalBytes": 100, "needBytes": 0, missing: 2});
            state.apply(&event("FolderCompletion", data));
            assert_eq!(row(&state), (RowState::Syncing, 95, ""), "{missing}");
        }
    }

    #[test]
    fn a_device_that_was_never_connected_has_no_time() {
        let mut state = state();
        for (seen, expected) in
            [("1970-01-01T01:00:00+01:00", ""), ("2026-01-02T03:04:05Z", "2026-01-02T03:04:05Z")]
        {
            let statistics = json!({"OTHER12-X": {"lastSeen": seen}});
            let statistics = serde_json::from_value(statistics).unwrap();
            state.set_connections(&BTreeMap::new(), &statistics);
            assert_eq!(state.devices["OTHER12-X"].last_seen, expected);
        }
    }
}
