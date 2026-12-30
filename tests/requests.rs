//! What happens between two requests, against a pretended Syncthing that the tests can stop there.

use avoska_desktop::autostart::Login;
use avoska_desktop::changes::Conflict;
use avoska_desktop::client::{ApiKey, Client, Endpoint, Session};
use avoska_desktop::edit::{
    self, Answer, DeviceChange, FolderChange, LimitChange, NewFolder, Origin,
};
use avoska_desktop::gen_ui::FolderMode;
use avoska_desktop::local::Local;
use avoska_desktop::problem::Msg;
use avoska_desktop::selection::Rules;
use avoska_desktop::state::{Offer, Shared};
use avoska_desktop::worker::{
    self, Command, DeviceRef, FileCommand, FolderRef, OfferRef, Reply, SettingsChange, apply,
};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Called before each answer with the request, such as `GET /rest/config`, and the configuration.
/// False makes the request fail.
type Hook = Box<dyn FnMut(&str, &mut Value) -> bool + Send>;

struct Fake {
    session: Session,
    config: Arc<Mutex<Value>>,
    requests: Arc<Mutex<Vec<String>>>,
}

fn fake(config: Value, mut hook: Hook) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = Endpoint { addr: listener.local_addr().unwrap(), key: ApiKey::new("key") };
    let session = Session { client: Client::new(&endpoint), own_id: "ONE".into() };
    let config = Arc::new(Mutex::new(config));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (shown, seen) = (config.clone(), requests.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            answer(stream.unwrap(), &mut hook, &shown, &seen);
        }
    });
    Fake { session, config, requests }
}

fn answer(
    mut stream: TcpStream,
    hook: &mut Hook,
    config: &Mutex<Value>,
    requests: &Mutex<Vec<String>>,
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        lines.push(line.to_lowercase());
        if lines.len() == 1 {
            lines[0] = line;
        }
    }
    let length = lines.iter().find_map(|it| it.strip_prefix("content-length:"));
    let mut body = vec![0; length.map_or(0, |it| it.trim().parse().unwrap())];
    reader.read_exact(&mut body).unwrap();
    let target = lines[0].split([' ', '?']).take(2).collect::<Vec<_>>().join(" ");
    requests.lock().unwrap().push(target.clone());

    let mut config = config.lock().unwrap();
    let done = hook(&target, &mut config);
    let shown = target.strip_prefix("GET /rest/config/devices/");
    let is_file = target == "GET /rest/db/file";
    let is_unknown = is_file
        || shown.is_some_and(|id| {
            config["devices"].as_array().unwrap().iter().all(|it| it["deviceID"] != id)
        });
    let text = if !done {
        "refused".to_owned()
    } else if is_file {
        config["no file"].as_str().unwrap().to_owned()
    } else if target == "GET /rest/config/options" {
        let mut options =
            json!({ "maxRecvKbps": 0, "maxSendKbps": 0, "limitBandwidthInLan": false });
        for (key, value) in config["options"].as_object().into_iter().flatten() {
            options[key] = value.clone();
        }
        options.to_string()
    } else if target == "PATCH /rest/config/options" {
        config["options"] = serde_json::from_slice(&body).unwrap();
        String::new()
    } else if target == "GET /rest/cluster/pending/folders" && !config["offers"].is_null() {
        config["offers"].to_string()
    } else if target == "GET /rest/config/folders" {
        config["folders"].to_string()
    } else if target == "POST /rest/config/folders" {
        let new = serde_json::from_slice(&body).unwrap();
        config["folders"].as_array_mut().unwrap().push(new);
        String::new()
    } else if target == "PATCH /rest/config/folders/f" {
        let change: Value = serde_json::from_slice(&body).unwrap();
        for (key, value) in change.as_object().unwrap() {
            config["folders"][0][key] = value.clone();
        }
        String::new()
    } else if shown.is_some() || target.starts_with("GET /rest/cluster/pending/") {
        "{}".to_owned()
    } else if target == "POST /rest/config/devices" {
        let new = serde_json::from_slice(&body).unwrap();
        config["devices"].as_array_mut().unwrap().push(new);
        String::new()
    } else if let Some(id) = target.strip_prefix("PATCH /rest/config/devices/") {
        let change: Value = serde_json::from_slice(&body).unwrap();
        *device(&mut config, id) = change["paused"].clone();
        String::new()
    } else if target == "GET /rest/config" {
        config.to_string()
    } else if target == "GET /rest/db/ignores" {
        json!({ "ignore": [], "expanded": [] }).to_string()
    } else {
        // Every ignore file is stored and has an error.
        let sent: Value = serde_json::from_slice(&body).unwrap();
        json!({ "ignore": sent["ignore"], "error": "bad pattern" }).to_string()
    };
    let status = match done {
        true if is_unknown => "404 Not Found",
        true => "200 OK",
        false => "500 Internal Server Error",
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nX-Syncthing-ID: ONE\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}",
        text.len()
    )
    .unwrap();
}

