//! The parts of Syncthing's REST answers that the application reads.

use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub folders: Vec<FolderConfig>,
    #[serde(default)]
    pub devices: Vec<DeviceConfig>,
    #[serde(default, rename = "remoteIgnoredDevices", deserialize_with = "or_default")]
    pub ignored_devices: Vec<IgnoredDevice>,
    #[serde(default)]
    pub defaults: Defaults,
}

/// What new folders begin with.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Defaults {
    pub folder: DefaultFolder,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DefaultFolder {
    /// The directory in which new folders are created.
    pub path: String,
}

/// A device that may not connect and whose requests Syncthing does not report.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct IgnoredDevice {
    #[serde(rename = "deviceID")]
    pub device_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub address: String,
}

/// Go writes an empty list or map as null in some places.
fn or_default<'de, D: serde::Deserializer<'de>, T: Default + Deserialize<'de>>(
    d: D,
) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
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
    /// Syncthing shares a folder with it only with a password.
    #[serde(default)]
    pub untrusted: bool,
    #[serde(default, rename = "ignoredFolders", deserialize_with = "or_default")]
    pub ignored_folders: Vec<IgnoredFolder>,
}

/// A folder whose offers from a device Syncthing does not report. It does not keep whether the
/// folder is encrypted.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct IgnoredFolder {
    pub id: String,
    pub label: String,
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
#[serde(rename_all = "camelCase", default)]
pub struct Connection {
    /// Also for a moment while the other device refuses the connection.
    pub connected: bool,
    pub in_bytes_total: u64,
}

impl Connection {
    /// The other device has said more than who it is, so it has this one in its list too.
    pub fn is_accepted(&self) -> bool {
        self.connected && self.in_bytes_total > 0
    }
}

/// `/rest/stats/device` for one device.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceStatistics {
    pub last_seen: String,
    #[serde(rename = "lastConnectionDurationS")]
    pub last_duration: Option<f64>,
}

/// `/rest/cluster/pending/devices` for one device that wants to connect.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PendingDevice {
    /// When it has tried the last time.
    pub time: String,
    pub name: String,
    pub address: String,
}

/// `/rest/system/discovery` for one device.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Discovered {
    #[serde(default, deserialize_with = "or_default")]
    pub addresses: Vec<String>,
}

/// `/rest/cluster/pending/folders` for one folder: which devices offer it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PendingFolder {
    pub offered_by: BTreeMap<String, FolderOffer>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FolderOffer {
    pub time: String,
    pub label: String,
    /// The device encrypts what it sends to this one.
    pub receive_encrypted: bool,
    /// The device has only encrypted data and needs the password from this one.
    pub remote_encrypted: bool,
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

/// `/rest/db/file`: what is known about one file. Both are missing when there is none.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FileVersions {
    pub local: FileVersion,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct FileVersion {
    /// Empty when this computer does not have the file.
    pub name: String,
    pub size: u64,
    pub modified: String,
    pub deleted: bool,
}

/// `/rest/folder/errors`
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FolderFailures {
    #[serde(default, deserialize_with = "or_default")]
    pub errors: Vec<ItemFailure>,
}

/// An item of a folder that could not be synced.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ItemFailure {
    pub path: String,
    pub error: String,
}

/// The part of `/rest/config/options` that the application shows. In KiB/s; 0 is without a limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Limits {
    pub max_recv_kbps: i64,
    pub max_send_kbps: i64,
    /// They count between devices of the local network too.
    pub limit_bandwidth_in_lan: bool,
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
