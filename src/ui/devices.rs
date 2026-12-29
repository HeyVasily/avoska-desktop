//! Connecting, declining and removing devices.

use super::dialogs::Dialog;
use super::{Ui, with};
use crate::display;
use crate::edit::DeviceChange;
use crate::gen_ui::{Data, DialogKind};
use crate::problem::{Msg, Problem};
use crate::state::ConnState;
use crate::statelog;
use crate::types::Discovered;
use crate::worker::{Command, DeviceRef};
use serde_json::json;
use slint::Global;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

/// How often Syncthing is asked for devices in the local network, while they are shown.
const NEARBY_INTERVAL: Duration = Duration::from_secs(5);

pub fn connect(ui: &Rc<Ui>, data: &Data) {
    let on = |task: fn(&Ui)| {
        let ui = Rc::downgrade(ui);
        move || with(&ui, |ui| task(ui))
    };
    data.on_go_back(on(Ui::go_back));
    data.on_check_id(on(Ui::check_id));
    data.on_connect_peer(on(Ui::connect_peer));
    data.on_decline_peer(on(Ui::decline_peer));
    data.on_remove_peer(on(|ui| ui.change_peer(DialogKind::RemoveDevice, DeviceChange::Remove)));
    let weak = Rc::downgrade(ui);
    data.on_open_nearby(move |id| {
        with(&weak, |ui| {
            // Back leads to the list and not to a text from before.
            ui.data().set_entered_id("".into());
            ui.open_peer(DialogKind::Verify, &id);
        });
    });
    let weak = Rc::downgrade(ui);
    data.on_open_request(move |id| with(&weak, |ui| ui.open_peer(DialogKind::Request, &id)));
}

impl Ui {
    /// Opens a dialog about a device that is not connected.
    fn open_peer(&self, kind: DialogKind, id: &str) {
        let (peer, owner) = {
            let state = self.shared.state();
            (super::rows::peer(&state, id), state.owners.get(id).cloned().unwrap_or_default())
        };
        let data = self.data();
        data.set_peer_name(peer.name.clone());
        data.set_peer_owner(owner.into());
        data.set_decline_forever(false);
        data.set_peer(peer);
        self.show_dialog(kind, id, -1);
    }

    fn go_back(&self) {
        let Some(Dialog { kind, subject, .. }) = self.dialog.borrow().clone() else { return };
        match kind {
            DialogKind::Request => self.show_dialog(DialogKind::Inbox, "", -1),
            DialogKind::RemoveDevice => self.open_device(&subject),
            _ if self.data().get_entered_id().is_empty() => {
                self.show_dialog(DialogKind::ConnectNear, "", -1)
            }
            _ => self.show_dialog(DialogKind::ConnectCode, "", -1),
        }
    }

    /// Opens the dialog of a device in the list.
    fn open_device(&self, id: &str) {
        match self.rows.device(id) {
            Some(row) => self.show_dialog(DialogKind::Device, id, row as i32),
            None => self.close_dialog(),
        }
    }

    // Entering an ID

    fn check_id(&self) {
        let text = self.data().get_entered_id();
        if !text.trim().is_empty() {
            self.send(Command::CheckId { text: text.into() });
        }
    }

    pub fn id_checked(&self, text: &str, id: Result<String, Problem>) {
        let data = self.data();
        // The user can have changed the text or gone somewhere else meanwhile.
        if !self.is_open(DialogKind::ConnectCode) || data.get_entered_id() != text {
            return;
        }
        let what = match id {
            Ok(id) => {
                let (own, known) = {
                    let state = self.shared.state();
                    (id == state.my_id, state.devices.contains_key(&id))
                };
                if !own && !known {
                    return self.open_peer(DialogKind::Verify, &id);
                }
                if own { Msg::OwnDeviceId } else { Msg::DeviceKnown }
            }
            Err(problem) if problem.what == Msg::NotADeviceId => problem.what,
            Err(problem) => return self.show_problem(&problem),
        };
        statelog::log("id", || json!({ "problem": format!("{what:?}") }));
        data.set_id_problem(what);
    }

    // Changing a device

    fn connect_peer(&self) {
        let data = self.data();
        let text = |text: slint::SharedString| display::line(&text).trim().to_owned();
        let change = DeviceChange::Add {
            name: text(data.get_peer_name()),
            owner: text(data.get_peer_owner()),
        };
        let is_request = self.is_open(DialogKind::Request);
        self.change_peer(if is_request { DialogKind::Request } else { DialogKind::Verify }, change);
    }

