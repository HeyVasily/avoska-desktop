//! Connecting, declining and removing devices.

use super::dialogs::Dialog;
use super::{Ui, with};
use crate::display;
use crate::edit::{DeviceChange, Origin};
use crate::gen_ui::{Data, DialogKind};
use crate::problem::{Msg, Problem};
use crate::state::ConnState;
use crate::statelog;
use crate::types::Discovered;
use crate::worker::{Command, DeviceRef};
use serde_json::json;
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Global};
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
    data.on_limited(|text| limited(&text).into());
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

/// As much of a name as can be stored without shortening it.
pub fn limited(text: &str) -> String {
    text.chars().take(display::LIMIT).collect()
}

impl Ui {
    /// Opens a dialog about a device that is not connected.
    fn open_peer(&self, kind: DialogKind, id: &str) {
        self.fill_names(id);
        let data = self.data();
        data.set_decline_forever(false);
        self.origin.set(match kind {
            DialogKind::Request if data.get_peer().declined => Origin::Declined,
            DialogKind::Request => Origin::Request,
            _ => Origin::Entered,
        });
        self.show_dialog(kind, id, -1);
    }

    /// Puts what is known about the device into the fields.
    pub fn fill_names(&self, id: &str) {
        let (peer, given, owner) = {
            let state = self.shared.state();
            // Not the name in the window, which is the ID for a device without one.
            let given = state.devices.get(id).map(|it| display::line(&it.given_name));
            let owner = state.owners.get(id).cloned().unwrap_or_default();
            (super::rows::peer(&state, id), given, owner)
        };
        let name = limited(given.as_deref().unwrap_or(&peer.name));
        let data = self.data();
        data.set_peer_name(name.as_str().into());
        data.set_peer_owner(owner.as_str().into());
        data.set_peer(peer);
        self.names.replace((name, owner));
    }

    pub fn go_back(&self) {
        let Some(dialog) = self.dialog.borrow().clone() else { return };
        let Dialog { kind, subject, .. } = &dialog;
        match kind {
            DialogKind::Offer
            | DialogKind::UseDirectory
            | DialogKind::StopShare
            | DialogKind::RevokeOffer
            | DialogKind::RemoveFolder
            | DialogKind::ResumeFolder => self.leave_question(&dialog),
            DialogKind::AddFolder => self.close_dialog(),
            DialogKind::Request => self.show_dialog(DialogKind::Inbox, "", -1),
            DialogKind::RemoveDevice | DialogKind::EditDevice => self.open_device(subject),
            _ if self.data().get_entered_id().is_empty() => {
                self.show_dialog(DialogKind::ConnectNear, "", -1)
            }
            _ => self.show_dialog(DialogKind::ConnectCode, "", -1),
        }
    }

    /// Opens the dialog of a device in the list.
    pub fn open_device(&self, id: &str) {
        match self.rows.device(id) {
            Some(row) => self.show_dialog(DialogKind::Device, id, row as i32),
            None => self.close_dialog(),
        }
    }

    // Entering an ID

    fn check_id(&self) {
        let text = self.data().get_entered_id();
        if !text.is_empty() {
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
        let text = |text: &str| display::line(&limited(text)).trim().to_owned();
        let (name, owner) = (data.get_peer_name(), data.get_peer_owner());
        if self.is_open(DialogKind::EditDevice) {
            // What the user has left alone stays as it is, also when it is not shown completely.
            let change = {
                let names = self.names.borrow();
                let changed = |new: &str, old: &String| (new != old).then(|| text(new));
                (changed(&name, &names.0), changed(&owner, &names.1))
            };
            return match change {
                (None, None) => self.go_back(),
                (name, owner) => {
                    self.change_peer(DialogKind::EditDevice, DeviceChange::Edit { name, owner });
                }
            };
        }
        let (name, owner) = (text(&name), text(&owner));
        let is_request = self.is_open(DialogKind::Request);
        let kind = if is_request { DialogKind::Request } else { DialogKind::Verify };
        self.change_peer(kind, DeviceChange::Add { origin: self.origin.get(), name, owner });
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
        let data = self.data();
        if !is_connected || data.get_changing() {
            return;
        }
        self.changing.replace(Some(device.id.clone()));
        data.set_changing(true);
        data.set_message("".into());
        self.send(Command::ChangeDevice { device, change });
    }

    pub fn device_changed(
        &self,
        id: &str,
        change: &DeviceChange,
        done: Result<Option<Problem>, Problem>,
    ) {
        let action = match change {
            DeviceChange::Add { .. } => "add",
            DeviceChange::Edit { .. } => "edit",
            DeviceChange::Dismiss => "dismiss",
            DeviceChange::Ignore => "ignore",
            DeviceChange::Remove => "remove",
        };
        statelog::log("device", || json!({ "action": action, "ok": done.is_ok() }));
        let has_asked = self.is_answered(id, change);
        if done.is_ok() {
            // Still in this state, so that the dialog does not take the change for one from outside.
            self.changed(None);
            if has_asked {
                self.data().set_entered_id("".into());
                match change {
                    DeviceChange::Add { .. } | DeviceChange::Edit { .. } => self.open_device(id),
                    _ => self.close_dialog(),
                }
            }
        }
        self.changing.take();
        self.data().set_changing(false);
        match done {
            Ok(None) => {}
            Ok(Some(problem)) | Err(problem) => {
                self.changed(None);
                if has_asked {
                    self.show_problem(&problem);
                } else {
                    self.show_later(&problem);
                }
            }
        }
    }

    /// Whether nothing is left to do in the open dialog after this change of the device. The user can
    /// have gone on to another question about it meanwhile.
    fn is_answered(&self, id: &str, change: &DeviceChange) -> bool {
        let kinds: &[_] = match change {
            DeviceChange::Add { .. } => &[DialogKind::Verify, DialogKind::Request],
            DeviceChange::Edit { .. } => &[DialogKind::EditDevice],
            DeviceChange::Dismiss | DeviceChange::Ignore => &[DialogKind::Request],
            DeviceChange::Remove => &[DialogKind::RemoveDevice, DialogKind::EditDevice],
        };
        self.dialog.borrow().as_ref().is_some_and(|it| kinds.contains(&it.kind) && it.subject == id)
    }

    /// Brings the device of the dialog up to date. False when it is gone.
    pub fn follow_peer(&self, kind: DialogKind, id: &str) -> bool {
        if self.changing.borrow().as_deref() == Some(id) {
            return true;
        }
        let (is_there, peer) = {
            let state = self.shared.state();
            let is_there = match kind {
                DialogKind::Request if self.origin.get() == Origin::Declined => {
                    state.declined.contains_key(id)
                }
                DialogKind::Request => state.requests.contains_key(id),
                DialogKind::RemoveDevice | DialogKind::EditDevice => state.devices.contains_key(id),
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
            // An answer that is still to come belongs to an earlier visit.
            self.visit.set(self.visit.get() + 1);
            self.asks_nearby.set(false);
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
        // Only X11, Windows and macOS say this. On Wayland closing the window without a tray, which
        // minimizes it, also closes the dialog.
        let minimized = self.window.window().with_winit_window(|it| it.is_minimized()).flatten();
        if minimized != Some(true) && !self.asks_nearby.replace(true) {
            statelog::log("asks-nearby", || json!({}));
            self.send(Command::FindNearby { visit: self.visit.get() });
        }
    }

    pub fn nearby_found(&self, visit: u64, found: Option<BTreeMap<String, Discovered>>) {
        if visit != self.visit.get() {
            return;
        }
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
