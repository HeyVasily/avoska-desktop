//! Connecting, declining and removing devices in the window, without a display and a Syncthing.

use avoska_desktop::edit::{DeviceChange, Origin};
use avoska_desktop::events::{Ctl, Notice};
use avoska_desktop::gen_ui::{Data, DialogKind};
use avoska_desktop::problem::{Msg, Problem};
use avoska_desktop::state::{ConnState, Shared};
use avoska_desktop::types::Config;
use avoska_desktop::ui::Ui;
use avoska_desktop::worker::{Command, DeviceRef, FileCommand, Reply};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, init_no_event_loop};
use serde_json::{Value, json};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Global, Model, SharedString};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::Duration;

const ME: &str = "MYSELF7-AAAAAAA-BBBBBBB";
const KNOWN: &str = "KNOWN77-AAAAAAA-BBBBBBB";
const PHONE: &str = "PHONE77-AAAAAAA-BBBBBBB";
const TABLET: &str = "TABLET7-AAAAAAA-BBBBBBB";

struct Test {
    ui: Rc<Ui>,
    shared: Arc<Shared>,
    commands: mpsc::Receiver<Command>,
    _receivers: (mpsc::Receiver<FileCommand>, mpsc::Receiver<Ctl>),
}

/// The configuration with these devices and ignored devices.
fn config(devices: &[&str], ignored: &[&str]) -> Config {
    let device = |id: &&str| json!({ "deviceID": id, "name": format!("Name of {}", &id[..7]) });
    let all = |ids: &[&str]| ids.iter().map(device).collect::<Vec<_>>();
    let config = json!({ "devices": all(devices), "remoteIgnoredDevices": all(ignored) });
    serde_json::from_value(config).unwrap()
}

/// This computer and one device; the phone asks for a connection.
fn open() -> Test {
    init_no_event_loop();
    let shared = Arc::new(Shared::default());
    {
        let mut state = shared.state();
        state.conn = ConnState::Connected;
        state.my_id = ME.into();
        state.set_config(config(&[ME, KNOWN], &[]));
    }
    let (config_tx, commands) = mpsc::channel();
    let (files_tx, files_rx) = mpsc::channel();
    let (ctl_tx, ctl_rx) = mpsc::channel();
    let ui = Ui::new(shared.clone(), config_tx, files_tx, ctl_tx).unwrap();
    slint::select_bundled_translation("en").unwrap();
    let test = Test { ui, shared, commands, _receivers: (files_rx, ctl_rx) };
    test.ask(json!({ PHONE: { "name": "Pho\u{202e}ne\n", "address": "192.0.2.7:22000" } }));
    test.ui.show();
    test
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

    /// Replaces the requests.
    fn ask(&self, pending: Value) {
        self.shared.state().set_requests(serde_json::from_value(pending).unwrap());
        self.ui.refresh();
    }

    fn dialog(&self) -> DialogKind {
        self.data().get_dialog()
    }

    fn changes(&self) -> Vec<(DeviceRef, DeviceChange)> {
        let change = |it| match it {
            Command::ChangeDevice { device, change } => Some((device, change)),
            _ => None,
        };
        self.commands.try_iter().filter_map(change).collect()
    }

    fn reply(&self, id: &str, change: DeviceChange, done: Result<(), Problem>) {
        let done = done.map(|()| None);
        self.ui.on_reply(Reply::DeviceChanged { id: id.into(), change, done });
    }

    fn enter(&self, text: &str) {
        self.data().set_entered_id(text.into());
        self.click("Continue");
        let asks = |it| matches!(it, Command::CheckId { text: asked } if asked == text);
        assert!(self.commands.try_iter().any(asks), "{text}");
    }
}

fn device(id: &str) -> DeviceRef {
    DeviceRef { syncthing: ME.into(), id: id.into() }
}

fn add(name: &str, owner: &str) -> DeviceChange {
    DeviceChange::Add { origin: Origin::Request, name: name.into(), owner: owner.into() }
}

fn add_from(origin: Origin, name: &str) -> DeviceChange {
    DeviceChange::Add { origin, name: name.into(), owner: String::new() }
}

