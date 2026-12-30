//! Runs the requests of the user one after another. The application has two threads for them: one
//! for the files, where a request can take long, and one for all the rest. Each has its own type of
//! commands, so that all changes of the configuration wait for each other.

use crate::autostart::Login;
use crate::changes::{Conflict, original};
use crate::client::{Client, Session};
use crate::edit::{Answer, DeviceChange, FolderChange, LimitChange, NewFolder};
use crate::problem::{Msg, Problem};
use crate::selection::{IgnoreFile, Rules};
use crate::state::{Offer, Shared};
use crate::types::{
    BrowseEntry, Discovered, FileVersion, FolderConfig, Ignores, ItemFailure, Limits, Traffic,
};
use crate::{edit, shell, statelog};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

/// A folder as the user sees it. With another path or in another Syncthing it is another folder,
/// also when it has the same ID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct FolderRef {
    /// The own ID of the Syncthing.
    pub syncthing: String,
    pub id: String,
    pub path: String,
}

/// A device as the user sees it, whether it is connected or not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceRef {
    /// The own ID of the Syncthing.
    pub syncthing: String,
    pub id: String,
}

/// A folder that another device offers, as the user sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferRef {
    pub device: DeviceRef,
    /// The ID of the folder.
    pub folder: String,
    pub offer: Offer,
    /// It was declined permanently.
    pub declined: bool,
}

pub enum FileCommand {
    Browse {
        folder: FolderRef,
        prefix: String,
        request: u64,
    },
    LoadIgnores {
        folder: FolderRef,
    },
    /// Replaces `baseline`, the rules the user started from, with `rules`.
    Apply {
        folder: FolderRef,
        baseline: Rules,
        rules: Rules,
    },
}

#[derive(Debug)]
pub enum Command {
    /// Pauses all other devices.
    Pause,
    /// Resumes those that `Pause` has paused.
    Resume,
    ReadTraffic,
    /// Adds a folder that no other device has yet.
    AddFolder {
        /// The own ID of the Syncthing for which it was entered.
        syncthing: String,
        new: NewFolder,
    },
    ChangeFolder {
        folder: FolderRef,
        change: FolderChange,
    },
    AnswerOffer {
        offer: OfferRef,
        answer: Answer,
    },
    /// Which devices are in the local network.
    FindNearby {
        visit: u64,
    },
    /// Whether the text is the ID of a device.
    CheckId {
        text: String,
    },
    ChangeDevice {
        device: DeviceRef,
        change: DeviceChange,
    },
    /// Reads both versions of the file. A copy that is not there any more is no conflict.
    ReadConflict {
        copy: Conflict,
    },
    DismissConflicts(Vec<Conflict>),
    /// Which items could not be synced.
    ReadFailures {
        folder: String,
    },
    /// Looks again whether the problem of the folder is over.
    CheckFolder {
        folder: FolderRef,
    },
    /// Corrects the entry for the start at login, if there is one.
    UpdateAutostart,
    ReadSettings {
        /// The number of the dialog that asks.
        dialog: u64,
    },
    ChangeSettings {
        /// The own ID of the Syncthing whose limits were shown.
        syncthing: String,
        change: SettingsChange,
    },
    Notify {
        title: String,
        text: String,
    },
}

/// What the user has changed in the settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsChange {
    pub autostart: Option<bool>,
    pub notifications: Option<bool>,
    pub limits: LimitChange,
}

/// The settings that are not in the state.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub autostart: Result<bool, Problem>,
    /// None when Syncthing did not answer.
    pub limits: Option<Limits>,
}

/// A file and its conflict copy, as they are on this computer. None is one that is not there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Versions {
    pub file: Option<FileVersion>,
    pub copy: Option<FileVersion>,
}

