//! The history, conflicts, problems of folders and the settings in the window, without a display and
//! a Syncthing.

use avoska_desktop::changes::Conflict;
use avoska_desktop::edit::{FolderChange, LimitChange};
use avoska_desktop::events::{Ctl, Notice};
use avoska_desktop::gen_ui::{Data, DialogKind};
use avoska_desktop::problem::{Msg, Problem};
use avoska_desktop::state::{ConnState, Failure, Shared};
use avoska_desktop::types::{Event, FileVersion, FolderStatus, ItemFailure, Limits};
use avoska_desktop::ui::Ui;
use avoska_desktop::worker::{
    Command, FileCommand, FolderRef, Reply, Settings, SettingsChange, Versions,
};
use i_slint_backend_testing::{ElementHandle, init_no_event_loop};
use serde_json::json;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, Global, LogicalPosition, SharedString};
use std::rc::Rc;
use std::sync::{Arc, mpsc};

const ME: &str = "MYSELF7-AAAAAAA-BBBBBBB";
const PC: &str = "PCPCPC7-AAAAAAA-BBBBBBB";
const ONE: &str = "in/plan.sync-conflict-20260102-030405-PCPCPC7.txt";
const TWO: &str = "other.sync-conflict-20260102-030405-PCPCPC7.txt";

struct Test {
    ui: Rc<Ui>,
    shared: Arc<Shared>,
    commands: mpsc::Receiver<Command>,
    _receivers: (mpsc::Receiver<FileCommand>, mpsc::Receiver<Ctl>),
}

fn open() -> Test {
    init_no_event_loop();
    let shared = Arc::new(Shared::default());
    {
        let mut state = shared.state();
        state.conn = ConnState::Connected;
        state.my_id = ME.into();
        let config = json!({
            "folders": [
                { "id": "docs", "label": "Docs", "path": "/docs",
                  "devices": [{ "deviceID": ME }, { "deviceID": PC }] },
                { "id": "rest", "label": "Rest", "path": "/rest", "devices": [{ "deviceID": ME }] },
            ],
            "devices": [{ "deviceID": ME, "name": "Mine" }, { "deviceID": PC, "name": "PC" }],
        });
        state.set_config(serde_json::from_value(config).unwrap());
    }
    let (config_tx, commands) = mpsc::channel();
    let (files_tx, files_rx) = mpsc::channel();
    let (ctl_tx, ctl_rx) = mpsc::channel();
    let ui = Ui::new(shared.clone(), config_tx, files_tx, ctl_tx).unwrap();
    slint::select_bundled_translation("en").unwrap();
    ui.show();
    let test = Test { ui, shared, commands, _receivers: (files_rx, ctl_rx) };
    test.status("docs", json!({ "state": "idle" }));
    test.status("rest", json!({ "state": "idle" }));
    test
}

fn change(id: u64, kind: &str, action: &str, path: &str, by: &str) -> Event {
    let data = json!({ "folder": "docs", "label": "Docs", "action": action, "type": "file",
        "path": path, "modifiedBy": by });
    let time = "2026-01-02T03:04:05+01:00".into();
    Event { id, global_id: id, kind: kind.into(), time, data }
}

fn copy(path: &str) -> Conflict {
    Conflict { folder: "docs".into(), path: path.into() }
}

fn version(size: u64) -> Option<FileVersion> {
    let modified = "2025-01-02T13:14:15+01:00".into();
    Some(FileVersion { name: "x".into(), size, modified, deleted: false })
}

fn docs() -> FolderRef {
    FolderRef { syncthing: ME.into(), id: "docs".into(), path: "/docs".into() }
}

impl Test {
    fn data(&self) -> Data<'_> {
        Data::get(&self.ui.window)
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.ui.window.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn find(&self, label: &str) -> Option<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.ui.window, label).next()
    }

    fn element(&self, label: &str) -> ElementHandle {
        self.find(label).unwrap_or_else(|| panic!("no element with the label {label}"))
    }

    fn click(&self, label: &str) {
        self.element(label).invoke_accessible_default_action();
    }

    fn shows(&self, text: &str) -> bool {
        let texts = ElementHandle::find_by_element_type_name(&self.ui.window, "Text");
        texts.filter_map(|it| it.accessible_label()).any(|it| it.contains(text))
    }

    fn status(&self, folder: &str, status: serde_json::Value) {
        let status: FolderStatus = serde_json::from_value(status).unwrap();
        self.shared.state().set_folder_status(folder, status);
        self.ui.refresh();
    }

    fn add(&self, events: &[Event]) {
        self.shared.state().add_changes(events);
        self.ui.refresh();
    }

    fn commands(&self) -> Vec<Command> {
        self.commands.try_iter().collect()
    }

    fn dialog(&self) -> DialogKind {
        self.data().get_dialog()
    }
}

