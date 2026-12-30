//! Sharing, accepting and removing folders, with a real Syncthing.

mod common;

use avoska_desktop::client::Session;
use avoska_desktop::edit::{self, Answer, FolderChange, LimitChange, NewFolder};
use avoska_desktop::gen_ui::FolderMode;
use avoska_desktop::problem::Msg;
use avoska_desktop::state::Offer;
use avoska_desktop::worker::{DeviceRef, FolderRef, OfferRef};
use common::{Syncthing, wait_for};
use serde_json::{Value, json};
use std::path::Path;

fn get(syncthing: &Syncthing, path: &str) -> Value {
    syncthing.request("GET", path, json!(null))
}

fn config(syncthing: &Syncthing) -> Value {
    get(syncthing, "/rest/config")
}

/// The folder `f` in a configuration.
fn folder(config: &mut Value) -> &mut Value {
    config["folders"].as_array_mut().unwrap().iter_mut().find(|it| it["id"] == "f").unwrap()
}

fn change(session: &Session, folder: &FolderRef, change: FolderChange) -> Result<(), Msg> {
    let done = edit::change_folder(session, folder, &change);
    done.map(|after| assert_eq!(after, None)).map_err(|it| it.what)
}

fn answer(session: &Session, offer: &OfferRef, answer: Answer) -> Result<(), Msg> {
    let done = edit::answer_offer(session, offer, &answer);
    done.map(|after| assert_eq!(after, None)).map_err(|it| it.what)
}

fn new(path: &Path, mode: FolderMode) -> NewFolder {
    NewFolder { label: "New".into(), path: path.to_str().unwrap().into(), mode, with_files: false }
}

/// Two devices that lend their IDs and never connect.
fn others(syncthing: &Syncthing) -> [String; 2] {
    [0, 1].map(|_| {
        let id = Syncthing::stopped().configured_id();
        let device = json!({ "deviceID": id, "addresses": ["tcp://127.0.0.1:1"] });
        syncthing.request("POST", "/rest/config/devices", device);
        id
    })
}

fn share_of(id: &str, introduced_by: &str, password: &str) -> Value {
    json!({ "deviceID": id, "introducedBy": introduced_by, "encryptionPassword": password })
}

#[test]
fn a_change_of_a_folder_changes_nothing_else() {
    let one = Syncthing::start();
    let (session, own) = (one.session(), one.id());
    let [first, second] = others(&one);
    let third = Syncthing::stopped().configured_id();
    one.request("POST", "/rest/config/devices", json!({ "deviceID": third }));
    one.write("a.txt", "text");
    one.add_folder(&[]);
    // The first place in the list has a password and an introducer: an incomplete element there
    // would inherit both.
    let devices = json!([
        share_of(&first, &second, "secret"),
        share_of(&own, "", ""),
        share_of(&second, &first, "")
    ]);
    let settings = json!({ "devices": devices, "paused": true, "maxConflicts": 3,
        "versioning": { "type": "simple", "params": { "keep": "7" } } });
    one.request("PATCH", "/rest/config/folders/f", settings);
    let it = one.folder_ref("f");
    let before = config(&one);
    assert_eq!(folder(&mut before.clone())["devices"].as_array().unwrap().len(), 3);

    let mut expected = before.clone();
    let shares = folder(&mut expected)["devices"].as_array_mut().unwrap();
    shares.push(share_of(&third, "", ""));
    // Syncthing keeps the list in the order of the IDs.
    let sorted = |mut config: Value| {
        let shares = folder(&mut config)["devices"].as_array_mut().unwrap();
        shares.sort_by_key(|it| it["deviceID"].as_str().unwrap().to_owned());
        config
    };
    let share = || FolderChange::Share { device: third.clone() };
    assert_eq!(change(&session, &it, share()), Ok(()));
    assert_eq!(sorted(config(&one)), sorted(expected.clone()));
    assert_eq!(change(&session, &it, share()), Ok(()), "it is shared already");
    assert_eq!(sorted(config(&one)), sorted(expected));

    let stop = |device: &str| FolderChange::Stop { device: device.into(), ignore: false };
    assert_eq!(change(&session, &it, stop(&third)), Ok(()));
    assert_eq!(sorted(config(&one)), sorted(before.clone()));
    assert_eq!(change(&session, &it, stop(&third)), Err(Msg::ShareGone));

    let (from, to) = (FolderMode::SendReceive, FolderMode::ReceiveOnly);
    assert_eq!(change(&session, &it, FolderChange::SetMode { from, to }), Ok(()));
    assert_eq!(
        change(&session, &it, FolderChange::SetMode { from, to: FolderMode::SendOnly }),
        Err(Msg::ModeChanged)
    );
    assert_eq!(change(&session, &it, FolderChange::Resume), Ok(()));
    let mut expected = before.clone();
    folder(&mut expected)["type"] = json!("receiveonly");
    folder(&mut expected)["paused"] = json!(false);
    assert_eq!(sorted(config(&one)), sorted(expected));

    assert_eq!(change(&session, &it, FolderChange::Remove), Ok(()));
    let mut expected = before;
    expected["folders"].as_array_mut().unwrap().retain(|it| it["id"] != "f");
    assert_eq!(config(&one), expected);
    assert_eq!(one.read("a.txt").as_deref(), Some("text"));
    assert_eq!(change(&session, &it, FolderChange::Remove), Err(Msg::FolderGone));
}

