//! What Syncthing remembers about changed files since it was started: the history and the conflict
//! copies in it. Pure data; `edit` loads it.

use crate::types::Event;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};

/// How many of the latest changes the window shows. Syncthing keeps 1000.
const SHOWN: usize = 200;
const MARK: &str = ".sync-conflict-";

/// A file that Syncthing has added, changed or deleted on this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    pub folder: String,
    /// The name of the folder at that time.
    pub label: String,
    /// With `/` between the names on every system.
    pub path: String,
    /// The first group of the ID of the device that has made the change.
    pub by: String,
    /// The change was made on this computer and not received.
    pub is_own: bool,
    pub is_deleted: bool,
    pub is_dir: bool,
    pub time: String,
}

impl Change {
    /// None for an event of another kind.
    fn read(event: &Event, windows: bool) -> Option<Self> {
        let text = |key: &str| event.data[key].as_str().unwrap_or_default().to_owned();
        let is_own = match event.kind.as_str() {
            "LocalChangeDetected" => true,
            "RemoteChangeDetected" => false,
            _ => return None,
        };
        let path = text("path");
        Some(Self {
            folder: text("folder"),
            label: text("label"),
            path: if windows { path.replace('\\', "/") } else { path },
            by: text("modifiedBy"),
            is_own,
            is_deleted: event.data["action"] == "deleted",
            is_dir: event.data["type"] == "dir",
            time: event.time.clone(),
        })
    }
}

/// A conflict copy, by the ID of its folder and its path in it. Its name has the time and the device of
/// the conflict, so the same name is the same conflict.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Conflict {
    pub folder: String,
    pub path: String,
}

/// The path of the file that this one is a conflict copy of, if its name says so.
pub fn original(path: &str) -> Option<String> {
    let name = path.rfind('/').map_or(0, |at| at + 1);
    let at = name + path[name..].rfind(MARK)?;
    let rest = &path[at + MARK.len()..];
    // The date, the time and the device, such as `20260102-030405-ABCDEFG`.
    let (stamp, rest) = rest.split_at_checked("20260102-030405".len())?;
    let is_stamp = stamp.bytes().enumerate().all(|(at, byte)| match at {
        8 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    let end = rest.find('.').unwrap_or(rest.len());
    let is_device = |it: &str| it.is_empty() || it.starts_with('-');
    (is_stamp && is_device(&rest[..end])).then(|| format!("{}{}", &path[..at], &rest[end..]))
}

#[derive(Debug, Default)]
pub struct History {
    /// The number of the last entry of Syncthing.
    pub last: u64,
    /// The newest first.
    pub changes: VecDeque<Change>,
    /// The conflict copies that are there and that the user has not hidden.
    pub conflicts: BTreeSet<Conflict>,
}

impl History {
    /// Takes over new entries in their order.
    pub fn add(&mut self, events: &[Event], windows: bool, dismissed: &[Conflict]) {
        let new: Vec<_> = events.iter().filter_map(|it| Change::read(it, windows)).collect();
        for change in new.iter().filter(|it| !it.is_dir && original(&it.path).is_some()) {
            let copy = Conflict { folder: change.folder.clone(), path: change.path.clone() };
            if change.is_deleted {
                self.conflicts.remove(&copy);
            } else if !dismissed.contains(&copy) {
                self.conflicts.insert(copy);
            }
        }
        self.last = events.last().map_or(self.last, |it| it.id);
        for change in new {
            self.changes.push_front(change);
        }
        self.changes.truncate(SHOWN);
    }

    /// The conflict copies in the folder.
    pub fn conflicts_in(&self, folder: &str) -> impl Iterator<Item = &Conflict> {
        self.conflicts.iter().filter(move |it| it.folder == folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(id: u64, kind: &str, action: &str, path: &str) -> Event {
        let data = json!({"folder": "f", "label": "Files", "action": action, "type": "file",
            "path": path, "modifiedBy": "OTHER12"});
        Event { id, global_id: id, kind: kind.into(), time: "2026-01-02T03:04:05Z".into(), data }
    }

    #[test]
    fn the_name_of_a_conflict_copy_leads_to_its_file() {
        for (path, expected) in [
            ("a/b.sync-conflict-20260102-030405-ABCDEFG.txt", Some("a/b.txt")),
            ("no end.sync-conflict-20260102-030405-ABCDEFG", Some("no end")),
            (".sync-conflict-20260102-030405-ABCDEFG.hidden", Some(".hidden")),
            ("a.b.sync-conflict-20260102-030405-ABCDEFG.c", Some("a.b.c")),
            // Before there were devices in the names.
            ("old.sync-conflict-20140102-030405.txt", Some("old.txt")),
            ("Отчёт.sync-conflict-20260102-030405-ABCDEFG.docx", Some("Отчёт.docx")),
            ("x.sync-conflict-20260102-030405-ABCDEFG/inside.txt", None),
            ("notes about .sync-conflict- files.txt", None),
            ("a.sync-conflict-2026010я-030405.txt", None),
            ("a.sync-conflict-about that file.txt", None),
            ("plain.txt", None),
        ] {
            assert_eq!(original(path).as_deref(), expected, "{path}");
        }
    }

    #[test]
    fn a_conflict_is_there_until_its_copy_is_deleted_or_hidden() {
        const ONE: &str = "a\\b.sync-conflict-20260102-030405-ABCDEFG.txt";
        const TWO: &str = "c.sync-conflict-20260102-030405-ABCDEFG.txt";
        let copy = |path: &str| Conflict { folder: "f".into(), path: path.replace('\\', "/") };
        let mut history = History::default();
        let events =
            [ONE, TWO].map(|path| event(1, "LocalChangeDetected", "modified", path)).to_vec();
        let dismissed = [copy(TWO)];
        history.add(&events, true, &dismissed);
        assert_eq!(history.conflicts_in("f").collect::<Vec<_>>(), [&copy(ONE)]);
        assert_eq!(history.conflicts_in("g").count(), 0);
        let deleted = [ONE, TWO].map(|path| event(2, "RemoteChangeDetected", "deleted", path));
        history.add(&deleted, true, &dismissed);
        assert_eq!((history.conflicts.len(), history.changes.len(), history.last), (0, 4, 2));
        let newest = &history.changes[1];
        assert!(newest.is_deleted && !newest.is_own && newest.path == copy(ONE).path);
        // Made again, also together with the deletion.
        history.add(&events, true, &dismissed);
        assert_eq!(history.conflicts_in("f").collect::<Vec<_>>(), [&copy(ONE)]);
        history.add(&[&deleted[..], &events].concat(), true, &dismissed);
        assert_eq!(history.conflicts_in("f").collect::<Vec<_>>(), [&copy(ONE)]);
    }

    #[test]
    fn only_the_latest_changes_are_kept() {
        let events: Vec<_> = (1..=1000)
            .map(|id| event(id, "RemoteChangeDetected", "modified", &id.to_string()))
            .collect();
        let mut history = History::default();
        history.add(&events, false, &[]);
        assert_eq!((history.changes.len(), history.last), (SHOWN, 1000));
        assert_eq!(
            (history.changes[0].path.as_str(), history.changes[199].path.as_str()),
            ("1000", "801")
        );
    }
}
