//! What the application knows about Syncthing. Pure data: the event thread changes it, the UI
//! thread copies from it, and nobody holds its lock during I/O.

use crate::client::Client;
use crate::types::*;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Conn {
    #[default]
    Connecting,
    Connected,
    NotFound,
    NotRunning,
    AuthFailed,
    Unsupported,
}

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
    pub devices: Vec<String>,
    pub status: FolderStatus,
    /// Stays set through the retries of a failing folder, so that each failure is reported once.
    failing: bool,
}

impl Folder {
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

    pub fn percent(&self) -> i32 {
        percent(self.status.global_bytes, self.status.need_bytes)
    }

    /// Differs when the content that Syncthing knows has changed.
    pub fn content_stamp(&self) -> (u64, u64) {
        (self.status.global_total_items, self.status.global_bytes)
    }

    pub fn error_text(&self) -> String {
        if self.status.error.is_empty() && self.status.pull_errors > 0 {
            format!("{} items could not be synced", self.status.pull_errors)
        } else {
            self.status.error.clone()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Device {
    pub name: String,
    pub paused: bool,
    pub connected: bool,
    /// Bytes (global, needed) per folder shared with the device.
    completion: BTreeMap<String, (u64, u64)>,
}

impl Device {
    pub fn percent(&self) -> i32 {
        let sums = self.completion.values().fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1));
        percent(sums.0, sums.1)
    }
}

/// Rounded down, so that 100 % means that nothing is missing.
fn percent(global: u64, need: u64) -> i32 {
    if need == 0 || global == 0 {
        return 100;
    }
    (global.saturating_sub(need) as f64 / global as f64 * 100.0) as i32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayKind {
    Offline,
    Idle,
    Syncing,
    Paused,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayState {
    pub kind: TrayKind,
    pub text: String,
    pub paused: bool,
}

/// What the caller has to do after an event was applied.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    ReloadConfig,
    /// The folder has started to fail: its name and the reason, for a notification.
    Failed(String, String),
}

#[derive(Debug, Default)]
pub struct AppState {
    pub conn: Conn,
    pub conn_text: String,
    /// Counts the connections, so that a reconnect is noticed also after the window was hidden.
    pub connects: u64,
    pub my_id: String,
    pub version: SystemVersion,
    pub folders: BTreeMap<String, Folder>,
    pub devices: BTreeMap<String, Device>,
}

impl AppState {
    /// Takes over the configuration and keeps what is known about folders and devices that
    /// are still there. Returns the folders that need a fresh status.
    pub fn set_config(&mut self, config: Config) -> Vec<String> {
        let mut stale = Vec::new();
        let mut old = std::mem::take(&mut self.folders);
        for folder in config.folders {
            let known = old.remove(&folder.id);
            if !folder.paused && known.as_ref().is_none_or(|known| known.paused) {
                stale.push(folder.id.clone());
            }
            let mut entry = known.unwrap_or_default();
            entry.label = if folder.label.is_empty() { folder.id.clone() } else { folder.label };
            entry.path = folder.path;
            entry.paused = folder.paused;
            entry.devices = folder.devices.into_iter().map(|device| device.device_id).collect();
            self.folders.insert(folder.id, entry);
        }
        let mut old = std::mem::take(&mut self.devices);
        for device in config.devices {
            if device.device_id == self.my_id {
                continue;
            }
            let mut entry = old.remove(&device.device_id).unwrap_or_default();
            let short_id = device.device_id.get(..7).unwrap_or_default();
            entry.name = if device.name.is_empty() { short_id.into() } else { device.name };
            entry.paused = device.paused;
            entry.completion.retain(|folder, _| self.folders.contains_key(folder));
            self.devices.insert(device.device_id, entry);
        }
        stale
    }

    pub fn active_folders(&self) -> Vec<String> {
        let active = self.folders.iter().filter(|(_, folder)| !folder.paused);
        active.map(|(id, _)| id.clone()).collect()
    }

    pub fn set_folder_status(&mut self, folder: &str, status: FolderStatus) -> Effect {
        let Some(entry) = self.folders.get_mut(folder) else { return Effect::None };
        entry.status = status;
        Self::folder_changed(entry)
    }

    pub fn set_completion(&mut self, answer: Completion) {
        if let Some(device) = self.devices.get_mut(&answer.device) {
            device.completion.insert(answer.folder, (answer.global_bytes, answer.need_bytes));
        }
    }

    fn folder_changed(folder: &mut Folder) -> Effect {
        match folder.state() {
            FolderState::Error if !folder.failing => {
                folder.failing = true;
                Effect::Failed(folder.label.clone(), folder.error_text())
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
                }
            }
            "DeviceConnected" | "DeviceDisconnected" => {
                if let Some(device) = self.devices.get_mut(text("id")) {
                    device.connected = event.kind == "DeviceConnected";
                }
            }
            "DevicePaused" | "DeviceResumed" => {
                if let Some(device) = self.devices.get_mut(text("device")) {
                    device.paused = event.kind == "DevicePaused";
                }
            }
            _ => {}
        }
        Effect::None
    }

    pub fn tray(&self) -> TrayState {
        let paused = !self.devices.is_empty() && self.devices.values().all(|device| device.paused);
        let any = |state| self.folders.values().any(|folder| folder.state() == state);
        let (kind, text) = if self.conn != Conn::Connected {
            (TrayKind::Offline, conn_label(self.conn))
        } else if any(FolderState::Error) {
            (TrayKind::Error, "a folder has a problem")
        } else if paused {
            (TrayKind::Paused, "paused")
        } else if any(FolderState::Syncing) {
            (TrayKind::Syncing, "syncing")
        } else if self.folders.values().any(|f| !f.paused && f.status.need_total_items > 0) {
            (TrayKind::Idle, "waiting for other devices")
        } else {
            (TrayKind::Idle, "up to date")
        };
        TrayState { kind, text: text.into(), paused }
    }
}

pub fn conn_label(conn: Conn) -> &'static str {
    match conn {
        Conn::Connecting => "connecting",
        Conn::Connected => "connected",
        Conn::NotFound => "Syncthing not found",
        Conn::NotRunning => "Syncthing is not running",
        Conn::AuthFailed => "Syncthing refused the API key",
        Conn::Unsupported => "Syncthing setup not supported",
    }
}