#[test]
fn a_folder_is_changed_only_where_and_when_it_was_shown() {
    let one = Syncthing::start();
    let session = one.session();
    let [device, untrusted] = others(&one);
    let address = format!("/rest/config/devices/{untrusted}");
    one.request("PATCH", &address, json!({ "untrusted": true }));
    one.add_folder(&[&device]);
    let it = one.folder_ref("f");
    let all = || {
        [
            FolderChange::Share { device: device.clone() },
            FolderChange::Revoke { device: device.clone() },
            FolderChange::Stop { device: device.clone(), ignore: true },
            FolderChange::SetMode { from: FolderMode::SendReceive, to: FolderMode::SendOnly },
            FolderChange::Resume,
            FolderChange::Remove,
        ]
    };
    let before = config(&one);
    let elsewhere = FolderRef { path: "/other".into(), ..it.clone() };
    let another = FolderRef { syncthing: device.clone(), ..it.clone() };
    let gone = FolderRef { id: "g".into(), ..it.clone() };
    for (wrong, expected) in
        [(elsewhere, Msg::FolderMoved), (another, Msg::AnotherSyncthing), (gone, Msg::FolderGone)]
    {
        for what in all() {
            assert_eq!(change(&session, &wrong, what.clone()), Err(expected), "{what:?}");
        }
    }
    let share = |device: &str| FolderChange::Share { device: device.into() };
    assert_eq!(change(&session, &it, share(&untrusted)), Err(Msg::UntrustedDevice));
    assert_eq!(change(&session, &it, share("NOBODY")), Err(Msg::DeviceGone));
    assert_eq!(config(&one), before);
}

/// The default folder is what the user has set up for new folders, but not whom they go to.
#[test]
fn a_new_folder_takes_no_shares_and_no_mode_from_the_defaults() {
    let one = Syncthing::start();
    let (session, own) = (one.session(), one.id());
    let [device, _] = others(&one);
    let defaults = json!({ "type": "receiveonly", "maxConflicts": 4,
        "devices": [share_of(&device, &own, "secret"), share_of(&own, &device, "")] });
    one.request("PATCH", "/rest/config/defaults/folder", defaults);
    let before = config(&one);
    let place = one.folder_path();
    let id = edit::add_folder(&session, &own, &new(&place, FolderMode::SendOnly)).unwrap();
    let mut after = config(&one);
    let folders = after["folders"].as_array_mut().unwrap();
    let at = folders.iter().position(|it| it["id"] == *id).unwrap();
    let added = folders.remove(at);
    assert_eq!(after, before);
    assert_eq!(added["devices"], json!([share_of(&own, "", "")]));
    assert_eq!((&added["type"], &added["label"]), (&json!("sendonly"), &json!("New")));
    assert_eq!(added["maxConflicts"], json!(4));

    let add = |syncthing: &str, new: &NewFolder| {
        edit::add_folder(&session, syncthing, new).map_err(|it| it.what)
    };
    let before = config(&one);
    let free = one.dir.path().join("free");
    let mode = FolderMode::SendReceive;
    assert_eq!(add(&device, &new(&free, mode)), Err(Msg::AnotherSyncthing));
    // For Syncthing the second is relative too: it removes the `..` first.
    for path in ["relative", "~/../relative"] {
        assert_eq!(add(&own, &new(Path::new(path), mode)), Err(Msg::PathNotFull));
    }
    assert_eq!(add(&own, &new(&place.join("in"), mode)), Err(Msg::PathOverlaps));
    std::fs::write(&free, "a file").unwrap();
    assert_eq!(add(&own, &new(&free, mode)), Err(Msg::PathUnusable));
    let full = one.dir.path().join("full");
    std::fs::create_dir(&full).unwrap();
    std::fs::write(full.join("old.txt"), "text").unwrap();
    assert_eq!(add(&own, &new(&full, mode)), Err(Msg::DirectoryNotEmpty));
    assert_eq!(config(&one), before);
    assert!(add(&own, &NewFolder { with_files: true, ..new(&full, mode) }).is_ok());
}

