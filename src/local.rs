//! What this application remembers itself: which devices it has paused, whose the devices are, which
//! conflicts the user has hidden and whether there are notifications.
//! All other settings are Syncthing's.

use crate::changes::Conflict;
use crate::problem::{Msg, Problem};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;
const MOST_CONFLICTS: usize = 1000;

/// The devices that were paused here and are paused since, for each Syncthing by its own ID.
pub type Paused = BTreeMap<String, BTreeSet<String>>;

/// Who a device belongs to, by its ID. Without an entry nobody has said.
pub type Owners = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Data {
    version: u32,
    paused: Paused,
    owners: Owners,
    notifications: bool,
    /// The conflicts that are not shown any more, the last hidden one at the end.
    dismissed_conflicts: Vec<Conflict>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            version: 0,
            paused: Paused::default(),
            owners: Owners::default(),
            notifications: true,
            dismissed_conflicts: Vec::new(),
        }
    }
}

/// The file of the application. Without a path nothing can be saved.
#[derive(Debug, Default)]
pub struct Local {
    path: Option<PathBuf>,
    /// What is in the file.
    data: Data,
    /// Why there is a file that must not be overwritten.
    unreadable: Option<String>,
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
        let read = path.as_deref().map_or(Ok(Data::default()), read);
        let (data, unreadable) = match read {
            Ok(data) => (data, None),
            Err(error) => (Data::default(), Some(error.to_string())),
        };
        Self { path, data, unreadable }
    }

    pub fn paused(&self) -> &Paused {
        &self.data.paused
    }

    /// Writes the file if it says something else.
    pub fn save(&mut self, mut paused: Paused) -> Result<(), Problem> {
        paused.retain(|_, devices| !devices.is_empty());
        self.store(Data { paused, ..self.data.clone() })
    }

    pub fn owners(&self) -> &Owners {
        &self.data.owners
    }

    /// An empty name removes the entry.
    pub fn set_owner(&mut self, device: &str, owner: &str) -> Result<(), Problem> {
        let mut data = self.data.clone();
        if owner.is_empty() {
            data.owners.remove(device);
        } else {
            data.owners.insert(device.to_owned(), owner.to_owned());
        }
        self.store(data)
    }

    pub fn notifications(&self) -> bool {
        self.data.notifications
    }

    pub fn set_notifications(&mut self, notifications: bool) -> Result<(), Problem> {
        self.store(Data { notifications, ..self.data.clone() })
    }

    pub fn dismissed(&self) -> &[Conflict] {
        &self.data.dismissed_conflicts
    }

    /// Remembers that these are hidden. The oldest ones go when there are too many.
    pub fn dismiss(&mut self, conflicts: Vec<Conflict>) -> Result<(), Problem> {
        let mut data = self.data.clone();
        let all = &mut data.dismissed_conflicts;
        all.retain(|it| !conflicts.contains(it));
        all.extend(conflicts);
        all.drain(..all.len().saturating_sub(MOST_CONFLICTS));
        self.store(data)
    }

    /// The files are gone, so there is nothing to hide.
    pub fn forget_conflicts(&mut self, gone: &[Conflict]) -> Result<(), Problem> {
        let mut data = self.data.clone();
        data.dismissed_conflicts.retain(|it| !gone.contains(it));
        self.store(data)
    }

    fn store(&mut self, data: Data) -> Result<(), Problem> {
        let data = Data { version: VERSION, ..data };
        // A file that is not there yet has no version.
        if data == (Data { version: VERSION, ..self.data.clone() }) {
            return Ok(());
        }
        if let Some(error) = &self.unreadable {
            return Err(Problem::new(Msg::LocalFile, error));
        }
        let failed = |error: io::Error| Problem::new(Msg::LocalFile, error);
        let path = self.path.as_deref();
        write(path.ok_or_else(|| failed(io::ErrorKind::NotFound.into()))?, &data)
            .map_err(failed)?;
        self.data = data;
        Ok(())
    }
}

/// A file that cannot be understood is put aside. The error means that it is still there.
fn read(path: &Path) -> io::Result<Data> {
    let text = match std::fs::read(path) {
        Err(error) if is_absent(&error) => return Ok(Data::default()),
        text => text?,
    };
    let reason = match serde_json::from_slice(&text) {
        Ok(data @ Data { version: VERSION, .. }) => return Ok(data),
        Ok(Data { version, .. }) => format!("version {version}"),
        Err(error) => error.to_string(),
    };
    eprintln!("cannot use {}: {reason}", path.display());
    let names = (1..).map(|number| path.with_extension(format!("json.broken-{number}")));
    let free = names.into_iter().find(|name| name.symlink_metadata().is_err());
    std::fs::rename(path, free.unwrap_or_default())?;
    Ok(Data::default())
}

