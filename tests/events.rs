//! The event thread against a real Syncthing.

mod common;

use avoska_desktop::autostart::Login;
use avoska_desktop::changes::Conflict;
use avoska_desktop::edit::{DeviceChange, NewFolder, Origin};
use avoska_desktop::events::{Ctl, Notice, Watcher};
use avoska_desktop::gen_ui::{ChangeKind, FolderMode, RowState};
use avoska_desktop::local::Local;
use avoska_desktop::locate::Locator;
use avoska_desktop::problem::{Msg, Problem};
use avoska_desktop::selection::Rules;
use avoska_desktop::state::{CellState, ConnState, FolderState, PauseAction, Shared};
use avoska_desktop::worker::{self, Command, DeviceRef, FileCommand, FolderRef, Reply};
use common::{Syncthing, wait_for, wait_until};
use serde_json::json;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

struct Running {
    shared: Arc<Shared>,
    ctl: mpsc::Sender<Ctl>,
    notices: Arc<Mutex<Vec<Notice>>>,
    thread: JoinHandle<()>,
}

fn watch(syncthing: &Syncthing) -> Running {
    watch_with(syncthing, Local::default())
}

fn watch_with(syncthing: &Syncthing, local: Local) -> Running {
    let shared = Arc::new(Shared::new(local));
    let (ctl, ctl_rx) = mpsc::channel();
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = notices.clone();
    let notify = Box::new(move |notice| sink.lock().unwrap().push(notice));
    let locator = Locator::new(Some(syncthing.home()));
    let watcher = Watcher::new(shared.clone(), locator, ctl_rx, notify);
    let thread = std::thread::spawn(|| watcher.run());
    Running { shared, ctl, notices, thread }
}

impl Running {
    fn wait_conn(&self, conn: ConnState) {
        wait_for(&format!("{conn:?}"), || self.shared.state().conn == conn);
    }

    fn wait_folder(&self, state: FolderState) {
        wait_for(&format!("{state:?}"), || {
            self.shared.state().folders.get("f").is_some_and(|folder| folder.state() == state)
        });
    }

    /// Ends the thread. It is waiting for an event, so it gets one.
    fn stop(self, syncthing: &Syncthing) {
        self.ctl.send(Ctl::Quit).unwrap();
        let own = format!("/rest/config/devices/{}", syncthing.id());
        syncthing.request("PATCH", &own, json!({ "name": "stopping" }));
        self.thread.join().unwrap();
        syncthing.request("PATCH", &own, json!({ "name": "stopped" }));
    }

    fn action(&self) -> PauseAction {
        self.shared.state().tray().action
    }

    /// Everything that happens during `task` reaches the event thread in one answer.
    fn in_one_batch(&self, syncthing: &Syncthing, task: impl FnOnce()) {
        self.shared.set_visible(true);
        // The thread stops at its next notice.
        let notices = self.notices.lock().unwrap();
        syncthing.request(
            "POST",
            "/rest/config/folders",
            json!({ "id": "wake", "path": syncthing.folder_path().with_file_name("wake") }),
        );
        std::thread::sleep(std::time::Duration::from_secs(3));
        task();
        drop(notices);
    }

    fn failures(&self) -> usize {
        let notices = self.notices.lock().unwrap();
        notices.iter().filter(|notice| matches!(notice, Notice::Failed(_))).count()
    }
}

