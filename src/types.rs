//! The parts of Syncthing's REST answers that the application reads.

use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub folders: Vec<FolderConfig>,
    #[serde(default)]
    pub devices: Vec<DeviceConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderConfig {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub paused: bool,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub marker_name: String,
    #[serde(default)]
    pub devices: Vec<FolderDevice>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FolderDevice {
    #[serde(rename = "deviceID")]
    pub device_id: String,
    /// The device that has added this share, or nothing.
    #[serde(default, rename = "introducedBy")]
    pub introduced_by: String,
    /// The password itself is not kept.
    #[serde(default, rename = "encryptionPassword", deserialize_with = "is_not_empty")]
    pub encrypted: bool,
}

fn is_not_empty<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(!std::borrow::Cow::<str>::deserialize(d)?.is_empty())
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeviceConfig {
    #[serde(rename = "deviceID")]
    pub device_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub paused: bool,
    #[serde(default, rename = "introducedBy")]
    pub introduced_by: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SystemStatus {
    #[serde(rename = "myID")]
    pub my_id: String,
    /// The home directory that `~` in the path of a folder stands for.
    #[serde(default)]
    pub tilde: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SystemVersion {
    pub version: String,
    pub os: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Connections {
    #[serde(default)]
    pub connections: BTreeMap<String, Connection>,
    #[serde(default)]
    pub total: Traffic,
}

/// The bytes of all connections since Syncthing was started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Traffic {
    pub in_bytes_total: u64,
    pub out_bytes_total: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Connection {
    #[serde(default)]
    pub connected: bool,
}

/// `/rest/stats/device` for one device.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceStatistics {
    pub last_seen: String,
}

/// `/rest/cluster/pending/folders` for one folder: which devices offer it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PendingFolder {
    pub offered_by: BTreeMap<String, serde::de::IgnoredAny>,
}

/// `/rest/db/status` and the `summary` of a `FolderSummary` event.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FolderStatus {
    pub state: String,
    pub error: String,
    pub global_bytes: u64,
    pub global_files: u64,
    pub global_total_items: u64,
    pub need_bytes: u64,
    pub need_total_items: u64,
    pub pull_errors: u64,
}

/// `/rest/db/completion` for one folder and device, and the `FolderCompletion` event.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Completion {
    pub folder: String,
    pub device: String,
    pub global_bytes: u64,
    pub need_bytes: u64,
    /// Files, directories and links, without those to delete.
    pub need_items: u64,
    pub need_deletes: u64,
    /// What the device says about the folder; `unknown` until it has said something.
    pub remote_state: String,
    /// How much of the index of the device Syncthing has. 0 until it has shared the folder.
    pub sequence: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Event {
    pub id: u64,
    #[serde(rename = "globalID")]
    pub global_id: u64,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BrowseEntry {
    pub name: String,
    #[serde(default)]
    pub size: u64,
    #[serde(rename = "type", deserialize_with = "is_directory")]
    pub is_dir: bool,
}

/// The full type string is dropped at once: a flat directory can hold 200 000 entries.
fn is_directory<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let kind = std::borrow::Cow::<str>::deserialize(d)?;
    Ok(kind == "FILE_INFO_TYPE_DIRECTORY")
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Ignores {
    #[serde(default)]
    pub ignore: Option<Vec<String>>,
    /// Missing when Syncthing has read no file; an empty file gives an empty list.
    #[serde(default)]
    pub expanded: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    pub error: Option<String>,
}
