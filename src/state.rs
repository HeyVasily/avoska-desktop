//! What the application knows about Syncthing. Pure data: the event thread changes it, the UI
//! thread copies from it, and nobody holds its lock during I/O.

use crate::changes::{Change, Conflict, Dismissed, History};
use crate::client::Session;
use crate::display;
use crate::gen_ui::FolderMode;
pub use crate::gen_ui::{CellLock, CellState, ConnState, PauseAction, RowState, TrayKind};
use crate::gen_ui::{ChangeKind, ChangeRow, When};
use crate::local::{Local, Owners, Paused};
use crate::problem::Problem;
use crate::statelog;
use crate::types::*;
use serde::Deserialize;
use serde_json::json;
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

/// Syncthing's name of the folder type.
pub fn folder_type(mode: FolderMode) -> &'static str {
    match mode {
        FolderMode::SendReceive => "sendreceive",
        FolderMode::SendOnly => "sendonly",
        FolderMode::ReceiveOnly => "receiveonly",
        FolderMode::Encrypted => "receiveencrypted",
    }
}

impl Folder {
    /// A type that this application does not know counts as the usual one, as in Syncthing.
    pub fn mode(&self) -> FolderMode {
        let modes = [FolderMode::SendOnly, FolderMode::ReceiveOnly, FolderMode::Encrypted];
        let known = modes.into_iter().find(|it| folder_type(*it) == self.kind);
        known.unwrap_or(FolderMode::SendReceive)
    }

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

    /// The directory or the marker of the folder is not there, perhaps with its disk.
    pub fn is_missing(&self) -> bool {
        let error = self.status.error.as_str();
        error == "folder path missing" || error.starts_with("folder marker missing")
    }

