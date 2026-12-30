//! The dialog that chooses the files of a folder: the tree, its checkboxes and what is not applied.

use super::{Ui, with};
use crate::gen_ui::Data;
use crate::problem::{Msg, Problem};
use crate::selection::Rules;
use crate::statelog;
use crate::tree::{Load, Tree};
use crate::types::BrowseEntry;
use crate::worker::{FileCommand, FolderRef, Selection};
use serde_json::json;
use slint::Model;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// Changes of a selection that are not applied yet.
struct Edit {
    /// What was saved when the changes began.
    baseline: Rules,
    rules: Rules,
}

/// The number of the connection, and what Syncthing knew in the folder.
type Stamp = (u64, (u64, u64));

#[derive(Default)]
pub struct Files {
    pub tree: Rc<Tree>,
    /// The folder of the open dialog and whether it was paused when its tree was requested.
    current: RefCell<Option<(FolderRef, bool)>>,
    saved: RefCell<Option<Selection>>,
    /// By folder. They stay when the dialog is closed.
    edits: RefCell<HashMap<FolderRef, Edit>>,
    /// The folder and the rules that are being saved.
    applying: RefCell<Option<(FolderRef, Rules)>>,
    /// The connection and the content of the folder when its top level was requested.
    root_stamp: Cell<Option<Stamp>>,
    /// The selection was saved since the folder was paused.
    saved_in_pause: Cell<bool>,
}

impl Files {
    pub fn is_dirty(&self, folder: &str) -> bool {
        self.edits.borrow().keys().any(|it| it.id == folder)
    }
}

pub fn connect(ui: &Rc<Ui>, data: &Data) {
    let on = |task: fn(&Ui)| {
        let ui = Rc::downgrade(ui);
        move || with(&ui, |ui| task(ui))
    };
    data.on_apply_selection(on(Ui::apply_selection));
    data.on_discard_selection(on(Ui::discard_selection));
    data.on_refresh_tree(on(Ui::reload_tree));
    let on_row = |task: fn(&Ui, i32)| {
        let ui = Rc::downgrade(ui);
        move |row| with(&ui, |ui| task(ui, row))
    };
    data.on_tree_toggle_expand(on_row(|ui, row| {
        let load = ui.files.tree.toggle_expand(row as usize);
        ui.browse(load);
        ui.log_tree();
    }));
    data.on_tree_toggle_check(on_row(|ui, row| {
        if ui.files.tree.toggle_check(row as usize) {
            ui.selection_edited(row);
        }
    }));
    let tree = ui.files.tree.clone();
    data.on_tree_parent_row(move |row| tree.parent_row(row as usize));
    data.on_tree_moved(|row| statelog::log("row", || json!({ "row": row })));
    data.on_tree_focused(|focus| statelog::log("tree-focus", || json!({ "focus": focus })));
}

impl Ui {
    /// Which folder the ID stands for in the window. The state can be newer.
    pub fn folder_ref(&self, id: &str) -> Option<FolderRef> {
        let syncthing = self.data().get_own_id().into();
        Some(FolderRef { syncthing, id: id.to_owned(), path: self.rows.path(id)? })
    }

    fn is_current(&self, folder: &FolderRef) -> bool {
        self.files.current.borrow().as_ref().is_some_and(|(current, _)| current == folder)
    }

    fn current_folder(&self) -> Option<FolderRef> {
        self.files.current.borrow().as_ref().map(|(id, _)| id.clone())
    }

    fn is_paused(&self) -> bool {
        self.files.current.borrow().as_ref().is_some_and(|(_, paused)| *paused)
    }

    /// Shows the files of the folder. Nothing is loaded while it is paused.
    pub fn open_files(&self, folder: &str) {
        let paused = self.shared.state().folders.get(folder).is_some_and(|it| it.paused);
        // The dialog of a folder that has just gone is closed with the next update.
        let Some(subject) = self.folder_ref(folder) else { return };
        self.files.current.replace(Some((subject.clone(), paused)));
        self.files.saved_in_pause.set(false);
        self.files.saved.take();
        self.files.tree.clear();
        let data = self.data();
        data.set_current_row(0);
        data.set_tree_notice("".into());
        data.set_block_wins(false);
        self.show_placeholder();
        self.show_dirty();
        if !paused {
            self.send_files(FileCommand::LoadIgnores { folder: subject });
        }
        statelog::log("selected", || json!({ "folder": folder, "paused": paused }));
    }

    /// Frees the tree; changes that are not applied are kept.
    pub fn close_files(&self) {
        self.files.current.take();
        self.files.saved.take();
        self.files.tree.clear();
    }

