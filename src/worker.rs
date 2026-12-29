//! Runs the requests of the user one after another. The application has two of these threads: one
//! for the files, where a request can take long, and one for all the rest.

use crate::client::Client;
use crate::problem::{Msg, Problem};
use crate::selection::{IgnoreFile, Rules};
use crate::state::Shared;
use crate::types::{BrowseEntry, FolderConfig, Traffic};
use crate::{edit, shell, statelog};
use serde_json::json;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

pub enum Command {
    Browse {
        folder: String,
        prefix: String,
        request: u64,
    },
    LoadIgnores {
        folder: String,
    },
    /// Replaces `baseline`, the rules the user started from, with `rules`.
    Apply {
        folder: String,
        baseline: Rules,
        rules: Rules,
    },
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
        folder: String,
        request: u64,
        entries: Result<Vec<BrowseEntry>, Problem>,
    },
    Ignores {
        folder: String,
        selection: Selection,
    },
    Applied {
        folder: String,
        selection: Selection,
        error: Option<Problem>,
    },
    /// The outcome of Pause or Resume. The state is up to date.
    Paused(Result<(), Problem>),
    FolderAdded(Result<(), Problem>),
    Traffic(Traffic),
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

pub fn run(
    shared: Arc<Shared>,
    app_name: &str,
    commands: Receiver<Command>,
    reply: impl Fn(Reply),
) {
    let client = || shared.client().ok_or_else(|| Problem::from(Msg::NotConnected));
    for command in commands {
        match command {
            Command::Browse { folder, prefix, request } => {
                let started = std::time::Instant::now();
                let entries = client().and_then(|client| {
                    browse(&client, &folder, &prefix).map_err(|error| {
                        // Syncthing calls a paused folder unknown.
                        let paused = folder_config(&client, &folder).is_ok_and(|it| it.paused);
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
            Command::LoadIgnores { folder } => {
                let selection = load(&shared, &folder);
                reply(Reply::Ignores { folder, selection });
            }
            Command::Apply { folder, baseline, rules } => {
                let error = client()
                    .and_then(|client| {
                        apply(&client, is_windows(&shared), &folder, &baseline, &rules)
                    })
                    .err();
                let selection = load(&shared, &folder);
                reply(Reply::Applied { folder, selection, error });
            }
            Command::Pause => {
                let change = |client: &Client| edit::pause(&shared, client);
                reply(Reply::Paused(client().and_then(|client| edited(&shared, &client, change))));
            }
            Command::Resume => {
                let change = |client: &Client| edit::resume(&shared, client);
                reply(Reply::Paused(client().and_then(|client| edited(&shared, &client, change))));
            }
            Command::ReadTraffic => {
                if let Some(answer) = shared.client().and_then(|it| it.connections().ok()) {
                    reply(Reply::Traffic(answer.total));
                }
            }
            Command::AddFolder { label, path } => {
                let change = |client: &Client| edit::add_folder(client, &label, &path);
                let done = client().and_then(|client| edited(&shared, &client, change));
                reply(Reply::FolderAdded(done));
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
    client: &Client,
    change: impl FnOnce(&Client) -> Result<(), Problem>,
) -> Result<(), Problem> {
    let done = change(client);
    // Also after a failure: a part of the change can be done.
    let loaded = edit::load_config(shared, client);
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

fn load(shared: &Shared, folder: &str) -> Selection {
    let locked = |reason: Problem| Selection { locked: Some(reason), ..Default::default() };
    let Some(client) = shared.client() else {
        return locked(Msg::NotConnected.into());
    };
    load_selection(&client, is_windows(shared), folder).unwrap_or_else(locked)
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
    let path = config.path.as_str();
    let root = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
            let home = client.system_status()?.tilde;
            std::path::Path::new(&home).join(rest.trim_start_matches(std::path::is_separator))
        }
        _ => path.into(),
    };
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