    /// Whether the folder has a problem, also while Syncthing tries again.
    pub fn is_failing(&self) -> bool {
        self.failing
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

/// Seconds, a heuristic: Syncthing does not say whether the last connection was accepted. A device
/// that does not know this one ends it after one second, and the way there takes a moment too. A
/// refusal over a very slow way looks like a connection, and a real connection that was as short
/// like a refusal, until the next one.
const REFUSED_AFTER: f64 = 3.0;

#[derive(Debug, Clone, Default)]
pub struct Device {
    /// For the window; the short ID when there is none.
    pub name: String,
    /// As Syncthing has it.
    pub given_name: String,
    pub paused: bool,
    pub connected: bool,
    pub introduced_by: String,
    /// Syncthing shares a folder with it only with a password.
    pub untrusted: bool,
    /// As Syncthing writes it; nothing when the device has never accepted a connection.
    pub last_seen: String,
    /// The answer for each folder that is shared with the device.
    pub completion: BTreeMap<String, Completion>,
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
    /// Why this application does not change it.
    pub lock: CellLock,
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
    /// The last ones, the newest first.
    pub changes: Vec<ChangeRow>,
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
    /// Folders that other devices offer, by (folder, device).
    pub offers: BTreeMap<(String, String), Offer>,
    /// Those whose offers Syncthing refuses, because the user has said so.
    pub declined_offers: BTreeMap<(String, String), Offer>,
    /// The directory in which Syncthing would create new folders.
    pub new_folders_in: String,
    /// Unknown devices that want to connect, by their IDs.
    pub requests: BTreeMap<String, Request>,
    /// Devices whose requests Syncthing refuses, because the user has said so.
    pub declined: BTreeMap<String, Request>,
    /// Devices whose connection is an accepted one, from the events. Also those that are not in the
    /// configuration yet, because the event can come first.
    pub answering: BTreeSet<String>,
    /// Devices that were connected here after they had asked, so nothing is left to do on them. Only
    /// for the text about the wait, and only in this run.
    pub accepted: BTreeSet<String>,
    /// The requests that the user was told about in this run of the application, as (own ID of the
    /// Syncthing, device). An entry stays when the request goes away: Syncthing brings a dismissed
    /// one back within a minute, and another Syncthing can be followed by the first one again.
    pub announced: BTreeSet<(String, String)>,
    /// The same for the offers, as (own ID, folder, device). A dismissed one comes back with the next
    /// connection.
    pub announced_offers: BTreeSet<(String, String, String)>,
    /// Whose the devices are; the file of the application has the same.
    pub owners: Owners,
    /// The devices that this application has paused; see `edit`. The file only mirrors this.
    pub paused_here: Paused,
    pub history: History,
    /// The conflicts that the user does not want to see any more, as in the file of the application.
    pub dismissed: Vec<Dismissed>,
    /// The user wants no notifications.
    pub muted: bool,
}

impl AppState {
    /// The devices that the application has paused in the Syncthing with this ID.
    pub fn ours(&mut self, own_id: &str) -> &mut BTreeSet<String> {
        self.paused_here.entry(own_id.to_owned()).or_default()
    }

    /// Nothing that is known about one Syncthing is true for another. The connections are new ones
    /// even in the same: events were missed.
    pub fn set_my_id(&mut self, own_id: &str) {
        self.answering.clear();
        self.history = History::default();
        if self.my_id != own_id {
            self.my_id = own_id.to_owned();
            self.folders.clear();
            self.devices.clear();
            self.offers.clear();
            self.declined_offers.clear();
            self.requests.clear();
            self.declined.clear();
            self.accepted.clear();
        }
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
        let ignored = config.ignored_devices.into_iter();
        self.declined =
            ignored.map(|it| (it.device_id, Request::new(&it.name, &it.address))).collect();
        self.new_folders_in = config.defaults.folder.path;
        self.declined_offers.clear();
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
            entry.given_name = device.name;
            entry.paused = device.paused;
            entry.introduced_by = device.introduced_by;
            entry.untrusted = device.untrusted;
            for folder in device.ignored_folders {
                let offer = Offer { label: folder.label, ..Offer::default() };
                self.declined_offers.insert((folder.id, id.clone()), offer);
            }
            entry
                .completion
                .retain(|folder, _| self.folders.get(folder).is_some_and(|it| it.is_active(&id)));
            self.devices.insert(id, entry);
        }
        self.accepted.retain(|id| self.devices.contains_key(id));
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
            device.connected = connections
                .get(id)
                .is_some_and(|it| it.is_accepted() || it.connected && self.answering.contains(id));
            let statistics = statistics.get(id);
            let seen = statistics.map_or("", |it| it.last_seen.as_str());
            // The start of the Unix time, in any time zone, stands for never.
            let never = seen.starts_with("1970-01-01") || seen.starts_with("1969-12-31");
            let duration = statistics.and_then(|it| it.last_duration);
            let never = never || duration.is_some_and(|it| it < REFUSED_AFTER);
            device.last_seen = if never { String::new() } else { seen.to_owned() };
        }
    }

    /// Takes over new entries of the history.
    pub fn add_changes(&mut self, events: &[Event]) {
        self.history.add(events, self.version.os == "windows", &mut self.dismissed);
    }

    /// All hidden conflicts together with these, as far as they are still there.
    pub fn with_dismissed(&self, conflicts: &[Conflict]) -> Vec<Dismissed> {
        let new = conflicts.iter().filter_map(|it| self.history.conflicts.get_key_value(it));
        let new = new.map(|(copy, seen)| Dismissed { copy: copy.clone(), seen: seen.clone() });
        self.dismissed.iter().cloned().chain(new).collect()
    }

    pub fn set_dismissed(&mut self, dismissed: &[Dismissed]) {
        self.history.conflicts.retain(|copy, _| dismissed.iter().all(|it| it.copy != *copy));
        self.dismissed = dismissed.to_vec();
    }

    pub fn set_offers(&mut self, pending: BTreeMap<String, PendingFolder>) {
        let pairs = |(folder, it): (String, PendingFolder)| {
            let offers = it.offered_by.into_iter();
            offers.map(move |(device, it)| ((folder.clone(), device), Offer::from(&it)))
        };
        self.offers = pending.into_iter().flat_map(pairs).collect();
    }

    pub fn set_requests(&mut self, pending: BTreeMap<String, PendingDevice>) {
        let pending = pending.into_iter();
        self.requests = pending.map(|(id, it)| (id, Request::new(&it.name, &it.address))).collect();
    }