/// Whether the device is paused.
fn device<'a>(config: &'a mut Value, id: &str) -> &'a mut Value {
    let devices = config["devices"].as_array_mut().unwrap();
    &mut devices.iter_mut().find(|it| it["deviceID"] == id).unwrap()["paused"]
}

fn devices(paused: bool) -> Value {
    let device = |id: &str| json!({ "deviceID": id, "paused": paused });
    json!({ "devices": [json!({ "deviceID": "ONE" }), device("A"), device("B")] })
}

/// The application with this record in its file.
fn shared(record: Value) -> (Arc<Shared>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    std::fs::write(&path, json!({ "version": 1, "paused": record }).to_string()).unwrap();
    let shared = Shared::new(Local::load(Some(path)));
    shared.state().set_my_id("ONE");
    (Arc::new(shared), dir)
}

fn ours(shared: &Shared, own_id: &str) -> Vec<String> {
    shared.state().ours(own_id).iter().cloned().collect()
}

#[test]
fn a_device_that_could_not_be_paused_is_not_ours() {
    let (shared, dir) = shared(json!({}));
    let path = dir.path().join("state.json");
    let fake = fake(
        devices(false),
        Box::new(move |request, config| {
            if request == "PATCH /rest/config/devices/A" {
                // When the application ends now, only this one can have been paused by it.
                let file = std::fs::read_to_string(&path).unwrap();
                assert!(file.contains("\"A\"") && !file.contains("\"B\""), "{file}");
            }
            if request != "PATCH /rest/config/devices/B" {
                return true;
            }
            // The user pauses it before the application looks again.
            *device(config, "B") = json!(true);
            false
        }),
    );
    assert_eq!(edit::pause(&shared, &fake.session).unwrap_err().what, Msg::Http);
    assert_eq!(edit::load_config(&shared, &fake.session).unwrap(), None);
    assert_eq!(ours(&shared, "ONE"), ["A"]);
    let file = std::fs::read_to_string(dir.path().join("state.json")).unwrap();
    assert!(file.contains("\"A\"") && !file.contains("\"B\""), "{file}");

    edit::resume(&shared, &fake.session).unwrap();
    let mut config = fake.config.lock().unwrap();
    assert_eq!(
        (device(&mut config, "A").clone(), device(&mut config, "B").clone()),
        (json!(false), json!(true))
    );
}

#[test]
fn a_resume_during_a_change_of_the_syncthing_stays_with_its_own() {
    let (shared, _dir) = shared(json!({ "ONE": ["A"], "TWO": ["A", "B"] }));
    let other = shared.clone();
    let fake = fake(
        devices(true),
        Box::new(move |request, _| {
            if request == "GET /rest/config" {
                // The event thread has found another Syncthing.
                other.state().set_my_id("TWO");
            }
            true
        }),
    );
    edit::resume(&shared, &fake.session).unwrap();
    assert_eq!(edit::load_config(&shared, &fake.session).unwrap(), None);
    assert!(ours(&shared, "ONE").is_empty());
    assert_eq!(ours(&shared, "TWO"), ["A", "B"]);
    assert!(shared.state().devices.is_empty(), "the devices of the other one are not known yet");
    assert!(!fake.requests.lock().unwrap().contains(&"PATCH /rest/config/devices/B".to_owned()));
}

fn folder() -> (Value, FolderRef) {
    let config = json!({ "folders": [{ "id": "f", "path": "/one" }] });
    (config, FolderRef { syncthing: "ONE".into(), id: "f".into(), path: "/one".into() })
}

/// Applies a selection, and the folder gets another path at the given request. Returns the
/// problem and how often the ignore file was written.
fn applied_while_moving(at: &'static str) -> (Msg, usize) {
    let (config, folder) = folder();
    let fake = fake(
        config,
        Box::new(move |request, config| {
            if request == at {
                config["folders"][0]["path"] = json!("/other");
            }
            true
        }),
    );
    let mut rules = Rules::default();
    rules.set("a", false);
    let problem = apply(&fake.session, false, &folder, &Rules::default(), &rules).unwrap_err();
    let requests = fake.requests.lock().unwrap();
    let writes = requests.iter().filter(|it| *it == "POST /rest/db/ignores").count();
    (problem.what, writes)
}

