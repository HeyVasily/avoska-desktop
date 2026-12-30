//! Which dialog is open and what it is about.

use super::{Ui, joined, with};
use crate::changes::Conflict;
use crate::edit::NewFolder;
use crate::gen_ui::{AppWindow, Data, DialogKind, FolderMode};
use crate::problem::Msg;
use crate::statelog;
use crate::worker::{FolderRef, OfferRef};
use serde_json::json;
use slint::{ComponentHandle, Model};
use std::rc::Rc;

/// The folder or device is kept by its ID, because its row can move or go away.
#[derive(Clone, Default)]
pub struct Dialog {
    pub kind: DialogKind,
    pub subject: String,
    /// The own ID of the Syncthing that the window showed when the first of these dialogs was
    /// opened. All steps from one dialog to the next keep it.
    pub syncthing: String,
    /// Tells it from one that is opened later, also about the same.
    pub number: u64,
    /// The folder as it was when the dialog was opened, if it is about one that is here.
    pub folder: Option<FolderRef>,
    /// The device of a question about a share.
    pub device: String,
    pub offer: Option<OfferRef>,
    pub conflict: Option<Conflict>,
    /// The other conflicts of the folder that the dialog has counted.
    pub others: Vec<Conflict>,
    /// What was asked for, until the user has said whether files in the directory are fine.
    pub new: Option<NewFolder>,
    /// Where a question was opened.
    pub back: DialogKind,
}

fn is_about_a_folder(kind: DialogKind) -> bool {
    matches!(
        kind,
        DialogKind::Folder
            | DialogKind::Files
            | DialogKind::StopShare
            | DialogKind::RevokeOffer
            | DialogKind::RemoveFolder
            | DialogKind::ResumeFolder
            | DialogKind::Problem
            | DialogKind::Conflict
    )
}

fn is_about_a_device(kind: DialogKind) -> bool {
    matches!(kind, DialogKind::Device | DialogKind::RemoveDevice | DialogKind::EditDevice)
}

pub fn connect(ui: &Rc<Ui>, data: &Data) {
    let weak = Rc::downgrade(ui);
    data.on_open_dialog(move |kind, row| with(&weak, |ui| ui.open_dialog(kind, row)));
    let weak = Rc::downgrade(ui);
    data.on_close_dialog(move || with(&weak, |ui| ui.close_dialog()));
    let weak = Rc::downgrade(ui);
    data.on_pick_folder(move || with(&weak, |ui| ui.clone().pick_folder()));
}

impl Ui {
    pub fn is_open(&self, kind: DialogKind) -> bool {
        self.dialog.borrow().as_ref().is_some_and(|dialog| dialog.kind == kind)
    }

    /// Opens the dialog, in the place of the one that is open. `row` is the row of its subject.
    fn open_dialog(&self, kind: DialogKind, row: i32) {
        let subject = if is_about_a_folder(kind) {
            self.rows.folders.row_data(row as usize).map(|row| row.id)
        } else if is_about_a_device(kind) {
            self.rows.devices.row_data(row as usize).map(|row| row.id)
        } else {
            Some(Default::default())
        };
        let Some(subject) = subject else { return };
        if kind == DialogKind::RemoveDevice {
            self.data().set_peer(super::rows::peer(&self.shared.state(), &subject));
        }
        if kind == DialogKind::EditDevice {
            self.fill_names(&subject);
        }
        if kind == DialogKind::AddFolder {
            let data = self.data();
            data.set_new_folder_path("".into());
            data.set_new_folder_name("".into());
            data.set_new_folder_mode(FolderMode::SendReceive);
        }
        let subject = subject.into();
        // Only the questions of the folder dialog look at it.
        self.present(Dialog { kind, subject, back: DialogKind::Folder, ..Default::default() }, row);
        if kind == DialogKind::Settings {
            self.fill_settings();
        }
    }

    /// Whether the open dialog has this number.
    pub fn is_number(&self, number: u64) -> bool {
        self.dialog.borrow().as_ref().is_some_and(|it| it.number == number)
    }

    pub fn show_dialog(&self, kind: DialogKind, subject: &str, row: i32) {
        self.present(Dialog { kind, subject: subject.to_owned(), ..Default::default() }, row);
    }

    /// The own ID of the Syncthing that the open dialog is about, or else the window.
    pub fn seen_syncthing(&self) -> String {
        let open = self.dialog.borrow().as_ref().map(|it| it.syncthing.clone());
        open.unwrap_or_else(|| self.data().get_own_id().into())
    }

