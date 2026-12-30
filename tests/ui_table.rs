//! The table of folders and devices, without a display: keyboard, accessibility and dialogs.

use avoska_desktop::events::{Ctl, Notice};
use avoska_desktop::gen_ui::{Data, DialogKind, PauseAction};
use avoska_desktop::problem::{Msg, Problem};
use avoska_desktop::state::{ConnState, Shared};
use avoska_desktop::types::{Completion, FolderStatus, Traffic};
use avoska_desktop::ui::Ui;
use avoska_desktop::worker::{Command, FileCommand, Reply};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, init_no_event_loop};
use serde_json::{Value, json};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Global, SharedString};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

struct Test {
    ui: Rc<Ui>,
    shared: Arc<Shared>,
    cursor: Rc<Cell<(i32, i32)>>,
    commands: mpsc::Receiver<Command>,
    _receivers: (mpsc::Receiver<FileCommand>, mpsc::Receiver<Ctl>),
}

fn name(number: usize) -> String {
    format!("Device {number:02}")
}

/// Folder n is shared with all devices but device n.
fn config(folders: usize, devices: usize) -> Value {
    let folder = |at: usize| {
        let shares: Vec<_> = (1..=devices)
            .filter(|it| *it != at)
            .map(|it| json!({ "deviceID": name(it) }))
            .collect();
        json!({ "id": format!("f{at:02}"), "label": format!("Folder {at:02}"), "devices": shares })
    };
    let device = |at| json!({ "deviceID": name(at), "name": name(at) });
    json!({
        "folders": (1..=folders).map(folder).collect::<Vec<_>>(),
        "devices": (1..=devices).map(device).collect::<Vec<_>>(),
    })
}

fn open(folders: usize, devices: usize) -> Test {
    init_no_event_loop();
    let shared = Arc::new(Shared::default());
    {
        let mut state = shared.state();
        state.conn = ConnState::Connected;
        state.set_config(serde_json::from_value(config(folders, devices)).unwrap());
        for device in state.devices.values_mut() {
            device.connected = true;
        }
        let ids: Vec<_> = state.folders.keys().cloned().collect();
        for id in ids {
            let status: FolderStatus = serde_json::from_value(json!({ "state": "idle" })).unwrap();
            state.set_folder_status(&id, status);
        }
    }
    let (config_tx, config_rx) = mpsc::channel();
    let (files_tx, files_rx) = mpsc::channel();
    let (ctl_tx, ctl_rx) = mpsc::channel();
    let ui = Ui::new(shared.clone(), config_tx, files_tx, ctl_tx).unwrap();
    slint::select_bundled_translation("en").unwrap();
    let cursor = Rc::new(Cell::new((1, 0)));
    let moved = cursor.clone();
    Data::get(&ui.window).on_cursor_moved(move |row, column| moved.set((row, column)));
    ui.show();
    Test { ui, shared, cursor, commands: config_rx, _receivers: (files_rx, ctl_rx) }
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

    /// Where the cursor is after the key.
    fn walk(&self, key: Key) -> (i32, i32) {
        self.key(key);
        self.cursor.get()
    }

    fn element(&self, label: &str) -> ElementHandle {
        ElementHandle::find_by_accessible_label(&self.ui.window, label)
            .next()
            .unwrap_or_else(|| panic!("no element with the label {label}"))
    }

    fn description(&self, label: &str) -> String {
        self.element(label).accessible_description().unwrap().into()
    }

    fn answer(&self, folder: &str, device: usize, answer: Value) {
        let mut completion: Completion = serde_json::from_value(answer).unwrap();
        completion.folder = folder.into();
        completion.device = name(device);
        self.shared.state().set_completion(completion);
        self.ui.refresh();
    }
}