#[test]
fn a_selection_is_not_written_to_a_folder_that_moved_meanwhile() {
    assert_eq!(applied_while_moving("GET /rest/db/ignores"), (Msg::FolderReplaced, 0));
    // The old lines do not go to the new directory either.
    assert_eq!(applied_while_moving("POST /rest/db/ignores"), (Msg::RefusedCheckFile, 1));
    assert_eq!(applied_while_moving("never"), (Msg::Refused, 2));
}

#[test]
fn only_the_folder_that_was_seen_is_listed() {
    let (config, folder) = folder();
    let fake = fake(config, Box::new(|_, _| true));
    let (shared, _dir) = shared(json!({}));
    shared.set_client(Some(fake.session.clone()));
    let elsewhere = FolderRef { path: "/other".into(), ..folder.clone() };
    let another_syncthing = FolderRef { syncthing: "TWO".into(), ..folder };
    for folder in [elsewhere, another_syncthing] {
        let (commands, commands_rx) = mpsc::channel();
        let (replies, replies_rx) = mpsc::channel();
        commands.send(FileCommand::Browse { folder, prefix: String::new(), request: 1 }).unwrap();
        drop(commands);
        worker::run_files(shared.clone(), commands_rx, |it| replies.send(it).unwrap());
        let Reply::Browsed { entries, .. } = replies_rx.try_recv().unwrap() else {
            panic!("no answer")
        };
        assert_eq!(entries.unwrap_err().what, Msg::FolderReplaced);
    }
    assert!(!fake.requests.lock().unwrap().contains(&"GET /rest/db/browse".to_owned()));
}

/// Changes the device NEW that was seen in this Syncthing.
fn change_device(
    shared: &Arc<Shared>,
    syncthing: &str,
    change: DeviceChange,
) -> Result<Option<Msg>, Msg> {
    let (commands, commands_rx) = mpsc::channel();
    let (replies, replies_rx) = mpsc::channel();
    let device = DeviceRef { syncthing: syncthing.into(), id: "NEW".into() };
    commands.send(Command::ChangeDevice { device, change }).unwrap();
    drop(commands);
    worker::run(shared.clone(), &Login::default(), commands_rx, |it| replies.send(it).unwrap());
    let Reply::DeviceChanged { done, .. } = replies_rx.try_recv().unwrap() else {
        panic!("no answer")
    };
    done.map(|after| after.map(|it| it.what)).map_err(|it| it.what)
}

fn add(origin: Origin, owner: &str) -> DeviceChange {
    DeviceChange::Add { origin, name: String::new(), owner: owner.into() }
}

#[test]
fn what_comes_after_a_change_of_a_device_is_not_a_failure_of_it() {
    let fake_with = |loads: bool| {
        fake(devices(false), Box::new(move |request, _| loads || request != "GET /rest/config"))
    };
    let (shared, _dir) = shared(json!({}));
    let fake = fake_with(false);
    shared.set_client(Some(fake.session.clone()));
    assert_eq!(
        change_device(&shared, "ONE", add(Origin::Entered, "")),
        Ok(Some(Msg::DoneNotLoaded))
    );
    // The last question and the write follow each other directly.
    let requests = fake.requests.lock().unwrap().clone();
    let post = requests.iter().position(|it| it == "POST /rest/config/devices").unwrap();
    assert_eq!(requests[post - 1], "GET /rest/config/devices/NEW", "{requests:?}");

    // An application without a file for the owner.
    let shared = Arc::new(Shared::default());
    shared.state().set_my_id("ONE");
    let fake = fake_with(true);
    shared.set_client(Some(fake.session.clone()));
    let done = change_device(&shared, "ONE", add(Origin::Entered, "Ann"));
    assert_eq!(done, Ok(Some(Msg::LocalFile)));
    assert!(shared.state().devices.contains_key("NEW"));
}