    /// Opens the dialog and completes what it is about.
    pub fn present(&self, mut dialog: Dialog, row: i32) {
        dialog.syncthing = self.seen_syncthing();
        self.opened.set(self.opened.get() + 1);
        dialog.number = self.opened.get();
        if is_about_a_folder(dialog.kind) {
            dialog.folder = self.seen_folder(&dialog.subject);
        }
        let (kind, subject) = (dialog.kind, dialog.subject.clone());
        // The popup first: what is created in it afterwards can take the focus.
        if self.dialog.borrow().is_none() {
            self.window.invoke_show_dialog();
        }
        self.close_files();
        self.dialog.replace(Some(dialog));
        let data = self.data();
        data.set_message("".into());
        data.set_id_problem(Msg::None);
        data.set_subject(row);
        data.set_dialog(kind);
        if kind == DialogKind::Files {
            self.open_files(&subject);
        }
        self.follow_nearby();
        statelog::log("dialog", || json!({ "kind": format!("{kind:?}") }));
    }

    pub fn close_dialog(&self) {
        if self.dialog.take().is_none() {
            return;
        }
        self.window.invoke_hide_dialog();
        self.close_files();
        let data = self.data();
        data.set_message(self.late.take());
        data.set_dialog(DialogKind::None);
        data.set_subject(-1);
        data.set_entered_id("".into());
        self.follow_nearby();
        statelog::log("dialog", || json!({ "kind": "None" }));
    }

    /// Points the open dialog at the row where its subject is now.
    pub fn follow_dialog(&self) {
        let own_id = self.shared.state().my_id.clone();
        let Some(open) = self.dialog.borrow().clone() else { return };
        let Dialog { kind, subject, syncthing, .. } = open.clone();
        if syncthing.is_empty() {
            // Opened before there was one.
            if let Some(dialog) = &mut *self.dialog.borrow_mut() {
                dialog.syncthing = own_id;
            }
        } else if syncthing != own_id {
            return self.close_with(Msg::AnotherSyncthing);
        }
        let (row, gone) = if is_about_a_folder(kind) {
            let row = self.rows.folder(&subject);
            if row.is_none() && self.asked.get() == Some(open.number) {
                // Its own question has removed it.
                return self.close_dialog();
            }
            // The files belong to a directory and follow it themselves. The dialog about a problem can
            // move the folder itself.
            let is_asked = self.asked.get() == Some(open.number);
            let follows = kind == DialogKind::Files || (kind == DialogKind::Problem && is_asked);
            let is_moved = !follows && self.seen_folder(&subject) != open.folder;
            if row.is_some() && is_moved {
                (None, Msg::FolderMoved)
            } else {
                (row, Msg::FolderGone)
            }
        } else if kind == DialogKind::Device {
            (self.rows.device(&subject), Msg::DeviceGone)
        } else if matches!(
            kind,
            DialogKind::Request | DialogKind::RemoveDevice | DialogKind::EditDevice
        ) {
            let gone = if kind == DialogKind::Request { Msg::RequestGone } else { Msg::DeviceGone };
            // Their row is not used.
            (self.follow_peer(kind, &subject).then_some(usize::MAX), gone)
        } else {
            // A row is not used for these.
            (Some(usize::MAX), Msg::None)
        };
        match row {
            Some(row) => self.data().set_subject(row as i32),
            None => return self.close_with(gone),
        }
        if let Err(problem) = self.follow_question(&open) {
            self.close_with(problem);
        }
    }

    pub fn close_with(&self, what: Msg) {
        self.close_dialog();
        let data = self.data();
        data.set_message(joined(&data.get_message(), &self.text(&what.into())));
    }

    /// Lets the user choose the directory for the folder of the dialog.
    fn pick_folder(self: Rc<Self>) {
        let Some(number) = self.dialog.borrow().as_ref().map(|it| it.number) else { return };
        self.data().set_picking(true);
        let title = self.strings().invoke_pick_title();
        let picked = pick_directory(&self.window, title.into());
        let ui = self.clone();
        let task = slint::spawn_local(async move {
            let path = picked.await;
            ui.data().set_picking(false);
            // Closing the dialog meanwhile is a change of mind.
            let Some(path) = path.filter(|_| ui.is_number(number)) else { return };
            // A replacement character would name another directory.
            match path.to_str() {
                Some(text) if ui.is_open(DialogKind::Problem) => ui.move_open_folder(text.into()),
                Some(text) => ui.data().set_new_folder_path(text.into()),
                None => ui.show_problem(&Msg::PathNotText.into()),
            }
            statelog::log("picked", || json!({}));
        });
        if let Err(error) = task {
            eprintln!("cannot open the folder dialog: {error}");
            self.data().set_picking(false);
        }
    }
}

fn pick_directory(
    window: &AppWindow,
    title: String,
) -> impl Future<Output = Option<std::path::PathBuf>> + 'static {
    #[cfg(feature = "e2e-hooks")]
    let preset = std::env::var_os("AVOSKA_E2E_PICK_FOLDER").map(std::path::PathBuf::from);
    #[cfg(not(feature = "e2e-hooks"))]
    let preset: Option<std::path::PathBuf> = None;
    let handle = window.window().window_handle();
    async move {
        if preset.is_some() {
            return preset;
        }
        let dialog = rfd::AsyncFileDialog::new().set_title(title).set_parent(&handle);
        dialog.pick_folder().await.map(|folder| folder.path().to_owned())
    }
}
