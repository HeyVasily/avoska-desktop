//! The connection to Syncthing: finds it, loads the whole state, then follows its events.

use crate::client::{Client, Error};
use crate::locate::{Located, Locator};
use crate::state::{Conn, Effect, Shared, TrayState};
use crate::statelog;
use crate::types::Event;
use serde_json::json;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// One fixed list: every different list is a separate buffer in Syncthing until it exits.
const MASK: &str = "StateChanged,FolderSummary,FolderCompletion,FolderErrors,FolderPaused,\
    FolderResumed,DeviceConnected,DeviceDisconnected,DevicePaused,DeviceResumed,ConfigSaved";
const POLL: Duration = Duration::from_secs(60);
const PUSH_INTERVAL: Duration = Duration::from_secs(1);
const BACKOFF: [u64; 5] = [1, 2, 5, 10, 30];

/// Position in the event stream. Ids count per event list, `globalID` per Syncthing run; both
/// start again when Syncthing restarts.
#[derive(Debug, Default, Clone, Copy)]
pub struct Cursor {
    pub id: u64,
    global: u64,
}

impl Cursor {
    pub fn at(newest: Option<&Event>) -> Self {
        newest.map_or_else(Self::default, |event| Self { id: event.id, global: event.global_id })
    }

    /// Moves past the event. False means that events are missing or Syncthing has restarted,
    /// and the state has to be loaded again.
    #[must_use]
    pub fn advance(&mut self, event: &Event) -> bool {
        let follows = event.id == self.id + 1 && event.global_id > self.global;
        *self = Self::at(Some(event));
        follows
    }

    /// After an empty poll: whether the newest event proves that the counting started again.
    pub fn is_ahead_of(&self, newest: Option<&Event>) -> bool {
        newest.map_or(0, |event| event.id) < self.id
    }
}

/// What the event thread tells the UI thread.
#[derive(Debug, Clone)]
pub enum Notice {
    /// The state changed while the window is visible.
    Changed,
    Tray(TrayState),
    Failed {
        title: String,
        text: String,
    },
}

pub enum Ctl {
    /// Do not wait for the next attempt.
    RetryNow,
    Quit,
}

pub struct Watcher {
    shared: Arc<Shared>,
    locator: Locator,
    ctl: Receiver<Ctl>,
    notify: Box<dyn Fn(Notice) + Send>,
    tray: Option<TrayState>,
    last_push: Option<Instant>,
}

impl Watcher {
    pub fn new(
        shared: Arc<Shared>,
        locator: Locator,
        ctl: Receiver<Ctl>,
        notify: Box<dyn Fn(Notice) + Send>,
    ) -> Self {
        Self { shared, locator, ctl, notify, tray: None, last_push: None }
    }

    /// Returns when the application quits.
    pub fn run(mut self) {
        let mut step = 0;
        let mut lost: Option<Instant> = None;
        loop {
            let (conn, text) = match self.attempt() {
                Attempt::Dropped => {
                    lost = Some(Instant::now());
                    step = 0;
                    if self.wait(Duration::from_millis(500)).is_none() {
                        return;
                    }
                    continue;
                }
                Attempt::Failed(conn, text) => (conn, text),
            };
            // A restart of Syncthing takes a moment and is not worth a notification.
            if lost.is_some_and(|since| since.elapsed() > Duration::from_secs(3)) {
                lost = None;
                (self.notify)(Notice::Failed {
                    title: "Syncthing is not reachable".into(),
                    text: text.clone(),
                });
            }
            self.disconnected(conn, text);
            let slow = matches!(conn, Conn::NotFound | Conn::Unsupported);
            let seconds = if slow { 30 } else { BACKOFF[step] };
            step = (step + 1).min(BACKOFF.len() - 1);
            match self.wait(Duration::from_secs(seconds)) {
                None => return,
                Some(true) => step = 0,
                Some(false) => {}
            }
        }
    }

