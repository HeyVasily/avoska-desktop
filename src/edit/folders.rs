//! Adding, accepting, sharing and removing folders.

use super::{folder_path, overlap, real_path};
use crate::client::{Client, Error, Session};
use crate::gen_ui::FolderMode;
use crate::place;
use crate::problem::{Msg, Problem};
use crate::state::{Offer, folder_type};
use crate::types::FolderConfig;
use crate::worker::{FolderRef, OfferRef};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// What the user has chosen for a folder that is new on this computer.
#[derive(Debug, Clone, PartialEq)]
pub struct NewFolder {
    pub label: String,
    pub path: String,
    pub mode: FolderMode,
    /// The user knows that there are files in the directory, which will be synced too.
    pub with_files: bool,
}

/// What is to be done with one folder. Devices are given by their IDs.
#[derive(Debug, Clone, PartialEq)]
pub enum FolderChange {
    /// Offers it to the device, or accepts what the device offers.
    Share {
        device: String,
    },
    /// Takes back an offer that the device has not answered.
    Revoke {
        device: String,
    },
    /// Ends the sharing. `ignore` makes Syncthing refuse further offers from the device.
    Stop {
        device: String,
        ignore: bool,
    },
    SetMode {
        from: FolderMode,
        to: FolderMode,
    },
    Resume,
    /// Uses the directory to which the user has moved the files.
    Move {
        to: String,
    },
    /// Only from Syncthing: the files stay.
    Remove,
}

/// What the user says to an offer of another device.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// The folder is new here.
    New(NewFolder),
    /// The folder is here already and gets shared with the device.
    Existing(FolderRef),
    /// Forgets the offer until the device repeats it.
    Dismiss,
    /// Makes Syncthing refuse it.
    Ignore,
}

/// Adds a folder that is shared with nobody. Returns its ID.
pub fn add_folder(client: &Session, syncthing: &str, new: &NewFolder) -> Result<String, Problem> {
    same_syncthing(client, syncthing)?;
    let known = check_place(client, new)?;
    let mut id = new_folder_id();
    while known.iter().any(|it| it.id == id) {
        id = new_folder_id();
    }
    post_folder(client, &id, new, folder_type(new.mode), None)?;
    Ok(id)
}

/// The returned problem comes from what follows after Syncthing has made the change.
pub fn change_folder(
    client: &Session,
    folder: &FolderRef,
    change: &FolderChange,
) -> Result<Option<Problem>, Problem> {
    match change {
        FolderChange::Share { device } => share(client, folder, device)?,
        FolderChange::Revoke { device } => {
            seen(client, folder)?;
            let answer = client.completion(&folder.id, device);
            if answer.is_ok_and(|it| ["valid", "paused"].contains(&&*it.remote_state)) {
                return Err(Msg::OfferAccepted.into());
            }
            unshare(client, folder, device)?;
        }
        FolderChange::Stop { device, ignore } => {
            let label = unshare(client, folder, device)?;
            // Only now: sharing a folder ends its ignoring.
            if *ignore && let Err(error) = ignore_folder(client, device, &folder.id, &label, &now())
            {
                return Ok(Some(Problem { what: Msg::StoppedNotIgnored, ..error }));
            }
        }
        FolderChange::SetMode { from, to } => {
            if seen(client, folder)?["type"] != folder_type(*from) {
                return Err(Msg::ModeChanged.into());
            }
            client.patch_folder(&folder.id, &json!({ "type": folder_type(*to) }))?;
        }
        FolderChange::Resume => {
            seen(client, folder)?;
            client.patch_folder(&folder.id, &json!({ "paused": false }))?;
        }
        FolderChange::Move { to } => {
            let found = seen(client, folder)?;
            let marker = found["markerName"].as_str().filter(|it| !it.is_empty());
            check_moved(client, folder, marker.unwrap_or(".stfolder"), to)?;
            client.patch_folder(&folder.id, &json!({ "path": to }))?;
        }
        FolderChange::Remove => {
            seen(client, folder)?;
            client.delete_folder(&folder.id)?;
        }
    }
    Ok(None)
}

/// Accepts or declines. The offer has to be the one that the user has seen.
pub fn answer_offer(
    client: &Session,
    offer: &OfferRef,
    answer: &Answer,
) -> Result<Option<Problem>, Problem> {
    same_syncthing(client, &offer.device.syncthing)?;
    let device = offer.device.id.as_str();
    match answer {
        Answer::New(new) => {
            check_id(&offer.folder)?;
            let mut kind = folder_type(new.mode);
            if offer.offer.receive_encrypted {
                kind = folder_type(FolderMode::Encrypted);
            } else if offer.offer.remote_encrypted {
                return Err(Msg::EncryptedOffer.into());
            } else {
                check_device(client, device)?;
            }
            still_open(client, offer)?;
            // Last, because `POST` would replace a folder that is there.
            if check_place(client, new)?.iter().any(|it| it.id == offer.folder) {
                return Err(Msg::OfferChanged.into());
            }
            post_folder(client, &offer.folder, new, kind, Some(device))?;
        }
        Answer::Existing(folder) => {
            still_open(client, offer)?;
            share(client, folder, device)?;
        }
        Answer::Dismiss => {
            still_open(client, offer)?;
            client.delete_pending_folder(&offer.folder, device)?;
        }
        Answer::Ignore => {
            let time = still_open(client, offer)?;
            ignore_folder(client, device, &offer.folder, &offer.offer.label, &time)?;
        }
    }
    Ok(None)
}