#[test]
fn a_device_is_only_changed_in_the_syncthing_where_it_was_seen() {
    let (shared, _dir) = shared(json!({}));
    let other = shared.clone();
    let fake = fake(
        devices(false),
        Box::new(move |request, _| {
            if request == "GET /rest/cluster/pending/devices" {
                // The event thread has found another Syncthing, and somebody asks there.
                let mut state = other.state();
                state.set_my_id("TWO");
                state.requests.insert("NEW".into(), Default::default());
            }
            true
        }),
    );
    shared.set_client(Some(fake.session.clone()));
    let done = change_device(&shared, "TWO", add(Origin::Entered, ""));
    assert_eq!(done, Err(Msg::AnotherSyncthing));
    // The answer of the first one, which knows no request, is not taken for one of the second.
    assert!(shared.state().requests.contains_key("NEW"));
    let done = change_device(&shared, "ONE", add(Origin::Request, ""));
    assert_eq!(done, Err(Msg::RequestGone));
    let requests = fake.requests.lock().unwrap();
    assert!(requests.iter().all(|it| it.starts_with("GET ")), "{requests:?}");
}

fn shares(ids: &[&str]) -> Value {
    ids.iter().map(|id| json!({ "deviceID": id })).collect()
}

/// Changes the folder `f` at `/one`.
fn change_folder(fake: &Fake, change: FolderChange) -> (Result<Option<Msg>, Msg>, Arc<Shared>) {
    let (shared, _dir) = shared(json!({}));
    shared.set_client(Some(fake.session.clone()));
    let (commands, commands_rx) = mpsc::channel();
    let (replies, replies_rx) = mpsc::channel();
    commands.send(Command::ChangeFolder { folder: folder().1, change }).unwrap();
    drop(commands);
    worker::run(shared.clone(), &Login::default(), commands_rx, |it| replies.send(it).unwrap());
    let Reply::FolderChanged { done, .. } = replies_rx.try_recv().unwrap() else {
        panic!("no answer")
    };
    (done.map(|after| after.map(|it| it.what)).map_err(|it| it.what), shared)
}

fn shared_folder(with: &[&str]) -> Value {
    let mut config = devices(false);
    config["folders"] = json!([{ "id": "f", "path": "/one", "devices": shares(with) }]);
    config
}

#[test]
fn what_comes_after_a_change_of_a_folder_is_not_a_failure_of_it() {
    // The end of the sharing is done when Syncthing does not take the second part.
    let refuses = |request: &str, _: &mut Value| request != "PATCH /rest/config/devices/A";
    let fake_one = fake(shared_folder(&["ONE", "A", "B"]), Box::new(refuses));
    let stop = FolderChange::Stop { device: "A".into(), ignore: true };
    let (done, shared) = change_folder(&fake_one, stop);
    assert_eq!(done, Ok(Some(Msg::StoppedNotIgnored)));
    assert_eq!(fake_one.config.lock().unwrap()["folders"][0]["devices"], shares(&["ONE", "B"]));
    assert_eq!(shared.state().folders["f"].shares.keys().collect::<Vec<_>>(), ["B"]);

    // Syncthing goes away right after the change.
    let mut changed = false;
    let goes_away = move |request: &str, _: &mut Value| {
        changed |= request == "PATCH /rest/config/folders/f";
        !changed || request == "PATCH /rest/config/folders/f"
    };
    let fake_two = fake(shared_folder(&["ONE"]), Box::new(goes_away));
    let share = FolderChange::Share { device: "A".into() };
    assert_eq!(change_folder(&fake_two, share).0, Ok(Some(Msg::DoneNotLoaded)));
}

#[test]
fn a_folder_that_appears_before_it_is_accepted_is_not_replaced() {
    let mut config = devices(false);
    config["folders"] = json!([]);
    config["offers"] = json!({ "f": { "offeredBy": { "A": { "label": "Files" } } } });
    let appears = |request: &str, config: &mut Value| {
        if request == "GET /rest/cluster/pending/folders" {
            config["folders"] = json!([{ "id": "f", "path": "/one", "devices": [] }]);
        }
        true
    };
    let dir = tempfile::tempdir().unwrap();
    let offer = OfferRef {
        device: DeviceRef { syncthing: "ONE".into(), id: "A".into() },
        folder: "f".into(),
        offer: Offer { label: "Files".into(), ..Default::default() },
        declined: false,
    };
    let answer = |fake: &Fake| {
        let new = NewFolder {
            label: "Files".into(),
            path: dir.path().to_str().unwrap().into(),
            mode: FolderMode::SendReceive,
            with_files: false,
        };
        let done = edit::answer_offer(&fake.session, &offer, &Answer::New(new));
        let requests = fake.requests.lock().unwrap().clone();
        (done.map_err(|it| it.what), requests)
    };
    let (done, requests) = answer(&fake(config.clone(), Box::new(appears)));
    assert_eq!(done, Err(Msg::OfferChanged));
    assert!(requests.iter().all(|it| it.starts_with("GET ")), "{requests:?}");
    // The last question and the write follow each other directly.
    let (done, requests) = answer(&fake(config, Box::new(|_, _| true)));
    assert_eq!(done, Ok(None));
    assert_eq!(requests[requests.len() - 2..], ["GET /rest/config", "POST /rest/config/folders"]);
}