    /// Some(true): a retry was asked for; None: quit.
    fn wait(&self, time: Duration) -> Option<bool> {
        let mut answer = match self.ctl.recv_timeout(time) {
            Ok(Ctl::RetryNow) => true,
            Ok(Ctl::Quit) | Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => false,
        };
        while let Ok(more) = self.ctl.try_recv() {
            match more {
                Ctl::RetryNow => answer = true,
                Ctl::Quit => return None,
            }
        }
        Some(answer)
    }

    fn disconnected(&mut self, conn: Conn, text: String) {
        self.shared.set_client(None);
        let changed = {
            let mut state = self.shared.state();
            let changed = state.conn != conn || state.conn_text != text;
            state.conn = conn;
            state.conn_text = text;
            changed
        };
        if changed {
            statelog::log("connection", || json!({ "state": format!("{conn:?}") }));
            self.publish(true);
        }
    }

    /// Connects and follows the events until the connection breaks.
    fn attempt(&mut self) -> Attempt {
        let mut key_reread = false;
        loop {
            let endpoint = match self.locator.locate() {
                Located::Found(endpoint) => endpoint,
                Located::NotFound(dirs) => {
                    let dirs: Vec<_> = dirs.iter().map(|dir| dir.display().to_string()).collect();
                    let text = format!("No Syncthing configuration in: {}", dirs.join(", "));
                    return Attempt::Failed(Conn::NotFound, text);
                }
                Located::Unsupported(reason) => {
                    return Attempt::Failed(Conn::Unsupported, reason);
                }
            };
            let client = Client::new(&endpoint);
            let error = match self.load(&client) {
                Ok(cursor) => {
                    statelog::log("ready", || {
                        let state = self.shared.state();
                        json!({
                            "port": endpoint.addr.port(),
                            "folders": state.folders.len(),
                            "devices": state.devices.len(),
                        })
                    });
                    self.publish(true);
                    let error = self.follow(&client, cursor);
                    statelog::log("dropped", || json!({ "restart": error.is_none() }));
                    return Attempt::Dropped;
                }
                Err(error) => error,
            };
            if matches!(error, Error::Auth) && !key_reread {
                key_reread = true;
                self.locator.forget();
                continue;
            }
            let conn =
                if matches!(error, Error::Auth) { Conn::AuthFailed } else { Conn::NotRunning };
            return Attempt::Failed(conn, error.to_string());
        }
    }

    /// The subscription comes first and the state second, so nothing in between is missed.
    fn load(&mut self, client: &Client) -> Result<Cursor, Error> {
        let status = client.system_status()?;
        let newest = client.events(MASK, 0, 1, Duration::ZERO)?;
        let cursor = Cursor::at(newest.last());
        let version = client.version()?;
        {
            let mut state = self.shared.state();
            state.my_id = status.my_id;
            state.version = version;
        }
        self.load_config(client, true)?;
        let connections = client.connections()?.connections;
        let pairs: Vec<(String, String)> = {
            let mut state = self.shared.state();
            for (id, device) in &mut state.devices {
                device.connected = connections.get(id).is_some_and(|found| found.connected);
            }
            let folders = state.folders.iter().filter(|(_, folder)| !folder.paused);
            folders
                .flat_map(|(id, folder)| {
                    let known = folder.devices.iter().filter(|id| state.devices.contains_key(*id));
                    known.map(|device| (id.clone(), device.clone()))
                })
                .collect()
        };
        for (folder, device) in pairs {
            match client.completion(&folder, &device) {
                Ok(answer) => self.shared.state().set_completion(answer),
                Err(error) if error.is_disconnect() => return Err(error),
                Err(_) => {}
            }
        }
        self.shared.set_client(Some(client.clone()));
        let mut state = self.shared.state();
        state.conn = Conn::Connected;
        state.connects += 1;
        state.conn_text.clear();
        Ok(cursor)
    }