#[test]
fn follows_start_changes_and_restart() {
    let mut syncthing = Syncthing::stopped();
    let running = watch(&syncthing);
    running.wait_conn(ConnState::NotRunning);
    syncthing.run();
    running.ctl.send(Ctl::RetryNow).unwrap();
    running.wait_conn(ConnState::Connected);

    syncthing.write("a.txt", "text");
    syncthing.add_folder(&[]);
    running.wait_folder(FolderState::Idle);

    // Without its marker the folder stops with an error, and that is reported once.
    let marker = syncthing.folder_path().join(".stfolder");
    std::fs::remove_dir_all(&marker).unwrap();
    for _ in 0..2 {
        syncthing.request("POST", "/rest/db/scan?folder=f", json!(null));
    }
    running.wait_folder(FolderState::Error);
    // The notice comes a moment after the state.
    wait_for("the notice", || running.failures() > 0);
    assert_eq!(running.failures(), 1);
    std::fs::create_dir(&marker).unwrap();
    syncthing.scan();
    running.wait_folder(FolderState::Idle);

    syncthing.stop();
    running.wait_conn(ConnState::NotRunning);
    syncthing.run();
    running.ctl.send(Ctl::RetryNow).unwrap();
    running.wait_conn(ConnState::Connected);
    running.wait_folder(FolderState::Idle);

    // Nothing asks for window updates while the window is hidden.
    let changed = |notice: &Notice| matches!(notice, Notice::Changed);
    assert!(!running.notices.lock().unwrap().iter().any(changed));

    running.ctl.send(Ctl::Quit).unwrap();
    syncthing.stop();
    running.thread.join().unwrap();
}

/// Runs one command and waits for its reply.
fn replied(running: &Running, command: Command) -> Reply {
    let (commands, commands_rx) = mpsc::channel();
    let (replies, replies_rx) = mpsc::channel();
    commands.send(command).unwrap();
    drop(commands);
    worker::run(running.shared.clone(), &Login::default(), commands_rx, |it| {
        replies.send(it).unwrap()
    });
    replies_rx.try_recv().unwrap()
}

fn command(running: &Running, command: Command) -> Result<(), Problem> {
    match replied(running, command) {
        Reply::Paused(done) => done,
        Reply::FolderAdded(done) => done.map(|(_, after)| assert_eq!(after, None)),
        Reply::DeviceChanged { done, .. } => done.map(|after| assert_eq!(after, None)),
        Reply::IdChecked { id, .. } => id.map(drop),
        other => panic!("{other:?}"),
    }
}

#[test]
fn resume_leaves_a_pause_of_the_user_alone() {
    let (one, two) = Syncthing::pair();
    let (two, other) = (two.id(), Syncthing::stopped().configured_id());
    one.request("POST", "/rest/config/devices", json!({ "deviceID": other, "paused": true }));
    let paused = || {
        let devices = one.client().config().unwrap().devices;
        let find = |id: &str| devices.iter().find(|it| it.device_id == id).unwrap().paused;
        (find(&two), find(&other))
    };
    let set = |id: &str, paused: bool| {
        one.request("PATCH", &format!("/rest/config/devices/{id}"), json!({ "paused": paused }));
    };
    let dir = tempfile::tempdir().unwrap();
    let local = || Local::load(Some(dir.path().join("state.json")));

    let running = watch_with(&one, local());
    running.shared.set_visible(true);
    running.wait_conn(ConnState::Connected);
    let action = Running::action;
    assert_eq!(action(&running), PauseAction::Pause);
    assert_eq!(command(&running, Command::Pause), Ok(()));
    // The reply comes after the state.
    assert_eq!((paused(), action(&running)), ((true, true), PauseAction::Resume));

    // Another run of the application still knows which pause is its own.
    running.stop(&one);
    let running = watch_with(&one, local());
    running.wait_conn(ConnState::Connected);
    assert_eq!(action(&running), PauseAction::Resume);
    assert_eq!(command(&running, Command::Resume), Ok(()));
    assert_eq!((paused(), action(&running)), ((false, true), PauseAction::Pause));

    // Resumed and paused again in Syncthing: this pause belongs to the user.
    assert_eq!(command(&running, Command::Pause), Ok(()));
    set(&two, false);
    wait_for("the resumed device", || action(&running) == PauseAction::Pause);
    set(&two, true);
    wait_for("the paused device", || action(&running) == PauseAction::None);
    assert_eq!(command(&running, Command::Resume), Ok(()));
    assert_eq!(paused(), (true, true));

    // The same while the application does not run.
    set(&two, false);
    wait_for("the resumed device", || action(&running) == PauseAction::Pause);
    assert_eq!(command(&running, Command::Pause), Ok(()));
    running.stop(&one);
    set(&two, false);
    let running = watch_with(&one, local());
    running.wait_conn(ConnState::Connected);
    assert_eq!(action(&running), PauseAction::Pause);
    let record = std::fs::read_to_string(dir.path().join("state.json")).unwrap();
    assert!(!record.contains(&two), "{record}");
}