/// Waits for the offer of `f` from the other one, and returns it as the user would see it.
fn offered(one: &Syncthing, two: &Syncthing) -> OfferRef {
    let device = DeviceRef { syncthing: one.id(), id: two.id() };
    let offer = || {
        let folder = one.client().pending_folders().unwrap().remove("f")?;
        folder.offered_by.get(&device.id).map(Offer::from)
    };
    wait_for("the offer", || offer().is_some());
    let offer = offer().unwrap();
    OfferRef { device: device.clone(), folder: "f".into(), offer, declined: false }
}

/// Makes the devices tell each other again what they share.
fn reconnect(one: &Syncthing, two: &Syncthing) {
    pause(one, two, true);
    pause(one, two, false);
}

fn pause(one: &Syncthing, two: &Syncthing, paused: bool) {
    let address = format!("/rest/config/devices/{}", one.id());
    two.request("PATCH", &address, json!({ "paused": paused }));
    wait_for("the connection to change", || {
        let connections = one.client().connections().unwrap().connections;
        connections[&two.id()].connected != paused
    });
}

#[test]
fn an_offer_is_declined_for_now_or_permanently_and_accepted_later() {
    let (one, two) = Syncthing::connected(false);
    let (session, device) = (one.session(), two.id());
    one.request("PATCH", "/rest/config/options", json!({ "reconnectionIntervalS": 5 }));
    two.request("PATCH", "/rest/config/options", json!({ "reconnectionIntervalS": 5 }));
    two.write("theirs.txt", "text");
    // Only the next connection tells about the folder. A connected device can repeat an offer that
    // was just declined.
    pause(&one, &two, true);
    two.add_folder(&[&one.id()]);
    pause(&one, &two, false);
    let offer = offered(&one, &two);
    let is_open = || one.client().pending_folders().unwrap().contains_key("f");
    let before = config(&one);
    let place = new(&one.folder_path(), FolderMode::ReceiveOnly);

    // What the user has not seen gets no answer.
    let renamed =
        OfferRef { offer: Offer { label: "Other".into(), ..offer.offer.clone() }, ..offer.clone() };
    let another =
        OfferRef { device: DeviceRef { syncthing: two.id(), id: device.clone() }, ..offer.clone() };
    for (wrong, expected) in [(renamed, Msg::OfferChanged), (another, Msg::AnotherSyncthing)] {
        for what in [Answer::New(place.clone()), Answer::Dismiss, Answer::Ignore] {
            assert_eq!(answer(&session, &wrong, what), Err(expected));
        }
    }
    assert!(is_open());

    assert_eq!(answer(&session, &offer, Answer::Dismiss), Ok(()));
    assert!(!is_open());
    assert_eq!(answer(&session, &offer, Answer::Dismiss), Err(Msg::OfferGone));
    assert_eq!(answer(&session, &offer, Answer::New(place.clone())), Err(Msg::OfferGone));
    assert_eq!(config(&one), before);
    reconnect(&one, &two);
    assert_eq!(offered(&one, &two), offer, "it comes back with the next connection");

    let address = format!("/rest/config/devices/{device}");
    let old = json!({ "id": "old", "label": "Old", "time": "2026-01-02T03:04:05Z" });
    one.request("PATCH", &address, json!({ "ignoredFolders": [old] }));
    let mut before = get(&one, &address);
    assert_eq!(answer(&session, &offer, Answer::Ignore), Ok(()));
    let mut after = get(&one, &address);
    let ignored = after["ignoredFolders"].take();
    before["ignoredFolders"].take();
    assert_eq!(after, before);
    assert_eq!(ignored[0], old);
    assert_eq!((&ignored[1]["id"], &ignored[1]["label"]), (&json!("f"), &json!("Files")));
    assert!(!is_open());
    reconnect(&one, &two);
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(!is_open());

    let declined = OfferRef { declined: true, ..offer.clone() };
    let unknown = OfferRef { folder: "g".into(), ..declined.clone() };
    assert_eq!(answer(&session, &unknown, Answer::New(place.clone())), Err(Msg::OfferGone));
    let full = one.folder_path();
    std::fs::create_dir(&full).unwrap();
    std::fs::write(full.join("mine.txt"), "text").unwrap();
    let accept = |new| answer(&session, &declined, Answer::New(new));
    assert_eq!(accept(place.clone()), Err(Msg::DirectoryNotEmpty));
    assert_eq!(accept(NewFolder { with_files: true, ..place }), Ok(()));
    let accepted = folder(&mut config(&one)).clone();
    assert_eq!(accepted["type"], json!("receiveonly"));
    let shares = accepted["devices"].as_array().unwrap();
    assert_eq!(shares.len(), 2);
    assert!(shares.contains(&share_of(&device, "", "")), "{shares:?}");
    // Syncthing itself has ended the ignoring.
    assert_eq!(get(&one, &address)["ignoredFolders"], json!([old]));
    wait_for("the file", || one.read("theirs.txt").is_some());
}