    /// Brings the open dialog in line with the state.
    pub fn follow_files(&self, reconnected: bool) {
        self.drop_edits();
        let Some((folder, was_paused)) = self.files.current.borrow().clone() else { return };
        let paused = self.shared.state().folders.get(&folder.id).is_some_and(|it| it.paused);
        if paused != was_paused || self.folder_ref(&folder.id).as_ref() != Some(&folder) {
            self.open_files(&folder.id);
        } else if reconnected && !paused {
            self.reload_tree();
        }
        self.fill_empty_tree();
    }

    /// Changes are only for the directory that the user has seen.
    fn drop_edits(&self) {
        let is_gone = |folder: &FolderRef| self.folder_ref(&folder.id).as_ref() != Some(folder);
        let gone: Vec<_> = self.files.edits.borrow_mut().extract_if(|it, _| is_gone(it)).collect();
        if gone.is_empty() {
            return;
        }
        // Of what is being saved the answer will tell, but not of a change that was made since.
        let applying = self.files.applying.borrow();
        let is_saving = |folder: &FolderRef, edit: &Edit| {
            applying.as_ref().is_some_and(|(it, rules)| it == folder && *rules == edit.rules)
        };
        let lost: Vec<_> = gone
            .iter()
            .filter(|(folder, edit)| !is_saving(folder, edit))
            .map(|(folder, _)| &*folder.path)
            .collect();
        drop(applying);
        if !lost.is_empty() {
            self.show_problem(&Problem::new(Msg::FolderReplaced, lost.join(", ")));
        }
        self.show_dirty();
    }

    pub fn browsed(
        &self,
        folder: &FolderRef,
        request: u64,
        entries: Result<Vec<BrowseEntry>, Problem>,
    ) {
        if !self.is_current(folder) {
            return;
        }
        let error = entries.as_ref().err().cloned();
        let current = self.data().get_current_row().max(0) as usize;
        if let Some(row) = self.files.tree.loaded(request, entries.map_err(drop), current) {
            self.data().set_current_row(row as i32);
            // The error of a directory that is gone or closed by now is of no interest.
            if let Some(error) = error {
                self.show_problem(&error);
            }
        }
        self.show_placeholder();
        self.log_tree();
        if self.shared.is_visible() {
            // The content can have changed since the request.
            self.fill_empty_tree();
        }
    }

    pub fn applied(&self, folder: &FolderRef, selection: Selection, error: Option<Problem>) {
        let applied = self.files.applying.take();
        let saved = error.is_none();
        // The checkboxes can have changed since; then something is left to apply.
        let mut edits = self.files.edits.borrow_mut();
        if let Some(edit) = edits.get_mut(folder) {
            if saved && let Some((_, rules)) = applied {
                edit.baseline = rules;
            }
            if edit.rules == edit.baseline {
                edits.remove(folder);
            }
        }
        drop(edits);
        match error {
            Some(error) if self.is_current(folder) => self.show_problem(&error),
            Some(error) => self.show_later(&error),
            None => {}
        }
        if self.is_current(folder) {
            self.files.saved_in_pause.set(saved);
            self.selection_loaded(folder, selection);
        }
        self.show_dirty();
        statelog::log("applied", || json!({ "folder": folder.id, "ok": saved }));
    }

    pub fn selection_loaded(&self, folder: &FolderRef, selection: Selection) {
        if !self.is_current(folder) {
            return;
        }
        let mut edits = self.files.edits.borrow_mut();
        if selection.locked.is_none()
            && edits.get(folder).is_some_and(|edit| edit.baseline != selection.rules)
        {
            edits.remove(folder);
            if self.data().get_message().is_empty() {
                self.show_problem(&Msg::SelectionChanged.into());
            }
        }
        let rules = edits.get(folder).map_or(&selection.rules, |edit| &edit.rules).clone();
        drop(edits);
        let notice = match &selection.locked {
            Some(reason) => self.strings().invoke_locked(self.text(reason)),
            None if selection.block_wins => self.text(&Msg::BlockWins.into()),
            None if selection.user_patterns => self.text(&Msg::UserPatterns.into()),
            None => Default::default(),
        };
        self.data().set_tree_notice(notice);
        self.data().set_block_wins(selection.block_wins);
        let locked = selection.locked.is_some();
        if self.is_paused() {
            // Syncthing cannot list a paused folder; it is loaded when it is resumed.
        } else if self.files.tree.is_started() {
            self.files.tree.set_rules(rules, selection.escape, locked);
        } else {
            let load = self.files.tree.start(rules, selection.escape, locked);
            self.browse(Some(load));
        }
        self.files.saved.replace(Some(selection));
        self.show_placeholder();
        self.show_dirty();
    }

