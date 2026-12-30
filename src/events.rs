//! The connection to Syncthing: finds it, loads the whole state, then follows its events.

use crate::client::{Client, Error, Session};
use crate::edit;
use crate::locate::{Located, Locator};
use crate::problem::{Msg, Problem};
use crate::state::{ConnState, Effect, Failure, Request, Shared, TrayState};
use crate::statelog;
use crate::types::{Event, SystemVersion};
use serde_json::json;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

/// One fixed list: every different list is a separate buffer in Syncthing until it exits.
const MASK: &str = "StateChanged,FolderSummary,FolderCompletion,FolderErrors,FolderPaused,\
    FolderResumed,DeviceConnected,DeviceDisconnected,DevicePaused,DeviceResumed,ConfigSaved,\
    ClusterConfigReceived,\
    PendingDevicesChanged,PendingFoldersChanged";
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
    Failed(Failure),
    /// A device wants to connect, for the first time in this run.
    Asked {
        id: String,
        request: Request,
    },
    /// The same for a folder. Both names are for the window.
    Offered {
        device: String,
        folder: String,
    },
    Unreachable(Problem),
    /// The file of the application cannot be saved.
    NotSaved(Problem),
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
    /// Why the file could not be saved the last time.
    unsaved: Option<Problem>,
    quit: bool,
}

impl Watcher {
    pub fn new(
        shared: Arc<Shared>,
        locator: Locator,
        ctl: Receiver<Ctl>,
        notify: Box<dyn Fn(Notice) + Send>,
    ) -> Self {
        Self {
            shared,
            locator,
            ctl,
            notify,
            tray: None,
            last_push: None,
            unsaved: None,
            quit: false,
        }
    }

