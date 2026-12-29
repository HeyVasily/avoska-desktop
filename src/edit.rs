//! The only code that changes Syncthing's configuration.
//!
//! A change is a `PATCH` with the changed keys of one folder or device, so everything that this
//! application does not know stays. Two traps: `POST` with an ID that exists replaces the whole
//! object, and `PATCH` replaces arrays and mixes incomplete elements with old ones, so an array
//! has to be sent with every element complete.

use crate::client::Client;
use crate::problem::{Msg, Problem};
use crate::state::Shared;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Adds a folder that is shared with nobody.
pub fn add_folder(client: &Client, label: &str, path: &str) -> Result<(), Problem> {
    let new = real_path(path.into());
    for folder in client.config()?.folders {
        let old = real_path(folder_path(client, &folder.path)?);
        // Two folders would write the same files, and one ignore file.
        if new.starts_with(&old) || old.starts_with(&new) {
            let name = if folder.label.is_empty() { folder.id } else { folder.label };
            return Err(Problem::new(Msg::PathOverlaps, name));
        }
    }
    let mut id = new_folder_id();
    while client.folder_exists(&id)? {
        id = new_folder_id();
    }
    // The rest comes from the default folder, which can have devices; Syncthing adds this one.
    let folder =
        json!({ "id": id, "label": label, "path": path, "type": "sendreceive", "devices": [] });
    Ok(client.post_folder(&folder)?)
}

/// The path of a folder from the configuration, where `~` is the home directory of Syncthing.
pub fn folder_path(client: &Client, path: &str) -> Result<PathBuf, crate::client::Error> {
    let separator = std::path::is_separator;
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(separator) => {
            let home = client.system_status()?.tilde;
            Ok(Path::new(&home).join(rest.trim_start_matches(separator)))
        }
        _ => Ok(path.into()),
    }
}

/// Without links and in the spelling of the disk, as far as the path exists.
fn real_path(path: PathBuf) -> PathBuf {
    let parts = path.ancestors().filter(|it| it.is_absolute());
    let real = parts.filter_map(|it| Some((it.canonicalize().ok()?, path.strip_prefix(it).ok()?)));
    // Joining nothing would add a separator.
    let joined =
        |(real, rest): (PathBuf, &Path)| real.components().chain(rest.components()).collect();
    real.map(joined).next().unwrap_or(path.clone())
}

/// Pauses the other devices. Those that were active are written down first, so that `resume`
/// leaves the ones alone that the user had paused in Syncthing.
pub fn pause(shared: &Shared, client: &Client) -> Result<(), Problem> {
    let mut local = shared.local();
    let own_id = shared.state().my_id.clone();
    let devices = client.config()?.devices.into_iter();
    let active: Vec<String> = devices
        .filter(|device| !device.paused && device.device_id != own_id)
        .map(|device| device.device_id)
        .collect();
    let mut record = shared.state().paused_here.clone();
    record.entry(own_id).or_default().extend(active.iter().cloned());
    local.save(record)?;
    {
        let mut state = shared.state();
        state.ours().extend(active.iter().cloned());
        state.unconfirmed.extend(active.iter().cloned());
    }
    set_paused(client, &active, true)
}

/// Resumes the devices that `pause` has paused.
pub fn resume(shared: &Shared, client: &Client) -> Result<(), Problem> {
    let mut local = shared.local();
    let ours = shared.state().ours().clone();
    let devices = client.config()?.devices.into_iter();
    let paused: Vec<String> = devices
        .filter(|device| device.paused && ours.contains(&device.device_id))
        .map(|device| device.device_id)
        .collect();
    set_paused(client, &paused, false)?;
    let record = {
        let mut state = shared.state();
        *state.ours() = BTreeSet::new();
        state.paused_here.clone()
    };
    local.save(record)
}

fn set_paused(client: &Client, devices: &[String], paused: bool) -> Result<(), Problem> {
    for id in devices {
        client.patch_device(id, &json!({ "paused": paused }))?;
    }
    Ok(())
}

/// Loads the configuration into the state. A device that was paused here and is active now was
/// resumed by the user in Syncthing: from now on its pause is not ours any more. A resume and a
/// new pause while this application does not run leave no trace, so that pause counts as ours.
///
/// The record in the state is the one that counts. The returned problem says that the file could
/// not follow it; the next load tries again.
///
/// The lock on the local file is held from the request to the end, so that an older answer never
/// replaces a newer one, and a pause that is under way is not taken for a resume.
pub fn load_config(
    shared: &Shared,
    client: &Client,
) -> Result<Option<Problem>, crate::client::Error> {
    let mut local = shared.local();
    let config = client.config()?;
    let mut state = shared.state();
    state.ours().retain(|id| config.devices.iter().any(|it| it.device_id == *id && it.paused));
    let ours = state.ours().clone();
    state.unconfirmed.retain(|id| ours.contains(id));
    state.set_config(config);
    let record = state.paused_here.clone();
    drop(state);
    Ok(local.save(record).err())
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
    use super::real_path;

    #[test]
    fn paths_are_compared_without_links() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        std::fs::create_dir(dir.path().join("one")).unwrap();
        assert_eq!(real_path(dir.path().join("one/")), real.join("one"));
        assert_eq!(real_path(dir.path().join("new/two")), real.join("new/two"));
        assert_eq!(real_path("relative".into()), std::path::Path::new("relative"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("one"), dir.path().join("link")).unwrap();
            assert_eq!(real_path(dir.path().join("link/new")), real.join("one/new"));
        }
    }

    #[test]
    fn folder_ids_look_like_those_of_syncthing_and_differ() {
        let (one, two) = (super::new_folder_id(), super::new_folder_id());
        assert_eq!((one.len(), one.find('-')), (11, Some(5)));
        assert_ne!(one, two);
    }
}