#[test]
fn an_offer_of_a_folder_that_is_here_shares_it() {
    let (one, two) = Syncthing::connected(false);
    let (session, device) = (one.session(), two.id());
    one.write("mine.txt", "text");
    one.add_folder(&[]);
    two.write("theirs.txt", "text");
    two.add_folder(&[&one.id()]);
    let offer = offered(&one, &two);
    let before = config(&one);
    // `POST` with this ID would replace the folder.
    let place = new(&one.dir.path().join("new"), FolderMode::SendReceive);
    assert_eq!(answer(&session, &offer, Answer::New(place)), Err(Msg::OfferChanged));
    let here = one.folder_ref("f");
    let moved = FolderRef { path: "/other".into(), ..here.clone() };
    assert_eq!(answer(&session, &offer, Answer::Existing(moved)), Err(Msg::FolderMoved));
    assert_eq!(config(&one), before);

    assert_eq!(answer(&session, &offer, Answer::Existing(here.clone())), Ok(()));
    let mut expected = before.clone();
    let mut after = config(&one);
    let shares = folder(&mut after)["devices"].take();
    assert!(shares.as_array().unwrap().contains(&share_of(&device, "", "")));
    folder(&mut expected)["devices"].take();
    assert_eq!(after, expected);
    wait_for("both files on both sides", || {
        [&one, &two]
            .iter()
            .all(|it| it.read("mine.txt").is_some() && it.read("theirs.txt").is_some())
    });

    // The other one has accepted, so this is no open offer any more.
    let revoke = || FolderChange::Revoke { device: device.clone() };
    wait_for("the answer", || {
        one.client().completion("f", &device).is_ok_and(|it| it.remote_state == "valid")
    });
    assert_eq!(change(&session, &here, revoke()), Err(Msg::OfferAccepted));

    let stop = FolderChange::Stop { device: device.clone(), ignore: true };
    assert_eq!(change(&session, &here, stop), Ok(()));
    let ignored = || get(&one, &format!("/rest/config/devices/{device}"))["ignoredFolders"].clone();
    assert_eq!((&ignored()[0]["id"], &ignored()[0]["label"]), (&json!("f"), &json!("Files")));
    let time = ignored()[0]["time"].as_str().unwrap().to_owned();
    assert!(time.starts_with("20") && time.ends_with('Z'), "{time}");
    assert_eq!(config(&one)["folders"], before["folders"]);
    assert!(one.read("theirs.txt").is_some() && two.read("mine.txt").is_some());

    assert_eq!(change(&session, &here, FolderChange::Share { device: device.clone() }), Ok(()));
    assert_eq!(ignored(), json!([]), "sharing ends the ignoring");
}