    /// Returns when the application quits.
    pub fn run(mut self) {
        let mut step = 0;
        let mut lost: Option<Instant> = None;
        loop {
            let (conn, problem) = match self.attempt() {
                Attempt::Dropped => {
                    lost = Some(Instant::now());
                    step = 0;
                    if self.wait(Duration::from_millis(500)).is_none() {
                        return;
                    }
                    continue;
                }
                Attempt::Failed(conn, problem) => (conn, problem),
            };
            // A restart of Syncthing takes a moment and is not worth a notification.
            if lost.is_some_and(|since| since.elapsed() > Duration::from_secs(3)) {
                lost = None;
                (self.notify)(Notice::Unreachable(problem.clone()));
            }
            self.disconnected(conn, problem);
            let slow = matches!(conn, ConnState::NotFound | ConnState::Unsupported);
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
        if self.quit {
            return None;
        }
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

    fn disconnected(&mut self, conn: ConnState, problem: Problem) {
        self.shared.set_client(None);
        let changed = {
            let mut state = self.shared.state();
            let changed = state.conn != conn || state.problem != problem;
            state.conn = conn;
            state.problem = problem;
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
                    let problem = Problem::new(Msg::ConfigNotFound, dirs.join(", "));
                    return Attempt::Failed(ConnState::NotFound, problem);
                }
                Located::Unsupported(problem) => {
                    return Attempt::Failed(ConnState::Unsupported, problem);
                }
            };
            let client = Client::new(&endpoint);
            let version = client.version();
            if let Ok(SystemVersion { version, .. }) = &version
                && !is_supported(version)
            {
                let problem = Problem::new(Msg::TooOld, version);
                return Attempt::Failed(ConnState::Unsupported, problem);
            }
            let error = match version.and_then(|version| self.load(client, version)) {
                Ok((session, cursor)) => {
                    statelog::log("ready", || {
                        let state = self.shared.state();
                        json!({
                            "port": endpoint.addr.port(),
                            "folders": state.folders.len(),
                            "devices": state.devices.len(),
                        })
                    });
                    self.publish(true);
                    let error = self.follow(&session, cursor);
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
            let conn = if matches!(error, Error::Auth) {
                ConnState::AuthFailed
            } else {
                ConnState::NotRunning
            };
            return Attempt::Failed(conn, error.into());
        }
    }

    /// The subscription comes first and the state second, so nothing in between is missed.
    fn load(&mut self, client: Client, version: SystemVersion) -> Result<(Session, Cursor), Error> {
        let own_id = client.system_status()?.my_id;
        let session = Session { client, own_id };
        let newest = session.events(MASK, 0, 1, Duration::ZERO)?;
        let cursor = Cursor::at(newest.last());
        {
            let mut state = self.shared.state();
            state.set_my_id(&session.own_id);
            state.version = version;
        }
        self.load_config(&session, true)?;
        self.load_requests(&session)?;
        self.load_changes(&session)?;
        self.shared.set_client(Some(session.clone()));
        let mut state = self.shared.state();
        state.conn = ConnState::Connected;
        state.connects += 1;
        state.problem = Problem::default();
        Ok((session, cursor))
    }

    /// Loads the configuration and what is not known yet about the folders and shares in it, or
    /// everything about them.
    fn load_config(&mut self, client: &Session, all: bool) -> Result<(), Error> {
        let unsaved = edit::load_config(&self.shared, client)?;
        if self.unsaved != unsaved {
            self.unsaved = unsaved;
            if let Some(problem) = self.unsaved.clone() {
                (self.notify)(Notice::NotSaved(problem));
            }
        }
        // The event about the connection of a new device can have come before the device.
        let connections = client.connections()?.connections;
        let statistics = client.device_statistics()?;
        self.shared.state().set_connections(&connections, &statistics);
        self.load_answers(client, all)
    }

    fn load_answers(&self, client: &Client, all: bool) -> Result<(), Error> {
        let folders = self.shared.state().missing_statuses(all);
        for folder in folders {
            if let Some(status) = known(client.folder_status(&folder))? {
                let effect = self.shared.state().set_folder_status(&folder, status);
                self.report(effect);
            }
        }
        let pairs = self.shared.state().missing_completions(all);
        for (folder, device) in pairs {
            if let Some(answer) = known(client.completion(&folder, &device))? {
                self.shared.state().set_completion(answer);
            }
        }
        Ok(())
    }

    fn load_requests(&self, client: &Session) -> Result<(), Error> {
        edit::load_requests(&self.shared, client)?;
        let new = self.shared.state().new_requests();
        for (id, request) in new {
            statelog::log("asked", || json!({ "device": id }));
            (self.notify)(Notice::Asked { id, request });
        }
        let new = self.shared.state().new_offers();
        for (device, folder) in new {
            statelog::log("offered", || json!({}));
            (self.notify)(Notice::Offered { device, folder });
        }
        Ok(())
    }

    fn load_changes(&self, client: &Session) -> Result<(), Error> {
        if let Some(problem) = edit::load_changes(&self.shared, client)? {
            (self.notify)(Notice::NotSaved(problem));
        }
        Ok(())
    }

    /// None when Syncthing has restarted, events were lost or the application quits, else the error.
    fn follow(&mut self, client: &Session, mut cursor: Cursor) -> Option<Error> {
        let mut pending = false;
        loop {
            if self.quits() {
                return None;
            }
            let wait = if pending { PUSH_INTERVAL } else { POLL };
            let events = match client.events(MASK, cursor.id, 0, wait) {
                Ok(events) => events,
                Err(error) => return Some(error),
            };
            if self.quits() {
                return None;
            }
            if events.is_empty() && !pending {
                match client.events(MASK, 0, 1, Duration::ZERO) {
                    Ok(newest) if cursor.is_ahead_of(newest.last()) => return None,
                    Ok(_) => {}
                    Err(error) => return Some(error),
                }
            }
            let (mut reload, mut requests, mut changes) = (false, false, false);
            for event in &events {
                if !cursor.advance(event) {
                    return None;
                }
                let effect = self.shared.state().apply(event);
                reload |= effect == Effect::ReloadConfig;
                requests |= effect == Effect::ReloadPending;
                // A folder that has looked at its files or received some is idle afterwards.
                changes |= event.kind == "StateChanged" && event.data["to"] == "idle";
                self.report(effect);
                log_event(event);
            }
            if reload && let Err(error) = self.load_config(client, false) {
                return Some(error);
            }
            if requests && let Err(error) = self.load_requests(client) {
                return Some(error);
            }
            if changes && let Err(error) = self.load_changes(client) {
                return Some(error);
            }
            let changed = pending || !events.is_empty();
            pending = changed && !self.publish(false);
        }
    }

    /// Connected already, so there is nothing to retry.
    fn quits(&mut self) -> bool {
        self.quit |= loop {
            match self.ctl.try_recv() {
                Ok(Ctl::RetryNow) => {}
                Ok(Ctl::Quit) | Err(TryRecvError::Disconnected) => break true,
                Err(TryRecvError::Empty) => break false,
            }
        };
        self.quit
    }

    fn report(&self, effect: Effect) {
        if let Effect::Failed(failure) = effect {
            (self.notify)(Notice::Failed(failure));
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

/// Only a broken connection is an error. The folder can be gone or paused by now, and then an
/// event will tell.
fn known<T>(answer: Result<T, Error>) -> Result<Option<T>, Error> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(error) if error.is_disconnect() => Err(error),
        Err(_) => Ok(None),
    }
}

enum Attempt {
    /// The connection worked and is lost now.
    Dropped,
    Failed(ConnState, Problem),
}

/// Older versions do not say whether the other device has accepted a folder. A version that
/// cannot be read is a build of a developer.
fn is_supported(version: &str) -> bool {
    let mut parts = version.trim_start_matches('v').split('.').map(|part| part.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) => (major, minor) >= (1, 20),
        _ => true,
    }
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
        Event {
            id,
            global_id,
            kind: String::new(),
            time: String::new(),
            data: serde_json::Value::Null,
        }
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
    fn supported_versions() {
        for (version, supported) in
            [("v1.19.2", false), ("v1.20.0", true), ("v2.2.0-rc.1", true), ("unknown-dev", true)]
        {
            assert_eq!(is_supported(version), supported, "{version}");
        }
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