/// Older versions do not know a paused folder.
#[test]
fn only_a_file_that_is_gone_ends_its_conflict() {
    let copy = Conflict { folder: "f".into(), path: "a".into() };
    let is_left_after = |text: &str| {
        let (shared, _dir) = shared(json!({}));
        let fake = fake(json!({ "no file": text }), Box::new(|_, _| true));
        shared.set_client(Some(fake.session.clone()));
        shared.state().history.conflicts.insert(copy.clone());
        let (commands, commands_rx) = mpsc::channel();
        commands.send(Command::ReadConflict { copy: copy.clone() }).unwrap();
        drop(commands);
        worker::run(shared.clone(), &Login::default(), commands_rx, drop);
        !shared.state().history.conflicts.is_empty()
    };
    assert!(!is_left_after("No such object in the index"));
    assert!(is_left_after("no such folder"));
}

/// Settings are saved one after another, and what comes after a failure is left.
#[test]
fn saved_settings_end_at_the_first_failure() {
    // No system takes such a long name for a file or a value.
    let login = Login { instance: Some("x".repeat(20_000)), ..Default::default() };
    let save = |shared: &Arc<Shared>| {
        let (commands, commands_rx) = mpsc::channel();
        let (replies, replies_rx) = mpsc::channel();
        let change = SettingsChange {
            autostart: Some(true),
            notifications: Some(false),
            limits: LimitChange { receive: Some(5), send: None },
        };
        commands.send(Command::ChangeSettings { syncthing: "ONE".into(), change }).unwrap();
        drop(commands);
        worker::run(shared.clone(), &login, commands_rx, |it| replies.send(it).unwrap());
        let Reply::SettingsChanged { settings, problem } = replies_rx.try_recv().unwrap() else {
            panic!("no answer")
        };
        let limits = settings.limits.unwrap();
        assert_eq!(limits.max_send_kbps, 0);
        (limits.max_recv_kbps, settings.notifications, problem.unwrap().what)
    };
    let (with_file, _dir) = shared(json!({}));
    let refuses = |request: &str, _: &mut Value| request != "PATCH /rest/config/options";
    let refusing = fake(devices(false), Box::new(refuses));
    with_file.set_client(Some(refusing.session.clone()));
    let (limit, notifications, problem) = save(&with_file);
    assert_eq!((limit, notifications), (0, true), "{problem:?}");
    assert!(refusing.requests.lock().unwrap().contains(&"PATCH /rest/config/options".to_owned()));

    let without_file = Arc::new(Shared::default());
    let fake = fake(devices(false), Box::new(|_, _| true));
    without_file.set_client(Some(fake.session.clone()));
    assert_eq!(save(&without_file), (5, true, Msg::LocalFile));
    assert_eq!(fake.config.lock().unwrap()["options"], json!({ "maxRecvKbps": 5 }));

    with_file.set_client(Some(fake.session.clone()));
    assert_eq!(save(&with_file), (5, false, Msg::System));
}

/// The window needs the state all the time, and Syncthing can take long.
#[test]
fn the_state_is_free_while_the_settings_are_read() {
    let (shared, _dir) = shared(json!({}));
    let (free, free_rx) = mpsc::channel();
    let state = shared.clone();
    let hook = move |_: &str, _: &mut Value| {
        let (state, locked) = (state.clone(), mpsc::channel());
        std::thread::spawn(move || {
            drop(state.state());
            let _ = locked.0.send(());
        });
        free.send(locked.1.recv_timeout(Duration::from_secs(2)).is_ok()).unwrap();
        true
    };
    let fake = fake(devices(false), Box::new(hook));
    shared.set_client(Some(fake.session.clone()));
    let (commands, commands_rx) = mpsc::channel();
    commands.send(Command::ReadSettings { dialog: 1 }).unwrap();
    drop(commands);
    worker::run(shared, &Login::default(), commands_rx, drop);
    assert_eq!(free_rx.try_iter().collect::<Vec<_>>(), [true]);
}
