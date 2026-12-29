//! The only code that changes Syncthing's configuration.
//!
//! A change is a `PATCH` with the changed keys of one folder or device, so everything that this
//! application does not know stays. Two traps: `POST` with an ID that exists replaces the whole
//! object, and `PATCH` replaces arrays and mixes incomplete elements with old ones, so an array
//! has to be sent with every element complete.

use crate::client::Client;
use crate::problem::Problem;
use crate::state::Shared;
use serde_json::json;
use std::collections::BTreeSet;

/// Adds a folder that is shared with nobody.
pub fn add_folder(client: &Client, label: &str, path: &str) -> Result<(), Problem> {
    let mut id = new_folder_id();
    while client.folder_exists(&id)? {
        id = new_folder_id();
    }
    let folder = json!({ "id": id, "label": label, "path": path, "type": "sendreceive" });
    Ok(client.post_folder(&folder)?)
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
    let mut paused = local.paused(&own_id);
    paused.extend(active.iter().cloned());
    local.set_paused(&own_id, paused)?;
    set_paused(client, &active, true)
}

/// Resumes the devices that `pause` has paused.
pub fn resume(shared: &Shared, client: &Client) -> Result<(), Problem> {
    let mut local = shared.local();
    let own_id = shared.state().my_id.clone();
    let ours = local.paused(&own_id);
    let devices = client.config()?.devices.into_iter();
    let paused: Vec<String> = devices
        .filter(|device| device.paused && ours.contains(&device.device_id))
        .map(|device| device.device_id)
        .collect();
    set_paused(client, &paused, false)?;
    local.set_paused(&own_id, BTreeSet::new())
}

fn set_paused(client: &Client, devices: &[String], paused: bool) -> Result<(), Problem> {
    for id in devices {
        client.patch_device(id, &json!({ "paused": paused }))?;
    }
    Ok(())
}

/// Loads the configuration into the state. A device that was paused here and is active now was
/// resumed by the user in Syncthing: from now on its pause is not ours any more.
///
/// The lock on the local file is held from the request to the end, so that an older answer never
/// replaces a newer one, and a pause that is under way is not taken for a resume.
pub fn load_config(shared: &Shared, client: &Client) -> Result<(), crate::client::Error> {
    let mut local = shared.local();
    let config = client.config()?;
    let mut state = shared.state();
    let own_id = state.my_id.clone();
    let mut ours = local.paused(&own_id);
    ours.retain(|id| config.devices.iter().any(|it| it.device_id == *id && it.paused));
    state.set_config(config);
    state.paused_here = ours.clone();
    drop(state);
    if let Err(problem) = local.set_paused(&own_id, ours) {
        eprintln!("cannot save the paused devices: {}", problem.detail);
    }
    Ok(())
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
    #[test]
    fn folder_ids_look_like_those_of_syncthing_and_differ() {
        let (one, two) = (super::new_folder_id(), super::new_folder_id());
        assert_eq!((one.len(), one.find('-')), (11, Some(5)));
        assert_ne!(one, two);
    }
}