/// Looks again at a folder with a problem. The answer is the problem that it still has.
pub fn check_folder(client: &Session, folder: &FolderRef) -> Result<(), Problem> {
    seen(client, folder)?;
    client.scan(&folder.id).map_err(|error| match error {
        Error::Http(500, text) => Problem::new(Msg::StillFailing, text),
        error => error.into(),
    })
}

pub(super) fn same_syncthing(client: &Session, seen: &str) -> Result<(), Problem> {
    if client.own_id == seen { Ok(()) } else { Err(Msg::AnotherSyncthing.into()) }
}

/// Syncthing takes a `/` in an address for the end of the ID, also when it is encoded, so it would
/// never find the folder.
fn check_id(folder: &str) -> Result<(), Problem> {
    if folder.contains('/') { Err(Msg::FolderIdUnusable.into()) } else { Ok(()) }
}

/// The folder with all its settings, if it is still the one that the user has seen.
fn seen(client: &Session, folder: &FolderRef) -> Result<Value, Problem> {
    same_syncthing(client, &folder.syncthing)?;
    check_id(&folder.id)?;
    let mut all = client.folders()?.into_iter();
    let found = all.find(|it| it["id"] == *folder.id).ok_or(Msg::FolderGone)?;
    if found["path"] == *folder.path { Ok(found) } else { Err(Msg::FolderMoved.into()) }
}

/// The time of the offer, if it is still open and says the same.
fn still_open(client: &Client, offer: &OfferRef) -> Result<String, Problem> {
    let device = &offer.device.id;
    let (now, time) = if offer.declined {
        let devices = client.config()?.devices;
        let mut ignored = devices
            .into_iter()
            .filter(|it| it.device_id == *device)
            .flat_map(|it| it.ignored_folders);
        let found = ignored.find(|it| it.id == offer.folder).ok_or(Msg::OfferGone)?;
        (Offer { label: found.label, ..Offer::default() }, String::new())
    } else {
        let folder = client.pending_folders()?.remove(&offer.folder);
        let found = folder.and_then(|mut it| it.offered_by.remove(device)).ok_or(Msg::OfferGone)?;
        (Offer::from(&found), found.time)
    };
    if now == offer.offer { Ok(time) } else { Err(Msg::OfferChanged.into()) }
}

/// Syncthing drops a share with such a device without a word.
fn check_device(client: &Client, device: &str) -> Result<(), Problem> {
    let mut devices = client.config()?.devices.into_iter();
    match devices.find(|it| it.device_id == device) {
        None => Err(Msg::DeviceGone.into()),
        Some(device) if device.untrusted => Err(Msg::UntrustedDevice.into()),
        Some(_) => Ok(()),
    }
}

/// An entry that is complete: what is missing in it, Syncthing takes from the entry that was at its
/// place before, also from one of the default folder, and that can be a password.
fn new_share(device: &str) -> Value {
    json!({ "deviceID": device, "introducedBy": "", "encryptionPassword": "" })
}

fn share(client: &Session, folder: &FolderRef, device: &str) -> Result<(), Problem> {
    check_device(client, device)?;
    // With one side encrypted and the other not, Syncthing ends every connection to the device.
    let offers = client.pending_folders()?;
    let offer = offers.get(&folder.id).and_then(|it| it.offered_by.get(device));
    if offer.is_some_and(|it| it.receive_encrypted || it.remote_encrypted) {
        return Err(Msg::EncryptedOffer.into());
    }
    let mut found = seen(client, folder)?;
    if found["type"] == folder_type(FolderMode::Encrypted) {
        return Err(Msg::EncryptedShares.into());
    }
    let mut shares = list(&mut found, "devices")?;
    if shares.iter().all(|it| it["deviceID"] != device) {
        shares.push(new_share(device));
        client.patch_folder(&folder.id, &json!({ "devices": shares }))?;
    }
    Ok(())
}

/// Returns the label of the folder.
fn unshare(client: &Session, folder: &FolderRef, device: &str) -> Result<String, Problem> {
    let mut found = seen(client, folder)?;
    if found["type"] == folder_type(FolderMode::Encrypted) {
        return Err(Msg::EncryptedShares.into());
    }
    let mut shares = list(&mut found, "devices")?;
    let before = shares.len();
    shares.retain(|it| it["deviceID"] != device);
    if shares.len() == before {
        return Err(Msg::ShareGone.into());
    }
    client.patch_folder(&folder.id, &json!({ "devices": shares }))?;
    Ok(found["label"].as_str().unwrap_or_default().to_owned())
}

