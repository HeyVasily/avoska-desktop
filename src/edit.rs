//! The only code that changes Syncthing's configuration.
//!
//! A change is a `PATCH` with the changed keys of one folder or device, so everything that this
//! application does not know stays. Two traps: `POST` with an ID that exists replaces the whole
//! object, and `PATCH` replaces arrays and mixes incomplete elements with old ones, so an array
//! has to be sent with every element complete.
//!
//! The API has no versions, so a change that somebody else makes in Syncthing within the round trip
//! of a request from here cannot be ruled out. Nothing is built for that.

use crate::changes::Conflict;
use crate::client::{Client, Session};
use crate::local::Local;
use crate::place;
use crate::problem::{Msg, Problem};
use crate::state::Shared;
use crate::types::Config;
use crate::worker::DeviceRef;
use serde_json::json;
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

mod folders;
pub use folders::*;

/// The path of a folder from the configuration, where `~` is the home directory of Syncthing.
pub fn folder_path(client: &Client, path: &str) -> Result<PathBuf, crate::client::Error> {
    let path = place::cleaned(path);
    if !path.starts_with("~") {
        return Ok(path);
    }
    Ok(place::in_home(&client.system_status()?.tilde, &path))
}

/// Whether one of the directories is the other or lies in it. A relative path in the configuration is
/// not recognised: Syncthing does not tell its working directory.
fn overlap(one: &Path, two: &Path) -> bool {
    one.starts_with(two) || two.starts_with(one)
}

/// The directory that Syncthing uses for the path, with the links in it followed. The part that does
/// not exist keeps its spelling, or loses it where the names of files usually have none.
fn real_path(path: PathBuf) -> PathBuf {
    if !path.is_absolute() {
        return path;
    }
    let mut parts = path.ancestors().filter_map(|it| Some((it, it.canonicalize().ok()?)));
    let real: PathBuf = parts.next().map_or(path.clone(), |(it, real)| {
        real.components().chain(path.components().skip(it.components().count())).collect()
    });
    let ignores_case = cfg!(any(windows, target_os = "macos"));
    if ignores_case { real.to_string_lossy().to_lowercase().into() } else { real }
}

/// Changes the record of the devices that were paused here, then the file.
fn record(
    shared: &Shared,
    local: &mut Local,
    own_id: &str,
    change: impl FnOnce(&mut BTreeSet<String>),
) -> Result<(), Problem> {
    let mut state = shared.state();
    change(state.ours(own_id));
    let all = state.paused_here.clone();
    drop(state);
    local.save(all)
}

/// Pauses the other devices. Each one that is active is written down right before its request, so
/// that `resume` leaves the ones alone that the user had paused in Syncthing, also when this
/// application ends in between.
pub fn pause(shared: &Shared, session: &Session) -> Result<(), Problem> {
    let mut local = shared.local();
    let own_id = &session.own_id;
    let devices = session.config()?.devices.into_iter();
    for device in devices.filter(|it| !it.paused && it.device_id != *own_id) {
        let id = device.device_id;
        let done = record(shared, &mut local, own_id, |ours| ours.extend([id.clone()]))
            .and_then(|()| set_paused(session, &id, true));
        if done.is_err() {
            // It was not paused here. If the file cannot follow, the next load tries it again.
            let _ = record(shared, &mut local, own_id, |ours| ours.retain(|it| *it != id));
            return done;
        }
    }
    Ok(())
}

/// Resumes the devices that `pause` has paused.
pub fn resume(shared: &Shared, session: &Session) -> Result<(), Problem> {
    let mut local = shared.local();
    let devices = session.config()?.devices;
    let ours = shared.state().ours(&session.own_id).clone();
    for device in devices.iter().filter(|it| it.paused && ours.contains(&it.device_id)) {
        set_paused(session, &device.device_id, false)?;
    }
    record(shared, &mut local, &session.own_id, BTreeSet::clear)
}

fn set_paused(client: &Client, device: &str, paused: bool) -> Result<(), Problem> {
    Ok(client.patch_device(device, &json!({ "paused": paused }))?)
}