/// The file says that a device is paused here which is not or not any more.
#[test]
fn a_failed_save_brings_no_old_pause_back() {
    let (one, two) = Syncthing::pair();
    let device = format!("/rest/config/devices/{}", two.id());
    let set = |paused: bool| one.request("PATCH", &device, json!({ "paused": paused }));
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("app");
    let running = watch_with(&one, Local::load(Some(app.join("state.json"))));
    running.wait_conn(ConnState::Connected);
    assert_eq!(command(&running, Command::Pause), Ok(()));

    let kept = dir.path().join("kept");
    std::fs::rename(&app, &kept).unwrap();
    std::fs::write(&app, "").unwrap();
    let is_paused = || running.shared.state().devices.values().all(|it| it.paused);
    set(false);
    wait_for("the report", || {
        let notices = running.notices.lock().unwrap();
        notices
            .iter()
            .any(|it| matches!(it, Notice::NotSaved(problem) if problem.what == Msg::LocalFile))
    });
    set(true);
    wait_for("the paused device", is_paused);
    assert_eq!(command(&running, Command::Resume).unwrap_err().what, Msg::LocalFile);
    assert!(is_paused() && running.action() == PauseAction::None);

    // The old file again, as after a crash between the record and the pause itself.
    running.stop(&one);
    set(false);
    std::fs::remove_file(&app).unwrap();
    std::fs::rename(&kept, &app).unwrap();
    let running = watch_with(&one, Local::load(Some(app.join("state.json"))));
    running.wait_conn(ConnState::Connected);
    set(true);
    wait_for("the paused device", || running.shared.state().all_paused());
    assert_eq!(running.action(), PauseAction::None);
}

#[test]
fn a_new_device_that_connects_at_once_is_online() {
    let (one, two) = Syncthing::pair();
    let id = two.id();
    let running = watch(&one);
    running.wait_conn(ConnState::Connected);
    one.request("DELETE", &format!("/rest/config/devices/{id}"), json!(null));
    wait_for("the removed device", || running.shared.state().devices.is_empty());
    running.in_one_batch(&one, || {
        let device = json!({ "deviceID": id, "name": "other", "addresses": [two.listen] });
        one.request("POST", "/rest/config/devices", device);
        wait_for("a connection", || one.client().connections().unwrap().connections[&id].connected);
    });
    wait_for("the new device", || running.shared.state().devices.contains_key(&id));
    // Syncthing repeats the event after some seconds, which would hide a missed one.
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(running.shared.state().devices[&id].connected);
}

#[test]
fn a_pause_that_cannot_be_remembered_does_not_happen() {
    let (one, two) = Syncthing::pair();
    let running = watch(&one);
    running.wait_conn(ConnState::Connected);
    let failed = command(&running, Command::Pause).unwrap_err();
    assert_eq!(failed.what, Msg::LocalFile);
    let devices = one.client().config().unwrap().devices;
    assert!(devices.iter().any(|it| it.device_id == two.id() && !it.paused));
}

#[test]
fn a_new_folder_is_known_when_the_reply_comes() {
    let one = Syncthing::start();
    let running = watch(&one);
    running.wait_conn(ConnState::Connected);
    let path = one.folder_path().to_str().unwrap().to_owned();
    let new =
        NewFolder { label: "New".into(), path, mode: FolderMode::SendOnly, with_files: false };
    let add = Command::AddFolder { syncthing: one.id(), new };
    assert_eq!(command(&running, add), Ok(()));
    let labels: Vec<String> =
        running.shared.state().folders.values().map(|it| it.label.clone()).collect();
    assert!(labels.contains(&"New".to_owned()), "{labels:?}");
}

