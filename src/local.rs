//! What this application remembers itself: which devices it has paused. All other settings are
//! Syncthing's.

use crate::problem::{Msg, Problem};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Data {
    version: u32,
    /// The devices that were paused here and are paused since, for each Syncthing by its own ID.
    #[serde(default)]
    paused: BTreeMap<String, BTreeSet<String>>,
}

/// Without a path nothing can be saved.
#[derive(Debug, Default)]
pub struct Local {
    path: Option<PathBuf>,
    data: Data,
}

/// The file of the application with this name in the configuration directory of the user.
pub fn path(app_name: &str) -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|it| it.is_absolute());
    let home = || std::env::home_dir();
    let dir = if cfg!(target_os = "windows") {
        var("AppData")
    } else if cfg!(target_os = "macos") {
        home().map(|home| home.join("Library/Application Support"))
    } else {
        var("XDG_CONFIG_HOME").or_else(|| home().map(|home| home.join(".config")))
    };
    dir.map(|dir| dir.join(app_name).join("state.json"))
}

impl Local {
    pub fn load(path: Option<PathBuf>) -> Self {
        let data = path.as_deref().and_then(read).unwrap_or_default();
        Self { path, data }
    }

    /// The devices that were paused here, not in Syncthing.
    pub fn paused(&self, own_id: &str) -> BTreeSet<String> {
        self.data.paused.get(own_id).cloned().unwrap_or_default()
    }

    /// Keeps the old value when the new one cannot be saved.
    pub fn set_paused(&mut self, own_id: &str, devices: BTreeSet<String>) -> Result<(), Problem> {
        let mut data = self.data.clone();
        data.version = VERSION;
        if devices.is_empty() {
            data.paused.remove(own_id);
        } else {
            data.paused.insert(own_id.to_owned(), devices);
        }
        if data.paused == self.data.paused {
            return Ok(());
        }
        let failed = |error: io::Error| Problem::new(Msg::LocalFile, error);
        let path = self.path.as_deref();
        write(path.ok_or_else(|| failed(io::ErrorKind::NotFound.into()))?, &data)
            .map_err(failed)?;
        self.data = data;
        Ok(())
    }
}

/// A file that cannot be understood is put aside, not overwritten.
fn read(path: &Path) -> Option<Data> {
    let text = std::fs::read(path).ok()?;
    match serde_json::from_slice(&text) {
        Ok(data) => Some(data),
        Err(error) => {
            eprintln!("cannot use {}: {error}", path.display());
            let _ = std::fs::rename(path, path.with_extension("json.broken"));
            None
        }
    }
}

/// Never leaves half of a file behind.
fn write(path: &Path, data: &Data) -> io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap_or(path))?;
    let temporary = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(serde_json::to_string_pretty(data)?.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn devices_are_remembered_for_each_syncthing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app/state.json");
        let mut local = Local::load(Some(path.clone()));
        local.set_paused("ONE", set(&["A", "B"])).unwrap();
        local.set_paused("TWO", set(&["C"])).unwrap();
        local.set_paused("ONE", set(&["B"])).unwrap();
        local.set_paused("TWO", set(&[])).unwrap();
        let again = Local::load(Some(path.clone()));
        assert_eq!((again.paused("ONE"), again.paused("TWO")), (set(&["B"]), set(&[])));
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_broken_file_is_put_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, "{\"version\":").unwrap();
        assert_eq!(Local::load(Some(path.clone())).paused("ONE"), set(&[]));
        assert!(!path.exists() && dir.path().join("state.json.broken").exists());
    }

    #[test]
    fn what_cannot_be_saved_is_not_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        // A file is in the place of the directory.
        std::fs::write(dir.path().join("app"), "").unwrap();
        for path in [None, Some(dir.path().join("app/state.json"))] {
            let mut local = Local::load(path);
            assert_eq!(local.set_paused("ONE", set(&["A"])).unwrap_err().what, Msg::LocalFile);
            assert_eq!(local.paused("ONE"), set(&[]));
        }
    }
}