/// Loads the configuration into the state. A device that was paused here and is active now was
/// resumed by the user in Syncthing: from now on its pause is not ours any more. A resume and a
/// new pause between two loads leave no trace, so that pause counts as ours.
///
/// The record in the state is the one that counts. The returned problem says that the file could
/// not follow it; the next load tries again.
///
/// The lock on the local file is held from the request to the end, so that an older answer never
/// replaces a newer one, and a pause that is under way is not taken for a resume.
pub fn load_config(
    shared: &Shared,
    session: &Session,
) -> Result<Option<Problem>, crate::client::Error> {
    let mut local = shared.local();
    let config = session.config()?;
    let is_paused = |id: &String| config.devices.iter().any(|it| it.device_id == *id && it.paused);
    let saved = record(shared, &mut local, &session.own_id, |ours| ours.retain(is_paused));
    let mut state = shared.state();
    // Else there is a new connection to another Syncthing by now.
    if state.my_id == session.own_id {
        state.set_config(config);
    }
    Ok(saved.err())
}

/// Reads what is new in the history of Syncthing. The problem says that the file of the application
/// could not follow.
pub fn load_changes(
    shared: &Shared,
    session: &Session,
) -> Result<Option<Problem>, crate::client::Error> {
    let since = shared.state().history.last;
    let events = match session.changes(since) {
        Err(error) if !error.is_disconnect() => return Ok(None),
        events => events?,
    };
    let mut local = shared.local();
    let dismissed = {
        let mut state = shared.state();
        let before = state.dismissed.len();
        state.add_changes(&events);
        if state.dismissed.len() == before {
            return Ok(None);
        }
        state.dismissed.clone()
    };
    Ok(local.set_dismissed(dismissed).err())
}

/// The user does not want to see these conflicts any more. The files stay as they are.
pub fn dismiss_conflicts(shared: &Shared, conflicts: &[Conflict]) -> Result<(), Problem> {
    let mut local = shared.local();
    let dismissed = shared.state().with_dismissed(conflicts);
    local.set_dismissed(dismissed)?;
    shared.state().set_dismissed(local.dismissed());
    Ok(())
}

pub fn set_notifications(shared: &Shared, on: bool) -> Result<(), Problem> {
    let mut local = shared.local();
    local.set_notifications(on)?;
    shared.state().muted = !on;
    Ok(())
}

/// New speed limits in KiB/s; None is one that the user has not changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LimitChange {
    pub receive: Option<u32>,
    pub send: Option<u32>,
}

pub fn set_limits(client: &Session, syncthing: &str, limits: &LimitChange) -> Result<(), Problem> {
    same_syncthing(client, syncthing)?;
    let mut change = serde_json::Map::new();
    for (key, value) in [("maxRecvKbps", limits.receive), ("maxSendKbps", limits.send)] {
        change.extend(value.map(|it| (key.to_owned(), it.into())));
    }
    Ok(client.patch_options(&change.into())?)
}

// Other devices

/// Where the ID of a device to connect comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Origin {
    /// The user has entered it or found it in the local network.
    #[default]
    Entered,
    /// The device has asked.
    Request,
    /// It was declined permanently.
    Declined,
}

/// What is to be done with one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceChange {
    /// Connects it, whether it has asked for that or not. Without a name Syncthing takes the one
    /// that the device gives itself. The owner is only for this application.
    Add { origin: Origin, name: String, owner: String },
    /// Changes the name or the owner of a device in the list, or both.
    Edit { name: Option<String>, owner: Option<String> },
    /// Forgets its request until it asks again.
    Dismiss,
    /// Makes Syncthing refuse it.
    Ignore,
    /// Ends the connection and all sharing with it.
    Remove,
}

