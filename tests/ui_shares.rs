//! Sharing, adding and accepting folders in the window, without a display and a Syncthing.

use avoska_desktop::edit::{Answer, FolderChange, NewFolder};
use avoska_desktop::events::{Ctl, Notice};
use avoska_desktop::gen_ui::{Data, DialogKind, FolderMode};
use avoska_desktop::problem::{Msg, Problem};
use avoska_desktop::state::{ConnState, Offer, Shared};
use avoska_desktop::ui::Ui;
use avoska_desktop::worker::{Command, DeviceRef, FileCommand, FolderRef, OfferRef, Reply};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, init_no_event_loop};
use serde_json::{Value, json};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, Global, LogicalPosition, Model, SharedString};
use std::path::MAIN_SEPARATOR_STR;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

const ME: &str = "MYSELF7-AAAAAAA-BBBBBBB";
const PC: &str = "PCPCPC7-AAAAAAA-BBBBBBB";
const PHONE: &str = "PHONE77-AAAAAAA-BBBBBBB";
const SAFE: &str = "SAFE777-AAAAAAA-BBBBBBB";

struct Test {
    ui: Rc<Ui>,
    shared: Arc<Shared>,
    commands: mpsc::Receiver<Command>,
    _receivers: (mpsc::Receiver<FileCommand>, mpsc::Receiver<Ctl>),
}

/// The devices in the order of the columns: PC, Phone and the untrusted one.
fn config() -> Value {
    let share = |id: &str| json!({ "deviceID": id });
    json!({
        "folders": [
            { "id": "docs", "label": "Docs", "path": "/docs", "type": "sendreceive",
              "devices": [share(ME), { "deviceID": PC, "introducedBy": PHONE }] },
            { "id": "enc", "label": "Encrypted", "path": "/enc", "type": "receiveencrypted",
              "devices": [share(ME), share(PC)] },
            { "id": "rest", "label": "Rest", "path": "/rest", "type": "sendonly", "paused": true,
              "devices": [share(ME)] },
        ],
        "devices": [
            { "deviceID": ME, "name": "Mine" }, { "deviceID": PC, "name": "PC" },
            { "deviceID": PHONE, "name": "Phone" },
            { "deviceID": SAFE, "name": "Safe", "untrusted": true },
        ],
        "defaults": { "folder": { "path": "/home/me" } },
    })
}

fn open() -> Test {
    init_no_event_loop();
    let shared = Arc::new(Shared::default());
    {
        let mut state = shared.state();
        state.conn = ConnState::Connected;
        state.my_id = ME.into();
        state.set_config(serde_json::from_value(config()).unwrap());
        state.devices.get_mut(PC).unwrap().connected = true;
    }
    let (config_tx, commands) = mpsc::channel();
    let (files_tx, files_rx) = mpsc::channel();
    let (ctl_tx, ctl_rx) = mpsc::channel();
    let ui = Ui::new(shared.clone(), config_tx, files_tx, ctl_tx).unwrap();
    slint::select_bundled_translation("en").unwrap();
    ui.show();
    Test { ui, shared, commands, _receivers: (files_rx, ctl_rx) }
}

#[derive(Debug, PartialEq)]
enum Asked {
    Add(String, NewFolder),
    Change(FolderRef, FolderChange),
    Answer(OfferRef, Answer),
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