#[test]
fn a_request_is_accepted_once_and_becomes_a_device() {
    let test = open();
    assert_eq!(test.element("Inbox").accessible_description().unwrap(), "1 request");
    test.click("Inbox");
    // What the device says about itself is only shown in a safe form.
    let row = test.element("Phone");
    assert_eq!(row.accessible_description().unwrap(), "PHONE77-AAAAAAA · 192.0.2.7:22000");
    row.invoke_accessible_default_action();
    assert_eq!(test.dialog(), DialogKind::Request);
    assert_eq!(test.element("Device ID").accessible_value().unwrap(), PHONE);

    test.data().set_peer_owner(" Аня ".into());
    test.click("Accept");
    test.click("Accept");
    assert_eq!(test.changes(), [(device(PHONE), add("Phone", "Аня"))], "one at a time");
    assert_eq!(test.element("Accept").accessible_enabled(), Some(false));

    // The change is in the state before the reply comes. It is not a change from outside.
    test.shared.state().set_config(config(&[ME, KNOWN, PHONE], &[]));
    test.ask(json!({}));
    assert_eq!((test.dialog(), test.data().get_message()), (DialogKind::Request, "".into()));
    test.reply(PHONE, add("Phone", "Аня"), Ok(()));
    assert_eq!(test.dialog(), DialogKind::Device);
    let row = test.data().get_devices().row_data(test.data().get_subject() as usize).unwrap();
    assert_eq!(row.id, PHONE);
    assert!(test.data().get_requests().row_count() == 0 && !test.data().get_changing());
}

#[test]
fn declining_is_for_now_unless_the_user_says_otherwise() {
    let test = open();
    for (forever, change) in [(false, DeviceChange::Dismiss), (true, DeviceChange::Ignore)] {
        test.data().invoke_open_request(PHONE.into());
        let check = test.element("Decline permanently");
        assert_eq!(check.accessible_role(), Some(AccessibleRole::Checkbox));
        assert_eq!(check.accessible_checked(), Some(false), "off for every request");
        if forever {
            test.click("Decline permanently");
            assert_eq!(test.element("Decline permanently").accessible_checked(), Some(true));
        }
        test.click("Decline");
        assert_eq!(test.changes(), [(device(PHONE), change.clone())]);
        test.reply(PHONE, change, Ok(()));
        assert_eq!(test.dialog(), DialogKind::None);
    }

    // Declined before: it can only be accepted.
    test.shared.state().set_config(config(&[ME], &[PHONE]));
    test.ask(json!({}));
    assert_eq!(test.element("Inbox").accessible_description().unwrap(), "No requests");
    test.click("Inbox");
    test.click("Name of PHONE77");
    assert!(test.find("Decline").is_none() && test.find("Decline permanently").is_none());
    test.click("Accept");
    assert_eq!(test.changes(), [(device(PHONE), add_from(Origin::Declined, "Name of PHONE77"))]);
}

#[test]
fn a_request_that_goes_away_closes_its_dialog() {
    let test = open();
    test.data().invoke_open_request(PHONE.into());
    // The text of the user stays when the device asks again under another name.
    test.data().set_peer_name("mine".into());
    test.ask(json!({ PHONE: { "name": "Other" }, TABLET: { "name": "Tablet" } }));
    assert_eq!(test.dialog(), DialogKind::Request);
    assert_eq!(
        (test.data().get_peer().name, test.data().get_peer_name()),
        ("Other".into(), "mine".into())
    );
    test.ask(json!({ TABLET: { "name": "Tablet" } }));
    assert_eq!(test.dialog(), DialogKind::None);
    assert_eq!(test.data().get_message(), "This request is not open any more.");
    test.data().invoke_connect_peer();
    test.data().invoke_decline_peer();
    assert!(test.changes().is_empty(), "there is nothing to answer");
}

