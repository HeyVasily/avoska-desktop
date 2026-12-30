//! What Syncthing remembers about changed files since it was started: the history and the conflict
//! copies in it. Pure data; `edit` loads it.

use crate::types::Event;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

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

/// A conflict copy, by the ID of its folder and its path in it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Conflict {
    pub folder: String,
    pub path: String,
}

/// A conflict that the user does not want to see any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dismissed {
    #[serde(flatten)]
    pub copy: Conflict,
    /// The time of the last change of the copy that was known then. After a new connection Syncthing
    /// tells of all changes again, and this tells the older ones from those that came later.
    pub seen: String,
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
    /// The conflict copies that are there and that the user has not hidden, with the time of their last
    /// change.
    pub conflicts: BTreeMap<Conflict, String>,
}

impl History {
    /// Takes over new entries in their order. A hidden conflict ends with its copy.
    pub fn add(&mut self, events: &[Event], windows: bool, dismissed: &mut Vec<Dismissed>) {
        let copy_in = |change: &Change| {
            let is_copy = !change.is_dir && original(&change.path).is_some();
            is_copy.then(|| Conflict { folder: change.folder.clone(), path: change.path.clone() })
        };
        let new: Vec<_> = events.iter().filter_map(|it| Change::read(it, windows)).collect();
        for (at, change) in new.iter().enumerate() {
            let Some(copy) = copy_in(change) else { continue };
            if change.is_deleted {
                self.conflicts.remove(&copy);
                let is_older = |seen: &str| {
                    new[at..]
                        .iter()
                        .any(|it| it.time == seen && copy_in(it).as_ref() == Some(&copy))
                };
                dismissed.retain(|it| it.copy != copy || is_older(&it.seen));
            } else if dismissed.iter().all(|it| it.copy != copy) {
                self.conflicts.insert(copy, change.time.clone());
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
        self.conflicts.keys().filter(move |it| it.folder == folder)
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
        let mut dismissed = vec![Dismissed { copy: copy(TWO), seen: String::new() }];
        history.add(&events, true, &mut dismissed);
        assert_eq!(history.conflicts_in("f").collect::<Vec<_>>(), [&copy(ONE)]);
        assert_eq!((history.conflicts_in("g").count(), dismissed.len()), (0, 1));
        let deleted = [ONE, TWO].map(|path| event(2, "RemoteChangeDetected", "deleted", path));
        history.add(&deleted, true, &mut dismissed);
        assert_eq!((history.conflicts.len(), history.changes.len(), history.last), (0, 4, 2));
        assert_eq!(dismissed, []);
        let newest = &history.changes[1];
        assert!(newest.is_deleted && !newest.is_own && newest.path == copy(ONE).path);
    }

    #[test]
    fn a_hidden_conflict_ends_only_with_a_later_deletion() {
        const COPY: &str = "a.sync-conflict-20260102-030405-ABCDEFG.txt";
        let at = |time: u64, action: &str| {
            let time_text = format!("2026-01-02T03:04:0{time}Z");
            Event { time: time_text, ..event(time, "LocalChangeDetected", action, COPY) }
        };
        let all = [at(1, "modified"), at(2, "deleted"), at(3, "modified"), at(4, "deleted")];
        let shown = |events: &[Event], seen: Option<&Event>| {
            let copy = Conflict { folder: "f".into(), path: COPY.into() };
            let seen = seen.map(|it| Dismissed { copy, seen: it.time.clone() });
            let (mut history, mut dismissed) = (History::default(), Vec::from_iter(seen));
            history.add(events, false, &mut dismissed);
            (history.conflicts.len(), dismissed.len())
        };
        // Told again after a new connection: the deletion was before the user has hidden it.
        assert_eq!(shown(&all[..3], Some(&all[2])), (0, 1));
        assert_eq!(shown(&all, Some(&all[2])), (0, 0));
        // Deleted and made again since, whether the first entries are still there or not.
        assert_eq!(shown(&all[..3], Some(&all[0])), (1, 0));
        assert_eq!(shown(&all[1..3], Some(&all[0])), (1, 0));
        assert_eq!(shown(&all[..3], None), (1, 0));
    }

    #[test]
    fn only_the_latest_changes_are_kept() {
        let events: Vec<_> = (1..=1000)
            .map(|id| event(id, "RemoteChangeDetected", "modified", &id.to_string()))
            .collect();
        let mut history = History::default();
        history.add(&events, false, &mut Vec::new());
        assert_eq!((history.changes.len(), history.last), (SHOWN, 1000));
        assert_eq!(
            (history.changes[0].path.as_str(), history.changes[199].path.as_str()),
            ("1000", "801")
        );
    }
}