    /// The requests that the user was not told about yet. From now on he was.
    pub fn new_requests(&mut self) -> Vec<(String, Request)> {
        let requests = self.requests.iter();
        requests
            .filter(|(id, _)| self.announced.insert((self.my_id.clone(), (*id).clone())))
            .map(|(id, it)| (id.clone(), it.clone()))
            .collect()
    }

    /// The same for the offers, with the names of the device and the folder.
    pub fn new_offers(&mut self) -> Vec<(String, String)> {
        let offers = self.offers.iter();
        offers
            .filter(|((folder, device), _)| {
                let key = (self.my_id.clone(), folder.clone(), device.clone());
                self.announced_offers.insert(key)
            })
            .map(|((folder, device), offer)| {
                let name = self.devices.get(device).map_or(short_id(device), |it| &it.name);
                (name.to_owned(), offer.name(folder))
            })
            .collect()
    }

    /// The devices of an answer about the local network that could be connected, with an address.
    pub fn nearby(&self, found: &BTreeMap<String, Discovered>) -> Vec<(String, String)> {
        let is_new = |id: &String| *id != self.my_id && !self.devices.contains_key(id);
        let address = |it: &Discovered| {
            // Without the protocol: most have one address for each.
            let first = it.addresses.first().map_or("", String::as_str);
            display::line(first.split_once("://").map_or(first, |(_, address)| address))
        };
        let new = found.iter().filter(|(id, _)| is_new(id));
        new.map(|(id, it)| (id.clone(), address(it))).collect()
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
            "ConfigSaved" | "DevicePaused" | "DeviceResumed" => return Effect::ReloadConfig,
            "PendingFoldersChanged" | "PendingDevicesChanged" => return Effect::ReloadPending,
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
                if event.kind == "DeviceDisconnected" {
                    self.answering.remove(text("id"));
                } else if event.data["deviceName"] != "" {
                    self.answering.insert(text("id").to_owned());
                }
                if let Some(device) = self.devices.get_mut(text("id")) {
                    let was_connected = device.connected;
                    // A device that does not know this one gives no name and hangs up. If it only
                    // has none, the next event comes.
                    device.connected = event.kind == "DeviceConnected"
                        && (was_connected || event.data["deviceName"] != "");
                    if device.connected || was_connected {
                        device.last_seen = event.time.clone();
                    }
                }
            }
            "ClusterConfigReceived" => {
                self.answering.insert(text("device").to_owned());
                if let Some(device) = self.devices.get_mut(text("device")) {
                    device.connected = true;
                    device.last_seen = event.time.clone();
                }
            }
            _ => {}
        }
        Effect::None
    }

    // What the window and the tray show

    /// Rows and columns: devices by owner, then by name, and those with one name always in the same order.
    pub fn sorted_folders(&self) -> Vec<(&String, &Folder)> {
        let mut folders: Vec<_> = self.folders.iter().collect();
        folders.sort_by_cached_key(|(id, folder)| (folder.label.to_lowercase(), *id));
        folders
    }

    pub fn sorted_devices(&self) -> Vec<(&String, &Device)> {
        let mut devices: Vec<_> = self.devices.iter().collect();
        devices.sort_by_cached_key(|(id, device)| {
            // Those without an owner first: they are the own ones.
            let owner = self.owners.get(*id).map(|owner| owner.to_lowercase());
            (owner, device.name.to_lowercase(), *id)
        });
        devices
    }

    pub fn cell(&self, folder: (&String, &Folder), device: (&String, &Device)) -> Cell {
        let ((folder_id, folder), (device_id, device)) = (folder, device);
        let known = device.completion.get(folder_id);
        let is_unknown =
            known.is_none_or(|it| !["valid", "paused", "notSharing"].contains(&&*it.remote_state));
        let offer = self.offers.get(&(folder_id.clone(), device_id.clone()));
        let is_shared = folder.shares.contains_key(device_id);
        let state = if !is_shared {
            if offer.is_some() { CellState::Offered } else { CellState::Off }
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
        let lock = if is_shared && folder.mode() != FolderMode::Encrypted {
            CellLock::None
        } else {
            lock(Some(folder), Some(device), offer)
        };
        Cell {
            state,
            lock,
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
        let has_conflict = self.history.conflicts_in(id).next().is_some();
        match self.sync_state(id, folder) {
            state if state.0 == RowState::Error || !has_conflict => state,
            _ => (RowState::Conflict, 100, ""),
        }
    }

    /// The same without the conflicts, which stop nothing.
    fn sync_state(&self, id: &String, folder: &Folder) -> (RowState, i32, &str) {
        let devices = self.sorted_devices();
        let shares = devices.iter().filter(|(id, _)| folder.shares.contains_key(*id));
        let cells: Vec<_> =
            shares.map(|(at, it)| (it, self.cell((id, folder), (*at, *it)))).collect();
        let missing = folder.status.need_total_items > 0;
        let there = cells.iter().filter(|(_, cell)| cell.is_syncing());
        let state = match folder.state() {
            FolderState::Error => RowState::Error,
            FolderState::Unknown => RowState::Starting,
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
        let rows: Vec<_> = self.folders.iter().map(|(id, it)| self.sync_state(id, it).0).collect();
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
        } else if self.folders.keys().any(|id| self.history.conflicts_in(id).next().is_some()) {
            TrayKind::Conflict
        } else {
            TrayKind::Idle
        };
        let changes = if self.conn == ConnState::Connected { self.last_changes(3) } else { vec![] };
        TrayState { kind, conn: self.conn, action: self.pause_action(), changes }
    }

    /// The last changes of files for the window and the tray.
    pub fn last_changes(&self, count: usize) -> Vec<ChangeRow> {
        self.history.changes.iter().take(count).map(|it| self.change_row(it)).collect()
    }

    fn change_row(&self, change: &Change) -> ChangeRow {
        let (parent, file) = change.path.rsplit_once('/').unwrap_or(("", &change.path));
        // The folder can be gone from the configuration.
        let folder = self.folders.get(&change.folder).map(|it| it.label.clone());
        let folder = folder.unwrap_or_else(|| shown(&change.label, &change.folder));
        let is_by = |id: &String| short_id(id) == change.by;
        let device = match self.devices.iter().find(|(id, _)| is_by(id)) {
            Some((_, device)) => &device.name,
            None if is_by(&self.my_id) => &self.my_name,
            None => "",
        };
        ChangeRow {
            file: display::line(file).into(),
            place: if parent.is_empty() {
                folder
            } else {
                display::line(&format!("{folder}/{parent}"))
            }
            .into(),
            device: device.into(),
            kind: match (change.is_own, change.is_deleted) {
                (true, false) => ChangeKind::ChangedHere,
                (true, true) => ChangeKind::DeletedHere,
                (false, false) => ChangeKind::Received,
                (false, true) => ChangeKind::DeletedThere,
            },
            is_dir: change.is_dir,
            when: when(&change.time),
        }
    }
}

/// A device that is not connected and what it says about itself, made safe to show. The name can be
/// empty, and any device can take any name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    pub name: String,
    pub address: String,
}