#[test]
fn a_folder_with_a_slash_in_its_id_is_left_to_syncthing() {
    let one = Syncthing::start();
    let session = one.session();
    let [device, _] = others(&one);
    let ignored = json!({ "id": "a/b", "label": "Files", "time": "2026-01-02T03:04:05Z" });
    let address = format!("/rest/config/devices/{device}");
    one.request("PATCH", &address, json!({ "ignoredFolders": [ignored] }));
    // Syncthing 2.2.0 does not list such an offer as open, so it can only be a declined one.
    let offer = OfferRef {
        device: DeviceRef { syncthing: one.id(), id: device.clone() },
        folder: "a/b".into(),
        offer: Offer { label: "Files".into(), ..Default::default() },
        declined: true,
    };
    let before = config(&one);
    let place = new(&one.folder_path(), FolderMode::SendReceive);
    assert_eq!(answer(&session, &offer, Answer::New(place)), Err(Msg::FolderIdUnusable));
    assert_eq!(config(&one), before);

    let folder = json!({ "id": "a/b", "label": "Files", "path": one.folder_path() });
    one.request("POST", "/rest/config/folders", folder);
    let (here, before) = (one.folder_ref("a/b"), config(&one));
    let (from, to) = (FolderMode::SendReceive, FolderMode::SendOnly);
    for what in [
        FolderChange::Share { device },
        FolderChange::SetMode { from, to },
        FolderChange::Resume,
        FolderChange::Remove,
    ] {
        assert_eq!(change(&session, &here, what), Err(Msg::FolderIdUnusable));
    }
    assert_eq!(config(&one), before);
}

#[test]
fn a_revoked_offer_is_gone_on_the_other_side() {
    let (one, two) = Syncthing::connected(false);
    let (session, device) = (one.session(), two.id());
    one.add_folder(&[]);
    let here = one.folder_ref("f");
    assert_eq!(change(&session, &here, FolderChange::Share { device: device.clone() }), Ok(()));
    offered(&two, &one);
    assert_eq!(change(&session, &here, FolderChange::Revoke { device }), Ok(()));
    wait_for("the end of the offer", || two.client().pending_folders().unwrap().is_empty());
}

#[test]
fn an_encrypted_offer_becomes_an_encrypted_folder_or_nothing() {
    let (one, two) = Syncthing::connected(false);
    let session = one.session();
    for it in [&one, &two] {
        it.request("PATCH", "/rest/config/options", json!({ "reconnectionIntervalS": 5 }));
    }
    two.write("theirs.txt", "text");
    let folder_of_two = json!({ "id": "f", "label": "Files", "path": two.folder_path(),
        "devices": [share_of(&two.id(), "", ""), share_of(&one.id(), "", "secret")] });
    two.request("POST", "/rest/config/folders", folder_of_two);
    let offer = offered(&one, &two);
    assert!(offer.offer.receive_encrypted && !offer.offer.remote_encrypted);

    // A plain folder with this ID would make Syncthing end every connection.
    one.add_folder(&[]);
    let here = one.folder_ref("f");
    let share = FolderChange::Share { device: two.id() };
    assert_eq!(change(&session, &here, share.clone()), Err(Msg::EncryptedOffer));
    let existing = Answer::Existing(here.clone());
    assert_eq!(answer(&session, &offer, existing), Err(Msg::EncryptedOffer));
    assert_eq!(change(&session, &here, FolderChange::Remove), Ok(()));
    // Syncthing has forgotten the offer together with the folder.
    reconnect(&one, &two);
    assert_eq!(offered(&one, &two), offer);

    // Whatever the mode in the answer is.
    let place = new(&one.dir.path().join("encrypted"), FolderMode::SendReceive);
    assert_eq!(answer(&session, &offer, Answer::New(place)), Ok(()));
    assert_eq!(folder(&mut config(&one))["type"], json!("receiveencrypted"));
    // Syncthing learns only from the next greeting of the other one how the data is encrypted.
    reconnect(&one, &two);
    wait_for("the encrypted data", || {
        one.client().folder_status("f").is_ok_and(|it| it.global_files == 1 && it.need_bytes == 0)
    });
    let before = config(&one);
    let here = one.folder_ref("f");
    for what in [share, FolderChange::Stop { device: two.id(), ignore: true }] {
        assert_eq!(change(&session, &here, what), Err(Msg::EncryptedShares));
    }
    assert_eq!(config(&one), before);

    // The owner has lost the folder, and now it is offered what only the password can open.
    two.request("DELETE", "/rest/config/folders/f", json!(null));
    reconnect(&one, &two);
    let offer = offered(&two, &one);
    assert!(offer.offer.remote_encrypted && !offer.offer.receive_encrypted);
    let before = config(&two);
    let place = new(&two.dir.path().join("again"), FolderMode::SendReceive);
    let session = two.session();
    assert_eq!(answer(&session, &offer, Answer::New(place)), Err(Msg::EncryptedOffer));
    assert_eq!(config(&two), before);
    assert_eq!(answer(&session, &offer, Answer::Dismiss), Ok(()));
}