    fn browse(&self, load: Option<Load>) {
        if let (Some(folder), Some(Load { prefix, request })) = (self.current_folder(), load) {
            if prefix.is_empty() {
                self.files.root_stamp.set(self.content_stamp(&folder.id));
            }
            self.send_files(FileCommand::Browse { folder, prefix, request });
        }
    }

    fn content_stamp(&self, folder: &str) -> Option<Stamp> {
        let state = self.shared.state();
        state.folders.get(folder).map(|folder| (state.connects, folder.content_stamp()))
    }

    /// An empty top level can have content by now, for example after the first scan, and a failed
    /// one can work again. Asks once for every change of the content or the connection.
    fn fill_empty_tree(&self) {
        let Some(folder) = self.current_folder() else { return };
        if (self.files.tree.root_is_empty() || self.files.tree.root_has_failed())
            && !self.files.tree.is_reloading()
            && self.content_stamp(&folder.id) != self.files.root_stamp.get()
        {
            self.reload_tree();
        }
    }

    /// Loads the ignore file and all that is open in the tree again. Open directories stay open.
    pub fn reload_tree(&self) {
        let Some(folder) = self.current_folder().filter(|_| !self.is_paused()) else { return };
        self.send_files(FileCommand::LoadIgnores { folder });
        for load in self.files.tree.reload() {
            self.browse(Some(load));
        }
        self.show_placeholder();
    }

    fn show_placeholder(&self) {
        let tree = &self.files.tree;
        let what = if self.is_paused() && self.files.saved_in_pause.get() {
            Msg::FolderPausedSaved
        } else if self.is_paused() {
            Msg::FolderPaused
        } else if tree.root_has_failed() {
            Msg::LoadFailed
        } else if !tree.is_open() {
            Msg::Loading
        } else if tree.row_count() == 0 {
            Msg::FolderEmpty
        } else {
            Msg::None
        };
        self.data().set_tree_paused(self.is_paused());
        self.data().set_tree_placeholder(self.text(&what.into()));
    }

    fn selection_edited(&self, row: i32) {
        let (Some(folder), Some(saved)) = (self.current_folder(), &*self.files.saved.borrow())
        else {
            return;
        };
        let rules = self.files.tree.rules();
        let mut edits = self.files.edits.borrow_mut();
        let baseline = saved.rules.clone();
        // While these changes are being saved, going back to the old rules is a change too.
        let applying = self.files.applying.borrow().as_ref().is_some_and(|(it, _)| *it == folder);
        if rules == baseline && !applying {
            edits.remove(&folder);
        } else {
            edits.insert(folder, Edit { baseline, rules });
        }
        drop(edits);
        self.show_dirty();
        statelog::log("check", || {
            let check = self.files.tree.row_data(row as usize).map(|row| row.check);
            json!({ "row": row, "check": check, "dirty": self.data().get_selection_dirty() })
        });
    }

    fn show_dirty(&self) {
        let current = self.current_folder().unwrap_or_default();
        self.data().set_selection_dirty(self.files.is_dirty(&current.id));
        self.data().set_applying(self.files.applying.borrow().is_some());
        for (at, mut row) in self.rows.folders.iter().enumerate() {
            let dirty = self.files.is_dirty(&row.id);
            if row.dirty != dirty {
                row.dirty = dirty;
                self.rows.folders.set_row_data(at, row);
            }
        }
    }

    fn apply_selection(&self) {
        let Some(folder) = self.current_folder() else { return };
        if self.files.applying.borrow().is_some() {
            return;
        }
        // Without changes this only moves the block behind the patterns of the user.
        let (baseline, rules) =
            match (self.files.edits.borrow().get(&folder), &*self.files.saved.borrow()) {
                (Some(edit), _) => (edit.baseline.clone(), edit.rules.clone()),
                (None, Some(saved)) if saved.block_wins => {
                    (saved.rules.clone(), saved.rules.clone())
                }
                _ => return,
            };
        self.files.applying.replace(Some((folder.clone(), rules.clone())));
        self.send_files(FileCommand::Apply { folder, baseline, rules });
        self.show_dirty();
    }

    fn discard_selection(&self) {
        let Some(folder) = self.current_folder() else { return };
        self.files.edits.borrow_mut().remove(&folder);
        if let Some(saved) = &*self.files.saved.borrow() {
            self.files.tree.set_rules(saved.rules.clone(), saved.escape, saved.locked.is_some());
        }
        self.show_dirty();
    }

    fn log_tree(&self) {
        statelog::log("tree", || json!({ "rows": self.files.tree.row_count() }));
    }
}