    /// Loads the configuration and the status of new folders, or of all of them.
    fn load_config(&mut self, client: &Client, all: bool) -> Result<(), Error> {
        let config = client.config()?;
        let folders = {
            let mut state = self.shared.state();
            let new = state.set_config(config);
            if all { state.active_folders() } else { new }
        };
        for folder in folders {
            match client.folder_status(&folder) {
                Ok(status) => {
                    let effect = self.shared.state().set_folder_status(&folder, status);
                    self.report(effect);
                }
                Err(error) if error.is_disconnect() => return Err(error),
                // The folder can be gone or paused again by now; an event will tell.
                Err(_) => {}
            }
        }
        Ok(())
    }

    /// None when Syncthing has restarted or events were lost, else the error.
    fn follow(&mut self, client: &Client, mut cursor: Cursor) -> Option<Error> {
        let mut pending = false;
        loop {
            let wait = if pending { PUSH_INTERVAL } else { POLL };
            let events = match client.events(MASK, cursor.id, 0, wait) {
                Ok(events) => events,
                Err(error) => return Some(error),
            };
            if events.is_empty() && !pending {
                match client.events(MASK, 0, 1, Duration::ZERO) {
                    Ok(newest) if cursor.is_ahead_of(newest.last()) => return None,
                    Ok(_) => {}
                    Err(error) => return Some(error),
                }
            }
            let mut reload = false;
            for event in &events {
                if !cursor.advance(event) {
                    return None;
                }
                let effect = self.shared.state().apply(event);
                reload |= effect == Effect::ReloadConfig;
                self.report(effect);
                log_event(event);
            }
            if reload && let Err(error) = self.load_config(client, false) {
                return Some(error);
            }
            let changed = pending || !events.is_empty();
            pending = changed && !self.publish(false);
        }
    }

    fn report(&self, effect: Effect) {
        if let Effect::Failed(folder, text) = effect {
            (self.notify)(Notice::Failed { title: format!("Problem with {folder}"), text });
        }
    }

    /// Tells the UI what has changed. While the window is hidden this is only the tray state.
    /// False when the update of the window was put off to keep to one per second.
    fn publish(&mut self, now: bool) -> bool {
        let tray = self.shared.state().tray();
        if self.tray.as_ref() != Some(&tray) {
            statelog::log("tray", || json!({ "kind": format!("{:?}", tray.kind) }));
            self.tray = Some(tray.clone());
            (self.notify)(Notice::Tray(tray));
        }
        if !self.shared.is_visible() {
            return true;
        }
        if !now && self.last_push.is_some_and(|last| last.elapsed() < PUSH_INTERVAL) {
            return false;
        }
        self.last_push = Some(Instant::now());
        (self.notify)(Notice::Changed);
        true
    }
}

enum Attempt {
    /// The connection worked and is lost now.
    Dropped,
    Failed(Conn, String),
}

fn log_event(event: &Event) {
    if event.kind == "StateChanged" {
        statelog::log(
            "folder",
            || json!({ "folder": event.data["folder"], "state": event.data["to"] }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: u64, global_id: u64) -> Event {
        Event { id, global_id, kind: String::new(), data: serde_json::Value::Null }
    }

    #[test]
    fn cursor_accepts_only_the_next_event_of_the_same_run() {
        let start = Cursor::at(Some(&event(5, 90)));
        assert!({ start }.advance(&event(6, 95)));
        assert!(!{ start }.advance(&event(8, 95)), "events are missing");
        assert!(!{ start }.advance(&event(6, 40)), "another run of Syncthing");
        assert!(!{ start }.advance(&event(1, 91)), "counting started again");
        assert!(Cursor::default().advance(&event(1, 7)));
    }

    #[test]
    fn empty_poll_after_a_restart() {
        let cursor = Cursor::at(Some(&event(5, 90)));
        assert!(!cursor.is_ahead_of(Some(&event(5, 90))));
        assert!(!cursor.is_ahead_of(Some(&event(6, 91))));
        assert!(cursor.is_ahead_of(Some(&event(2, 3))));
        assert!(cursor.is_ahead_of(None));
        assert!(!Cursor::default().is_ahead_of(None));
    }
}