#[derive(Debug)]
pub enum Reply {
    Browsed {
        folder: FolderRef,
        request: u64,
        entries: Result<Vec<BrowseEntry>, Problem>,
    },
    Ignores {
        folder: FolderRef,
        selection: Selection,
    },
    Applied {
        folder: FolderRef,
        selection: Selection,
        error: Option<Problem>,
    },
    /// Nothing was found when Syncthing did not answer.
    Nearby {
        visit: u64,
        found: Option<BTreeMap<String, Discovered>>,
    },
    IdChecked {
        text: String,
        id: Result<String, Problem>,
    },
    /// The state is up to date. A problem in `Ok` came after the change, which is made.
    DeviceChanged {
        id: String,
        change: DeviceChange,
        done: Result<Option<Problem>, Problem>,
    },
    /// The outcome of Pause or Resume. The state is up to date.
    Paused(Result<(), Problem>),
    /// The ID of the new folder. The state is up to date, as for the next two.
    FolderAdded(Result<(String, Option<Problem>), Problem>),
    FolderChanged {
        folder: FolderRef,
        change: FolderChange,
        done: Result<Option<Problem>, Problem>,
    },
    OfferAnswered {
        offer: OfferRef,
        answer: Answer,
        done: Result<Option<Problem>, Problem>,
    },
    /// None when Syncthing did not answer.
    Traffic(Option<Traffic>),
    Conflict {
        copy: Conflict,
        versions: Result<Versions, Problem>,
    },
    ConflictsDismissed(Result<(), Problem>),
    Failures {
        folder: String,
        items: Vec<ItemFailure>,
    },
    FolderChecked(Result<(), Problem>),
    Settings {
        /// Zero when no dialog has asked.
        dialog: u64,
        settings: Settings,
    },
    SettingsChanged {
        settings: Settings,
        /// What was changed before the problem, or all.
        saved: SettingsChange,
        problem: Option<Problem>,
    },
}

/// The saved selection of a folder.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selection {
    pub rules: Rules,
    pub escape: char,
    pub user_patterns: bool,
    /// The user added patterns after the block, which wins over them until the next Apply.
    pub block_wins: bool,
    /// Why the selection cannot be changed.
    pub locked: Option<Problem>,
}

fn session(shared: &Shared) -> Result<Session, Problem> {
    shared.client().ok_or_else(|| Msg::NotConnected.into())
}

pub fn run_files(shared: Arc<Shared>, commands: Receiver<FileCommand>, reply: impl Fn(Reply)) {
    for command in commands {
        match command {
            FileCommand::Browse { folder, prefix, request } => {
                let started = std::time::Instant::now();
                let entries = session(&shared).and_then(|session| {
                    // Syncthing would call a paused folder unknown.
                    if folder_config(&session, &folder)?.paused {
                        return Err(Msg::FolderPaused.into());
                    }
                    browse(&session, &folder.id, &prefix)
                });
                statelog::log("browsed", || {
                    json!({
                        "request": request,
                        "entries": entries.as_ref().map_or(0, Vec::len),
                        "ok": entries.is_ok(),
                        "request_ms": started.elapsed().as_millis() as u64,
                    })
                });
                reply(Reply::Browsed { folder, request, entries });
            }
            FileCommand::LoadIgnores { folder } => {
                let selection = load(&shared, &folder);
                reply(Reply::Ignores { folder, selection });
            }
            FileCommand::Apply { folder, baseline, rules } => {
                let error = session(&shared)
                    .and_then(|it| apply(&it, is_windows(&shared), &folder, &baseline, &rules))
                    .err();
                let selection = load(&shared, &folder);
                reply(Reply::Applied { folder, selection, error });
            }
        }
    }
}

