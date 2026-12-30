//! Turns the state into what the window shows. Pure functions, and the update of the models.

use crate::changes::original;
use crate::display;
use crate::gen_ui::*;
use crate::state::{AppState, Cell, Device, Folder, Offer, Progress, Request, short_id, when};
use crate::tree::size;
use slint::{Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

/// The rows of the table; each keeps its cells in a model of its own, so that a change in one
/// cell draws only that cell again.
#[derive(Default)]
pub struct Rows {
    pub folders: Rc<VecModel<FolderRow>>,
    pub devices: Rc<VecModel<DeviceRow>>,
    pub requests: Rc<VecModel<Peer>>,
    pub declined: Rc<VecModel<Peer>>,
    pub nearby: Rc<VecModel<Peer>>,
    pub history: Rc<VecModel<ChangeRow>>,
    /// The paths of the folders in the rows, by their IDs, as Syncthing has them.
    paths: RefCell<HashMap<String, String>>,
}

impl Rows {
    pub fn update(&self, state: &AppState, is_dirty: impl Fn(&str) -> bool) {
        let devices = state.sorted_devices();
        let folders = state.sorted_folders();
        let paths = folders.iter().map(|(id, it)| (id.to_string(), it.path.clone()));
        self.paths.replace(paths.collect());
        // The rows first: they look into the list of the devices.
        update_rows(&self.devices, devices.iter().map(|it| device_row(state, *it)).collect());
        let rows = folders.iter().enumerate().map(|(at, (id, folder))| {
            let cells = devices.iter().map(|it| cell_data(state, (*id, *folder), *it)).collect();
            let known = self.folders.row_data(at).map(|row| row.cells);
            let cells = match known.as_ref().and_then(|it| it.as_any().downcast_ref()) {
                Some(model) => {
                    update_rows(model, cells);
                    known.unwrap_or_default()
                }
                None => ModelRc::new(VecModel::from(cells)),
            };
            FolderRow { dirty: is_dirty(id), cells, ..folder_row(state, id, folder) }
        });
        update_rows(&self.folders, rows.collect());
        let with_offers = |devices, folders, declined| {
            let mut rows = peers(state, devices);
            rows.extend(offers(state, folders, declined));
            rows
        };
        update_rows(&self.requests, with_offers(&state.requests, &state.offers, false));
        update_rows(&self.declined, with_offers(&state.declined, &state.declined_offers, true));
        update_rows(&self.history, state.last_changes(usize::MAX));
    }

    /// Shows devices as (ID, address). Returns how many.
    pub fn update_nearby(&self, devices: &[(String, String)]) -> usize {
        let row = |(id, address): &(String, String)| Peer {
            address: address.as_str().into(),
            ..peer_with_id(id)
        };
        update_rows(&self.nearby, devices.iter().map(row).collect());
        devices.len()
    }

    pub fn path(&self, folder: &str) -> Option<String> {
        self.paths.borrow().get(folder).cloned()
    }

    pub fn folder(&self, id: &str) -> Option<usize> {
        self.folders.iter().position(|row| row.id == id)
    }

    pub fn device(&self, id: &str) -> Option<usize> {
        self.devices.iter().position(|row| row.id == id)
    }
}

fn peers(state: &AppState, devices: &BTreeMap<String, Request>) -> Vec<Peer> {
    let mut rows: Vec<_> = devices.keys().map(|id| peer(state, id)).collect();
    rows.sort_by_cached_key(|row| (row.name.to_lowercase(), row.id.clone()));
    rows
}

fn offers(
    state: &AppState,
    offers: &BTreeMap<(String, String), Offer>,
    declined: bool,
) -> Vec<Peer> {
    let mut rows: Vec<_> = offers.iter().map(|(key, it)| offer(state, key, it, declined)).collect();
    rows.sort_by_cached_key(|row| (row.label.to_lowercase(), row.folder.clone(), row.id.clone()));
    rows
}

/// A folder and the device that offers it, by their IDs.
pub fn offer(
    state: &AppState,
    (folder, device): &(String, String),
    offer: &Offer,
    declined: bool,
) -> Peer {
    Peer {
        folder: folder.as_str().into(),
        label: offer.name(folder).into(),
        declined,
        ..peer(state, device)
    }
}

/// What is known about a device that has asked, was declined or is in the list.
pub fn peer(state: &AppState, id: &str) -> Peer {
    let declined = state.declined.get(id);
    let said = state.requests.get(id).or(declined);
    let device = state.devices.get(id);
    let name = device.map(|it| &it.name).or(said.map(|it| &it.name));
    Peer {
        name: name.map_or("", String::as_str).into(),
        address: said.map_or("", |it| it.address.as_str()).into(),
        declined: declined.is_some(),
        introduced_by: device.map_or("", |it| name_of(state, &it.introduced_by)).into(),
        online: device.is_some_and(Device::is_active),
        ..peer_with_id(id)
    }
}

fn peer_with_id(id: &str) -> Peer {
    // Two groups: enough to find it on the other screen, not to compare it.
    Peer { id: id.into(), short_id: id.get(..15).unwrap_or(id).into(), ..Default::default() }
}

/// Touches only the rows that differ, so that nothing else is drawn again.
fn update_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    for (at, row) in rows.into_iter().enumerate() {
        if model.row_data(at).as_ref() != Some(&row) {
            model.set_row_data(at, row);
        }
    }
}