#[test]
fn a_new_folder_is_shared_with_nobody_and_overlaps_with_no_other() {
    let one = Syncthing::start();
    let other = Syncthing::stopped().configured_id();
    one.request("POST", "/rest/config/devices", json!({ "deviceID": other }));
    let devices = json!({ "devices": [{ "deviceID": other }] });
    one.request("PATCH", "/rest/config/defaults/folder", devices);
    let running = watch(&one);
    running.wait_conn(ConnState::Connected);
    let base = one.folder_path();
    std::fs::create_dir_all(base.join("photos/2025")).unwrap();
    let add = |path: &std::path::Path| {
        let path = path.to_str().unwrap().to_owned();
        let mode = FolderMode::SendReceive;
        // One of them has a directory in it.
        let new = NewFolder { label: "New".into(), path, mode, with_files: true };
        command(&running, Command::AddFolder { syncthing: one.id(), new })
    };
    assert_eq!(add(&base.join("photos")), Ok(()));
    let folders = one.client().config().unwrap().folders;
    let new = folders.iter().find(|it| it.label == "New").unwrap();
    let shares: Vec<_> = new.devices.iter().map(|it| it.device_id.as_str()).collect();
    assert_eq!(shares, [one.id()], "only this computer");

    let overlaps = || Err(Problem::new(Msg::PathOverlaps, "New"));
    for path in ["photos", "photos/2025", "photos/new", ""] {
        assert_eq!(add(&base.join(path)), overlaps(), "{path}");
    }
    assert_eq!(add(&base.join("photos 2")), Ok(()), "only a part of the name is the same");
    // Syncthing does not run here with another home directory.
    let home = std::path::PathBuf::from(one.client().system_status().unwrap().tilde);
    let name = format!("~/{}", one.id());
    one.request(
        "POST",
        "/rest/config/folders",
        json!({ "id": "tilde", "label": "New", "path": name, "paused": true }),
    );
    assert_eq!(add(&home.join(one.id()).join("in")), overlaps());
}

#[test]
fn a_selection_is_only_written_for_the_folder_it_was_made_for() {
    let one = Syncthing::start();
    one.add_folder(&[]);
    let running = watch(&one);
    running.wait_conn(ConnState::Connected);
    let folder = one.folder_ref("f");
    let apply = |folder: FolderRef| {
        let mut rules = Rules::default();
        rules.set("a", false);
        let (commands, commands_rx) = mpsc::channel();
        let (replies, replies_rx) = mpsc::channel();
        commands.send(FileCommand::Apply { folder, baseline: Rules::default(), rules }).unwrap();
        drop(commands);
        worker::run_files(running.shared.clone(), commands_rx, |it| replies.send(it).unwrap());
        let Reply::Applied { error, .. } = replies_rx.try_recv().unwrap() else {
            panic!("no answer")
        };
        error.map(|it| it.what)
    };
    let elsewhere = FolderRef { path: "/other".into(), ..folder.clone() };
    let another_syncthing = FolderRef { syncthing: "OTHER".into(), ..folder.clone() };
    for wrong in [elsewhere, another_syncthing] {
        assert_eq!(apply(wrong), Some(Msg::FolderReplaced));
        assert_eq!(one.read(".stignore"), None);
    }
    assert_eq!(apply(folder), None);
    assert!(one.read(".stignore").is_some());
}