#[test]
fn a_folder_moves_only_to_its_own_files() {
    let mut one = Syncthing::start();
    one.write("a.txt", "text");
    one.add_folder(&[]);
    let other = one.dir.path().join("other");
    one.request("POST", "/rest/config/folders", json!({ "id": "g", "path": other }));
    wait_for("the marker of the other folder", || other.join(".stfolder").exists());
    let (it, before) = (one.folder_ref("f"), config(&one));
    let moved = one.dir.path().join("moved");
    // A second after a scan Syncthing looks into the directory again, also without a watcher, and
    // Windows does not rename one that is open.
    one.stop();
    std::fs::rename(one.folder_path(), &moved).unwrap();
    one.run();
    let session = one.session();
    let to = |path: &Path| FolderChange::Move { to: path.to_str().unwrap().into() };

    // The answer of Syncthing says what is wrong as soon as it has looked.
    let failing = edit::check_folder(&session, &it).unwrap_err();
    assert_eq!(failing.what, Msg::StillFailing);
    assert!(failing.detail.contains("folder path missing"), "{failing:?}");

    let empty = one.dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    assert_eq!(change(&session, &it, to(&empty)), Err(Msg::NotThisFolder));
    assert_eq!(change(&session, &it, to(&other)), Err(Msg::PathOverlaps));
    assert_eq!(change(&session, &it, to(&other.join("in it"))), Err(Msg::PathOverlaps));
    let relative = FolderChange::Move { to: "moved".into() };
    assert_eq!(change(&session, &it, relative), Err(Msg::PathNotFull));
    // The files of a folder that this Syncthing had before.
    let foreign = one.dir.path().join("foreign");
    std::fs::create_dir_all(foreign.join(".stfolder")).unwrap();
    let text = foreign.join(".stfolder/syncthing-folder-1a2b3c.txt");
    std::fs::write(text, "# This directory is a marker.\n\nfolderID: g\n").unwrap();
    assert_eq!(change(&session, &it, to(&foreign)), Err(Msg::NotThisFolder));
    // One of an older Syncthing, or of a folder that nobody knows any more.
    let nameless = one.dir.path().join("nameless");
    std::fs::create_dir_all(nameless.join(".stfolder")).unwrap();
    assert_eq!(change(&session, &it, to(&nameless)), Err(Msg::NotThisFolder));
    assert_eq!(config(&one), before);

    assert_eq!(change(&session, &it, to(&moved)), Ok(()));
    let mut expected = before;
    folder(&mut expected)["path"] = json!(moved);
    assert_eq!(config(&one), expected);
    edit::check_folder(&session, &one.folder_ref("f")).unwrap();
    assert_eq!(std::fs::read_to_string(moved.join("a.txt")).unwrap(), "text");
    assert_eq!(change(&session, &it, to(&moved)), Err(Msg::FolderMoved), "seen elsewhere");
}

#[test]
fn a_speed_limit_changes_nothing_else() {
    let one = Syncthing::start();
    let session = one.session();
    one.request("PATCH", "/rest/config/options", json!({ "maxSendKbps": 77 }));
    let before = config(&one);
    let limits = |receive, send| LimitChange { receive, send };
    edit::set_limits(&session, &one.id(), &limits(Some(512), None)).unwrap();
    let mut expected = before;
    expected["options"]["maxRecvKbps"] = json!(512);
    assert_eq!(config(&one), expected);
    edit::set_limits(&session, &one.id(), &limits(None, Some(0))).unwrap();
    expected["options"]["maxSendKbps"] = json!(0);
    assert_eq!(config(&one), expected);
    let other = edit::set_limits(&session, "ANOTHER", &limits(Some(1), None)).unwrap_err();
    assert_eq!((other.what, config(&one)), (Msg::AnotherSyncthing, expected));
}