#[test]
fn keyboard_walks_over_header_folders_and_cells() {
    let test = open(3, 2);
    // The table has the keyboard from the start. Nothing is above the names of the folders.
    assert_eq!(test.walk(Key::UpArrow), (1, 0));
    assert_eq!(test.walk(Key::LeftArrow), (1, 0));
    assert_eq!(test.walk(Key::RightArrow), (1, 1));
    assert_eq!(test.walk(Key::UpArrow), (0, 1));
    assert_eq!(test.walk(Key::RightArrow), (0, 2));
    assert_eq!(test.walk(Key::RightArrow), (0, 2));
    // The header has no folder to go to.
    assert_eq!(test.walk(Key::Home), (0, 1));
    test.key(Key::Return);
    assert_eq!((test.data().get_dialog(), test.data().get_subject()), (DialogKind::Device, 0));
    test.key(Key::Escape);
    assert_eq!(test.data().get_dialog(), DialogKind::None);
    // The keyboard is back in the table.
    assert_eq!(test.walk(Key::End), (0, 2));
    assert_eq!(test.walk(Key::PageDown), (3, 2));
    assert_eq!(test.walk(Key::DownArrow), (3, 2));
    // On a cell the keys change it, on a name they open its folder.
    test.key(Key::Space);
    assert_eq!((test.data().get_dialog(), test.data().get_subject()), (DialogKind::RevokeOffer, 2));
    test.key(Key::Escape);
    assert_eq!(test.walk(Key::PageUp), (1, 2));
    assert_eq!(test.walk(Key::Home), (1, 0));
    test.key(Key::Space);
    assert_eq!((test.data().get_dialog(), test.data().get_subject()), (DialogKind::Folder, 0));
}

#[test]
fn cells_say_what_they_show() {
    let test = open(2, 2);
    let shared = test.element("Folder 01, Device 02");
    assert_eq!(shared.accessible_role(), Some(AccessibleRole::Checkbox));
    assert_eq!(shared.accessible_checkable(), Some(true));
    assert_eq!(shared.accessible_read_only(), Some(false));
    assert_eq!(shared.accessible_checked(), Some(true));
    assert_eq!(test.description("Folder 01, Device 02"), "Waiting for an answer");
    assert_eq!(test.element("Folder 01, Device 01").accessible_checked(), Some(false));
    assert_eq!(test.description("Folder 01, Device 01"), "Not shared");
    assert_eq!(test.description("Device 01"), "Online");
    assert_eq!(test.description("Folder 01"), "Waiting for an answer, 0 B · 0 files");

    test.answer("f01", 2, json!({ "remoteState": "valid", "globalBytes": 100, "sequence": 1 }));
    assert_eq!(test.description("Folder 01, Device 02"), "Up to date");
    test.answer(
        "f01",
        2,
        json!({ "remoteState": "valid", "globalBytes": 1000, "needBytes": 250, "needItems": 1,
                "completion": 75, "sequence": 1 }),
    );
    assert_eq!(test.description("Folder 01, Device 02"), "75%, 250 B left");
    assert!(test.description("Folder 01").starts_with("Syncing 75%, "));
}

#[test]
fn cursor_scrolls_a_large_table_both_ways() {
    let test = open(40, 12);
    let left = |label: &str| test.element(label).absolute_position().x;
    let width = test.ui.window.window().size().width as f32;
    let is_in_view = |label: &str| {
        ElementHandle::find_by_accessible_label(&test.ui.window, label).next().is_some_and(|it| {
            let (start, end) = (it.absolute_position().x, it.size().width);
            start >= 0.0 && start + end <= width + 1.0
        })
    };
    assert!(!is_in_view("Folder 01, Device 12"));
    assert_eq!(test.walk(Key::End), (1, 12));
    assert!(is_in_view("Folder 01, Device 12") && is_in_view("Device 12"));
    let names = left("Folder 01");
    assert!((0.0..100.0).contains(&names), "the folders have moved to {names}");
    for _ in 0..39 {
        test.key(Key::DownArrow);
    }
    assert_eq!(test.cursor.get(), (40, 12));
    assert!(is_in_view("Folder 40, Device 12"));
    assert_eq!(left("Folder 40"), names);
    assert_eq!(test.walk(Key::Home), (40, 0));
    assert_eq!(test.walk(Key::RightArrow), (40, 1));
    assert!(is_in_view("Folder 40, Device 01"));
}