impl Request {
    fn new(name: &str, address: &str) -> Self {
        Self { name: display::line(name).trim().to_owned(), address: display::line(address) }
    }
}

/// What a device says about a folder that it offers. The label is the original: it is compared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Offer {
    pub label: String,
    /// The device encrypts what it sends to this one.
    pub receive_encrypted: bool,
    /// The device has only encrypted data and needs the password from this one.
    pub remote_encrypted: bool,
}

impl Offer {
    pub fn is_encrypted(&self) -> bool {
        self.receive_encrypted || self.remote_encrypted
    }

    /// For the window.
    pub fn name(&self, folder: &str) -> String {
        shown(&self.label, folder)
    }
}

impl From<&FolderOffer> for Offer {
    fn from(it: &FolderOffer) -> Self {
        Self {
            label: it.label.clone(),
            receive_encrypted: it.receive_encrypted,
            remote_encrypted: it.remote_encrypted,
        }
    }
}

/// The digits of a time such as `2026-01-02T03:04:05+01:00`. Syncthing runs on this computer, so
/// it is the local time already.
pub fn when(time: &str) -> When {
    let part = |range: std::ops::Range<usize>| time.get(range).unwrap_or_default().into();
    When { year: part(0..4), month: part(5..7), day: part(8..10), time: part(11..16) }
}

/// The first group of a device ID.
pub fn short_id(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}