#[test]
fn a_failure_keeps_the_dialog_and_can_be_repeated() {
    let test = open();
    test.data().invoke_open_request(PHONE.into());
    test.click("Accept");
    assert_eq!(test.changes().len(), 1);
    test.reply(PHONE, add("", ""), Err(Problem::new(Msg::Http, "500 no\nroom")));
    assert_eq!(test.dialog(), DialogKind::Request);
    assert_eq!(test.data().get_message(), "Syncthing answered: 500 no room");
    test.click("Accept");
    assert_eq!(test.changes().len(), 1);
    // Without Syncthing nothing can be answered.
    test.reply(PHONE, add("", ""), Err(Msg::NotConnected.into()));
    test.shared.state().conn = ConnState::NotRunning;
    test.ui.refresh();
    assert_eq!(test.element("Accept").accessible_enabled(), Some(false));
    test.data().invoke_connect_peer();
    assert!(test.changes().is_empty());
}

#[test]
fn an_entered_id_is_checked_before_anything_is_changed() {
    let test = open();
    test.click("Connect device");
    test.click("Enter ID");
    assert_eq!(test.element("Continue").accessible_enabled(), Some(false));
    let checked = |text: &str, id: Result<&str, Msg>| {
        test.enter(text);
        let id = id.map(str::to_owned).map_err(Problem::from);
        test.ui.on_reply(Reply::IdChecked { text: text.into(), id });
        (test.dialog(), test.data().get_id_problem())
    };
    let code = DialogKind::ConnectCode;
    assert_eq!(checked("x", Err(Msg::NotADeviceId)), (code, Msg::NotADeviceId));
    assert!(
        test.find("This is not a device ID. It has 8 groups of 7 Latin letters and digits.")
            .is_some()
    );
    assert_eq!(checked("me", Ok(ME)), (code, Msg::OwnDeviceId));
    assert_eq!(checked("known", Ok(KNOWN)), (code, Msg::DeviceKnown));
    // An answer about a text that is not there any more.
    test.enter("old");
    test.data().set_entered_id("new".into());
    test.ui.on_reply(Reply::IdChecked { text: "old".into(), id: Ok(TABLET.into()) });
    assert_eq!(test.dialog(), code);

    assert_eq!(checked("tablet", Ok(TABLET)).0, DialogKind::Verify);
    assert_eq!(test.element("Device ID").accessible_value().unwrap(), TABLET);
    test.click("Back");
    assert_eq!((test.dialog(), test.data().get_entered_id()), (code, "tablet".into()));
    assert_eq!(checked("tablet", Ok(TABLET)).0, DialogKind::Verify);
    test.click("The IDs match");
    assert_eq!(test.changes(), [(device(TABLET), add_from(Origin::Entered, ""))]);
}

#[test]
fn the_local_network_is_only_asked_while_it_is_shown() {
    let test = open();
    let asked = || {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(20));
        test.commands.try_iter().filter(|it| matches!(it, Command::FindNearby { .. })).count()
    };
    assert_eq!(asked(), 0);
    test.click("Connect device");
    assert_eq!(asked(), 1, "one request at a time");
    let found = json!({
        TABLET: { "addresses": ["tcp://192.0.2.9:22000", "quic://192.0.2.9:22000"] },
        KNOWN: { "addresses": ["tcp://192.0.2.1:22000"] },
        ME: { "addresses": null },
    });
    let answer = |visit| {
        let found = serde_json::from_value(found.clone()).unwrap();
        test.ui.on_reply(Reply::Nearby { visit, found });
    };
    answer(1);
    assert_eq!(test.data().get_nearby().row_count(), 1);
    assert_eq!(
        test.element("TABLET7-AAAAAAA").accessible_description().unwrap(),
        "192.0.2.9:22000"
    );
    assert_eq!(asked(), 1);
    // No answer at all changes nothing.
    test.ui.on_reply(Reply::Nearby { visit: 1, found: None });
    assert_eq!((asked(), test.data().get_nearby().row_count()), (1, 1));

    test.click("My ID");
    assert_eq!(asked(), 0);
    // The answer to the last question of the first visit comes during the second one.
    test.click("Nearby");
    answer(1);
    assert_eq!((asked(), test.data().get_nearby().row_count()), (1, 0), "nothing old is shown");
    assert!(!test.data().get_nearby_known());
    answer(2);
    test.data().set_entered_id("left on the other page".into());
    test.click("TABLET7-AAAAAAA");
    assert_eq!((test.dialog(), test.data().get_peer().id), (DialogKind::Verify, TABLET.into()));
    assert_eq!(asked(), 0);
    test.click("Back");
    assert_eq!(test.dialog(), DialogKind::ConnectNear);

    // The window goes to the tray, or without one it is minimized.
    answer(3);
    test.ui.window.window().dispatch_event(WindowEvent::CloseRequested);
    assert_eq!(test.dialog(), DialogKind::None);
    test.commands.try_iter().for_each(drop);
    assert_eq!(asked(), 0);
}

