//! Which dialog is open and what it is about.

use super::{Ui, with};
use crate::gen_ui::{AppWindow, Data, DialogKind};
use crate::problem::{Msg, Problem};
use crate::statelog;
use crate::worker::Command;
use serde_json::json;
use slint::{ComponentHandle, Model};
use std::rc::Rc;

/// The folder or device is kept by its ID, because its row can move or go away.
#[derive(Clone)]
pub struct Dialog {
    pub kind: DialogKind,
    pub subject: String,
    /// The own ID of the Syncthing that the window showed when the first of these dialogs was
    /// opened. All steps from one dialog to the next keep it.
    pub syncthing: String,
}

fn is_about_a_folder(kind: DialogKind) -> bool {
    matches!(kind, DialogKind::Folder | DialogKind::Files)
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
        self.show_dialog(kind, &subject, row);
    }

    pub fn show_dialog(&self, kind: DialogKind, subject: &str, row: i32) {
        // The popup first: what is created in it afterwards can take the focus.
        if self.dialog.borrow().is_none() {
            self.window.invoke_show_dialog();
        }
        self.close_files();
        let before = self.dialog.borrow().as_ref().map(|it| it.syncthing.clone());
        let syncthing = before.unwrap_or_else(|| self.data().get_own_id().into());
        self.dialog.replace(Some(Dialog { kind, subject: subject.to_owned(), syncthing }));
        let data = self.data();
        data.set_message("".into());
        data.set_id_problem(Msg::None);
        data.set_subject(row);
        data.set_dialog(kind);
        if kind == DialogKind::Files {
            self.open_files(subject);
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
        data.set_message("".into());
        data.set_dialog(DialogKind::None);
        data.set_subject(-1);
        data.set_entered_id("".into());
        self.follow_nearby();
        statelog::log("dialog", || json!({ "kind": "None" }));
    }

    /// Points the open dialog at the row where its subject is now.
    pub fn follow_dialog(&self) {
        let own_id = self.shared.state().my_id.clone();
        let Some(Dialog { kind, subject, syncthing }) = self.dialog.borrow().clone() else {
            return;
        };
        if syncthing.is_empty() {
            // Opened before there was one.
            if let Some(dialog) = &mut *self.dialog.borrow_mut() {
                dialog.syncthing = own_id;
            }
        } else if syncthing != own_id && kind != DialogKind::Settings {
            self.close_dialog();
            return self.show_problem(&Msg::AnotherSyncthing.into());
        }
        let (row, gone) = if is_about_a_folder(kind) {
            (self.rows.folder(&subject), Msg::FolderGone)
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
            return;
        };
        match row {
            Some(row) => self.data().set_subject(row as i32),
            None => {
                self.close_dialog();
                self.show_problem(&gone.into());
            }
        }
    }

    // Adding a folder

    fn pick_folder(self: Rc<Self>) {
        self.data().set_adding(true);
        let title = self.strings().invoke_pick_title();
        let picked = pick_directory(&self.window, title.into());
        let ui = self.clone();
        let task = slint::spawn_local(async move {
            let path = picked.await;
            // Closing the dialog meanwhile is a change of mind.
            let path = path.filter(|_| ui.is_open(DialogKind::AddFolder));
            let Some(path) = path else { return ui.data().set_adding(false) };
            // A replacement character would name another directory.
            let Some(text) = path.to_str().map(str::to_owned) else {
                return ui.folder_added(Err(Msg::PathNotText.into()));
            };
            let label = match ui.data().get_new_folder_name().trim() {
                "" => path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned(),
                name => name.to_owned(),
            };
            ui.send(Command::AddFolder { label, path: text });
        });
        if let Err(error) = task {
            eprintln!("cannot open the folder dialog: {error}");
            self.data().set_adding(false);
        }
    }

    pub fn folder_added(&self, done: Result<(), Problem>) {
        self.data().set_adding(false);
        statelog::log("added", || json!({ "ok": done.is_ok() }));
        match done {
            Ok(()) => {
                self.data().set_new_folder_name("".into());
                if self.is_open(DialogKind::AddFolder) {
                    self.close_dialog();
                }
            }
            Err(problem) => self.show_problem(&problem),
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