/// Why the folder cannot be shared with the device, or its offer not accepted. Without a folder it
/// is new here.
pub fn lock(folder: Option<&Folder>, device: Option<&Device>, offer: Option<&Offer>) -> CellLock {
    if folder.is_some_and(|it| it.mode() == FolderMode::Encrypted) {
        CellLock::EncryptedFolder
    } else if folder.is_none() && offer.is_some_and(|it| it.receive_encrypted) {
        CellLock::None
    } else if offer.is_some_and(Offer::is_encrypted) {
        CellLock::EncryptedOffer
    } else if device.is_some_and(|it| it.untrusted) {
        CellLock::UntrustedDevice
    } else {
        CellLock::None
    }
}

/// The name for the window.
fn shown(name: &str, instead: &str) -> String {
    match display::name(name).as_str() {
        "" => display::name(instead),
        name => name.to_owned(),
    }
}

/// Everything the threads share.
#[derive(Default)]
pub struct Shared {
    state: Mutex<AppState>,
    local: Mutex<Local>,
    client: Mutex<Option<Session>>,
    visible: AtomicBool,
    /// What the tray shows.
    tray: Mutex<Option<TrayState>>,
}

impl Shared {
    pub fn new(local: Local) -> Self {
        let state = AppState {
            paused_here: local.paused().clone(),
            owners: local.owners().clone(),
            dismissed: local.dismissed().to_vec(),
            muted: !local.notifications(),
            ..Default::default()
        };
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
    pub fn client(&self) -> Option<Session> {
        self.client.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    pub fn set_client(&self, client: Option<Session>) {
        *self.client.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = client;
    }

    /// Whether the tray has to change since the last call. Whoever changes the state asks.
    pub fn is_tray_new(&self) -> bool {
        let mut shown = self.tray.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let tray = self.state().tray();
        let is_new = shown.as_ref() != Some(&tray);
        if is_new {
            statelog::log("tray", || json!({ "kind": format!("{:?}", tray.kind) }));
            *shown = Some(tray);
        }
        is_new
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
    fn a_request_is_new_once_even_when_it_comes_back() {
        let mut state = state();
        let set = |state: &mut AppState, ids: &[&str]| {
            let pending = ids.iter().map(|id| ((*id).to_owned(), PendingDevice::default()));
            state.set_requests(pending.collect());
            let new = state.new_requests();
            new.into_iter().map(|(id, _)| id).collect::<Vec<_>>()
        };
        assert_eq!(set(&mut state, &["A"]), ["A"]);
        assert_eq!(set(&mut state, &["A", "B"]), ["B"]);
        assert!(set(&mut state, &[]).is_empty());
        assert!(set(&mut state, &["A", "B"]).is_empty());
        let pending = event("PendingDevicesChanged", json!({"removed": []}));
        assert_eq!(state.apply(&pending), Effect::ReloadPending);
    }

    #[test]
    fn a_request_stays_known_while_another_syncthing_runs() {
        let mut state = AppState::default();
        let mut is_new_in = |own_id: &str| {
            state.set_my_id(own_id);
            state.set_requests([("NEW".to_owned(), Default::default())].into());
            !state.new_requests().is_empty()
        };
        assert_eq!(["A", "B", "A", "B"].map(&mut is_new_in), [true, true, false, false]);
    }

    #[test]
    fn nearby_devices_are_those_that_can_be_connected() {
        let state = state();
        let answer = json!({
            "ME": {"addresses": ["tcp://192.0.2.1:22000"]},
            "OTHER12-X": {"addresses": ["tcp://192.0.2.2:22000"]},
            "NEW": {"addresses": ["quic://192.0.2.3:22000", "tcp://192.0.2.3:22000"], "x": 1},
            "SILENT": {"addresses": null},
            "ODD": {"addresses": ["no\nprotocol"]},
        });
        let found = serde_json::from_value(answer).unwrap();
        let expected = [("NEW", "192.0.2.3:22000"), ("ODD", "no protocol"), ("SILENT", "")];
        let nearby = state.nearby(&found);
        let nearby: Vec<_> = nearby.iter().map(|(id, it)| (id.as_str(), it.as_str())).collect();
        assert_eq!(nearby, expected);
    }

    #[test]
    fn devices_are_sorted_by_owner_and_then_by_name() {
        let mut state = AppState::default();
        let device = |id: &str, name: &str| json!({"deviceID": id, "name": name});
        let devices = [device("1", "b"), device("2", "A"), device("3", "c"), device("4", "a")];
        state.set_config(serde_json::from_value(json!({ "devices": devices })).unwrap());
        state.owners = [("2", "mark"), ("4", "Anna")].map(|(id, it)| (id.into(), it.into())).into();
        let order: Vec<_> = state.sorted_devices().iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(order, ["1", "3", "4", "2"]);
    }

    /// The entry in the history of Syncthing about a file in `f`.
    fn disk(kind: &str, action: &str, path: &str, by: &str) -> Event {
        let data = json!({"folder": "f", "label": "old", "action": action, "type": "file",
            "path": path, "modifiedBy": by});
        event(kind, data)
    }

    #[test]
    fn a_conflict_is_shown_and_hides_no_transfer_in_the_tray() {
        const COPY: &str = "a.sync-conflict-20260102-030405-OTHER12.txt";
        let mut state = state();
        state.apply(&changed("idle"));
        state.add_changes(&[disk("RemoteChangeDetected", "modified", COPY, "OTHER12")]);
        assert_eq!((row(&state).0, state.tray().kind), (RowState::Conflict, TrayKind::Conflict));
        state.apply(&changed("syncing"));
        assert_eq!((row(&state).0, state.tray().kind), (RowState::Conflict, TrayKind::Syncing));
        state.apply(&changed("error"));
        assert_eq!((row(&state).0, state.tray().kind), (RowState::Error, TrayKind::Error));
        state.apply(&changed("idle"));
        let copy = Conflict { folder: "f".into(), path: COPY.into() };
        let dismissed = state.with_dismissed(&[copy]);
        state.set_dismissed(&dismissed);
        assert_eq!(state.tray().kind, TrayKind::Idle);
        // After a new connection Syncthing tells of it again.
        state.set_my_id("ME");
        state.add_changes(&[disk("RemoteChangeDetected", "modified", COPY, "OTHER12")]);
        assert!(state.history.conflicts.is_empty());
        let deleted = disk("LocalChangeDetected", "deleted", COPY, "ME");
        state.add_changes(&[Event { time: "2026-01-03".into(), ..deleted }]);
        assert_eq!(state.dismissed, []);
    }

    #[test]
    fn the_last_changes_say_where_and_by_whom() {
        let mut state = state();
        state.my_id = "ME".into();
        state.add_changes(&[
            disk("LocalChangeDetected", "modified", "old.txt", "ME"),
            disk("LocalChangeDetected", "deleted", "in/a\nb.txt", "ME"),
            disk("RemoteChangeDetected", "modified", "x/y/c.txt", "OTHER12"),
            disk("RemoteChangeDetected", "deleted", "d.txt", "UNKNOWN"),
        ]);
        let rows = state.tray().changes;
        let texts: Vec<_> = rows
            .iter()
            .map(|it| (it.file.as_str(), it.place.as_str(), it.device.as_str(), it.kind))
            .collect();
        assert_eq!(
            texts,
            [
                ("d.txt", "Files", "", ChangeKind::DeletedThere),
                ("c.txt", "Files/x/y", "OTHER12", ChangeKind::Received),
                ("a b.txt", "Files/in", "mine", ChangeKind::DeletedHere),
            ]
        );
        state.conn = ConnState::NotRunning;
        assert_eq!(state.tray().changes, []);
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
        for change in ["DevicePaused", "DeviceResumed"] {
            let effect = state.apply(&event(change, json!({"device": "OTHER12-X"})));
            assert_eq!(effect, Effect::ReloadConfig);
        }
        state.devices.get_mut("OTHER12-X").unwrap().paused = true;
        let tray = state.tray();
        assert_eq!((tray.kind, tray.action), (TrayKind::Paused, PauseAction::None));
        state.ours("ME").insert("OTHER12-X".into());
        assert_eq!(state.tray().action, PauseAction::Resume);
        state.conn = ConnState::NotRunning;
        let tray = state.tray();
        assert_eq!((tray.kind, tray.action), (TrayKind::Offline, PauseAction::None));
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
    fn a_device_that_goes_away_leaves_no_advice_behind() {
        let mut state = AppState::default();
        let config = |ids: &[&str]| {
            let devices: Vec<_> = ids.iter().map(|id| json!({ "deviceID": id })).collect();
            serde_json::from_value(json!({ "devices": devices })).unwrap()
        };
        state.set_config(config(&["A", "B"]));
        state.accepted = ["A", "B"].map(Into::into).into();
        state.set_config(config(&["B"]));
        state.set_config(config(&["A", "B"]));
        assert_eq!(state.accepted, ["B"].map(Into::into).into());
    }

    #[test]
    fn a_device_that_connects_before_it_is_known_is_online() {
        let named = json!({"id": "OTHER12-X", "deviceName": "other"});
        for accepted in [
            event("DeviceConnected", named),
            event("ClusterConfigReceived", json!({"device": "OTHER12-X"})),
        ] {
            let mut state = state();
            let config = state.devices.remove("OTHER12-X");
            state.apply(&accepted);
            state.devices.insert("OTHER12-X".into(), config.unwrap());
            // Syncthing counts the first bytes only some time later.
            let load = |state: &mut AppState, connected: bool| {
                let connection = json!({"OTHER12-X": {"connected": connected, "inBytesTotal": 0}});
                state.set_connections(
                    &serde_json::from_value(connection).unwrap(),
                    &BTreeMap::new(),
                );
                state.devices["OTHER12-X"].connected
            };
            assert!(load(&mut state, true));
            assert!(load(&mut state, true), "it stays so when it is loaded again");
            assert!(!load(&mut state, false), "Syncthing says that it has gone");
            // The next connection can be refused.
            state.apply(&event("DeviceDisconnected", json!({"id": "OTHER12-X"})));
            assert!(!load(&mut state, true));
            state.apply(&accepted);
            state.set_my_id("ME");
            assert!(!load(&mut state, true), "from before a restart of Syncthing");
        }
    }

    /// What Syncthing reports while the other device has not accepted this one.
    #[test]
    fn a_refused_connection_is_none() {
        let mut state = state();
        let other = |state: &AppState| {
            let device = &state.devices["OTHER12-X"];
            (device.connected, device.last_seen.clone())
        };
        let connected =
            |name: &str| event("DeviceConnected", json!({"id": "OTHER12-X", "deviceName": name}));
        state.apply(&connected(""));
        assert_eq!(other(&state), (false, String::new()));
        connect(&mut state, "DeviceDisconnected");
        assert_eq!(other(&state), (false, String::new()));

        let now = "2026-01-02T03:04:05Z";
        for (name, bytes, duration, expected) in [
            ("Name", 0, 1.5, (false, "")),
            ("Name", 6, 1.5, (true, "")),
            ("Name", 0, 60.0, (false, now)),
            // It has no name, which says nothing about its connections.
            ("OTHER12", 0, 3600.0, (false, now)),
        ] {
            state.devices.get_mut("OTHER12-X").unwrap().name = name.into();
            let connection = json!({"OTHER12-X": {"connected": true, "inBytesTotal": bytes}});
            let statistics =
                json!({"OTHER12-X": {"lastSeen": now, "lastConnectionDurationS": duration}});
            let connections = serde_json::from_value(connection).unwrap();
            state.set_connections(&connections, &serde_json::from_value(statistics).unwrap());
            assert_eq!(other(&state), (expected.0, expected.1.into()), "{name} {bytes} {duration}");
        }

        // Accepted: it gives its name, or it has none and tells what it shares.
        let shares = event("ClusterConfigReceived", json!({"device": "OTHER12-X"}));
        for accepted in [connected("other"), shares] {
            state.apply(&accepted);
            assert_eq!(other(&state), (true, "2026-01-02".into()));
            connect(&mut state, "DeviceDisconnected");
            assert!(!other(&state).0);
        }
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
            state.devices.get_mut("OTHER12-X").unwrap().name = "Name".into();
            let statistics = json!({"OTHER12-X": {"lastSeen": seen}});
            let statistics = serde_json::from_value(statistics).unwrap();
            state.set_connections(&BTreeMap::new(), &statistics);
            assert_eq!(state.devices["OTHER12-X"].last_seen, expected);
        }
    }
}