#[test]
fn the_history_shows_the_last_changes() {
    let test = open();
    test.click("History");
    assert!(test.shows("The latest changes appear here."));
    test.add(&[
        change(1, "LocalChangeDetected", "modified", "in/mine.txt", "MYSELF7"),
        change(2, "RemoteChangeDetected", "deleted", "theirs.txt", "PCPCPC7"),
        change(3, "RemoteChangeDetected", "modified", "strange.txt", "UNKNOWN"),
    ]);
    let rows: Vec<_> = ElementHandle::find_by_element_type_name(&test.ui.window, "ChangeItem")
        .map(|it| {
            let texts = (it.accessible_label().unwrap(), it.accessible_description().unwrap());
            format!("{} | {}", texts.0, texts.1)
        })
        .collect();
    assert_eq!(rows.len(), 3);
    assert!(rows[0].starts_with("strange.txt | Docs · changed on another device, "), "{rows:?}");
    assert!(rows[1].starts_with("theirs.txt | Docs · deleted on PC, "), "{rows:?}");
    assert!(rows[2].starts_with("mine.txt | Docs/in · changed here, "), "{rows:?}");
    assert!(test.find("Docs").is_none(), "the table is on another page");
    test.click("Folders");
    assert!(test.find("Docs").is_some());
}

#[test]
fn both_versions_are_shown_until_the_message_is_hidden() {
    let test = open();
    let made = |at, path| change(at, "RemoteChangeDetected", "modified", path, "PCPCPC7");
    test.add(&[made(1, ONE), made(2, TWO)]);
    assert!(test.shows("Two versions of a file"));
    assert!(test.shows("The folder “Docs” has a conflict copy of the file “plan.txt”."));
    test.commands();
    test.click("Details");
    assert_eq!(test.dialog(), DialogKind::Conflict);
    let asked = test.commands();
    assert!(
        matches!(&asked[..], [Command::ReadConflict { copy: it }] if *it == copy(ONE)),
        "{asked:?}"
    );
    // An answer about another conflict says nothing here.
    let versions = Versions { file: version(5000), copy: version(6000) };
    test.ui.on_reply(Reply::Conflict { copy: copy(TWO), versions: Ok(versions) });
    assert!(test.find("plan.txt, …").is_some());
    let versions = Versions { file: version(1230), copy: None };
    test.ui.on_reply(Reply::Conflict { copy: copy(ONE), versions: Ok(versions) });
    assert!(test.find("plan.txt, 2025-01-02, 13:14 · 1.23 KB").is_some());
    let name = ONE.trim_start_matches("in/");
    assert!(test.find(&format!("{name}, Not there any more")).is_some());

    test.click("Hide message");
    let asked = test.commands();
    let one = [copy(ONE)];
    assert!(matches!(&asked[..], [Command::DismissConflicts(it)] if *it == one), "{asked:?}");
    test.shared.state().set_dismissed(&one);
    test.ui.on_reply(Reply::ConflictsDismissed(Ok(())));
    assert_eq!(test.dialog(), DialogKind::None);
    // The next one in the same folder has its turn.
    assert!(test.shows("conflict copy of the file “other.txt”"));
    assert!(test.data().get_message().is_empty());
}

#[test]
fn all_conflicts_of_a_folder_can_be_hidden_at_once() {
    let test = open();
    let made = |at, path| change(at, "RemoteChangeDetected", "modified", path, "PCPCPC7");
    test.add(&[made(1, ONE), made(2, TWO)]);
    test.click("Docs");
    // The dialog of the folder leads there too.
    test.click("Details");
    assert_eq!(test.dialog(), DialogKind::Conflict);
    test.click("Hide the other 1 conflict of this folder too");
    test.commands();
    test.click("Hide message");
    let asked = test.commands();
    let both = [copy(ONE), copy(TWO)];
    assert!(matches!(&asked[..], [Command::DismissConflicts(it)] if *it == both), "{asked:?}");
    test.ui.on_reply(Reply::ConflictsDismissed(Err(Problem::new(Msg::System, "full"))));
    assert_eq!(test.dialog(), DialogKind::Conflict);
    assert!(test.data().get_message().contains("full"));
    // Somebody deletes the copy.
    test.add(&[change(3, "LocalChangeDetected", "deleted", ONE, "MYSELF7")]);
    assert_eq!(test.dialog(), DialogKind::None);
}