fn is_absent(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// Never leaves half of a file behind.
fn write(path: &Path, data: &Data) -> io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap_or(path))?;
    let temporary = path.with_extension("json.tmp");
    // One that was left behind can have other permissions or be a link.
    match std::fs::remove_file(&temporary) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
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

    fn paused(all: &[(&str, &[&str])]) -> Paused {
        let set = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
        all.iter().map(|(own, ids)| ((*own).to_owned(), set(ids))).collect()
    }

    #[test]
    fn devices_are_remembered_for_each_syncthing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app/state.json");
        let mut local = Local::load(Some(path.clone()));
        local.save(paused(&[("ONE", &["A", "B"]), ("TWO", &["C"])])).unwrap();
        // Left behind by a crash, or put there by somebody else.
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, "").unwrap();
        local.save(paused(&[("ONE", &["B"]), ("TWO", &[])])).unwrap();
        assert_eq!(Local::load(Some(path.clone())).paused(), &paused(&[("ONE", &["B"])]));
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            // A link in the place of the temporary file is not followed.
            let other = dir.path().join("other");
            std::fs::write(&other, "text").unwrap();
            std::os::unix::fs::symlink(&other, temporary).unwrap();
            local.save(paused(&[("ONE", &["A"])])).unwrap();
            assert_eq!(std::fs::read_to_string(other).unwrap(), "text");
            assert!(path.symlink_metadata().unwrap().is_file());
        }
    }

    #[test]
    fn owners_and_paused_devices_do_not_disturb_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        // A file from before there were owners.
        std::fs::write(&path, r#"{"version": 1, "paused": {"ONE": ["A"]}}"#).unwrap();
        let mut local = Local::load(Some(path.clone()));
        local.set_owner("A", "Аня").unwrap();
        local.set_owner("B", "Mark").unwrap();
        local.save(paused(&[("ONE", &["B"])])).unwrap();
        local.set_owner("B", "").unwrap();
        let local = Local::load(Some(path));
        assert_eq!(local.paused(), &paused(&[("ONE", &["B"])]));
        assert_eq!(local.owners(), &Owners::from([("A".into(), "Аня".into())]));
    }

    #[test]
    fn hidden_conflicts_and_notifications_are_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let copy = |it: usize| Conflict { folder: "f".into(), path: it.to_string() };
        // A file from before there was any of it.
        std::fs::write(&path, r#"{"version": 1, "owners": {"A": "Mark"}}"#).unwrap();
        let mut local = Local::load(Some(path.clone()));
        assert!(local.notifications() && local.dismissed().is_empty());
        local.set_notifications(false).unwrap();
        local.dismiss((0..MOST_CONFLICTS).map(copy).collect()).unwrap();
        local.dismiss(vec![copy(5), copy(MOST_CONFLICTS)]).unwrap();
        let mut local = Local::load(Some(path.clone()));
        assert!(!local.notifications() && local.owners().contains_key("A"));
        let hidden = local.dismissed();
        assert_eq!(hidden.len(), MOST_CONFLICTS);
        assert_eq!((&hidden[0], &hidden[999]), (&copy(1), &copy(1000)));
        assert!(hidden.contains(&copy(5)));
        local.forget_conflicts(&[copy(1), copy(7)]).unwrap();
        assert_eq!(Local::load(Some(path)).dismissed().len(), MOST_CONFLICTS - 2);
    }

    #[test]
    fn a_file_that_cannot_be_used_is_put_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        for (number, text) in ["{\"version\":", "{\"version\": 2}"].iter().enumerate() {
            std::fs::write(&path, text).unwrap();
            assert_eq!(Local::load(Some(path.clone())).paused(), &paused(&[]));
            let aside = dir.path().join(format!("state.json.broken-{}", number + 1));
            assert_eq!(std::fs::read_to_string(aside).unwrap(), *text);
            assert!(!path.exists());
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        // Reading a directory fails, whoever runs the test.
        let path = dir.path().join("state.json");
        std::fs::create_dir(&path).unwrap();
        let mut local = Local::load(Some(path.clone()));
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "text").unwrap();
        assert_eq!(local.save(paused(&[("ONE", &["A"])])).unwrap_err().what, Msg::LocalFile);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "text");
    }

    #[test]
    fn a_failed_save_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        // A file is in the place of the directory.
        std::fs::write(&app, "").unwrap();
        let mut local = Local::load(Some(app.join("state.json")));
        let record = paused(&[("ONE", &["A"])]);
        assert_eq!(local.save(record.clone()).unwrap_err().what, Msg::LocalFile);
        std::fs::remove_file(app).unwrap();
        assert_eq!(local.save(record), Ok(()));
        assert_eq!(
            Local::default().save(paused(&[("ONE", &["A"])])).unwrap_err().what,
            Msg::LocalFile
        );
    }
}