/// The other device accepts a folder after the application was started, and goes away.
#[test]
fn an_answer_of_the_other_device_arrives_as_an_event() {
    let (one, mut two) = Syncthing::pair();
    let id = two.id();
    two.request("DELETE", "/rest/config/folders/f", json!(null));
    // Without its index the folder looks like one that was never accepted.
    for devices in [json!([]), json!([{ "deviceID": id }])] {
        one.request("PATCH", "/rest/config/folders/f", json!({ "devices": devices }));
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    let running = watch(&one);
    running.wait_conn(ConnState::Connected);
    let cell = || {
        let state = running.shared.state();
        let folder = state.folders.get_key_value("f").unwrap();
        let cell = state.cell(folder, state.devices.get_key_value(&id).unwrap());
        (cell.state, cell.dim)
    };
    wait_for("an open question", || cell() == (CellState::Waiting, false));
    two.write("theirs.txt", "text");
    two.add_folder(&[&one.id()]);
    wait_for("the answer", || cell() == (CellState::Shared, false));
    // Its index comes a moment later, and only that shows after the end who has shared the folder.
    wait_for("its index", || {
        running.shared.state().devices[&id].completion.get("f").is_some_and(|it| it.sequence > 0)
    });
    two.stop();
    wait_until("the end of the connection", cell, |it| *it == (CellState::Shared, true));
}

#[test]
fn browsing_a_paused_folder_fails_without_breaking_the_connection() {
    let syncthing = Syncthing::start();
    syncthing.add_folder(&[]);
    syncthing.request("PATCH", "/rest/config/folders/f", json!({ "paused": true }));
    let running = watch(&syncthing);
    running.wait_conn(ConnState::Connected);
    running.wait_folder(FolderState::Paused);
    let client = running.shared.client().unwrap();
    assert!(!client.browse("f", "").unwrap_err().is_disconnect());
}

#[test]
fn a_device_is_changed_only_where_and_when_it_was_shown() {
    // The other one lends its ID and never connects.
    let (syncthing, other) = (Syncthing::start(), Syncthing::stopped());
    let (own, id) = (syncthing.id(), other.configured_id());
    // The address of nobody: nothing leaves this computer.
    let address = json!({ "addresses": ["tcp://127.0.0.1:1"] });
    syncthing.request("PATCH", "/rest/config/defaults/device", address);
    let before = syncthing.request("GET", "/rest/config", json!(null));
    let dir = tempfile::tempdir().unwrap();
    let running = watch_with(&syncthing, Local::load(Some(dir.path().join("state.json"))));
    running.wait_conn(ConnState::Connected);
    let change = |syncthing: &str, id: &str, change: DeviceChange| {
        let device = DeviceRef { syncthing: syncthing.into(), id: id.into() };
        command(&running, Command::ChangeDevice { device, change }).map_err(|it| it.what)
    };
    let add = |owner: &str| DeviceChange::Add {
        origin: Origin::Entered,
        name: "Name".into(),
        owner: owner.into(),
    };

    assert_eq!(change(&id, &id, add("Ann")), Err(Msg::AnotherSyncthing));
    assert_eq!(change(&own, &own, add("Ann")), Err(Msg::DeviceKnown));
    assert_eq!(change(&own, &id, DeviceChange::Remove), Err(Msg::DeviceGone));
    // There is no request to answer.
    assert_eq!(change(&own, &id, DeviceChange::Ignore), Err(Msg::RequestGone));
    assert_eq!(syncthing.request("GET", "/rest/config", json!(null)), before);
    assert!(running.shared.state().owners.is_empty());

    assert_eq!(change(&own, &id, add("Ann")), Ok(()));
    let owner = || running.shared.state().owners.get(&id).cloned();
    assert_eq!(
        (owner().as_deref(), running.shared.state().devices[&id].name.as_str()),
        (Some("Ann"), "Name")
    );
    // Adding it again would replace it.
    assert_eq!(change(&own, &id, add("Bob")), Err(Msg::DeviceKnown));
    assert_eq!(owner().as_deref(), Some("Ann"));
    // The name and the owner can be changed later, each on its own, and nothing else with them.
    let edit = |name: Option<&str>, owner: Option<&str>| DeviceChange::Edit {
        name: name.map(Into::into),
        owner: owner.map(Into::into),
    };
    let config = || syncthing.request("GET", &format!("/rest/config/devices/{id}"), json!(null));
    let mut expected = config();
    assert_eq!(change(&own, &id, edit(None, Some("Eve"))), Ok(()));
    assert_eq!((owner().as_deref(), config()), (Some("Eve"), expected.clone()));
    assert_eq!(change(&own, &id, edit(Some("New"), None)), Ok(()));
    expected["name"] = json!("New");
    assert_eq!((owner().as_deref(), config()), (Some("Eve"), expected));

    assert_eq!(change(&own, &id, DeviceChange::Remove), Ok(()));
    assert_eq!(change(&own, &id, edit(None, Some("x"))), Err(Msg::DeviceGone));
    assert_eq!((owner(), running.shared.state().devices.contains_key(&id)), (None, false));
    assert_eq!(syncthing.request("GET", "/rest/config", json!(null)), before);

    let check = |text: &str| command(&running, Command::CheckId { text: text.into() });
    assert_eq!(check(&format!(" {} ", id.to_lowercase().replace('-', " "))), Ok(()));
    for wrong in ["", "x", &id[..60], &id.repeat(9), "я", "a&id=b#%"] {
        assert_eq!(check(wrong).map_err(|it| it.what), Err(Msg::NotADeviceId), "{wrong}");
    }
    running.stop(&syncthing);
}

/// What the user has set up for new devices and folders must not decide about somebody else's.
#[test]
fn a_connected_device_gets_no_rights_and_declining_changes_no_folder() {
    let (one, two) = (Syncthing::start(), Syncthing::start());
    let (own, id) = (one.id(), two.id());
    let get = |path: &str| one.request("GET", path, json!(null));
    let defaults = json!({ "addresses": ["tcp://127.0.0.1:1"], "introducer": true, "autoAcceptFolders": true });
    one.request("PATCH", "/rest/config/defaults/device", defaults);
    let running = watch(&one);
    running.wait_conn(ConnState::Connected);
    let change = |change: DeviceChange| {
        let device = DeviceRef { syncthing: own.clone(), id: id.clone() };
        command(&running, Command::ChangeDevice { device, change })
    };
    let add = |origin| DeviceChange::Add { origin, name: String::new(), owner: String::new() };
    let default_device = get("/rest/config/defaults/device");
    assert_eq!(change(add(Origin::Entered)), Ok(()));
    let device = get(&format!("/rest/config/devices/{id}"));
    assert_eq!(
        (&device["introducer"], &device["autoAcceptFolders"]),
        (&json!(false), &json!(false))
    );
    assert_eq!(get("/rest/config/defaults/device"), default_device);
    assert_eq!(default_device["introducer"], json!(true));
    assert_eq!(change(DeviceChange::Remove), Ok(()));

    // Without a request or an ignored device there is nothing to accept.
    for origin in [Origin::Request, Origin::Declined] {
        assert_eq!(change(add(origin)).map_err(|it| it.what), Err(Msg::RequestGone));
    }

    // Now the other one asks.
    let device = json!({ "deviceID": own, "addresses": [one.listen] });
    two.request("POST", "/rest/config/devices", device);
    let asks = || running.shared.state().requests.contains_key(&id);
    wait_for("the request", asks);
    // The versioning without `keep` keeps five versions, the one for new folders keeps one.
    let versioning = |params| json!({ "versioning": { "type": "simple", "params": params } });
    one.add_folder(&[]);
    one.request("PATCH", "/rest/config/folders/f", versioning(json!({})));
    one.request("PATCH", "/rest/config/defaults/folder", versioning(json!({ "keep": "1" })));
    let before = get("/rest/config");
    let refused = change(DeviceChange::Ignore).unwrap_err();
    assert_eq!(refused.what, Msg::VersioningWouldChange);
    assert_eq!(get("/rest/config"), before);
    // A folder with the same parameters takes nothing over.
    one.request("PATCH", "/rest/config/folders/f", versioning(json!({ "keep": "5" })));
    let mut before = get("/rest/config");
    assert_eq!(change(DeviceChange::Ignore), Ok(()));
    let mut after = get("/rest/config");
    assert_eq!(after["remoteIgnoredDevices"].as_array().unwrap().len(), 1);
    for config in [&mut before, &mut after] {
        config["remoteIgnoredDevices"] = json!(null);
    }
    assert_eq!(after, before);
    assert_eq!(change(add(Origin::Request)).map_err(|it| it.what), Err(Msg::RequestGone));
    assert_eq!(change(add(Origin::Declined)), Ok(()));
    running.stop(&one);
}

#[test]
fn the_history_and_its_conflicts_follow_syncthing() {
    const COPY: &str = "in/b.sync-conflict-20260102-030405-ABCDEFG.txt";
    let mut syncthing = Syncthing::start();
    let file = syncthing.dir.path().join("state.json");
    syncthing.write("in/a.txt", "text");
    syncthing.write(COPY, "their text");
    // What has happened before the application was started counts too.
    syncthing.add_folder(&[]);
    let running = watch_with(&syncthing, Local::load(Some(file.clone())));
    running.wait_conn(ConnState::Connected);
    let row = || {
        let state = running.shared.state();
        let (id, folder) = state.folders.get_key_value("f").unwrap();
        state.row_state(id, folder).0
    };
    let newest = || running.shared.state().last_changes(1);
    assert_eq!(running.shared.state().last_changes(9).len(), 3, "a directory and two files");
    assert_eq!(row(), RowState::Conflict);

    let copy = Conflict { folder: "f".into(), path: COPY.into() };
    let versions = Command::ReadConflict { copy: copy.clone() };
    let Reply::Conflict { versions, .. } = replied(&running, versions) else { panic!() };
    let versions = versions.unwrap();
    assert_eq!((versions.file, versions.copy.unwrap().size), (None, 10));

    let hidden = replied(&running, Command::DismissConflicts(vec![copy.clone()]));
    assert!(matches!(hidden, Reply::ConflictsDismissed(Ok(()))), "{hidden:?}");
    assert_eq!(row(), RowState::OnlyHere);
    assert_eq!(syncthing.read(COPY).as_deref(), Some("their text"));
    let is_hidden = || {
        let local = Local::load(Some(file.clone()));
        local.dismissed().iter().any(|it| it.copy == copy && !it.seen.is_empty())
    };
    assert!(is_hidden());

    // Only an event about the folder tells that there is something new.
    syncthing.write("in/a.txt", "another text");
    syncthing.scan();
    wait_for("the change", || {
        newest()[0].file == "a.txt" && newest()[0].kind == ChangeKind::ChangedHere
    });
    assert_eq!(row(), RowState::OnlyHere, "still hidden");
    std::fs::remove_file(syncthing.folder_path().join(COPY)).unwrap();
    syncthing.scan();
    wait_for("the end of the copy", || newest()[0].kind == ChangeKind::DeletedHere);
    wait_for("the file of the application", || !is_hidden());

    // Its deletion can be missing in the history, as that is short.
    let made =
        Conflict { path: "never there.sync-conflict-20260102-030405-ABCDEFG".into(), ..copy };
    running.shared.state().history.conflicts.insert(made.clone(), String::new());
    assert_eq!(row(), RowState::Conflict);
    let read = Command::ReadConflict { copy: made };
    let Reply::Conflict { versions, .. } = replied(&running, read) else { panic!() };
    assert_eq!(versions.unwrap().copy, None);
    assert_eq!(row(), RowState::OnlyHere);

    // Syncthing forgets the history, and the numbers of its events start again.
    syncthing.stop();
    running.wait_conn(ConnState::NotRunning);
    syncthing.run();
    running.ctl.send(Ctl::RetryNow).unwrap();
    running.wait_conn(ConnState::Connected);
    assert_eq!(running.shared.state().last_changes(9), []);
    syncthing.write("in/new.txt", "text");
    syncthing.scan();
    wait_for("a change after the restart", || {
        running.shared.state().last_changes(1).first().is_some_and(|it| it.file == "new.txt")
    });
    running.stop(&syncthing);
}