fn folder_row(state: &AppState, id: &String, folder: &Folder) -> FolderRow {
    let (row_state, percent, device) = state.row_state(id, folder);
    let is_known = !folder.paused && !folder.status.state.is_empty();
    FolderRow {
        id: id.as_str().into(),
        label: folder.label.as_str().into(),
        path: display::line(&folder.path).into(),
        color: color(id),
        mode: folder.mode(),
        state: row_state,
        percent,
        device: device.into(),
        error: folder.error().into(),
        failed_items: number(folder.status.pull_errors),
        missing: folder.is_missing(),
        conflicts: number(state.history.conflicts_in(id).count() as u64),
        size: if is_known {
            size(folder.status.global_bytes)
        } else {
            Size { unit: -1, ..Default::default() }
        },
        files: number(folder.status.global_files),
        paused: folder.paused,
        ..Default::default()
    }
}

/// One of six. A folder keeps its colour, whatever other folders there are.
fn color(id: &str) -> i32 {
    let hash = id.bytes().fold(5381u32, |hash, byte| hash.wrapping_mul(33) ^ u32::from(byte));
    (hash % 6) as i32
}

fn number(count: u64) -> i32 {
    count.try_into().unwrap_or(i32::MAX)
}

fn cell_data(state: &AppState, folder: (&String, &Folder), device: (&String, &Device)) -> CellData {
    let cell = state.cell(folder, device);
    let share = folder.1.shares.get(device.0);
    CellData {
        state: cell.state,
        percent: if cell.is_syncing() { cell.progress.percent() } else { 100 },
        left: left(cell.progress),
        dim: cell.dim,
        lock: cell.lock,
        encrypted: share.is_some_and(|share| share.encrypted),
        introduced_by: share.map_or("", |it| name_of(state, &it.introduced_by)).into(),
    }
}

fn left(progress: Progress) -> Left {
    Left { size: size(progress.bytes), items: number(progress.items) }
}

/// The introducer can be gone from the configuration.
pub fn name_of<'a>(state: &'a AppState, id: &'a str) -> &'a str {
    state.devices.get(id).map_or(short_id(id), |device| device.name.as_str())
}

fn device_row(state: &AppState, (id, device): (&String, &Device)) -> DeviceRow {
    let cells: Vec<Cell> = state
        .folders
        .iter()
        .filter(|(_, folder)| folder.shares.contains_key(id))
        .map(|folder| state.cell(folder, (id, device)))
        .collect();
    let live = cells.iter().filter(|cell| cell.state == CellState::Shared && !cell.dim);
    let progress: Progress = live.map(|cell| cell.progress).sum();
    DeviceRow {
        id: id.as_str().into(),
        short_id: short_id(id).into(),
        name: device.name.as_str().into(),
        connected: device.connected,
        paused: device.paused,
        percent: progress.percent(),
        left: left(progress),
        folders: number(cells.len() as u64),
        waiting: cells.iter().any(|cell| cell.state == CellState::Waiting),
        seen: !device.last_seen.is_empty(),
        last_seen: when(&device.last_seen),
        introduced_by: name_of(state, &device.introduced_by).into(),
        owner: state.owners.get(id).map_or("", String::as_str).into(),
        accepted: state.accepted.contains(id),
    }
}