#[test]
fn a_device_is_removed_after_a_confirmation() {
    let test = open();
    test.data().invoke_open_dialog(DialogKind::Device, 0);
    test.click("Remove device");
    assert_eq!(test.dialog(), DialogKind::RemoveDevice);
    assert!(test.changes().is_empty());
    test.click("Cancel");
    assert_eq!(test.dialog(), DialogKind::Device);
    test.click("Remove device");
    test.click("Remove");
    test.click("Remove");
    assert_eq!(test.changes(), [(device(KNOWN), DeviceChange::Remove)]);
    test.shared.state().set_config(config(&[ME], &[]));
    test.ui.refresh();
    assert_eq!(test.dialog(), DialogKind::RemoveDevice, "its own change is not a surprise");
    test.reply(KNOWN, DeviceChange::Remove, Ok(()));
    assert_eq!((test.dialog(), test.data().get_message()), (DialogKind::None, "".into()));

    // Removed somewhere else, before the click.
    test.shared.state().set_config(config(&[ME, KNOWN], &[]));
    test.ui.refresh();
    test.data().invoke_open_dialog(DialogKind::RemoveDevice, 0);
    test.shared.state().set_config(config(&[ME], &[]));
    test.ui.refresh();
    assert_eq!(test.dialog(), DialogKind::None);
    assert_eq!(test.data().get_message(), "Syncthing does not have this device any more.");
}

#[test]
fn an_answer_goes_to_the_syncthing_that_was_shown() {
    let test = open();
    test.data().invoke_open_request(PHONE.into());
    // The dialog is still open when another one takes its place.
    test.shared.state().my_id = "OTHER".into();
    test.data().invoke_connect_peer();
    assert_eq!(test.changes(), [(device(PHONE), add("Phone", ""))]);
}

/// The other Syncthing has the same devices, so nothing but its own ID tells them apart.
#[test]
fn no_step_of_a_dialog_goes_over_to_another_syncthing() {
    let test = open();
    let switch = |id: &str| test.shared.state().my_id = id.into();
    // Behind the card of the device, before the window shows the other one.
    test.data().invoke_open_dialog(DialogKind::Device, 0);
    switch("OTHER");
    test.click("Remove device");
    test.click("Cancel");
    test.click("Remove device");
    test.click("Remove");
    assert_eq!(test.changes(), [(device(KNOWN), DeviceChange::Remove)]);
    test.reply(KNOWN, DeviceChange::Remove, Err(Msg::AnotherSyncthing.into()));
    let message = "Another Syncthing is running now. Nothing was changed.";
    assert_eq!((test.dialog(), test.data().get_message().as_str()), (DialogKind::None, message));

    switch(ME);
    test.ui.refresh();
    // Even the first dialog belongs to what is on the screen.
    switch("OTHER");
    test.click("Inbox");
    test.click("Phone");
    test.click("Accept");
    assert_eq!(test.changes(), [(device(PHONE), add("Phone", ""))]);
    test.reply(PHONE, add("Phone", ""), Err(Msg::AnotherSyncthing.into()));

    test.click("Connect device");
    switch("THIRD");
    test.ui.refresh();
    assert_eq!((test.dialog(), test.data().get_message().as_str()), (DialogKind::None, message));
}