/// The device is one that the user has seen, perhaps in another Syncthing than the one of now.
/// The returned problem comes from what follows after Syncthing has made the change.
pub fn change_device(
    shared: &Shared,
    client: &Session,
    device: &DeviceRef,
    change: &DeviceChange,
) -> Result<Option<Problem>, Problem> {
    let mut owner_now = None;
    let id = device.id.as_str();
    if client.own_id != device.syncthing {
        return Err(Msg::AnotherSyncthing.into());
    }
    match change {
        DeviceChange::Add { origin, name, owner } => {
            let is_open = match origin {
                Origin::Entered => true,
                Origin::Request => client.pending_devices()?.contains_key(id),
                Origin::Declined => {
                    client.config()?.ignored_devices.iter().any(|it| it.device_id == id)
                }
            };
            // `POST` would replace the device that is there.
            if id == client.own_id || client.device_exists(id)? {
                return Err(Msg::DeviceKnown.into());
            }
            if !is_open {
                return Err(Msg::RequestGone.into());
            }
            // The rest comes from the default device, but not the rights to share folders with this
            // computer and to add devices to it. Syncthing ends the ignoring and the request.
            client.post_device(&json!({
                "deviceID": id, "name": name, "autoAcceptFolders": false, "introducer": false,
            }))?;
            owner_now = Some(owner.as_str());
            let mut state = shared.state();
            if *origin != Origin::Entered || state.requests.contains_key(id) {
                state.accepted.insert(id.to_owned());
            }
        }
        DeviceChange::Edit { name, owner } => {
            if !client.device_exists(id)? {
                return Err(Msg::DeviceGone.into());
            }
            if let Some(name) = name {
                client.patch_device(id, &json!({ "name": name }))?;
            }
            owner_now = owner.as_deref();
        }
        DeviceChange::Dismiss => client.delete_pending_device(id)?,
        DeviceChange::Ignore => ignore_device(client, id)?,
        DeviceChange::Remove => {
            if !client.device_exists(id)? {
                return Err(Msg::DeviceGone.into());
            }
            client.delete_device(id)?;
            owner_now = Some("");
        }
    }
    Ok(owner_now.and_then(|owner| set_owner(shared, id, owner).err()))
}

/// The name stays in the file of this application: Syncthing tells the names in its configuration
/// to other devices.
fn set_owner(shared: &Shared, id: &str, owner: &str) -> Result<(), Problem> {
    let mut local = shared.local();
    local.set_owner(id, owner)?;
    shared.state().owners = local.owners().clone();
    Ok(())
}

/// The list of ignored devices has no address of its own, so this is the only place that writes
/// the whole configuration.
fn ignore_device(client: &Client, id: &str) -> Result<(), Problem> {
    let request = client.pending_devices()?.remove(id);
    let text = client.config_text()?;
    let config: Config = parse(&text)?;
    if config.ignored_devices.iter().any(|it| it.device_id == id) {
        return Ok(());
    }
    // Connected or dismissed somewhere else meanwhile.
    let Some(request) = request.filter(|_| config.devices.iter().all(|it| it.device_id != id))
    else {
        return Err(Msg::RequestGone.into());
    };
    if let Some(folder) = folder_that_would_change(&text)? {
        return Err(Problem::new(Msg::VersioningWouldChange, folder));
    }
    let entry = json!({
        "deviceID": id, "name": request.name, "address": request.address, "time": request.time,
    });
    Ok(client.put_config(&with_ignored_device(&text, &entry)?)?)
}

/// Syncthing reads each folder of a whole configuration over a copy of the default folder. Of all its
/// settings only the parameters of the versioning are a map, so one that the folder does not have
/// would come from there, and with it perhaps a smaller number of versions to keep.
fn folder_that_would_change(text: &str) -> Result<Option<String>, Problem> {
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Versioning {
        params: Option<BTreeMap<String, serde::de::IgnoredAny>>,
    }
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Folder {
        id: String,
        label: String,
        versioning: Versioning,
    }
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Defaults {
        folder: Folder,
    }
    #[derive(serde::Deserialize)]
    struct Whole {
        #[serde(default)]
        defaults: Defaults,
        folders: Option<Vec<Folder>>,
    }
    let whole: Whole = parse(text)?;
    let defaults = whole.defaults.folder.versioning.params.unwrap_or_default();
    let is_changed = |folder: &Folder| {
        let has = |name| folder.versioning.params.as_ref().is_some_and(|it| it.contains_key(name));
        !defaults.keys().all(has)
    };
    let found = whole.folders.unwrap_or_default().into_iter().find(is_changed);
    Ok(found.map(|it| if it.label.is_empty() { it.id } else { it.label }))
}

fn parse<'a, T: serde::Deserialize<'a>>(text: &'a str) -> Result<T, Problem> {
    // The text of the error can have a value of the configuration in it.
    let place =
        |it: serde_json::Error| format!("{:?}, {}:{}", it.classify(), it.line(), it.column());
    serde_json::from_str(text).map_err(|error| Problem::new(Msg::Decode, place(error)))
}