/// The last name in the path of a file, for the window.
pub fn file_name(path: &str) -> SharedString {
    display::line(path.rsplit('/').next().unwrap_or_default()).into()
}

/// The most important thing to say about all folders.
pub fn banner(state: &AppState) -> Banner {
    let folders = state.sorted_folders();
    let devices = state.sorted_devices();
    let rows: Vec<_> = folders.iter().map(|(id, it)| state.row_state(id, it)).collect();
    let find = |wanted: RowState| rows.iter().position(|(state, ..)| *state == wanted);
    let banner = |kind| Banner {
        kind,
        online: number(devices.iter().filter(|(_, it)| it.is_active()).count() as u64),
        percent: 100,
        ..Default::default()
    };
    let about = |kind, at: usize| Banner {
        folder: folders[at].1.label.as_str().into(),
        row: at as i32,
        ..banner(kind)
    };
    if let Some(at) = find(RowState::Error) {
        let status = &folders[at].1.status;
        return Banner {
            error: folders[at].1.error().into(),
            failed_items: number(status.pull_errors),
            missing: folders[at].1.is_missing(),
            ..about(BannerKind::Error, at)
        };
    }
    if let Some(at) = find(RowState::Conflict) {
        let copy = state.history.conflicts_in(folders[at].0).next();
        let file = copy.and_then(|it| original(&it.path)).unwrap_or_default();
        return Banner { file: file_name(&file), ..about(BannerKind::Conflict, at) };
    }
    if state.all_paused() {
        return banner(BannerKind::Paused);
    }
    // The transfer with the most missing bytes, first those to this computer.
    let is_receiving = |at: &usize| folders[*at].1.state() == crate::state::FolderState::Syncing;
    let missing = |progress: Progress| (progress.bytes, progress.items);
    let need = |at: &usize| missing(folders[*at].1.progress());
    if let Some(at) = (0..folders.len()).filter(is_receiving).max_by_key(need) {
        return Banner {
            percent: rows[at].1,
            left: left(folders[at].1.progress()),
            ..about(BannerKind::Receiving, at)
        };
    }
    let cells = folders.iter().enumerate().flat_map(|(at, folder)| {
        devices.iter().map(move |device| (at, device.1, state.cell(*folder, *device)))
    });
    let sending =
        cells.filter(|(at, _, cell)| rows[*at].0 == RowState::Syncing && cell.is_syncing());
    if let Some((at, device, cell)) = sending.max_by_key(|(_, _, cell)| missing(cell.progress)) {
        return Banner {
            device: device.name.as_str().into(),
            percent: cell.progress.percent(),
            left: left(cell.progress),
            ..about(BannerKind::Sending, at)
        };
    }
    if find(RowState::Scanning).or(find(RowState::Starting)).is_some() {
        banner(BannerKind::Checking)
    } else if let Some(at) = find(RowState::WaitingDevice) {
        Banner { device: rows[at].2.into(), ..about(BannerKind::Offline, at) }
    } else if let Some(at) = find(RowState::Behind).or(find(RowState::Differs)) {
        about(BannerKind::Behind, at)
    } else if devices.is_empty() {
        banner(BannerKind::NoDevices)
    } else if find(RowState::UpToDate).is_some() {
        banner(BannerKind::UpToDate)
    } else if find(RowState::WaitingAnswer).is_some() {
        banner(BannerKind::WaitingAnswer)
    } else if find(RowState::OnlyHere).is_some() {
        banner(BannerKind::NotShared)
    } else {
        // Every folder is paused.
        banner(BannerKind::FoldersPaused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Event;
    use serde_json::{Value, json};

    fn state() -> AppState {
        let mut state = AppState { my_id: "ME".into(), ..Default::default() };
        let shared = |ids: &[&str]| -> Vec<Value> {
            ids.iter().map(|id| json!({"deviceID": id, "introducedBy": ""})).collect()
        };
        let config = json!({
            "folders": [
                {"id": "b", "label": "Books", "devices": shared(&["ME", "A", "B"])},
                {"id": "a", "label": "alone", "devices": shared(&["ME"])},
            ],
            "devices": [{"deviceID": "B", "name": "Beta"}, {"deviceID": "A", "name": "alpha",
                "introducedBy": "GONE-ID"}],
        });
        state.set_config(serde_json::from_value(config).unwrap());
        state
    }

    fn apply(state: &mut AppState, kind: &str, data: Value) {
        let time = "2026-01-02T03:04:05+01:00".into();
        state.apply(&Event { id: 1, global_id: 1, kind: kind.into(), time, data });
    }

    fn idle(state: &mut AppState) {
        for folder in ["a", "b"] {
            apply(state, "StateChanged", json!({"folder": folder, "to": "idle"}));
        }
    }

    fn answer(state: &mut AppState, device: &str, need: u64) {
        apply(state, "DeviceConnected", json!({"id": device}));
        let data = json!({"folder": "b", "device": device, "remoteState": "valid", "sequence": 1,
            "globalBytes": 4000, "needBytes": need});
        apply(state, "FolderCompletion", data);
    }

    #[test]
    fn rows_and_cells_have_the_same_order_and_change_in_place() {
        let mut state = state();
        let rows = Rows::default();
        rows.update(&state, |id| id == "b");
        let folder = |at| rows.folders.row_data(at).unwrap();
        assert_eq!((folder(0).label.as_str(), folder(1).label.as_str()), ("alone", "Books"));
        assert!(folder(1).dirty && !folder(0).dirty);
        assert_eq!(folder(0).size.unit, -1, "nothing is known yet");
        let names: Vec<_> = rows.devices.iter().map(|row| row.name).collect();
        assert_eq!(names, ["alpha", "Beta"]);
        assert_eq!(rows.devices.row_data(0).unwrap().introduced_by, "GONE-ID");

        let before = folder(1);
        idle(&mut state);
        answer(&mut state, "B", 1000);
        rows.update(&state, |_| false);
        assert!(folder(1).cells == before.cells, "the same model");
        let cell = folder(1).cells.row_data(1).unwrap();
        assert_eq!((cell.state, cell.percent, cell.dim), (CellState::Shared, 75, false));
        assert_eq!(folder(1).cells.row_data(0).unwrap().state, CellState::WaitingOffline);
        let device = rows.devices.row_data(1).unwrap();
        assert_eq!((device.percent, device.folders, device.connected), (75, 1, true));
        assert_eq!(device.last_seen, when("2026-01-02T03:04"));
    }

    #[test]
    fn the_banner_says_the_most_important_thing() {
        let mut state = state();
        assert_eq!(banner(&state).kind, BannerKind::Checking);
        idle(&mut state);
        assert_eq!(banner(&state).kind, BannerKind::WaitingAnswer);
        answer(&mut state, "A", 0);
        let done = banner(&state);
        assert_eq!((done.kind, done.online), (BannerKind::UpToDate, 1));

        answer(&mut state, "A", 1000);
        answer(&mut state, "B", 2000);
        let sending = banner(&state);
        assert_eq!((sending.kind, sending.percent), (BannerKind::Sending, 50));
        assert_eq!((sending.folder.as_str(), sending.device.as_str()), ("Books", "Beta"));
        apply(&mut state, "StateChanged", json!({"folder": "b", "to": "syncing"}));
        assert_eq!(banner(&state).kind, BannerKind::Receiving);

        for device in ["A", "B"] {
            state.devices.get_mut(device).unwrap().paused = true;
        }
        assert_eq!(banner(&state).kind, BannerKind::Paused);
        apply(&mut state, "StateChanged", json!({"folder": "b", "to": "error", "error": "gone"}));
        let failed = banner(&state);
        assert_eq!(
            (failed.kind, failed.row, failed.error.as_str()),
            (BannerKind::Error, 1, "gone")
        );
    }

    #[test]
    fn the_banner_without_shares_devices_or_active_folders() {
        let mut state = state();
        idle(&mut state);
        state.folders.get_mut("b").unwrap().shares.clear();
        assert_eq!(banner(&state).kind, BannerKind::NotShared);
        state.folders.values_mut().for_each(|folder| folder.paused = true);
        assert_eq!(banner(&state).kind, BannerKind::FoldersPaused);
        state.devices.clear();
        assert_eq!(banner(&state).kind, BannerKind::NoDevices);
    }
}
