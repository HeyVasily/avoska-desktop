//! Sharing folders: the cells of the table, offers of other devices, new folders and the questions
//! about them.

use super::devices::limited;
use super::dialogs::Dialog;
use super::issues::has_issue;
use super::{Ui, with};
use crate::display;
use crate::edit::{Answer, FolderChange, NewFolder};
use crate::gen_ui::{CellLock, CellState, Data, DialogKind, FolderMode};
use crate::place;
use crate::problem::{Msg, Problem};
use crate::state::{AppState, ConnState, Offer, folder_type, lock};
use crate::statelog;
use crate::worker::{Command, DeviceRef, FolderRef, OfferRef};
use serde_json::json;
use slint::Model;
use std::path::Path;
use std::rc::Rc;

pub fn connect(ui: &Rc<Ui>, data: &Data) {
    let on = |task: fn(&Ui)| {
        let ui = Rc::downgrade(ui);
        move || with(&ui, |ui| task(ui))
    };
    data.on_decline_offer(on(Ui::decline_offer));
    data.on_save_folder(on(Ui::save_folder));
    data.on_confirm(on(Ui::confirm));
    let weak = Rc::downgrade(ui);
    data.on_toggle_share(move |folder, device| with(&weak, |ui| ui.toggle_share(folder, device)));
    let weak = Rc::downgrade(ui);
    data.on_set_mode(move |mode| with(&weak, |ui| ui.set_mode(mode)));
    let weak = Rc::downgrade(ui);
    data.on_open_offer(move |folder, device, declined| {
        with(&weak, |ui| ui.open_offer(&folder, &device, declined, DialogKind::Inbox));
    });
}

/// What the state has about the offer now.
fn known(state: &AppState, folder: &str, device: &str, declined: bool) -> Option<Offer> {
    let offers = if declined { &state.declined_offers } else { &state.offers };
    offers.get(&(folder.to_owned(), device.to_owned())).cloned()
}

/// A directory with the name of the offer, where Syncthing creates new folders.
fn proposed_path(state: &AppState, folder: &str, offer: &Offer) -> String {
    let base = match state.new_folders_in.as_str() {
        "" => "~",
        base => base,
    };
    let name = place::directory_name(&offer.label, folder);
    let separator =
        if base.ends_with(std::path::is_separator) { "" } else { std::path::MAIN_SEPARATOR_STR };
    format!("{base}{separator}{name}")
}

impl Ui {
    // The cells

    /// Offers a folder or asks before a share ends. What a click does is what the window shows, not
    /// what the state says by now.
    fn toggle_share(&self, folder_row: i32, device_row: i32) {
        let Some(folder) = self.rows.folders.row_data(folder_row as usize) else { return };
        let Some(cell) = folder.cells.row_data(device_row as usize) else { return };
        let Some(device) = self.rows.devices.row_data(device_row as usize) else { return };
        if cell.lock != CellLock::None {
            let what = match cell.lock {
                CellLock::EncryptedFolder => Msg::EncryptedShares,
                CellLock::UntrustedDevice => Msg::UntrustedDevice,
                _ => Msg::EncryptedOffer,
            };
            return self.show_problem(&what.into());
        }
        let open = self.dialog.borrow().as_ref().map_or(DialogKind::None, |it| it.kind);
        if matches!(cell.state, CellState::Off | CellState::Offered)
            && known(&self.shared.state(), &folder.id, &device.id, true).is_some()
        {
            // It could be encrypted, and its dialog says so.
            return self.open_offer(&folder.id, &device.id, true, open);
        }
        let Some(seen) = self.seen_folder(&folder.id) else { return };
        let kind = match cell.state {
            CellState::Off | CellState::Offered => {
                return self.change_folder(seen, FolderChange::Share { device: device.id.into() });
            }
            CellState::Waiting | CellState::WaitingOffline => DialogKind::RevokeOffer,
            CellState::Shared | CellState::PausedThere => DialogKind::StopShare,
        };
        let data = self.data();
        data.set_decline_forever(false);
        let dialog = Dialog {
            kind,
            subject: folder.id.into(),
            device: device.id.into(),
            back: open,
            ..Default::default()
        };
        self.fill_share(&dialog);
        self.present(dialog, folder_row);
    }

