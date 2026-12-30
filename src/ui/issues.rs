//! The dialogs about a folder with a problem and about two versions of a file.

use super::dialogs::Dialog;
use super::rows::file_name;
use super::{Ui, with};
use crate::changes::{Conflict, original};
use crate::display;
use crate::edit::FolderChange;
use crate::gen_ui::{Data, DialogKind, FileVersion, ItemFailure, RowState};
use crate::problem::{Msg, Problem};
use crate::state::{self, AppState};
use crate::statelog;
use crate::tree::size;
use crate::types;
use crate::worker::{Command, Versions};
use serde_json::json;
use slint::{Model, ModelRc, VecModel};
use std::rc::Rc;

pub fn connect(ui: &Rc<Ui>, data: &Data) {
    let weak = Rc::downgrade(ui);
    data.on_open_issue(move |row| with(&weak, |ui| ui.open_issue(row)));
}

fn version(path: &str, answer: Option<&Option<types::FileVersion>>) -> FileVersion {
    let found = answer.and_then(Option::as_ref);
    FileVersion {
        name: file_name(path),
        known: answer.is_some(),
        there: found.is_some(),
        size: found.map(|it| size(it.size)).unwrap_or_default(),
        when: found.map(|it| state::when(&it.modified)).unwrap_or_default(),
    }
}

/// Whether there is still something to say in the dialog.
pub fn has_issue(state: &AppState, dialog: &Dialog) -> bool {
    match &dialog.conflict {
        Some(copy) => state.history.conflicts.contains(copy),
        None => state.folders.get(&dialog.subject).is_some_and(|it| it.is_failing() && !it.paused),
    }
}

impl Ui {
    /// Opens the dialog about what the row says.
    fn open_issue(&self, row: i32) {
        let Some(folder) = self.rows.folders.row_data(row as usize) else { return };
        let subject = String::from(folder.id);
        let data = self.data();
        if folder.state == RowState::Error {
            data.set_failures(ModelRc::default());
            self.show_dialog(DialogKind::Problem, &subject, row);
            self.send(Command::ReadFailures { folder: subject });
        } else if folder.state == RowState::Conflict {
            let mut others: Vec<_> =
                self.shared.state().history.conflicts_in(&subject).cloned().collect();
            if others.is_empty() {
                return;
            }
            let copy = others.remove(0);
            let place = copy.path.rsplit_once('/').map_or("", |it| it.0);
            data.set_conflict_place(display::line(place).into());
            data.set_hide_all_conflicts(false);
            self.show_versions(&copy, None);
            let conflict = Some(copy.clone());
            let kind = DialogKind::Conflict;
            self.present(Dialog { kind, subject, conflict, others, ..Default::default() }, row);
            self.count_conflicts();
            self.send(Command::ReadConflict { copy });
        }
    }

    /// Counts those that were there when the dialog was opened and are still there.
    pub fn count_conflicts(&self) {
        let Some(dialog) = &mut *self.dialog.borrow_mut() else { return };
        let state = self.shared.state();
        dialog.others.retain(|it| state.history.conflicts.contains(it));
        let data = self.data();
        data.set_other_conflicts(dialog.others.len().try_into().unwrap_or(i32::MAX));
        if dialog.others.is_empty() {
            data.set_hide_all_conflicts(false);
        }
    }

    fn show_versions(&self, copy: &Conflict, versions: Option<&Versions>) {
        let file = original(&copy.path).unwrap_or_default();
        let data = self.data();
        data.set_conflict_file(version(&file, versions.map(|it| &it.file)));
        data.set_conflict_copy(version(&copy.path, versions.map(|it| &it.copy)));
    }

    pub fn versions_read(&self, copy: &Conflict, versions: Result<Versions, Problem>) {
        self.follow_tray();
        let is_shown =
            self.dialog.borrow().as_ref().is_some_and(|it| it.conflict.as_ref() == Some(copy));
        if versions.as_ref().is_ok_and(|it| it.copy.is_none()) {
            if is_shown {
                self.close_with(Msg::CopyGone);
            }
            if self.shared.is_visible() {
                self.refresh();
            }
            return;
        }
        if !is_shown {
            return;
        }
        match versions {
            Ok(versions) => self.show_versions(copy, Some(&versions)),
            Err(problem) => self.show_problem(&problem),
        }
        statelog::log("versions", || json!({}));
    }

    pub fn failures_read(&self, folder: &str, items: Vec<types::ItemFailure>) {
        if self.dialog_of(&[DialogKind::Problem]).is_some_and(|it| it.subject == folder) {
            let shown = items.iter().map(|it| ItemFailure {
                path: display::line(&it.path).into(),
                error: display::line(&it.error).into(),
            });
            self.data().set_failures(Rc::new(shown.collect::<VecModel<_>>()).into());
        }
    }

    /// The user has seen that there are two versions.
    pub fn hide_conflicts(&self, dialog: &Dialog) {
        let mut conflicts = Vec::from_iter(dialog.conflict.clone());
        if self.data().get_hide_all_conflicts() {
            conflicts.extend(dialog.others.iter().cloned());
        }
        self.ask(|_| Command::DismissConflicts(conflicts));
    }

    pub fn conflicts_hidden(&self, done: Result<(), Problem>) {
        statelog::log("conflicts-hidden", || json!({ "ok": done.is_ok() }));
        self.follow_tray();
        self.answered(done.map(|()| None), Self::close_dialog);
    }

    /// Uses the directory in which the user has found the files of the folder.
    pub fn move_open_folder(&self, to: String) {
        if let Some(folder) = self.dialog_of(&[DialogKind::Problem]).and_then(|it| it.folder) {
            self.change_folder(folder, FolderChange::Move { to });
        }
    }

    pub fn folder_checked(&self, done: Result<(), Problem>) {
        statelog::log("checked", || json!({ "ok": done.is_ok() }));
        self.answered(done.map(|()| None), |ui| {
            if let Some(dialog) = ui.dialog_of(&[DialogKind::Problem])
                && has_issue(&ui.shared.state(), &dialog)
            {
                // Items are left that could not be synced.
                ui.send(Command::ReadFailures { folder: dialog.subject });
            }
        });
        if self.shared.is_visible() {
            // The news that all is well can have come before this answer.
            self.refresh();
        }
    }
}