#[test]
fn a_declined_device_is_no_open_request() {
    let test = open();
    test.data().invoke_open_request(PHONE.into());
    // Declined permanently somewhere else.
    test.shared.state().set_config(config(&[ME], &[PHONE]));
    test.ask(json!({}));
    assert_eq!(test.dialog(), DialogKind::None);
    assert_eq!(test.data().get_message(), "This request is not open any more.");
}

#[test]
fn only_spaces_are_no_id() {
    let test = open();
    test.click("Connect device");
    test.click("Enter ID");
    test.enter("  ");
    test.ui.on_reply(Reply::IdChecked { text: "  ".into(), id: Err(Msg::NotADeviceId.into()) });
    assert_eq!(test.data().get_id_problem(), Msg::NotADeviceId);
}

#[test]
fn a_name_has_its_limit_while_it_is_typed() {
    let test = open();
    let long = "я".repeat(500);
    test.data().invoke_open_request(PHONE.into());
    test.data().set_peer_name(long.as_str().into());
    test.data().set_peer_owner(long.as_str().into());
    test.key(Key::Tab);
    for get in [Data::get_peer_name, Data::get_peer_owner] {
        test.key(Key::End);
        test.key("x");
        assert_eq!(get(&test.data()).chars().count(), 500);
        test.key(Key::Backspace);
        assert_eq!(get(&test.data()).chars().count(), 499);
        test.key(Key::Tab);
    }
    test.click("Accept");
    let [(_, DeviceChange::Add { name, owner, .. })] = &test.changes()[..] else { panic!() };
    assert!([name, owner].iter().all(|it| it.chars().count() == 499 && !it.contains('…')));
}

#[test]
fn a_name_and_an_owner_can_be_changed_later() {
    let test = open();
    let edit = |name: Option<&str>, owner: Option<&str>| DeviceChange::Edit {
        name: name.map(Into::into),
        owner: owner.map(Into::into),
    };
    let open_fields = || {
        test.data().invoke_open_dialog(DialogKind::Device, 0);
        test.click("Name and owner");
        assert_eq!(test.dialog(), DialogKind::EditDevice);
    };
    open_fields();
    assert_eq!(test.data().get_peer_name(), "Name of KNOWN77");
    // Nothing was changed, so nothing is sent.
    test.click("Save");
    assert_eq!((test.dialog(), test.changes().len()), (DialogKind::Device, 0));

    open_fields();
    // The first field has the keyboard.
    test.key("2");
    test.key(Key::Tab);
    test.key("Аня");
    test.key(Key::Return);
    let name = test.data().get_peer_name();
    let change = edit(Some(&name), Some("Аня"));
    assert_eq!(test.changes(), [(device(KNOWN), change.clone())]);
    test.shared.state().owners = [(KNOWN.into(), "Аня".into())].into();
    test.reply(KNOWN, change, Ok(()));
    assert_eq!(test.dialog(), DialogKind::Device);

    open_fields();
    test.data().set_peer_owner("".into());
    test.click("Save");
    assert_eq!(test.changes(), [(device(KNOWN), edit(None, Some("")))]);
    test.reply(KNOWN, edit(None, None), Err(Msg::NotConnected.into()));
    assert_eq!(test.dialog(), DialogKind::EditDevice, "it can be repeated");

    // A device without a name shows its ID, which must not become the name.
    test.click("Cancel");
    let give_name = |name: &str| {
        let device = json!({ "deviceID": KNOWN, "name": name });
        let config = json!({ "devices": [device] });
        test.shared.state().set_config(serde_json::from_value(config).unwrap());
        test.ui.refresh();
    };
    give_name("");
    test.click("Name and owner");
    assert_eq!(test.data().get_peer_name(), "");

    // The same text as a name can be cleared.
    test.click("Cancel");
    give_name("KNOWN77");
    test.click("Name and owner");
    assert_eq!(test.data().get_peer_name(), "KNOWN77");
    test.data().set_peer_name("".into());
    test.click("Save");
    assert_eq!(test.changes(), [(device(KNOWN), edit(Some(""), None))]);
    test.reply(KNOWN, edit(Some(""), None), Ok(()));
    test.click("Name and owner");

    // What is there already is not corrected on the way.
    test.click("Cancel");
    give_name("two  spaces ");
    test.click("Name and owner");
    test.click("Save");
    assert_eq!(test.changes(), []);
}