pub fn run(shared: Arc<Shared>, login: &Login, commands: Receiver<Command>, reply: impl Fn(Reply)) {
    for command in commands {
        match command {
            Command::Pause => {
                let change = |session: &Session| edit::pause(&shared, session);
                reply(Reply::Paused(edited(&shared, change)));
            }
            Command::Resume => {
                let change = |session: &Session| edit::resume(&shared, session);
                reply(Reply::Paused(edited(&shared, change)));
            }
            Command::ReadTraffic => {
                let answer = shared.client().and_then(|it| it.connections().ok());
                reply(Reply::Traffic(answer.map(|it| it.total)));
            }
            Command::AddFolder { syncthing, new } => {
                let mut id = String::new();
                let done = changed(&shared, |session| {
                    id = edit::add_folder(session, &syncthing, &new)?;
                    Ok(None)
                });
                reply(Reply::FolderAdded(done.map(|problem| (id, problem))));
            }
            Command::ChangeFolder { folder, change } => {
                let done = changed(&shared, |it| edit::change_folder(it, &folder, &change));
                reply(Reply::FolderChanged { folder, change, done });
            }
            Command::AnswerOffer { offer, answer } => {
                let done = changed(&shared, |it| edit::answer_offer(it, &offer, &answer));
                reply(Reply::OfferAnswered { offer, answer, done });
            }
            Command::FindNearby { visit } => {
                let found = shared.client().and_then(|it| it.discovery().ok());
                reply(Reply::Nearby { visit, found });
            }
            Command::CheckId { text } => {
                let id = check_id(&shared, &text);
                reply(Reply::IdChecked { text, id });
            }
            Command::ChangeDevice { device, change } => {
                let done =
                    changed(&shared, |it| edit::change_device(&shared, it, &device, &change));
                reply(Reply::DeviceChanged { id: device.id, change, done });
            }
            Command::ReadConflict { copy } => {
                let versions = session(&shared).and_then(|it| versions(&it, &copy));
                if versions.as_ref().is_ok_and(|it| it.copy.is_none()) {
                    // The history of Syncthing is short, so the deletion can be missing in it.
                    shared.state().history.conflicts.remove(&copy);
                }
                reply(Reply::Conflict { copy, versions });
            }
            Command::DismissConflicts(conflicts) => {
                reply(Reply::ConflictsDismissed(edit::dismiss_conflicts(&shared, &conflicts)));
            }
            Command::ReadFailures { folder } => {
                let items = shared.client().and_then(|it| it.failures(&folder).ok());
                reply(Reply::Failures { folder, items: items.unwrap_or_default() });
            }
            Command::CheckFolder { folder } => {
                let done = session(&shared).and_then(|it| edit::check_folder(&it, &folder));
                reply(Reply::FolderChecked(done));
            }
            Command::UpdateAutostart => {
                if let Err(error) = login.update() {
                    eprintln!("cannot update the entry for the start at login: {error}");
                }
                reply(Reply::Settings { dialog: 0, settings: settings(&shared, login) });
            }
            Command::ReadSettings { dialog } => {
                reply(Reply::Settings { dialog, settings: settings(&shared, login) });
            }
            Command::ChangeSettings { syncthing, change } => {
                let mut saved = SettingsChange::default();
                let done = change_settings(&shared, login, &syncthing, &change, &mut saved);
                let settings = settings(&shared, login);
                reply(Reply::SettingsChanged { settings, saved, problem: done.err() });
            }
            Command::Notify { title, text } => shell::notify(title, text),
        }
    }
}

fn settings(shared: &Shared, login: &Login) -> Settings {
    Settings {
        autostart: login.is_on().map_err(system),
        limits: shared.client().and_then(|it| it.limits().ok()),
    }
}

/// Stops at the first problem. What needs the network comes first, as it is the most likely to fail.
fn change_settings(
    shared: &Shared,
    login: &Login,
    syncthing: &str,
    change: &SettingsChange,
    saved: &mut SettingsChange,
) -> Result<(), Problem> {
    if change.limits != LimitChange::default() {
        edit::set_limits(&session(shared)?, syncthing, &change.limits)?;
        saved.limits = change.limits.clone();
    }
    if let Some(on) = change.notifications {
        edit::set_notifications(shared, on)?;
        saved.notifications = Some(on);
    }
    if let Some(on) = change.autostart {
        login.switch(on).map_err(system)?;
        saved.autostart = Some(on);
    }
    Ok(())
}

fn versions(client: &Client, copy: &Conflict) -> Result<Versions, Problem> {
    let file = original(&copy.path).unwrap_or_default();
    Ok(Versions {
        file: client.file(&copy.folder, &file)?,
        copy: client.file(&copy.folder, &copy.path)?,
    })
}

/// The ID in its usual form.
fn check_id(shared: &Shared, text: &str) -> Result<String, Problem> {
    let text: String = text.chars().filter(|it| !it.is_whitespace()).collect();
    // The longest form has 63 characters.
    let id = if text.len() > 100 { None } else { session(shared)?.device_id(&text)? };
    id.ok_or_else(|| Msg::NotADeviceId.into())
}

/// Changes a device or a folder and loads the configuration and the requests again, also after a
/// failure. A problem in `Ok` came after the change, which is made.
fn changed(
    shared: &Shared,
    change: impl FnOnce(&Session) -> Result<Option<Problem>, Problem>,
) -> Result<Option<Problem>, Problem> {
    let session = session(shared)?;
    let done = change(&session);
    let loaded =
        edit::load_config(shared, &session).and_then(|_| edit::load_requests(shared, &session));
    let not_loaded = loaded.err().map(|error| Problem { what: Msg::DoneNotLoaded, ..error.into() });
    done.map(|problem| problem.or(not_loaded))
}

fn system(error: std::io::Error) -> Problem {
    Problem::new(Msg::System, error)
}

/// Changes the configuration and loads it again, so that the reply finds the change in the state.
fn edited(
    shared: &Shared,
    change: impl FnOnce(&Session) -> Result<(), Problem>,
) -> Result<(), Problem> {
    let session = session(shared)?;
    let done = change(&session);
    // Also after a failure: a part of the change can be done. When the file of the application
    // cannot be saved, the event thread tells it: it loads the configuration as well.
    let loaded = edit::load_config(shared, &session).map(drop);
    done.and(loaded.map_err(Problem::from))
}