#[test]
fn a_dialog_follows_its_subject_and_closes_without_it() {
    let test = open(3, 2);
    test.data().invoke_open_dialog(DialogKind::Folder, 2);
    let mut without_first = config(3, 2);
    without_first["folders"].as_array_mut().unwrap().remove(0);
    test.shared.state().set_config(serde_json::from_value(without_first.clone()).unwrap());
    test.ui.refresh();
    assert_eq!((test.data().get_dialog(), test.data().get_subject()), (DialogKind::Folder, 1));

    without_first["folders"].as_array_mut().unwrap().pop();
    test.shared.state().set_config(serde_json::from_value(without_first).unwrap());
    test.ui.refresh();
    assert_eq!(test.data().get_dialog(), DialogKind::None);
    assert_eq!(test.data().get_message(), "Syncthing does not have this folder any more.");
}

#[test]
fn a_table_without_devices_or_folders_can_be_used() {
    let test = open(2, 0);
    assert_eq!(test.walk(Key::RightArrow), (1, 0));
    assert_eq!(test.walk(Key::DownArrow), (2, 0));
    assert_eq!(test.walk(Key::UpArrow), (1, 0));
    assert_eq!(test.walk(Key::UpArrow), (1, 0));
    test.shared.state().set_config(serde_json::from_value(config(0, 0)).unwrap());
    test.ui.refresh();
    test.element("Add folder").invoke_accessible_default_action();
    assert_eq!(test.data().get_dialog(), DialogKind::AddFolder);
}

#[test]
fn a_click_does_what_was_shown_or_nothing() {
    let test = open(1, 1);
    let pause = || test.data().invoke_pause(test.data().get_pause_action());
    assert_eq!(test.data().get_pause_action(), PauseAction::Pause);
    // Paused in Syncthing, which the window does not show yet.
    test.shared.state().devices.values_mut().for_each(|it| it.paused = true);
    pause();
    assert!(test.commands.try_recv().is_err(), "nothing is left to pause");
    assert_eq!(test.data().get_pause_action(), PauseAction::None);

    test.shared.state().ours("").insert(name(1));
    test.ui.refresh();
    assert_eq!(test.data().get_pause_action(), PauseAction::Resume);
    test.shared.state().devices.values_mut().for_each(|it| it.paused = false);
    test.shared.state().ours("").clear();
    pause();
    assert!(test.commands.try_recv().is_err(), "Resume must not pause");

    pause();
    pause();
    assert!(matches!(test.commands.try_recv(), Ok(Command::Pause)));
    assert!(test.commands.try_recv().is_err(), "one request at a time");
    test.ui.on_reply(Reply::Paused(Ok(())));
    pause();
    assert!(matches!(test.commands.try_recv(), Ok(Command::Pause)));
}

#[test]
fn syncing_can_be_resumed_without_folders() {
    let test = open(0, 1);
    test.shared.state().devices.values_mut().for_each(|it| it.paused = true);
    test.shared.state().ours("").insert(name(1));
    test.ui.refresh();
    let mut found = ElementHandle::find_by_accessible_label(&test.ui.window, "Resume syncing");
    found.next().expect("a button").invoke_accessible_default_action();
    assert!(matches!(test.commands.try_recv(), Ok(Command::Resume)));
}

#[test]
fn traffic_is_asked_for_once_at_a_time() {
    let test = open(1, 1);
    let answer = json!({ "folder": "f01", "device": name(1), "remoteState": "valid",
        "globalBytes": 4, "needBytes": 2 });
    test.shared.state().folders.get_mut("f01").unwrap().shares.insert(name(1), Default::default());
    test.shared.state().set_completion(serde_json::from_value(answer).unwrap());
    test.ui.refresh();
    let later = || {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(10));
        test.commands.try_iter().filter(|it| matches!(it, Command::ReadTraffic)).count()
    };
    assert_eq!(later(), 1);
    assert_eq!(later(), 0, "the first answer has not come yet");
    for answer in [None, Some(Traffic::default())] {
        test.ui.on_reply(Reply::Traffic(answer));
        assert_eq!(later(), 1);
    }
}

#[test]
fn a_file_that_cannot_be_saved_is_reported() {
    let test = open(1, 1);
    test.ui.on_notice(Notice::NotSaved(Problem::new(Msg::LocalFile, "disk\nfull")));
    assert!(test.data().get_message().contains("cannot be saved: disk full"));
    // Without the window it is a notification.
    test.shared.set_visible(false);
    test.ui.on_notice(Notice::NotSaved(Msg::LocalFile.into()));
    assert!(matches!(test.commands.try_recv(), Ok(Command::Notify { .. })));
}