    /// Shows who takes part in the share of the dialog.
    fn fill_share(&self, dialog: &Dialog) {
        let (peer, introduced_by) = {
            let state = self.shared.state();
            let shares = state.folders.get(&dialog.subject).map(|it| &it.shares);
            let share = shares.and_then(|it| it.get(&dialog.device));
            let introducer = share.map_or("", |it| super::rows::name_of(&state, &it.introduced_by));
            (super::rows::peer(&state, &dialog.device), introducer.to_owned())
        };
        self.data().set_peer(peer);
        self.data().set_share_introduced_by(introduced_by.into());
    }

    /// The folder that the ID stands for in the Syncthing that the window shows.
    pub fn seen_folder(&self, id: &str) -> Option<FolderRef> {
        let folder = self.folder_ref(id)?;
        Some(FolderRef { syncthing: self.seen_syncthing(), ..folder })
    }

    // Offers

    fn open_offer(&self, folder: &str, device: &str, declined: bool, back: DialogKind) {
        let (offer, path) = {
            let state = self.shared.state();
            let Some(offer) = known(&state, folder, device, declined) else { return };
            let path = proposed_path(&state, folder, &offer);
            (offer, path)
        };
        let device = DeviceRef { syncthing: self.seen_syncthing(), id: device.to_owned() };
        let offer = OfferRef { device, folder: folder.to_owned(), offer, declined };
        let data = self.data();
        data.set_new_folder_path(path.into());
        data.set_new_folder_mode(FolderMode::SendReceive);
        data.set_decline_forever(false);
        let here = self.seen_folder(folder);
        self.fill_offer(&offer, here.as_ref());
        let dialog = Dialog {
            kind: DialogKind::Offer,
            subject: folder.to_owned(),
            folder: here,
            device: offer.device.id.clone(),
            offer: Some(offer),
            back,
            ..Default::default()
        };
        self.present(dialog, -1);
    }

    fn fill_offer(&self, offer: &OfferRef, here: Option<&FolderRef>) {
        let (peer, lock) = {
            let state = self.shared.state();
            let key = (offer.folder.clone(), offer.device.id.clone());
            let peer = super::rows::offer(&state, &key, &offer.offer, offer.declined);
            let folder = here.and_then(|it| state.folders.get(&it.id));
            (peer, lock(folder, state.devices.get(&offer.device.id), Some(&offer.offer)))
        };
        let data = self.data();
        data.set_peer(peer);
        data.set_offer_lock(lock);
        data.set_offer_encrypted(offer.offer.receive_encrypted);
        data.set_offer_here(here.map_or(String::new(), |it| display::line(&it.path)).into());
    }

    fn decline_offer(&self) {
        let forever = self.data().get_decline_forever();
        self.answer_offer(if forever { Answer::Ignore } else { Answer::Dismiss });
    }

    // Following what happens in Syncthing