/// Takes a list out of an object of the configuration.
fn list(object: &mut Value, key: &str) -> Result<Vec<Value>, Problem> {
    match object[key].take() {
        Value::Array(list) => Ok(list),
        // Go writes an empty list as null in some places.
        Value::Null => Ok(Vec::new()),
        _ => Err(Problem::new(Msg::Decode, key)),
    }
}

fn ignore_folder(
    client: &Client,
    device: &str,
    id: &str,
    label: &str,
    time: &str,
) -> Result<(), Problem> {
    const KEY: &str = "ignoredFolders";
    let mut ignored = list(&mut client.device(device)?, KEY)?;
    if ignored.iter().all(|it| it["id"] != id) {
        ignored.push(json!({ "id": id, "label": label, "time": time }));
        client.patch_device(device, &json!({ KEY: ignored }))?;
    }
    Ok(())
}

/// Whether a new folder can be there. Returns the folders that there are.
fn check_place(client: &Client, new: &NewFolder) -> Result<Vec<FolderConfig>, Problem> {
    let path = folder_path(client, &new.path)?;
    let known = client.config()?.folders;
    check_overlap(client, &path, known.iter())?;
    let has_files = place::has_files(&path);
    if has_files.map_err(|error| Problem::new(Msg::PathUnusable, error))? && !new.with_files {
        return Err(Msg::DirectoryNotEmpty.into());
    }
    Ok(known)
}

/// Whether the directory has the files of this folder. Syncthing makes sure of that with a marker in
/// the directory: without it, all files would count as deleted, on the other devices too.
fn check_moved(client: &Client, folder: &FolderRef, marker: &str, to: &str) -> Result<(), Problem> {
    let path = folder_path(client, to)?;
    let known = client.config()?.folders;
    check_overlap(client, &path, known.iter().filter(|it| it.id != folder.id))?;
    if !place::has_marker(&path, marker, &folder.id) {
        return Err(Msg::NotThisFolder.into());
    }
    Ok(())
}

fn check_overlap<'a>(
    client: &Client,
    path: &Path,
    folders: impl Iterator<Item = &'a FolderConfig>,
) -> Result<(), Problem> {
    if !path.is_absolute() {
        return Err(Msg::PathNotFull.into());
    }
    let real = real_path(path.into());
    for folder in folders {
        // Two folders would write the same files, and one ignore file.
        if overlap(&real, &real_path(folder_path(client, &folder.path)?)) {
            let name = if folder.label.is_empty() { &folder.id } else { &folder.label };
            return Err(Problem::new(Msg::PathOverlaps, name));
        }
    }
    Ok(())
}

/// The rest comes from the default folder, which is there for that. It must not decide with whom
/// the folder is shared and in which direction.
fn post_folder(
    client: &Session,
    id: &str,
    new: &NewFolder,
    kind: &str,
    device: Option<&str>,
) -> Result<(), Problem> {
    let shares: Vec<_> =
        [Some(&*client.own_id), device].into_iter().flatten().map(new_share).collect();
    let folder = json!({
        "id": id, "label": new.label, "path": new.path, "type": kind, "devices": shares,
    });
    Ok(client.post_folder(&folder)?)
}

/// The time as Syncthing writes it.
fn now() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    rfc3339(now.as_secs())
}

fn rfc3339(seconds: u64) -> String {
    let (mut days, time) = (seconds / 86400, seconds % 86400);
    let is_leap = |year: u64| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let mut year = 1970;
    while days >= 365 + u64::from(is_leap(year)) {
        days -= 365 + u64::from(is_leap(year));
        year += 1;
    }
    let february = 28 + u64::from(is_leap(year));
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30] {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    let (hours, minutes, seconds) = (time / 3600, time / 60 % 60, time % 60);
    format!("{year}-{month:02}-{:02}T{hours:02}:{minutes:02}:{seconds:02}Z", days + 1)
}

fn new_folder_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut random = std::hash::RandomState::new().build_hasher().finish();
    let mut id = String::new();
    for at in 0..10 {
        if at == 5 {
            id.push('-');
        }
        id.push(char::from(b"abcdefghijkmnopqrstuvwxyz2345679"[(random % 32) as usize]));
        random /= 32;
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_ids_look_like_those_of_syncthing_and_differ() {
        let (one, two) = (new_folder_id(), new_folder_id());
        assert_eq!((one.len(), one.find('-')), (11, Some(5)));
        assert_ne!(one, two);
    }

    #[test]
    fn times_are_written_as_syncthing_does() {
        for (seconds, expected) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_782_399, "2000-02-28T23:59:59Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (1_767_322_983, "2026-01-02T03:03:03Z"),
            (1_798_761_599, "2026-12-31T23:59:59Z"),
        ] {
            assert_eq!(rfc3339(seconds), expected);
        }
    }
}
