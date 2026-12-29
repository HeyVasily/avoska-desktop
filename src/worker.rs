//! Runs the requests of the user one after another. The application has two threads for them: one
//! for the files, where a request can take long, and one for all the rest. Each has its own type of
//! commands, so that all changes of the configuration wait for each other.

use crate::client::Client;
use crate::problem::{Msg, Problem};
use crate::selection::{IgnoreFile, Rules};
use crate::state::Shared;
use crate::types::{BrowseEntry, FolderConfig, Traffic};
use crate::{edit, shell, statelog};
use serde_json::json;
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

pub enum Command {
    /// Pauses all other devices.
    Pause,
    /// Resumes those that `Pause` has paused.
    Resume,
    ReadTraffic,
    AddFolder {
        label: String,
        path: String,
    },
    ReadAutostart,
    SetAutostart(bool),
    Notify {
        title: String,
        text: String,
    },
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
    /// The outcome of Pause or Resume. The state is up to date.
    Paused(Result<(), Problem>),
    FolderAdded(Result<(), Problem>),
    /// None when Syncthing did not answer.
    Traffic(Option<Traffic>),
    Autostart(Result<bool, Problem>),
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

fn client(shared: &Shared) -> Result<Client, Problem> {
    shared.client().ok_or_else(|| Msg::NotConnected.into())
}

pub fn run_files(shared: Arc<Shared>, commands: Receiver<FileCommand>, reply: impl Fn(Reply)) {
    for command in commands {
        match command {
            FileCommand::Browse { folder, prefix, request } => {
                let started = std::time::Instant::now();
                let entries = client(&shared).and_then(|client| {
                    browse(&client, &folder.id, &prefix).map_err(|error| {
                        // Syncthing calls a paused folder unknown.
                        let paused = folder_config(&client, &folder.id).is_ok_and(|it| it.paused);
                        if paused { Msg::FolderPaused.into() } else { error }
                    })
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
                let error = client_with(&shared, &folder)
                    .and_then(|client| {
                        apply(&client, is_windows(&shared), &folder.id, &baseline, &rules)
                    })
                    .err();
                let selection = load(&shared, &folder);
                reply(Reply::Applied { folder, selection, error });
            }
        }
    }
}

pub fn run(
    shared: Arc<Shared>,
    app_name: &str,
    commands: Receiver<Command>,
    reply: impl Fn(Reply),
) {
    for command in commands {
        match command {
            Command::Pause => {
                let change = |client: &Client| edit::pause(&shared, client);
                reply(Reply::Paused(edited(&shared, change)));
            }
            Command::Resume => {
                let change = |client: &Client| edit::resume(&shared, client);
                reply(Reply::Paused(edited(&shared, change)));
            }
            Command::ReadTraffic => {
                let answer = shared.client().and_then(|it| it.connections().ok());
                reply(Reply::Traffic(answer.map(|it| it.total)));
            }
            Command::AddFolder { label, path } => {
                let change = |client: &Client| edit::add_folder(client, &label, &path);
                reply(Reply::FolderAdded(edited(&shared, change)));
            }
            Command::ReadAutostart => reply(Reply::Autostart(system(shell::autostart(app_name)))),
            Command::SetAutostart(on) => {
                reply(Reply::Autostart(system(shell::set_autostart(app_name, on))))
            }
            Command::Notify { title, text } => shell::notify(title, text),
        }
    }
}

fn system<T>(done: Result<T, String>) -> Result<T, Problem> {
    done.map_err(|error| Problem::new(Msg::System, error))
}

/// Changes the configuration and loads it again, so that the reply finds the change in the state.
fn edited(
    shared: &Shared,
    change: impl FnOnce(&Client) -> Result<(), Problem>,
) -> Result<(), Problem> {
    let client = client(shared)?;
    let done = change(&client);
    // Also after a failure: a part of the change can be done. When the file of the application
    // cannot be saved, the event thread tells it: it loads the configuration as well.
    let loaded = edit::load_config(shared, &client).map(drop);
    done.and(loaded.map_err(Problem::from))
}

/// The client, if the folder is still the one that the user has seen.
fn client_with(shared: &Shared, folder: &FolderRef) -> Result<Client, Problem> {
    let client = client(shared)?;
    let is_same = client.system_status()?.my_id == folder.syncthing
        && client.config()?.folders.iter().any(|it| it.id == folder.id && it.path == folder.path);
    if is_same { Ok(client) } else { Err(Problem::new(Msg::FolderReplaced, &folder.path)) }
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
    client_with(shared, folder)
        .and_then(|client| load_selection(&client, is_windows(shared), &folder.id))
        .unwrap_or_else(locked)
}

/// The error says why the ignore file cannot be used.
pub fn load_selection(client: &Client, windows: bool, folder: &str) -> Result<Selection, Problem> {
    let file = read(client, windows, folder)?.1;
    Ok(Selection {
        user_patterns: file.has_user_patterns(),
        block_wins: file.block_wins,
        escape: file.escape,
        rules: file.rules,
        locked: None,
    })
}

fn folder_config(client: &Client, folder: &str) -> Result<FolderConfig, Problem> {
    let found = client.config()?.folders.into_iter().find(|it| it.id == folder);
    found.ok_or_else(|| Msg::FolderGone.into())
}

/// Fails unless the lines of the ignore file are really known.
fn read(
    client: &Client,
    windows: bool,
    folder: &str,
) -> Result<(Vec<String>, IgnoreFile), Problem> {
    let config = folder_config(client, folder)?;
    if config.kind == "receiveencrypted" {
        // Syncthing writes the file of such a folder but never reads it.
        return Err(Msg::EncryptedFolder.into());
    }
    let answer = client.ignores(folder)?;
    if let Some(error) = answer.error.filter(|error| !error.is_empty()) {
        return Err(Problem::new(Msg::IgnoreError, error));
    }
    if answer.ignore.is_none() && answer.expanded.is_none() {
        check_no_ignore_file(client, &config)?;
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
    client: &Client,
    windows: bool,
    folder: &str,
    baseline: &Rules,
    rules: &Rules,
) -> Result<(), Problem> {
    let (old, file) = read(client, windows, folder)?;
    if file.rules != *baseline {
        return Err(Msg::SelectionChanged.into());
    }
    write_checked(client, folder, &old, &file.with_rules(rules))
}

/// Writes the lines and puts the old ones back when Syncthing reports an error in the new ones.
/// Anything else that comes back was not written here and is left alone.
pub fn write_checked(
    client: &Client,
    folder: &str,
    old: &[String],
    new: &[String],
) -> Result<(), Problem> {
    let answer = client.set_ignores(folder, new)?;
    let error = answer.error.filter(|error| !error.is_empty());
    let written = answer.ignore.unwrap_or_default() == new;
    let reason = match error {
        None if written => return Ok(()),
        Some(error) if written => error,
        _ => return Err(Msg::NotConfirmed.into()),
    };
    let restored = client.set_ignores(folder, old)?;
    if restored.ignore.unwrap_or_default() == old {
        Err(Problem::new(Msg::Refused, reason))
    } else {
        Err(Problem::new(Msg::RefusedCheckFile, reason))
    }
}