    /// Brings a dialog about a share, an offer or a new folder up to date. The problem says why it
    /// has nothing to ask any more.
    pub fn follow_question(&self, dialog: &Dialog) -> Result<(), Msg> {
        // The change that was asked for is not one from outside.
        if self.asked.get() == Some(dialog.number) {
            return Ok(());
        }
        match (dialog.kind, &dialog.offer) {
            (DialogKind::Offer | DialogKind::UseDirectory, Some(offer)) => {
                let now =
                    known(&self.shared.state(), &offer.folder, &offer.device.id, offer.declined);
                if now.ok_or(Msg::OfferGone)? != offer.offer
                    || self.seen_folder(&offer.folder) != dialog.folder
                {
                    return Err(Msg::OfferChanged);
                }
                self.fill_offer(offer, dialog.folder.as_ref());
            }
            (DialogKind::StopShare | DialogKind::RevokeOffer, _) => {
                let state = self.shared.state();
                let folder = state.folders.get_key_value(&dialog.subject).ok_or(Msg::FolderGone)?;
                let device = state.devices.get_key_value(&dialog.device).ok_or(Msg::DeviceGone)?;
                if !folder.1.shares.contains_key(&dialog.device) {
                    return Err(Msg::ShareGone);
                }
                let now = state.cell(folder, device).state;
                if dialog.kind == DialogKind::RevokeOffer
                    && !matches!(now, CellState::Waiting | CellState::WaitingOffline)
                {
                    return Err(Msg::OfferAccepted);
                }
                drop(state);
                self.fill_share(dialog);
            }
            (DialogKind::ResumeFolder, _) => {
                let is_paused =
                    self.shared.state().folders.get(&dialog.subject).is_some_and(|it| it.paused);
                if !is_paused {
                    self.go_back();
                }
            }
            (DialogKind::Problem | DialogKind::Conflict, _) => {
                let has_issue = has_issue(&self.shared.state(), dialog);
                if !has_issue {
                    self.close_dialog();
                } else if dialog.kind == DialogKind::Conflict {
                    self.count_conflicts();
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Goes back from one of these dialogs to where it was opened.
    pub fn leave_question(&self, dialog: &Dialog) {
        match dialog.kind {
            DialogKind::UseDirectory => {
                self.present(Dialog { kind: dialog.back, new: None, ..dialog.clone() }, -1);
            }
            _ if dialog.back == DialogKind::Device => self.open_device(&dialog.device),
            _ if dialog.back == DialogKind::Folder => self.open_folder(&dialog.subject),
            DialogKind::Offer if dialog.back != DialogKind::None => {
                self.show_dialog(DialogKind::Inbox, "", -1);
            }
            _ => self.close_dialog(),
        }
    }

    /// Opens the dialog of a folder in the table.
    fn open_folder(&self, id: &str) {
        match self.rows.folder(id) {
            Some(row) => self.show_dialog(DialogKind::Folder, id, row as i32),
            None => self.close_dialog(),
        }
    }

    // Changes

    fn set_mode(&self, to: FolderMode) {
        let Some(dialog) = self.dialog_of(&[DialogKind::Folder]) else { return };
        let row = self.rows.folder(&dialog.subject).and_then(|it| self.rows.folders.row_data(it));
        if let (Some(row), Some(folder)) = (row, dialog.folder) {
            self.change_folder(folder, FolderChange::SetMode { from: row.mode, to });
        }
    }

    /// Yes to the question of the dialog.
    fn confirm(&self) {
        let Some(dialog) = self.dialog.borrow().clone() else { return };
        if dialog.kind == DialogKind::Conflict {
            return self.hide_conflicts(&dialog);
        }
        let device = dialog.device;
        let change = match dialog.kind {
            DialogKind::StopShare => {
                FolderChange::Stop { device, ignore: self.data().get_decline_forever() }
            }
            DialogKind::RevokeOffer => FolderChange::Revoke { device },
            DialogKind::RemoveFolder => FolderChange::Remove,
            DialogKind::ResumeFolder => FolderChange::Resume,
            DialogKind::Problem => {
                let Some(folder) = dialog.folder else { return };
                self.ask(|_| Command::CheckFolder { folder });
                return;
            }
            DialogKind::UseDirectory => {
                let Some(new) = dialog.new else { return };
                return self.save_new(NewFolder { with_files: true, ..new });
            }
            _ => return,
        };
        if let Some(folder) = dialog.folder {
            self.change_folder(folder, change);
        }
    }

    /// Adds or accepts the folder with what is in the fields.
    fn save_folder(&self) {
        let kinds = [DialogKind::AddFolder, DialogKind::Offer];
        let Some(dialog) = self.dialog_of(&kinds) else { return };
        let data = self.data();
        if data.get_picking() || (dialog.offer.is_some() && data.get_offer_lock() != CellLock::None)
        {
            return;
        }
        if let Some(here) = dialog.folder {
            return self.answer_offer(Answer::Existing(here));
        }
        let path = String::from(data.get_new_folder_path());
        if path.is_empty() {
            return;
        }
        let label = match &dialog.offer {
            Some(it) => it.offer.label.clone(),
            None => match display::line(&limited(&data.get_new_folder_name())).trim() {
                "" => {
                    let name = Path::new(&path).file_name().unwrap_or(path.as_ref());
                    name.to_string_lossy().into_owned()
                }
                name => name.to_owned(),
            },
        };
        let mode = data.get_new_folder_mode();
        self.save_new(NewFolder { label, path, mode, with_files: false });
    }

    fn save_new(&self, new: NewFolder) {
        let Some(offer) = self.dialog.borrow_mut().as_mut().map(|it| {
            // For the question about the files that are there.
            it.new = Some(new.clone());
            it.offer.clone()
        }) else {
            return;
        };
        match offer {
            Some(_) => self.answer_offer(Answer::New(new)),
            None => {
                self.ask(|syncthing| Command::AddFolder { syncthing, new });
            }
        }
    }

    fn answer_offer(&self, answer: Answer) {
        let kinds = [DialogKind::Offer, DialogKind::UseDirectory];
        if let Some(offer) = self.dialog_of(&kinds).and_then(|it| it.offer) {
            self.ask(|_| Command::AnswerOffer { offer, answer });
        }
    }

    pub fn change_folder(&self, folder: FolderRef, change: FolderChange) {
        self.ask(|_| Command::ChangeFolder { folder, change });
    }

    /// The open dialog, if it is one of these.
    pub fn dialog_of(&self, kinds: &[DialogKind]) -> Option<Dialog> {
        self.dialog.borrow().clone().filter(|it| kinds.contains(&it.kind))
    }

    /// Sends the command that belongs to the open dialog, or to the table. One change at a time.
    pub fn ask(&self, command: impl FnOnce(String) -> Command) {
        let data = self.data();
        let is_connected = self.shared.state().conn == ConnState::Connected;
        if !is_connected || data.get_changing() {
            return;
        }
        data.set_changing(true);
        data.set_message("".into());
        self.asked.set(self.dialog.borrow().as_ref().map(|it| it.number));
        self.send(command(self.seen_syncthing()));
    }

    pub fn folder_added(&self, done: Result<(String, Option<Problem>), Problem>) {
        statelog::log("added", || json!({ "ok": done.is_ok() }));
        let (id, done) = match done {
            Ok((id, after)) => (id, Ok(after)),
            Err(problem) => (String::new(), Err(problem)),
        };
        // Next, the user chooses the devices.
        self.answered(done, |ui| ui.open_folder(&id));
    }

    pub fn folder_changed(&self, change: &FolderChange, done: Result<Option<Problem>, Problem>) {
        let action = match change {
            FolderChange::Share { .. } => "share",
            FolderChange::Revoke { .. } => "revoke",
            FolderChange::Stop { .. } => "stop",
            FolderChange::SetMode { to, .. } => folder_type(*to),
            FolderChange::Resume => "resume",
            FolderChange::Move { .. } => "move",
            FolderChange::Remove => "remove",
        };
        statelog::log("folder", || json!({ "action": action, "ok": done.is_ok() }));
        self.answered(done, |ui| match change {
            FolderChange::Share { .. } | FolderChange::SetMode { .. } => {}
            FolderChange::Remove | FolderChange::Move { .. } => ui.close_dialog(),
            _ => ui.go_back(),
        });
    }

    pub fn offer_answered(
        &self,
        offer: &OfferRef,
        answer: &Answer,
        done: Result<Option<Problem>, Problem>,
    ) {
        let action = match answer {
            Answer::New(_) => "new",
            Answer::Existing(_) => "existing",
            Answer::Dismiss => "dismiss",
            Answer::Ignore => "ignore",
        };
        statelog::log("offer", || json!({ "action": action, "ok": done.is_ok() }));
        self.answered(done, |ui| match answer {
            Answer::New(_) | Answer::Existing(_) => ui.open_folder(&offer.folder),
            Answer::Dismiss | Answer::Ignore => ui.close_dialog(),
        });
    }

    /// Shows the outcome of what was asked for last. `next` is for the dialog that has asked: one that
    /// was opened since, even for the same folder, is another question and stays.
    pub fn answered(&self, done: Result<Option<Problem>, Problem>, next: impl FnOnce(&Self)) {
        // None when it was asked in the table.
        let asked = self.asked.get();
        let is_open = || self.dialog.borrow().as_ref().map(|it| it.number) == asked;
        let has_asked = || asked.is_some() && is_open();
        // The problem can come after the change, when the dialog has made room for the next one.
        let belongs_here = is_open();
        let problem = match done {
            Ok(after) => {
                // Still asked for, so that the dialog does not take the change for one from outside.
                self.changed(None);
                if has_asked() {
                    next(self);
                }
                after
            }
            Err(problem) if problem.what == Msg::DirectoryNotEmpty => {
                let dialog = self.dialog.borrow().clone().filter(|_| has_asked());
                if let Some(dialog) = dialog {
                    let (kind, back) = (DialogKind::UseDirectory, dialog.kind);
                    self.present(Dialog { kind, back, ..dialog }, -1);
                }
                None
            }
            Err(problem) => {
                self.asked.take();
                self.changed(None);
                Some(problem)
            }
        };
        self.asked.take();
        self.data().set_changing(false);
        match problem {
            Some(problem) if belongs_here => self.show_problem(&problem),
            Some(problem) => self.show_later(&problem),
            None => {}
        }
    }
}