    /// With the mouse, in the middle of the element.
    fn press(&self, label: &str) {
        let element = self.element(label);
        let (at, size) = (element.absolute_position(), element.size());
        let position = LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let (button, window) = (PointerEventButton::Left, self.ui.window.window());
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    fn description(&self, label: &str) -> String {
        self.element(label).accessible_description().unwrap().into()
    }

    fn dialog(&self) -> DialogKind {
        self.data().get_dialog()
    }

    fn message(&self) -> String {
        self.data().get_message().into()
    }

    fn asked(&self) -> Vec<Asked> {
        let asked = |it| match it {
            Command::AddFolder { syncthing, new } => Some(Asked::Add(syncthing, new)),
            Command::ChangeFolder { folder, change } => Some(Asked::Change(folder, change)),
            Command::AnswerOffer { offer, answer } => Some(Asked::Answer(offer, answer)),
            _ => None,
        };
        self.commands.try_iter().filter_map(asked).collect()
    }

    /// The outcome of the last change of a folder.
    fn changed(&self, change: FolderChange, done: Result<Option<Problem>, Problem>) {
        self.ui.on_reply(Reply::FolderChanged { folder: folder("docs"), change, done });
    }

    /// Changes the configuration in Syncthing.
    fn configure(&self, change: impl FnOnce(&mut Value)) {
        let mut config = config();
        change(&mut config);
        self.shared.state().set_config(serde_json::from_value(config).unwrap());
        self.ui.refresh();
    }

    fn offer(&self, pending: Value) {
        self.shared.state().set_offers(serde_json::from_value(pending).unwrap());
        self.ui.refresh();
    }
}

fn folder(id: &str) -> FolderRef {
    FolderRef { syncthing: ME.into(), id: id.into(), path: format!("/{id}") }
}

fn from(device: &str, offer: Value) -> Value {
    json!({ "offeredBy": { device: offer } })
}

fn offer_of(folder: &str, device: &str, label: &str) -> OfferRef {
    OfferRef {
        device: DeviceRef { syncthing: ME.into(), id: device.into() },
        folder: folder.into(),
        offer: Offer { label: label.into(), ..Default::default() },
        declined: false,
    }
}

fn share(device: &str) -> FolderChange {
    FolderChange::Share { device: device.into() }
}

#[test]
fn a_click_on_an_empty_cell_offers_the_folder() {
    let test = open();
    let expected = || [Asked::Change(folder("docs"), share(PHONE))];
    test.press("Docs, Phone");
    assert_eq!(test.asked(), expected());
    assert_eq!(test.dialog(), DialogKind::None);
    // The window shows only what Syncthing has confirmed, and does one thing at a time.
    assert_eq!(test.element("Docs, Phone").accessible_checked(), Some(false));
    test.click("Docs, Phone");
    assert_eq!(test.asked(), []);
    test.changed(share(PHONE), Err(Msg::DeviceGone.into()));
    assert!(test.message().starts_with("Syncthing does not have this device"));
    test.click("Docs, Phone");
    assert_eq!(test.asked(), expected());
    test.changed(share(PHONE), Ok(None));

    // With the keyboard, and in the dialogs of the folder and of the device.
    for key in [Key::Home, Key::RightArrow, Key::RightArrow, Key::Space] {
        test.key(key);
    }
    assert_eq!(test.asked(), expected());
    test.changed(share(PHONE), Ok(None));
    test.data().invoke_open_dialog(DialogKind::Folder, 0);
    assert_eq!(test.description("Phone"), "Offline · offer the folder");
    test.press("Phone");
    assert_eq!((test.asked(), test.dialog()), (expected().into(), DialogKind::Folder));
    test.changed(share(PHONE), Ok(None));
    test.data().invoke_open_dialog(DialogKind::Device, 1);
    test.click("Docs");
    assert_eq!((test.asked(), test.dialog()), (expected().into(), DialogKind::Device));
}

#[test]
fn a_change_is_for_the_folder_that_the_window_shows() {
    let test = open();
    let move_folder = |path: &str| {
        let mut config = config();
        config["folders"][0]["path"] = json!(path);
        // The state is ahead: the window hears of it later.
        test.shared.state().set_config(serde_json::from_value(config).unwrap());
    };
    move_folder("/moved");
    test.press("Docs, Phone");
    assert_eq!(test.asked(), [Asked::Change(folder("docs"), share(PHONE))]);
    test.changed(share(PHONE), Ok(None));

    let refresh = || {
        move_folder("/docs");
        test.ui.refresh();
        move_folder("/moved");
    };
    for (kind, row, label) in [(DialogKind::Folder, 0, "Phone"), (DialogKind::Device, 1, "Docs")] {
        refresh();
        test.data().invoke_open_dialog(kind, row);
        test.press(label);
        assert_eq!(test.asked(), [Asked::Change(folder("docs"), share(PHONE))]);
        test.changed(share(PHONE), Ok(None));
        test.key(Key::Escape);
    }
    refresh();
    test.data().invoke_open_dialog(DialogKind::RemoveFolder, 0);
    test.click("Remove from this computer");
    assert_eq!(test.asked(), [Asked::Change(folder("docs"), FolderChange::Remove)]);
    test.changed(FolderChange::Remove, Err(Msg::FolderMoved.into()));
    test.data().invoke_close_dialog();
    refresh();
    test.data().invoke_open_dialog(DialogKind::Files, 0);
    let loaded = test._receivers.0.try_iter().find_map(|it| match it {
        FileCommand::LoadIgnores { folder } => Some(folder),
        _ => None,
    });
    assert_eq!(loaded, Some(folder("docs")));
}

#[test]
fn a_declined_offer_is_asked_about_before_the_folder_is_shared() {
    let test = open();
    test.configure(|config| {
        config["devices"][2]["ignoredFolders"] = json!([{ "id": "docs", "label": "Theirs" }]);
    });
    let warning = "Syncthing does not keep whether a declined folder is encrypted. If it is, accept it in Syncthing.";
    for (dialog, row, label) in [
        (DialogKind::None, 0, "Docs, Phone"),
        (DialogKind::Folder, 0, "Phone"),
        (DialogKind::Device, 1, "Docs"),
    ] {
        if dialog != DialogKind::None {
            test.data().invoke_open_dialog(dialog, row);
        }
        test.press(label);
        assert_eq!((test.dialog(), test.asked()), (DialogKind::Offer, vec![]), "{label}");
        assert!(test.find(warning).is_some());
        test.click("Back");
        assert_eq!(test.dialog(), dialog, "where it was opened");
        test.data().invoke_close_dialog();
    }
    // Pressing the key once more does not accept it.
    test.press("Docs, Phone");
    test.key(Key::Return);
    assert_eq!((test.dialog(), test.asked()), (DialogKind::None, vec![]));
    test.press("Docs, Phone");
    test.click("Accept folder");
    let offer = OfferRef { declined: true, ..offer_of("docs", PHONE, "Theirs") };
    assert_eq!(test.asked(), [Asked::Answer(offer, Answer::Existing(folder("docs")))]);
}

#[test]
fn a_key_that_is_held_does_not_answer() {
    let test = open();
    test.press("Docs, PC");
    assert_eq!(test.dialog(), DialogKind::RevokeOffer);
    let repeated = WindowEvent::KeyPressRepeated { text: Key::Return.into() };
    test.ui.window.window().dispatch_event(repeated);
    assert_eq!(test.dialog(), DialogKind::RevokeOffer);
    test.key(Key::Return);
    assert_eq!(test.dialog(), DialogKind::None, "the focus is on Back");
}

#[test]
fn a_share_ends_only_after_a_question() {
    let test = open();
    // Nobody has accepted it so far.
    test.press("Docs, PC");
    assert_eq!((test.dialog(), test.asked()), (DialogKind::RevokeOffer, vec![]));
    test.click("Back");
    assert_eq!((test.dialog(), test.asked()), (DialogKind::None, vec![]));
    let revoke = FolderChange::Revoke { device: PC.into() };
    test.press("Docs, PC");
    test.click("Revoke");
    assert_eq!(test.asked(), [Asked::Change(folder("docs"), revoke.clone())]);
    test.changed(revoke, Err(Msg::OfferAccepted.into()));
    assert!(test.message().contains("has accepted the folder meanwhile"));

    test.key(Key::Escape);
    let accept = || {
        let answer =
            json!({ "folder": "docs", "device": PC, "remoteState": "valid", "sequence": 1 });
        test.shared.state().set_completion(serde_json::from_value(answer).unwrap());
        test.ui.refresh();
    };
    // An answer that comes while the question is open makes it another question.
    test.press("Docs, PC");
    accept();
    assert_eq!(test.dialog(), DialogKind::None);
    assert!(test.message().contains("has accepted the folder meanwhile"));

    for ignore in [true, false] {
        test.data().invoke_open_dialog(DialogKind::Folder, 0);
        test.press("PC");
        assert_eq!((test.dialog(), test.asked()), (DialogKind::StopShare, vec![]));
        assert!(test.find("Phone has added this share and can add it again.").is_some());
        let check = "Do not show further offers of this folder";
        assert_eq!(test.element(check).accessible_checked(), Some(false), "off every time");
        if ignore {
            test.click(check);
        }
        test.click("Stop sharing");
        let stop = FolderChange::Stop { device: PC.into(), ignore };
        assert_eq!(test.asked(), [Asked::Change(folder("docs"), stop.clone())]);
        let after = ignore.then(|| Problem::new(Msg::StoppedNotIgnored, "why"));
        test.changed(stop, Ok(after));
        // Back where the question came from.
        assert_eq!(test.dialog(), DialogKind::Folder);
        assert_eq!(test.message().is_empty(), !ignore);
    }
}

#[test]
fn a_locked_cell_says_why() {
    let test = open();
    for (cell, reason) in [
        ("Docs, Safe", "This device is set as untrusted"),
        ("Encrypted, PC", "This folder holds encrypted data"),
        ("Encrypted, Phone", "This folder holds encrypted data"),
    ] {
        assert_eq!(test.element(cell).accessible_read_only(), Some(true));
        assert!(test.description(cell).contains(reason), "{cell}");
        test.press(cell);
        assert!(test.message().starts_with(reason), "{cell}");
        assert_eq!((test.asked(), test.dialog()), (vec![], DialogKind::None));
        test.data().set_message("".into());
    }
    let list = |row, device, expected: &str| {
        test.data().invoke_open_dialog(DialogKind::Folder, row);
        assert!(test.description(device).starts_with(expected), "{}", test.description(device));
        test.key(Key::Escape);
    };
    list(0, "Safe", "This device is set as untrusted");
    list(1, "PC", "Waiting for an answer. This folder holds encrypted data");
    test.offer(json!({ "docs": from(PHONE, json!({ "receiveEncrypted": true })) }));
    test.press("Docs, Phone");
    assert!(test.message().starts_with("This device offers the folder encrypted"));
    assert_eq!(test.asked(), []);
}

#[test]
fn an_offer_is_accepted_with_a_place_and_a_mode() {
    let test = open();
    test.offer(json!({ "new": from(PC, json!({ "label": "../Photos\u{202e}\n2026" })) }));
    assert_eq!(test.description("Inbox"), "1 request");
    test.click("Inbox");
    test.press("../Photos 2026");
    assert_eq!(test.dialog(), DialogKind::Offer);
    // Whatever the other device has written, the place is one in the usual directory.
    let proposed = ["/home/me", "_Photos 2026"].join(MAIN_SEPARATOR_STR);
    assert_eq!(test.data().get_new_folder_path(), proposed.as_str());
    let mode = test.element("Mode on this computer");
    assert_eq!(mode.accessible_role(), Some(AccessibleRole::Combobox));
    assert_eq!(mode.accessible_value().unwrap(), "Send and receive");
    mode.invoke_accessible_default_action();
    test.press("Receive only");
    assert!(test.find("Send only").is_none(), "the list is closed again");
    test.data().set_new_folder_path("/other place".into());
    test.click("Accept folder");
    let offer = offer_of("new", PC, "../Photos\u{202e}\n2026");
    let new = NewFolder {
        // As in Syncthing's own interface.
        label: "../Photos\u{202e}\n2026".into(),
        path: "/other place".into(),
        mode: FolderMode::ReceiveOnly,
        with_files: false,
    };
    let answer = Answer::New(new.clone());
    assert_eq!(test.asked(), [Asked::Answer(offer.clone(), answer.clone())]);

    // There are files: nothing is done before the user has agreed.
    let reply = |answer, done| {
        test.ui.on_reply(Reply::OfferAnswered { offer: offer.clone(), answer, done });
    };
    reply(answer.clone(), Err(Msg::DirectoryNotEmpty.into()));
    assert_eq!((test.dialog(), test.asked()), (DialogKind::UseDirectory, vec![]));
    assert!(test.find("There are files in /other place already.").is_some());
    test.click("Back");
    assert_eq!(test.dialog(), DialogKind::Offer);
    let data = test.data();
    assert_eq!(
        (data.get_new_folder_path().as_str(), data.get_new_folder_mode()),
        ("/other place", FolderMode::ReceiveOnly)
    );
    test.click("Accept folder");
    test.asked();
    reply(answer, Err(Msg::DirectoryNotEmpty.into()));
    test.click("Use this directory");
    let answer = Answer::New(NewFolder { with_files: true, ..new });
    assert_eq!(test.asked(), [Asked::Answer(offer.clone(), answer.clone())]);

    // The folder is in the state before the reply comes, and that is no change from outside.
    test.offer(json!({}));
    test.configure(|config| {
        let new = json!({ "id": "new", "label": "New", "path": "/other place" });
        config["folders"].as_array_mut().unwrap().push(new);
    });
    assert_eq!((test.dialog(), test.message()), (DialogKind::UseDirectory, String::new()));
    reply(answer, Ok(None));
    assert_eq!(test.dialog(), DialogKind::Folder);
    let row = test.data().get_folders().row_data(test.data().get_subject() as usize).unwrap();
    assert_eq!(row.id, "new");
}

#[test]
fn long_names_leave_the_buttons_in_the_smallest_window() {
    let test = open();
    let height = 560.0;
    test.ui.window.window().set_size(slint::LogicalSize::new(800.0, height));
    let long = "WORD ".repeat(100);
    test.configure(|config| {
        config["folders"][0]["label"] = json!(long);
        config["devices"][1]["name"] = json!(long);
        config["devices"][2]["name"] = json!(long);
        config["devices"][2]["ignoredFolders"] = json!([{ "id": "docs", "label": long }]);
    });
    test.offer(json!({ "new": from(PC, json!({ "label": long })) }));
    let fits = |button: &str| {
        let button = test.element(button);
        assert!(button.absolute_position().y + button.size().height < height);
    };
    test.data().invoke_open_offer("new".into(), PC.into(), false);
    fits("Accept folder");
    test.data().invoke_open_offer("docs".into(), PHONE.into(), true);
    fits("Accept folder");
    test.data().invoke_open_dialog(DialogKind::StopShare, 0);
    fits("Stop sharing");
}

#[test]
fn an_offer_is_declined_for_now_or_permanently() {
    let test = open();
    let pending = json!({ "new": from(PC, json!({ "label": "New" })) });
    for (forever, answer) in [(false, Answer::Dismiss), (true, Answer::Ignore)] {
        test.offer(pending.clone());
        test.data().invoke_open_offer("new".into(), PC.into(), false);
        let check = test.element("Decline permanently");
        assert_eq!(check.accessible_checked(), Some(false), "off for every offer");
        if forever {
            test.click("Decline permanently");
        }
        test.click("Decline");
        let offer = offer_of("new", PC, "New");
        assert_eq!(test.asked(), [Asked::Answer(offer.clone(), answer.clone())]);
        test.offer(json!({}));
        test.ui.on_reply(Reply::OfferAnswered { offer, answer, done: Ok(None) });
        assert_eq!((test.dialog(), test.message()), (DialogKind::None, String::new()));
    }

    test.configure(|config| {
        config["devices"][1]["ignoredFolders"] = json!([{ "id": "new", "label": "New" }]);
    });
    assert_eq!(test.description("Inbox"), "No requests");
    test.click("Inbox");
    test.press("New");
    assert!(test.find("Decline").is_none() && test.find("Decline permanently").is_none());
    test.click("Accept folder");
    let asked = test.asked();
    let [Asked::Answer(offer, Answer::New(_))] = &asked[..] else { panic!("{asked:?}") };
    assert_eq!(*offer, OfferRef { declined: true, ..offer_of("new", PC, "New") });
}

#[test]
fn an_offer_of_a_folder_that_is_here_shares_it() {
    let test = open();
    test.offer(json!({ "docs": from(PHONE, json!({ "label": "Theirs" })) }));
    test.data().invoke_open_offer("docs".into(), PHONE.into(), false);
    assert_eq!(test.data().get_offer_here(), "/docs");
    assert!(test.find("Where to save it").is_none());
    assert!(test.find("Mode on this computer").is_none());
    test.click("Accept folder");
    let answer = Answer::Existing(folder("docs"));
    assert_eq!(test.asked(), [Asked::Answer(offer_of("docs", PHONE, "Theirs"), answer)]);
}

#[test]
fn an_encrypted_offer_has_no_mode_or_cannot_be_accepted() {
    let test = open();
    test.offer(json!({
        "store": from(PC, json!({ "label": "Store", "receiveEncrypted": true })),
        "key": from(PC, json!({ "label": "Key", "remoteEncrypted": true })),
        "docs": from(PHONE, json!({ "label": "Docs", "receiveEncrypted": true })),
        "enc": from(PHONE, json!({ "label": "Encrypted", "receiveEncrypted": true })),
        "plain": from(SAFE, json!({ "label": "Plain" })),
    }));
    test.data().invoke_open_offer("store".into(), PC.into(), false);
    assert!(test.find("Mode on this computer").is_none());
    assert!(test.find("Accept folder").is_some());
    for (folder, device, reason) in [
        ("key", PC, "This device offers the folder encrypted"),
        ("docs", PHONE, "This device offers the folder encrypted"),
        ("enc", PHONE, "This folder holds encrypted data"),
        ("plain", SAFE, "This device is set as untrusted"),
    ] {
        test.data().invoke_open_offer(folder.into(), device.into(), false);
        assert!(test.find("Accept folder").is_none() && test.find("Where to save it").is_none());
        let texts = ElementHandle::find_by_element_type_name(&test.ui.window, "Text");
        let labels: Vec<_> = texts.filter_map(|it| it.accessible_label()).collect();
        assert!(labels.iter().any(|it| it.starts_with(reason)), "{folder}: {labels:?}");
        // The key Enter in a field is no way around it.
        test.data().invoke_save_folder();
        assert_eq!(test.asked(), []);
        assert!(test.find("Decline").is_some());
    }
}

#[test]
fn a_dialog_ends_when_its_subject_changes() {
    let test = open();
    let ends = |open: &dyn Fn(), change: &dyn Fn(), message: &str| {
        test.configure(|_| {});
        test.offer(json!({ "new": from(PC, json!({ "label": "New" })) }));
        open();
        assert_ne!(test.dialog(), DialogKind::None);
        change();
        assert_eq!(test.dialog(), DialogKind::None, "{message}");
        assert!(test.message().starts_with(message), "{}", test.message());
        test.data().set_message("".into());
    };
    let offer = || test.data().invoke_open_offer("new".into(), PC.into(), false);
    let stop = || test.data().invoke_toggle_share(0, 0);
    let moved = || test.configure(|config| config["folders"][0]["path"] = json!("/moved"));
    ends(&offer, &|| test.offer(json!({})), "This offer is not open");
    let renamed = || test.offer(json!({ "new": from(PC, json!({ "label": "Other" })) }));
    ends(&offer, &renamed, "The offer has changed");
    let encrypted = json!({ "label": "New", "receiveEncrypted": true });
    ends(&offer, &|| test.offer(json!({ "new": from(PC, encrypted.clone()) })), "The offer has");
    let appears = || {
        test.configure(|config| {
            let new = json!({ "id": "new", "path": "/new" });
            config["folders"].as_array_mut().unwrap().push(new);
        });
    };
    ends(&offer, &appears, "The offer has changed");
    for kind in [DialogKind::Folder, DialogKind::RemoveFolder] {
        let dialog = || test.data().invoke_open_dialog(kind, 0);
        ends(&dialog, &moved, "The folder has another directory");
        let gone = || test.configure(|config| config["folders"] = json!([]));
        ends(&dialog, &gone, "Syncthing does not have this folder");
    }
    ends(&stop, &moved, "The folder has another directory");
    let unshared = || test.configure(|config| config["folders"][0]["devices"] = json!([]));
    ends(&stop, &unshared, "The folder is not shared with this device");
    let another = || {
        test.shared.state().set_my_id("OTHER");
        test.ui.refresh();
        test.shared.state().set_my_id(ME);
    };
    ends(&stop, &another, "Another Syncthing is running");
    assert_eq!(test.asked(), []);
}

#[test]
fn a_new_folder_leads_to_the_devices() {
    let test = open();
    let add = |label: &str, path: &str, mode| {
        test.data().invoke_open_dialog(DialogKind::AddFolder, -1);
        assert_eq!(test.data().get_new_folder_path(), "", "nothing is left from before");
        assert_eq!(test.element("Add folder").accessible_enabled(), Some(false));
        test.data().set_new_folder_name(label.into());
        test.data().set_new_folder_path(path.into());
        test.data().set_new_folder_mode(mode);
        test.key(Key::Return);
        test.asked()
    };
    let new = |label: &str, path: &str, mode| {
        let (label, path) = (label.into(), path.into());
        [Asked::Add(ME.into(), NewFolder { label, path, mode, with_files: false })]
    };
    assert_eq!(
        add("", "/home/me/Pictures", FolderMode::SendReceive),
        new("Pictures", "/home/me/Pictures", FolderMode::SendReceive)
    );
    let refused = Problem::new(Msg::PathOverlaps, "Docs");
    test.ui.on_reply(Reply::FolderAdded(Err(refused)));
    assert_eq!(test.dialog(), DialogKind::AddFolder);
    assert!(test.message().contains("same as Docs"));

    let mode = FolderMode::SendOnly;
    assert_eq!(add(" My name ", "/docs2", mode), new("My name", "/docs2", mode));
    test.configure(|config| {
        let new = json!({ "id": "new", "label": "My name", "path": "/docs2" });
        config["folders"].as_array_mut().unwrap().push(new);
    });
    test.ui.on_reply(Reply::FolderAdded(Ok(("new".into(), None))));
    assert_eq!((test.dialog(), test.data().get_subject()), (DialogKind::Folder, 2));
}

#[test]
fn a_late_answer_leaves_a_dialog_that_was_opened_since() {
    let test = open();
    let add = || {
        test.data().invoke_open_dialog(DialogKind::AddFolder, -1);
        test.data().set_new_folder_path("/first".into());
        test.click("Add folder");
        assert_eq!(test.asked().len(), 1);
    };
    let types = || {
        let before = test.data().get_new_folder_path();
        test.key("x");
        test.data().get_new_folder_path() != before
    };
    for answer in [Ok(("docs".into(), None)), Err(Msg::DirectoryNotEmpty.into())] {
        add();
        assert!(!types(), "it would be lost");
        test.click("Cancel");
        test.data().invoke_open_dialog(DialogKind::AddFolder, -1);
        assert!(!types());
        test.ui.on_reply(Reply::FolderAdded(answer));
        assert_eq!((test.dialog(), test.message()), (DialogKind::AddFolder, String::new()));
        assert!(types());
        test.click("Cancel");
    }

    // Another question about the same folder.
    test.data().invoke_open_dialog(DialogKind::Folder, 0);
    test.data().invoke_set_mode(FolderMode::SendOnly);
    let change = FolderChange::SetMode { from: FolderMode::SendReceive, to: FolderMode::SendOnly };
    assert_eq!(test.asked(), [Asked::Change(folder("docs"), change.clone())]);
    test.click("Remove from this computer");
    test.changed(change, Ok(None));
    assert_eq!(test.dialog(), DialogKind::RemoveFolder);
}

#[test]
fn a_folder_is_resumed_or_removed_after_a_question() {
    let test = open();
    let ask = |row: i32, button: &str| {
        test.data().invoke_open_dialog(DialogKind::Folder, row);
        test.click(button);
        assert_eq!(test.asked(), []);
    };
    ask(0, "Remove from this computer");
    assert!(test.find("Resume").is_none(), "it is not paused");
    test.click("Cancel");
    assert_eq!(test.dialog(), DialogKind::Folder);
    ask(2, "Resume");
    test.click("Resume");
    assert_eq!(test.asked(), [Asked::Change(folder("rest"), FolderChange::Resume)]);
    test.configure(|config| config["folders"][2]["paused"] = json!(false));
    test.changed(FolderChange::Resume, Ok(None));
    assert_eq!((test.dialog(), test.data().get_subject()), (DialogKind::Folder, 2));

    ask(2, "Remove from this computer");
    test.click("Remove from this computer");
    assert_eq!(test.asked(), [Asked::Change(folder("rest"), FolderChange::Remove)]);
    test.configure(|config| drop(config["folders"].as_array_mut().unwrap().pop()));
    assert_eq!((test.dialog(), test.message()), (DialogKind::None, String::new()));
    test.changed(FolderChange::Remove, Ok(None));
    assert_eq!((test.dialog(), test.message()), (DialogKind::None, String::new()));
}

#[test]
fn an_offer_is_announced_once_with_its_names() {
    let test = open();
    let mut state = test.shared.state();
    let pending = json!({ "new": from(PC, json!({ "label": "New" })) });
    let mut set = |pending: &Value| {
        state.set_offers(serde_json::from_value(pending.clone()).unwrap());
        state.new_offers()
    };
    assert_eq!(set(&pending), [("PC".into(), "New".into())]);
    assert_eq!(set(&json!({})), []);
    assert_eq!(set(&pending), [], "it comes back with every connection");
    drop(state);
    test.ui.on_notice(Notice::Offered { device: "PC".into(), folder: "New".into() });
    let notified = test.commands.try_iter().find_map(|it| match it {
        Command::Notify { title, text } => Some((title, text)),
        _ => None,
    });
    let text = "PC offers the folder New. The offer is in the inbox.".to_owned();
    assert_eq!(notified, Some(("A folder is offered".into(), text)));
}