/// The configuration with one more entry in the list. Every other character stays as it is.
fn with_ignored_device(text: &str, entry: &serde_json::Value) -> Result<String, Problem> {
    const KEY: &str = "remoteIgnoredDevices";
    let parts: BTreeMap<String, &RawValue> = parse(text)?;
    let list = parts.get(KEY).ok_or_else(|| Problem::new(Msg::Decode, KEY))?.get();
    let new = match parse::<Option<Vec<&RawValue>>>(list)? {
        Some(old) if !old.is_empty() => {
            // Before the bracket at the end.
            format!("{},{entry}]", list[..list.len() - 1].trim_end())
        }
        _ => format!("[{entry}]"),
    };
    // The value is a part of the text.
    let start = list.as_ptr() as usize - text.as_ptr() as usize;
    Ok([&text[..start], &new, &text[start + list.len()..]].concat())
}

/// Loads who wants to connect and which folders are offered. The lock is held for the same reason
/// as in `load_config`.
pub fn load_requests(shared: &Shared, client: &Session) -> Result<(), crate::client::Error> {
    let _local = shared.local();
    let devices = client.pending_devices()?;
    let folders = client.pending_folders()?;
    let mut state = shared.state();
    if state.my_id == client.own_id {
        state.set_requests(devices);
        state.set_offers(folders);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{overlap, real_path, with_ignored_device};
    use serde_json::json;
    use std::path::{MAIN_SEPARATOR_STR, Path};

    #[test]
    fn ignoring_a_device_changes_nothing_else_in_the_configuration() {
        let entry = json!({ "deviceID": "NEW", "name": "\"new\" я" });
        let new = r#"{"deviceID":"NEW","name":"\"new\" я"}"#;
        // Forms that a parser would not write again in the same way.
        let around = |list: &str| {
            format!(
                "{{\n  \"future\": {{\"b\": 1.50, \"a\": 12345678901234567890123, \"b\": \"\\u044f\"}},\n  \
                 \"remoteIgnoredDevices\": {list},\n  \"remoteIgnoredDevicesToo\": [ ],\"folders\":[] }}\n"
            )
        };
        for (old, expected) in [
            ("[]", format!("[{new}]")),
            ("null", format!("[{new}]")),
            ("[ ]", format!("[{new}]")),
            (
                "[\n {\"deviceID\": \"OLD]\", \"time\":  \"x\"}\n  ]",
                format!("[\n {{\"deviceID\": \"OLD]\", \"time\":  \"x\"}},{new}]"),
            ),
        ] {
            assert_eq!(with_ignored_device(&around(old), &entry), Ok(around(&expected)), "{old}");
        }
        assert!(with_ignored_device("{}", &entry).is_err());
        assert!(with_ignored_device("{\"remoteIgnoredDevices\": {}}", &entry).is_err());
    }

    #[test]
    fn paths_that_stand_for_overlapping_directories_are_found() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sync/photos")).unwrap();
        std::fs::create_dir_all(dir.path().join("far/away")).unwrap();
        let overlaps = |one: &str, two: &str| {
            // The separators of the system, because Windows takes a path with `/` for other text.
            let real = |it: &str| {
                let path = dir.path().join(it.replace('/', MAIN_SEPARATOR_STR));
                real_path(crate::place::cleaned(path.to_str().unwrap()))
            };
            overlap(&real(one), &real(two))
        };
        for (path, expected) in [
            ("sync", true),
            ("sync/", true),
            ("sync/photos", true),
            ("sync/new/deep", true),
            ("", true),
            ("missing/../sync", true),
            ("sync/../far", false),
            ("sync 2", false),
        ] {
            assert_eq!(overlaps("sync", path), expected, "{path}");
        }
        let ignores_case = cfg!(any(windows, target_os = "macos"));
        assert_eq!(overlaps("New", "new/2026"), ignores_case);
        assert_eq!(real_path("relative".into()), Path::new("relative"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("far/away"), dir.path().join("link"))
                .unwrap();
            assert!(overlaps("link/new", "far/away"));
            // The link counts as a name here: this is `sync` and not `far/sync`.
            assert!(overlaps("link/../sync", "sync"));
            assert!(!overlaps("link/../sync", "far"));
        }
    }
}
