//! Runs the requests of the user one after another, so that writes never overlap.

use crate::client::{Client, Error};
use crate::selection::{IgnoreFile, Rules};
use crate::state::Shared;
use crate::types::{BrowseEntry, FolderConfig};
use crate::{shell, statelog};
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
    PauseAll(bool),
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
        entries: Result<Vec<BrowseEntry>, String>,
    },
    Ignores {
        folder: String,
        selection: Selection,
    },
    Applied {
        folder: String,
        selection: Selection,
        error: Option<String>,
    },
    /// The outcome of a request without a place of its own in the window.
    Done(Result<(), String>),
    Autostart(Result<bool, String>),
}

pub const PAUSED: &str = "This folder is paused.";

/// The saved selection of a folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub rules: Rules,
    pub escape: char,
    pub user_patterns: bool,
    /// The user added patterns after the block, which wins over them until the next Apply.
    pub block_wins: bool,
    /// Why the selection cannot be changed.
    pub locked: Option<String>,
}

pub fn run(
    shared: Arc<Shared>,
    app_name: &str,
    commands: Receiver<Command>,
    reply: impl Fn(Reply),
) {
    let client = || shared.client().ok_or_else(|| "Syncthing is not connected".to_owned());
    for command in commands {
        match command {
            Command::Browse { folder, prefix, request } => {
                let started = std::time::Instant::now();
                let entries = client().and_then(|client| {
                    browse(&client, &folder, &prefix).map_err(|error| {
                        // Syncthing calls a paused folder unknown.
                        let paused = folder_config(&client, &folder).is_ok_and(|it| it.paused);
                        if paused { PAUSED.to_owned() } else { error }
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
            Command::PauseAll(paused) => {
                let done = client().and_then(|client| client.set_all_paused(paused).map_err(text));
                reply(Reply::Done(done));
            }
            Command::AddFolder { label, path } => {
                let id = new_folder_id();
                let done =
                    client().and_then(|client| client.add_folder(&id, &label, &path).map_err(text));
                reply(Reply::Done(done));
            }
            Command::ReadAutostart => reply(Reply::Autostart(shell::autostart(app_name))),
            Command::SetAutostart(on) => {
                reply(Reply::Autostart(shell::set_autostart(app_name, on)))
            }
            Command::Notify { title, text } => shell::notify(title, text),
        }
    }
}

fn text(error: Error) -> String {
    error.to_string()
}

fn is_windows(shared: &Shared) -> bool {
    shared.state().version.os == "windows"
}

/// Directories first, then by name.
pub fn browse(client: &Client, folder: &str, prefix: &str) -> Result<Vec<BrowseEntry>, String> {
    let mut entries = client.browse(folder, prefix).map_err(text)?;
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    Ok(entries)
}

fn load(shared: &Shared, folder: &str) -> Selection {
    let locked = |reason: String| Selection { locked: Some(reason), ..Default::default() };
    let Some(client) = shared.client() else {
        return locked("Syncthing is not connected".into());
    };
    load_selection(&client, is_windows(shared), folder).unwrap_or_else(locked)
}

/// The error text says why the ignore file cannot be used.
pub fn load_selection(client: &Client, windows: bool, folder: &str) -> Result<Selection, String> {
    let file = read(client, windows, folder)?.1;
    Ok(Selection {
        user_patterns: file.has_user_patterns(),
        block_wins: file.block_wins,
        escape: file.escape,
        rules: file.rules,
        locked: None,
    })
}

fn folder_config(client: &Client, folder: &str) -> Result<FolderConfig, String> {
    let found = client.config().map_err(text)?.folders.into_iter().find(|it| it.id == folder);
    found.ok_or_else(|| "Syncthing does not have this folder any more.".to_owned())
}

/// Fails unless the lines of the ignore file are really known.
fn read(client: &Client, windows: bool, folder: &str) -> Result<(Vec<String>, IgnoreFile), String> {
    let config = folder_config(client, folder)?;
    if config.kind == "receiveencrypted" {
        // Syncthing writes the file of such a folder but never reads it.
        return Err("This folder holds encrypted data, and Syncthing ignores nothing in it.".into());
    }
    let answer = client.ignores(folder).map_err(text)?;
    if let Some(error) = answer.error.filter(|error| !error.is_empty()) {
        return Err(format!("The ignore file of this folder has an error: {error}"));
    }
    if answer.ignore.is_none() && answer.expanded.is_none() {
        check_no_ignore_file(client, &config)?;
    }
    let lines = answer.ignore.unwrap_or_default();
    let file = IgnoreFile::parse(&lines, windows).map_err(|_| {
        "The block of this application in the ignore file was edited by hand. Remove the block \
         to use the checkboxes again."
            .to_owned()
    })?;
    Ok((lines, file))
}

/// Syncthing says that there is no ignore file. It says the same when the whole folder is
/// missing, for example with its disk, and when the file is a link to nowhere. Writing would
/// then create or replace something that nobody has read, so this looks at the disk.
fn check_no_ignore_file(client: &Client, config: &FolderConfig) -> Result<(), String> {
    let path = config.path.as_str();
    let root = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
            let home = client.system_status().map_err(text)?.tilde;
            std::path::Path::new(&home).join(rest.trim_start_matches(std::path::is_separator))
        }
        _ => path.into(),
    };
    if root.join(&config.marker_name).symlink_metadata().is_err() {
        return Err("The folder or its marker was not found on this computer, so its ignore \
                    file is not known."
            .into());
    }
    match root.join(".stignore").symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err("The folder has an ignore file that Syncthing cannot read.".into()),
    }
}

pub fn apply(
    client: &Client,
    windows: bool,
    folder: &str,
    baseline: &Rules,
    rules: &Rules,
) -> Result<(), String> {
    let (old, file) = read(client, windows, folder)?;
    if file.rules != *baseline {
        return Err("The selection was changed somewhere else and has been loaded again.".into());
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
) -> Result<(), String> {
    let answer = client.set_ignores(folder, new).map_err(text)?;
    let error = answer.error.filter(|error| !error.is_empty());
    let written = answer.ignore.unwrap_or_default() == new;
    let reason = match error {
        None if written => return Ok(()),
        Some(error) if written => error,
        _ => {
            return Err("Syncthing did not confirm the selection, or the ignore file was changed \
                        at the same time. Check the ignore file."
                .into());
        }
    };
    let restored = client.set_ignores(folder, old).map_err(text)?;
    if restored.ignore.unwrap_or_default() == old {
        Err(format!("Syncthing did not accept the selection, nothing was changed: {reason}"))
    } else {
        Err(format!("Syncthing did not accept the selection: {reason}. Check the ignore file."))
    }
}

/// Syncthing replaces a folder when the id exists, so the id has to be a new one.
fn new_folder_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut random = std::hash::RandomState::new().build_hasher().finish();
    let mut id = String::new();
    for at in 0..10 {
        if at == 5 {
            id.push('-');
        }
        id.push(char::from(b"abcdefghijkmnopqrstuvwxyz2345679"[(random % 32) as usize]));
        random /= 32;
    }
    id
}

#[cfg(test)]
mod tests {
    #[test]
    fn folder_ids_look_like_those_of_syncthing_and_differ() {
        let (one, two) = (super::new_folder_id(), super::new_folder_id());
        assert_eq!((one.len(), one.find('-')), (11, Some(5)));
        assert_ne!(one, two);
    }
}