fn is_windows(shared: &Shared) -> bool {
    shared.state().version.os == "windows"
}

/// Directories first, then by name.
pub fn browse(client: &Client, folder: &str, prefix: &str) -> Result<Vec<BrowseEntry>, Problem> {
    let mut entries = client.browse(folder, prefix)?;
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    Ok(entries)
}

fn load(shared: &Shared, folder: &FolderRef) -> Selection {
    let locked = |reason: Problem| Selection { locked: Some(reason), ..Default::default() };
    session(shared)
        .and_then(|session| load_selection(&session, is_windows(shared), folder))
        .unwrap_or_else(locked)
}

/// The error says why the ignore file cannot be used.
pub fn load_selection(
    session: &Session,
    windows: bool,
    folder: &FolderRef,
) -> Result<Selection, Problem> {
    let file = read(session, windows, folder)?.1;
    Ok(Selection {
        user_patterns: file.has_user_patterns(),
        block_wins: file.block_wins,
        escape: file.escape,
        rules: file.rules,
        locked: None,
    })
}

/// The folder, if it is still the one that the user has seen.
fn folder_config(session: &Session, folder: &FolderRef) -> Result<FolderConfig, Problem> {
    let folders = session.config()?.folders.into_iter();
    let found = folders
        .filter(|_| session.own_id == folder.syncthing)
        .find(|it| it.id == folder.id && it.path == folder.path);
    found.ok_or_else(|| Problem::new(Msg::FolderReplaced, &folder.path))
}

/// Fails unless the lines of the ignore file are really known.
fn read(
    session: &Session,
    windows: bool,
    folder: &FolderRef,
) -> Result<(Vec<String>, IgnoreFile), Problem> {
    let config = folder_config(session, folder)?;
    if config.kind == "receiveencrypted" {
        // Syncthing writes the file of such a folder but never reads it.
        return Err(Msg::EncryptedFolder.into());
    }
    let answer = session.ignores(&folder.id)?;
    if let Some(error) = answer.error.filter(|error| !error.is_empty()) {
        return Err(Problem::new(Msg::IgnoreError, error));
    }
    if answer.ignore.is_none() && answer.expanded.is_none() {
        check_no_ignore_file(session, &config)?;
    }
    let lines = answer.ignore.unwrap_or_default();
    let file = IgnoreFile::parse(&lines, windows).map_err(|_| Problem::from(Msg::BlockEdited))?;
    Ok((lines, file))
}

/// Syncthing says that there is no ignore file. It says the same when the whole folder is
/// missing, for example with its disk, and when the file is a link to nowhere. Writing would
/// then create or replace something that nobody has read, so this looks at the disk.
fn check_no_ignore_file(client: &Client, config: &FolderConfig) -> Result<(), Problem> {
    let root = edit::folder_path(client, &config.path)?;
    if root.join(&config.marker_name).symlink_metadata().is_err() {
        return Err(Msg::MarkerMissing.into());
    }
    match root.join(".stignore").symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(Msg::IgnoreUnreadable.into()),
    }
}

pub fn apply(
    session: &Session,
    windows: bool,
    folder: &FolderRef,
    baseline: &Rules,
    rules: &Rules,
) -> Result<(), Problem> {
    let (old, file) = read(session, windows, folder)?;
    if file.rules != *baseline {
        return Err(Msg::SelectionChanged.into());
    }
    write_checked(session, folder, &old, &file.with_rules(rules))
}

/// Writes the lines and puts the old ones back when Syncthing reports an error in the new ones.
/// Anything else that comes back was not written here and is left alone.
pub fn write_checked(
    session: &Session,
    folder: &FolderRef,
    old: &[String],
    new: &[String],
) -> Result<(), Problem> {
    let answer = write(session, folder, new)?;
    let error = answer.error.filter(|error| !error.is_empty());
    let written = answer.ignore.unwrap_or_default() == new;
    let reason = match error {
        None if written => return Ok(()),
        Some(error) if written => error,
        _ => return Err(Msg::NotConfirmed.into()),
    };
    let restored = write(session, folder, old).is_ok_and(|it| it.ignore.unwrap_or_default() == old);
    Err(Problem::new(if restored { Msg::Refused } else { Msg::RefusedCheckFile }, reason))
}

fn write(session: &Session, folder: &FolderRef, lines: &[String]) -> Result<Ignores, Problem> {
    folder_config(session, folder)?;
    Ok(session.set_ignores(&folder.id, lines)?)
}