    fn decline_peer(&self) {
        let forever = self.data().get_decline_forever();
        let change = if forever { DeviceChange::Ignore } else { DeviceChange::Dismiss };
        self.change_peer(DialogKind::Request, change);
    }

    /// Changes the device of the open dialog, which has to be of this kind. One change at a time.
    fn change_peer(&self, kind: DialogKind, change: DeviceChange) {
        let device = match &*self.dialog.borrow() {
            Some(it) if it.kind == kind => {
                DeviceRef { syncthing: it.syncthing.clone(), id: it.subject.clone() }
            }
            _ => return,
        };
        let is_connected = self.shared.state().conn == ConnState::Connected;
        if !is_connected || self.changing.borrow().is_some() {
            return;
        }
        self.changing.replace(Some(device.id.clone()));
        let data = self.data();
        data.set_changing(true);
        data.set_message("".into());
        self.send(Command::ChangeDevice { device, change });
    }

    pub fn device_changed(&self, id: &str, change: &DeviceChange, done: Result<(), Problem>) {
        let action = match change {
            DeviceChange::Add { .. } => "add",
            DeviceChange::Dismiss => "dismiss",
            DeviceChange::Ignore => "ignore",
            DeviceChange::Remove => "remove",
        };
        statelog::log("device", || json!({ "action": action, "ok": done.is_ok() }));
        if done.is_ok() {
            // Still in this state, so that the dialog does not take the change for one from outside.
            self.changed(None);
            if self.is_about_peer(id) {
                self.data().set_entered_id("".into());
                match change {
                    DeviceChange::Add { .. } => self.open_device(id),
                    _ => self.close_dialog(),
                }
            }
        }
        self.changing.take();
        self.data().set_changing(false);
        if let Err(problem) = done {
            self.changed(Some(problem));
        }
    }

    /// Whether the open dialog is a question about this device.
    fn is_about_peer(&self, id: &str) -> bool {
        let is_question = |kind| {
            matches!(kind, DialogKind::Verify | DialogKind::Request | DialogKind::RemoveDevice)
        };
        self.dialog.borrow().as_ref().is_some_and(|it| is_question(it.kind) && it.subject == id)
    }

    /// Brings the device of the dialog up to date. False when it is gone.
    pub fn follow_peer(&self, kind: DialogKind, id: &str) -> bool {
        if self.changing.borrow().as_deref() == Some(id) {
            return true;
        }
        let (is_there, peer) = {
            let state = self.shared.state();
            let is_there = match kind {
                DialogKind::Request => {
                    state.requests.contains_key(id) || state.declined.contains_key(id)
                }
                DialogKind::RemoveDevice => state.devices.contains_key(id),
                _ => true,
            };
            (is_there, super::rows::peer(&state, id))
        };
        if is_there {
            self.data().set_peer(peer);
        }
        is_there
    }

    // Devices in the local network

    /// Syncthing has no event for them that would not come all the time, so this asks, but only while
    /// they are shown.
    pub fn follow_nearby(&self) {
        let shown = self.is_open(DialogKind::ConnectNear);
        if shown == self.nearby_timer.running() {
            return;
        }
        if shown {
            self.data().set_nearby_known(false);
            self.nearby.take();
            self.update_nearby();
            self.ask_nearby();
            self.nearby_timer.start(slint::TimerMode::Repeated, NEARBY_INTERVAL, || {
                if let Some(ui) = super::UI.with_borrow(Clone::clone) {
                    ui.ask_nearby();
                }
            });
        } else {
            self.nearby_timer.stop();
        }
    }

    fn ask_nearby(&self) {
        if !self.asks_nearby.replace(true) {
            statelog::log("asks-nearby", || json!({}));
            self.send(Command::FindNearby);
        }
    }

    pub fn nearby_found(&self, found: Option<BTreeMap<String, Discovered>>) {
        self.asks_nearby.set(false);
        let Some(found) = found.filter(|_| self.is_open(DialogKind::ConnectNear)) else { return };
        self.nearby.replace(found);
        self.data().set_nearby_known(true);
        let count = self.update_nearby();
        statelog::log("nearby", || json!({ "devices": count }));
    }

    pub fn update_nearby(&self) -> usize {
        self.rows.update_nearby(&self.shared.state().nearby(&self.nearby.borrow()))
    }

    /// The ID of this computer as a picture.
    pub fn update_own_id(&self, id: &str) {
        let data = Data::get(&self.window);
        if data.get_own_id() != id {
            data.set_own_id(id.into());
            data.set_own_qr(crate::qr::image(id));
        }
    }
}