/// Everything the threads share.
#[derive(Default)]
pub struct Shared {
    state: Mutex<AppState>,
    client: Mutex<Option<Client>>,
    visible: AtomicBool,
}

impl Shared {
    /// Never hold the guard across network or file access.
    pub fn state(&self) -> MutexGuard<'_, AppState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
        Event { id: 1, global_id: 1, kind: kind.into(), data }
    }

    fn state() -> AppState {
        let mut state =
            AppState { my_id: "ME".into(), conn: Conn::Connected, ..Default::default() };
        let config = json!({
            "folders": [{"id": "f", "label": "Files", "path": "/f"}],
            "devices": [{"deviceID": "ME"}, {"deviceID": "OTHER12-X", "name": ""}],
        });
        assert_eq!(state.set_config(serde_json::from_value(config).unwrap()), ["f"]);
        state
    }

    fn changed(to: &str) -> Event {
        event("StateChanged", json!({"folder": "f", "to": to, "error": "disk is gone"}))
    }

    #[test]
    fn own_device_is_not_listed_and_unnamed_ones_show_their_id() {
        let state = state();
        assert_eq!(state.devices.len(), 1);
        assert_eq!(state.devices["OTHER12-X"].name, "OTHER12");
    }

    #[test]
    fn a_failing_folder_is_reported_once_until_it_recovers() {
        let mut state = state();
        let failed = Effect::Failed("Files".into(), "disk is gone".into());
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
        let text = "1 items could not be synced".to_owned();
        assert_eq!(state.apply(&idle), Effect::Failed("Files".into(), text));
    }

    #[test]
    fn tray_shows_the_most_important_state() {
        let mut state = state();
        state.apply(&event("StateChanged", json!({"folder": "f", "to": "syncing"})));
        assert_eq!(state.tray().kind, TrayKind::Syncing);
        state.apply(&event("DevicePaused", json!({"device": "OTHER12-X"})));
        let tray = state.tray();
        assert_eq!((tray.kind, tray.paused), (TrayKind::Paused, true));
        state.conn = Conn::NotRunning;
        assert_eq!(state.tray().kind, TrayKind::Offline);
    }

    #[test]
    fn percent_is_100_only_when_nothing_is_missing() {
        assert_eq!(percent(1_000_000, 1), 99);
        assert_eq!(percent(0, 0), 100);
        assert_eq!(percent(100, 100), 0);
    }
}