#[test]
fn the_state_in_the_table_leads_to_the_reason() {
    let test = open();
    test.status("docs", json!({ "state": "error", "error": "folder path missing" }));
    let cell = test.element("Docs");
    let (at, size) = (cell.absolute_position(), cell.size());
    let press = |x: f32| {
        let position = LogicalPosition::new(at.x + x, at.y + size.height / 2.0);
        let (button, window) = (PointerEventButton::Left, test.ui.window.window());
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    press(30.0);
    assert_eq!(test.dialog(), DialogKind::Folder);
    test.key(Key::Escape);
    assert_eq!(test.dialog(), DialogKind::None);
    press(size.width + 30.0);
    assert_eq!(test.dialog(), DialogKind::Problem);
}

#[test]
fn a_missing_folder_is_checked_again_or_moved() {
    let test = open();
    test.status("docs", json!({ "state": "error", "error": "folder path missing" }));
    assert!(test.shows("Folder not found: Docs"));
    test.click("Details");
    assert_eq!(test.dialog(), DialogKind::Problem);
    assert!(test.shows("/docs") && test.shows("Syncthing says: folder path missing"));
    // Syncthing tries it again from time to time, which is no end of the problem.
    test.status("docs", json!({ "state": "scanning" }));
    assert_eq!(test.dialog(), DialogKind::Problem);
    test.status("docs", json!({ "state": "error", "error": "folder path missing" }));
    test.commands();
    test.click("Check again");
    let asked = test.commands();
    assert!(
        matches!(&asked[..], [Command::CheckFolder { folder }] if *folder == docs()),
        "{asked:?}"
    );
    let failing = Problem::new(Msg::StillFailing, "folder path missing");
    test.ui.on_reply(Reply::FolderChecked(Err(failing)));
    assert!(test.data().get_message().starts_with("The folder still has the problem"));

    test.click("Check again");
    // The good news comes before the answer.
    test.status("docs", json!({ "state": "idle" }));
    test.ui.on_reply(Reply::FolderChecked(Ok(())));
    assert_eq!(test.dialog(), DialogKind::None);
}

#[test]
fn items_that_could_not_be_synced_are_listed() {
    let test = open();
    test.status("docs", json!({ "state": "idle", "pullErrors": 1 }));
    test.click("Details");
    let asked = test.commands();
    let last = asked.last();
    assert!(
        matches!(last, Some(Command::ReadFailures { folder }) if folder == "docs"),
        "{asked:?}"
    );
    let item = ItemFailure { path: "in/a.txt".into(), error: "permission\ndenied".into() };
    test.ui.on_reply(Reply::Failures { folder: "rest".into(), items: vec![item.clone(); 2] });
    assert!(test.find("in/a.txt: permission denied").is_none());
    test.ui.on_reply(Reply::Failures { folder: "docs".into(), items: vec![item] });
    assert!(test.find("in/a.txt: permission denied").is_some());
    assert!(test.find("Choose directory…").is_none(), "the folder is in its place");
}

#[test]
fn a_problem_that_is_over_closes_its_dialog() {
    let test = open();
    let failing = json!({ "state": "error", "error": "folder marker missing (this ...)" });
    test.status("docs", failing.clone());
    test.click("Details");
    test.status("docs", json!({ "state": "idle" }));
    assert_eq!(test.dialog(), DialogKind::None);
    assert!(test.data().get_message().is_empty());
    // One that was moved by somebody else is another folder.
    test.status("docs", failing);
    test.click("Details");
    let config = json!({ "folders": [{ "id": "docs", "label": "Docs", "path": "/new" }] });
    test.shared.state().set_config(serde_json::from_value(config).unwrap());
    test.ui.refresh();
    assert_eq!(test.dialog(), DialogKind::None);
    assert!(!test.data().get_message().is_empty());
}

fn settings(autostart: bool, receive: i64, send: i64) -> Settings {
    let limits =
        Limits { max_recv_kbps: receive, max_send_kbps: send, limit_bandwidth_in_lan: false };
    Settings { autostart: Ok(autostart), limits: Some(limits) }
}

const AT_LOGIN: &str = "Start in the tray when I log in";

#[test]
fn settings_count_after_save() {
    let test = open();
    test.commands();
    test.click("Settings");
    assert!(matches!(&test.commands()[..], [Command::ReadSettings]));
    assert_eq!(test.element(AT_LOGIN).accessible_enabled(), Some(false), "not known yet");
    test.ui.on_reply(Reply::Settings(settings(true, 0, 77)));
    assert_eq!(test.element(AT_LOGIN).accessible_checked(), Some(true));
    assert_eq!(test.element("Sending").accessible_value().unwrap(), "77");
    test.click(AT_LOGIN);
    test.element("Receiving").set_accessible_value("12.5");
    // A second answer does not undo what was edited.
    test.ui.on_reply(Reply::Settings(settings(true, 0, 77)));
    assert_eq!(test.element(AT_LOGIN).accessible_checked(), Some(false));
    assert!(test.commands().is_empty());
    test.click("Save");
    assert_eq!(test.data().get_message(), "Enter a whole number from 0 to 9,999,999.");
    assert!(test.commands().is_empty());

    test.element("Receiving").set_accessible_value("512");
    test.click("Save");
    let expected = SettingsChange {
        autostart: Some(false),
        notifications: None,
        limits: LimitChange { receive: Some(512), send: None },
    };
    let asked = test.commands();
    assert!(
        matches!(&asked[..], [Command::ChangeSettings { syncthing, change }]
            if syncthing == ME && *change == expected),
        "{asked:?}"
    );
    // The system refuses; the switch shows what is there.
    let problem = Problem::new(Msg::System, "read-only");
    test.ui.on_reply(Reply::SettingsChanged(settings(true, 0, 77), Some(problem)));
    assert_eq!(test.dialog(), DialogKind::Settings);
    assert_eq!(test.element(AT_LOGIN).accessible_checked(), Some(true));
    assert_eq!(test.element("Receiving").accessible_value().unwrap(), "512");
    test.click("Save");
    test.commands();
    test.ui.on_reply(Reply::SettingsChanged(settings(true, 512, 77), None));
    assert_eq!(test.dialog(), DialogKind::None);

    test.click("Settings");
    test.ui.on_reply(Reply::Settings(settings(true, 512, 77)));
    test.commands();
    test.click("Save");
    assert_eq!(test.dialog(), DialogKind::None);
    assert!(test.commands().is_empty(), "nothing was changed");
}

#[test]
fn settings_of_this_application_need_no_syncthing() {
    let test = open();
    test.shared.state().conn = ConnState::NotRunning;
    test.ui.refresh();
    test.click("Settings");
    test.ui.on_reply(Reply::Settings(Settings { autostart: Ok(false), limits: None }));
    assert_eq!(test.element("Receiving").accessible_enabled(), Some(false));
    test.click("Show notifications");
    test.commands();
    test.click("Save");
    let expected = SettingsChange { notifications: Some(false), ..Default::default() };
    let asked = test.commands();
    let is_expected =
        matches!(&asked[..], [Command::ChangeSettings { change, .. }] if *change == expected);
    assert!(is_expected, "{asked:?}");
}

#[test]
fn no_notification_when_they_are_off() {
    let test = open();
    let failed = || {
        test.commands();
        let failure = Failure { folder: "Docs".into(), error: "gone".into(), failed_items: 0 };
        test.ui.on_notice(Notice::Failed(failure));
        test.commands().len()
    };
    assert_eq!(failed(), 1);
    test.shared.state().muted = true;
    assert_eq!(failed(), 0);
}

#[test]
fn a_moved_folder_is_no_change_from_outside() {
    let test = open();
    test.status("docs", json!({ "state": "error", "error": "folder path missing" }));
    test.click("Details");
    let moved = FolderChange::Move { to: "/new".into() };
    // The file dialog belongs to the system, so the test begins after it.
    test.ui.move_open_folder("/new".into());
    let asked = test.commands();
    assert!(
        matches!(asked.last(), Some(Command::ChangeFolder { folder, change })
            if *folder == docs() && *change == moved),
        "{asked:?}"
    );
    let config = json!({ "folders": [{ "id": "docs", "label": "Docs", "path": "/new" }] });
    test.shared.state().set_config(serde_json::from_value(config).unwrap());
    test.ui.refresh();
    assert_eq!(test.dialog(), DialogKind::Problem);
    test.ui.on_reply(Reply::FolderChanged { folder: docs(), change: moved, done: Ok(None) });
    assert_eq!(test.dialog(), DialogKind::None);
    assert!(test.data().get_message().is_empty());
}