#[test]
fn a_late_answer_takes_nothing_away() {
    let test = open();
    let change = DeviceChange::Edit { name: None, owner: Some("Ann".into()) };
    let save = || {
        test.data().invoke_open_dialog(DialogKind::EditDevice, 0);
        test.data().set_peer_owner("Ann".into());
        test.click("Save");
        assert_eq!(test.changes(), [(device(KNOWN), change.clone())]);
    };
    let types = || {
        let before = test.data().get_peer_name();
        test.key("x");
        test.data().get_peer_name() != before
    };
    // Neither in the same dialog nor in the next one can anything be typed that gets lost.
    save();
    assert!(!types());
    test.click("Cancel");
    test.click("Name and owner");
    assert!(!types());
    test.reply(KNOWN, change.clone(), Err(Msg::NotConnected.into()));
    assert!(types());

    // Another question about the device stays open.
    save();
    test.click("Cancel");
    test.click("Remove device");
    test.reply(KNOWN, change.clone(), Ok(()));
    assert_eq!(test.dialog(), DialogKind::RemoveDevice);

    // The answer to declining comes when the user has entered the ID to connect it after all.
    test.data().invoke_open_request(PHONE.into());
    test.click("Decline");
    test.data().invoke_open_nearby(PHONE.into());
    test.reply(PHONE, DeviceChange::Dismiss, Ok(()));
    assert_eq!(test.dialog(), DialogKind::Verify);
}

#[test]
fn a_problem_after_the_change_does_not_undo_it_in_the_window() {
    let test = open();
    test.data().invoke_open_dialog(DialogKind::RemoveDevice, 0);
    test.click("Remove");
    test.ui.on_reply(Reply::DeviceChanged {
        id: KNOWN.into(),
        change: DeviceChange::Remove,
        done: Ok(Some(Msg::DoneNotLoaded.into())),
    });
    assert_eq!(test.dialog(), DialogKind::None);
    let message = "The change was made, but Syncthing did not answer after it.";
    assert_eq!(test.data().get_message(), message);
}

#[test]
fn everything_can_be_done_with_the_keyboard() {
    let test = open();
    test.ask(json!({ PHONE: { "name": "Phone" }, TABLET: { "name": "Tablet" } }));
    test.click("Inbox");
    // The list has the keyboard.
    test.key(Key::DownArrow);
    test.key(Key::Return);
    assert_eq!((test.dialog(), test.data().get_peer().id), (DialogKind::Request, TABLET.into()));
    // The ID, the name, the owner.
    test.key(Key::Return);
    assert!(test.changes().is_empty(), "the ID comes first and answers nothing");
    for key in [Key::Tab, Key::Tab] {
        test.key(key);
    }
    test.key("Ira");
    test.key(Key::Return);
    assert_eq!(test.changes(), [(device(TABLET), add("Tablet", "Ira"))]);
    test.reply(TABLET, add("", ""), Err(Msg::NotConnected.into()));
    test.key(Key::Escape);
    assert_eq!(test.dialog(), DialogKind::None);

    test.click("Connect device");
    test.key(Key::Tab); // from Nearby to Enter ID
    test.key(Key::Return);
    assert_eq!(test.dialog(), DialogKind::ConnectCode);
    test.key("abc");
    test.key(Key::Return);
    assert!(
        test.commands.try_iter().any(|it| matches!(it, Command::CheckId { text } if text == "abc"))
    );
}

#[test]
fn a_new_request_is_a_notification() {
    let test = open();
    let request = test.shared.state().new_requests().remove(0).1;
    assert!(test.shared.state().new_requests().is_empty());
    test.ui.on_notice(Notice::Asked { id: PHONE.into(), request });
    let Ok(Command::Notify { title, text }) = test.commands.try_recv() else { panic!("nothing") };
    assert_eq!(title, "A device wants to connect");
    assert!(text.starts_with("It calls itself Phone, its ID begins with PHONE77."), "{text}");
}
