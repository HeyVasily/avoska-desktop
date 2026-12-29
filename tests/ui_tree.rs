//! The dialog with the files of a folder, without a display: tree, keyboard and accessibility.

use avoska_desktop::events::{Ctl, Notice};
use avoska_desktop::gen_ui::{Data, DialogKind};
use avoska_desktop::problem::{Msg, Problem};
use avoska_desktop::selection::Rules;
use avoska_desktop::state::{AppState, ConnState, Shared};
use avoska_desktop::types::BrowseEntry;
use avoska_desktop::ui::Ui;
use avoska_desktop::worker::{Command, FileCommand, FolderRef, Reply, Selection};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, init_no_event_loop};
use serde_json::json;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Global, Model, SharedString};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

struct Test {
    ui: Rc<Ui>,
    shared: Arc<Shared>,
    /// The requests for the thread that works on files.
    commands: mpsc::Receiver<FileCommand>,
    _config: mpsc::Receiver<Command>,
    _ctl: mpsc::Receiver<Ctl>,
}

fn dir(name: &str) -> BrowseEntry {
    BrowseEntry { name: name.into(), size: 0, is_dir: true }
}

fn file(name: &str) -> BrowseEntry {
    BrowseEntry { name: name.into(), size: 2048, is_dir: false }
}

/// A connected window with the open dialog for the files of `f`, which has the given top level.
fn open(entries: Vec<BrowseEntry>, selection: Selection) -> Test {
    init_no_event_loop();
    let shared = Arc::new(Shared::default());
    {
        let mut state = shared.state();
        state.conn = ConnState::Connected;
        let config = json!({ "folders": [{ "id": "f", "label": "Files" }, { "id": "g" }] });
        state.set_config(serde_json::from_value(config).unwrap());
    }
    let (config_tx, _config) = mpsc::channel();
    let (commands_tx, commands) = mpsc::channel();
    let (ctl_tx, _ctl) = mpsc::channel();
    let ui = Ui::new(shared.clone(), config_tx, commands_tx, ctl_tx).unwrap();
    slint::select_bundled_translation("en").unwrap();
    let test = Test { ui, shared, commands, _config, _ctl };
    test.ui.show();
    test.data().invoke_open_dialog(DialogKind::Files, 0);
    assert!(matches!(test.command(), FileCommand::LoadIgnores { folder } if folder == f()));
    test.ui.on_reply(Reply::Ignores { folder: f(), selection });
    test.answer("", entries);
    test
}

fn f() -> FolderRef {
    FolderRef { id: "f".into(), ..Default::default() }
}

fn system(text: &str) -> Problem {
    Problem::new(Msg::System, text)
}

fn unlocked() -> Selection {
    Selection { escape: '\\', ..Default::default() }
}

impl Test {
    fn data(&self) -> Data<'_> {
        Data::get(&self.ui.window)
    }

    fn command(&self) -> FileCommand {
        self.commands.try_recv().expect("a command for the worker")
    }

    /// Answers the request for this directory.
    fn answer(&self, expected: &str, entries: Vec<BrowseEntry>) {
        let FileCommand::Browse { folder, prefix, request } = self.command() else {
            panic!("not a request for a directory")
        };
        assert_eq!(prefix, expected);
        self.ui.on_reply(Reply::Browsed { folder, request, entries: Ok(entries) });
    }

    fn fail(&self, expected: &str) {
        let FileCommand::Browse { folder, prefix, request } = self.command() else {
            panic!("not a request for a directory")
        };
        assert_eq!(prefix, expected);
        let entries = Err(system("no answer"));
        self.ui.on_reply(Reply::Browsed { folder, request, entries });
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.ui.window.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn element(&self, label: &str) -> ElementHandle {
        let mut found: Vec<_> =
            ElementHandle::find_by_accessible_label(&self.ui.window, label).collect();
        assert_eq!(found.len(), 1, "elements with the label {label}");
        found.remove(0)
    }

    fn names(&self) -> Vec<String> {
        self.data().get_tree().iter().map(|row| row.name.into()).collect()
    }

    /// Moves the focus into the tree the way a user of the keyboard does.
    fn focus_tree(&self) {
        let focused = Rc::new(Cell::new(false));
        let seen = focused.clone();
        self.data().on_tree_focused(move |focus| seen.set(focus));
        for _ in 0..20 {
            self.key(Key::Tab);
            if focused.get() {
                return;
            }
        }
        panic!("Tab does not reach the tree");
    }
}

#[test]
fn rows_describe_themselves_to_assistive_technology() {
    let test = open(vec![dir("photos"), file("a.txt")], unlocked());
    let photos = test.element("photos");
    assert_eq!(photos.accessible_role(), Some(AccessibleRole::Checkbox));
    assert_eq!(photos.accessible_checkable(), Some(true));
    assert_eq!(photos.accessible_checked(), Some(true));
    assert_eq!(photos.accessible_expandable(), Some(true));
    assert_eq!(photos.accessible_expanded(), Some(false));
    assert_eq!(test.element("a.txt").accessible_expandable(), Some(false));
    assert_eq!(test.element("a.txt").accessible_item_index(), Some(1));

    photos.invoke_accessible_expand_action();
    test.answer("photos", vec![file("1.jpg"), file("2.jpg")]);
    assert_eq!(test.element("photos").accessible_expanded(), Some(true));
    assert_eq!(test.element("1.jpg").accessible_description().unwrap(), "Level 2");

    test.element("1.jpg").invoke_accessible_default_action();
    assert_eq!(test.element("1.jpg").accessible_checked(), Some(false));
    let photos = test.element("photos");
    assert_eq!(photos.accessible_description().unwrap(), "Level 1, partly selected");
    assert_eq!(photos.accessible_checked(), Some(false));
}

#[test]
fn keyboard_walks_through_the_tree() {
    let test = open(vec![dir("a"), dir("b"), file("c")], unlocked());
    let row = || test.data().get_current_row();
    test.focus_tree();
    assert_eq!(row(), 0);
    test.key(Key::RightArrow);
    test.answer("a", vec![file("a1"), file("a2")]);
    assert_eq!(test.names(), ["a", "a1", "a2", "b", "c"]);
    test.key(Key::RightArrow);
    assert_eq!(row(), 1);
    test.key(Key::DownArrow);
    test.key(Key::Space);
    assert_eq!(test.element("a2").accessible_checked(), Some(false));
    assert!(test.data().get_selection_dirty());
    test.key(Key::LeftArrow);
    assert_eq!(row(), 0);
    test.key(Key::LeftArrow);
    assert_eq!(test.names(), ["a", "b", "c"]);
    test.key(Key::End);
    assert_eq!(row(), 2);
    test.key(Key::Home);
    assert_eq!(row(), 0);
    test.key(Key::Return);
    assert!(matches!(test.command(), FileCommand::Browse { prefix, .. } if prefix == "a"));
}

#[test]
fn apply_sends_the_changes_and_discard_drops_them() {
    let test = open(vec![dir("a"), file("b")], unlocked());
    let apply = || test.element("Apply");
    assert_eq!(apply().accessible_enabled(), Some(false));
    test.element("b").invoke_accessible_default_action();
    assert_eq!(apply().accessible_enabled(), Some(true));
    test.element("Discard").invoke_accessible_default_action();
    assert_eq!(test.element("b").accessible_checked(), Some(true));
    assert_eq!(apply().accessible_enabled(), Some(false));

    test.element("b").invoke_accessible_default_action();
    // Changes of one folder survive a look at another one.
    test.data().invoke_open_dialog(DialogKind::Files, 1);
    assert!(!test.data().get_selection_dirty());
    test.data().invoke_open_dialog(DialogKind::Files, 0);
    assert!(matches!(test.command(), FileCommand::LoadIgnores { folder } if folder.id == "g"));
    assert!(matches!(test.command(), FileCommand::LoadIgnores { folder } if folder == f()));
    test.ui.on_reply(Reply::Ignores { folder: f(), selection: unlocked() });
    test.answer("", vec![dir("a"), file("b")]);
    assert_eq!(test.element("b").accessible_checked(), Some(false));

    apply().invoke_accessible_default_action();
    assert_eq!(apply().accessible_enabled(), Some(false));
    let FileCommand::Apply { folder, baseline, rules } = test.command() else {
        panic!("not applied")
    };
    assert_eq!((&folder, &baseline), (&f(), &Rules::default()));
    assert!(!rules.is_included("b"));
    let selection = Selection { rules, ..unlocked() };
    test.ui.on_reply(Reply::Applied { folder, selection, error: None });
    assert!(!test.data().get_selection_dirty());
    assert_eq!(test.element("b").accessible_checked(), Some(false));
}

/// Changes a file in the dialog and then the folder below it.
fn drops_the_changes(change: impl FnOnce(&mut AppState)) {
    let test = open(vec![file("b")], unlocked());
    test.element("b").invoke_accessible_default_action();
    assert!(test.data().get_selection_dirty());
    change(&mut test.shared.state());
    test.ui.on_notice(Notice::Changed);
    assert!(!test.data().get_selection_dirty());
    assert!(test.data().get_message().contains("was not applied"));
    if let Ok(command) = test.commands.try_recv() {
        // The dialog shows the new folder, and an answer about the old one changes nothing.
        let FileCommand::LoadIgnores { folder } = command else { panic!("not loaded") };
        assert_ne!(folder, f());
        test.ui.on_reply(Reply::Ignores { folder: f(), selection: unlocked() });
        assert!(test.commands.try_recv().is_err());
    }
}

#[test]
fn changes_are_dropped_when_the_folder_gets_another_path() {
    drops_the_changes(|state| state.folders.get_mut("f").unwrap().path = "/other".into());
}

#[test]
fn changes_are_dropped_when_another_syncthing_answers() {
    drops_the_changes(|state| state.my_id = "OTHER".into());
}

#[test]
fn changes_are_dropped_with_the_folder() {
    drops_the_changes(|state| drop(state.folders.remove("f")));
}

/// The folder goes away while a selection of it is being saved. Returns what the window says.
fn goes_away_while_applying(change: impl FnOnce(&Test)) -> SharedString {
    let test = open(vec![file("a"), file("b")], unlocked());
    test.element("a").invoke_accessible_default_action();
    test.element("Apply").invoke_accessible_default_action();
    let FileCommand::Apply { folder, rules, .. } = test.command() else { panic!("not applied") };
    change(&test);
    test.shared.state().folders.get_mut("f").unwrap().path = "/other".into();
    test.ui.on_notice(Notice::Changed);
    let selection = Selection { rules, ..unlocked() };
    test.ui.on_reply(Reply::Applied { folder, selection, error: None });
    test.data().get_message()
}

#[test]
fn a_change_made_while_applying_is_reported_when_the_folder_goes_away() {
    let message = goes_away_while_applying(|test| {
        test.element("b").invoke_accessible_default_action();
    });
    assert!(message.contains("was not applied"), "{message}");
}

#[test]
fn nothing_is_reported_as_lost_when_all_was_applied() {
    assert_eq!(goes_away_while_applying(|_| {}), "");
}

#[test]
fn names_of_files_are_shown_on_one_line_and_requested_as_they_are() {
    let test = open(vec![dir("a\nb\u{202e}c")], unlocked());
    assert_eq!(test.names(), ["a bc"]);
    test.data().invoke_tree_toggle_expand(0);
    test.answer("a\nb\u{202e}c", vec![]);
}

#[test]
fn a_failed_save_keeps_the_changes_unless_they_are_outdated() {
    let test = open(vec![file("b")], unlocked());
    test.element("b").invoke_accessible_default_action();
    let failed =
        |selection| Reply::Applied { folder: f(), selection, error: Some(system("no connection")) };
    let locked = Selection { locked: Some(system("no connection")), ..unlocked() };
    test.ui.on_reply(failed(locked));
    assert!(test.data().get_selection_dirty());
    assert_eq!(test.data().get_message(), "no connection");

    let mut theirs = Rules::default();
    theirs.set("other", false);
    test.ui.on_reply(failed(Selection { rules: theirs, ..unlocked() }));
    assert!(!test.data().get_selection_dirty());
    assert_eq!(test.element("b").accessible_checked(), Some(true));
}

#[test]
fn locked_selection_and_pause_are_explained() {
    let locked = Selection { locked: Some(system("Broken.")), ..unlocked() };
    let test = open(vec![file("b")], locked);
    assert_eq!(test.element("b").accessible_enabled(), Some(false));
    assert!(test.data().get_tree_notice().contains("Broken."));
    test.element("b").invoke_accessible_default_action();
    assert_eq!(test.element("b").accessible_checked(), Some(true));

    test.shared.state().folders.get_mut("f").unwrap().paused = true;
    test.ui.on_notice(Notice::Changed);
    assert_eq!(test.data().get_tree_placeholder(), "This folder is paused.");
    assert!(test.commands.try_recv().is_err(), "nothing is loaded from a paused folder");
}

/// Tells the window that Syncthing knows this many items in the folder.
fn content_changed(test: &Test, items: u64) {
    test.shared.state().folders.get_mut("f").unwrap().status.global_total_items = items;
    test.ui.on_notice(Notice::Changed);
}

#[test]
fn an_empty_top_level_is_loaded_again_when_the_content_changes() {
    let test = open(vec![], unlocked());
    test.ui.on_notice(Notice::Changed);
    assert!(test.commands.try_recv().is_err(), "nothing has changed");
    test.shared.set_visible(false);
    content_changed(&test, 1);
    assert!(test.commands.try_recv().is_err(), "nothing is loaded for a hidden window");
    test.ui.show();
    assert!(matches!(test.command(), FileCommand::LoadIgnores { .. }));
    // The next change comes before the answer, which is still empty.
    content_changed(&test, 2);
    test.answer("", vec![]);
    assert!(matches!(test.command(), FileCommand::LoadIgnores { .. }));
    test.answer("", vec![file("new")]);
    assert_eq!(test.names(), ["new"]);
    content_changed(&test, 3);
    assert!(test.commands.try_recv().is_err(), "a top level with content waits for Refresh");
}

#[test]
fn a_failed_top_level_can_be_loaded_again() {
    let test = open(vec![], unlocked());
    content_changed(&test, 1);
    test.command();
    test.fail("");
    assert_eq!(test.data().get_tree_placeholder(), "This folder is empty.");

    test.shared.state().folders.get_mut("f").unwrap().paused = true;
    test.ui.on_notice(Notice::Changed);
    test.shared.state().folders.get_mut("f").unwrap().paused = false;
    test.ui.on_notice(Notice::Changed);
    test.command();
    test.ui.on_reply(Reply::Ignores { folder: f(), selection: unlocked() });
    test.fail("");
    assert_eq!(test.data().get_tree_placeholder(), "The content could not be loaded.");
    test.element("Refresh the files").invoke_accessible_default_action();
    test.command();
    test.ui.on_reply(Reply::Ignores { folder: f(), selection: unlocked() });
    test.answer("", vec![file("a")]);
    assert_eq!(test.names(), ["a"]);
    assert!(test.commands.try_recv().is_err(), "the top level was requested twice");
}

#[test]
fn refresh_retries_a_failed_directory() {
    let test = open(vec![dir("d"), dir("closed")], unlocked());
    test.element("d").invoke_accessible_expand_action();
    test.fail("d");
    test.element("Refresh the files").invoke_accessible_default_action();
    assert!(matches!(test.command(), FileCommand::LoadIgnores { .. }));
    test.answer("", vec![dir("d"), dir("closed")]);
    test.answer("d", vec![file("in")]);
    assert_eq!(test.names(), ["d", "in", "closed"]);
    assert!(test.commands.try_recv().is_err(), "a closed directory is not loaded");
}

#[test]
fn a_directory_closed_during_a_refresh_stays_closed() {
    let test = open(vec![dir("d")], unlocked());
    test.element("d").invoke_accessible_expand_action();
    test.answer("d", vec![file("in")]);
    test.element("Refresh the files").invoke_accessible_default_action();
    test.element("d").invoke_accessible_expand_action();
    test.command();
    test.answer("", vec![dir("d")]);
    test.answer("d", vec![file("in")]);
    assert_eq!(test.names(), ["d"]);
}

#[test]
fn a_top_level_that_failed_across_a_reconnect_is_loaded_again() {
    let test = open(vec![], unlocked());
    content_changed(&test, 1);
    test.command();
    // The connection is back before the failure is known.
    test.shared.state().connects += 1;
    test.ui.on_notice(Notice::Changed);
    test.fail("");
    let left: Vec<FileCommand> = test.commands.try_iter().collect();
    let browses =
        left.iter().filter(|command| matches!(command, FileCommand::Browse { .. })).count();
    assert_eq!(browses, 1, "the retry");
}

#[test]
fn every_reconnect_loads_the_folder_again() {
    let test = open(vec![file("a")], unlocked());
    let reconnect = || {
        test.shared.state().conn = ConnState::NotRunning;
        test.ui.on_notice(Notice::Changed);
        let mut state = test.shared.state();
        state.conn = ConnState::Connected;
        state.connects += 1;
        drop(state);
        test.ui.on_notice(Notice::Changed);
    };
    for name in ["b", "c"] {
        reconnect();
        assert!(matches!(test.command(), FileCommand::LoadIgnores { .. }));
        test.answer("", vec![file(name)]);
        assert_eq!(test.names(), [name]);
    }
    test.ui.on_notice(Notice::Changed);
    assert!(test.commands.try_recv().is_err(), "the same connection");

    // While the window is hidden nothing is loaded, but the reconnect is not forgotten.
    test.shared.set_visible(false);
    reconnect();
    assert!(test.commands.try_recv().is_err());
    test.ui.show();
    assert!(matches!(test.command(), FileCommand::LoadIgnores { .. }));
}

#[test]
fn refresh_keeps_open_directories_and_changes() {
    let test = open(vec![dir("d"), dir("gone"), file("x")], unlocked());
    for (name, child) in [("gone", "old"), ("d", "in")] {
        test.element(name).invoke_accessible_expand_action();
        test.answer(name, vec![file(child)]);
    }
    test.element("in").invoke_accessible_default_action();
    test.element("Refresh the files").invoke_accessible_default_action();
    assert!(matches!(test.command(), FileCommand::LoadIgnores { .. }));
    assert_eq!(test.names(), ["d", "in", "gone", "old", "x"], "shown until the answer comes");
    test.ui.on_reply(Reply::Ignores { folder: f(), selection: unlocked() });
    test.answer("", vec![dir("d"), dir("new"), file("x")]);
    test.answer("d", vec![file("added"), file("in")]);
    // This directory is gone, so nobody has to know that it cannot be loaded.
    test.fail("gone");
    assert_eq!(test.data().get_message(), "");
    assert_eq!(test.names(), ["d", "added", "in", "new", "x"]);
    assert_eq!(test.element("in").accessible_checked(), Some(false));
    assert!(test.data().get_selection_dirty());
}

#[test]
fn applying_to_a_paused_folder_says_that_it_is_saved() {
    let test = open(vec![file("a")], unlocked());
    test.element("a").invoke_accessible_default_action();
    test.shared.state().folders.get_mut("f").unwrap().paused = true;
    test.ui.on_notice(Notice::Changed);
    test.element("Apply").invoke_accessible_default_action();
    let FileCommand::Apply { rules, .. } = test.command() else { panic!("nothing to apply") };
    let selection = Selection { rules, ..unlocked() };
    test.ui.on_reply(Reply::Applied { folder: f(), selection, error: None });
    assert!(test.commands.try_recv().is_err(), "nothing is loaded from a paused folder");
    assert!(test.data().get_tree_placeholder().contains("The selection is saved"));
    assert_eq!(test.data().get_message(), "");
    assert!(!test.data().get_selection_dirty());
}

#[test]
fn a_change_made_while_applying_is_kept() {
    let test = open(vec![file("a"), file("b")], unlocked());
    test.element("a").invoke_accessible_default_action();
    test.element("Apply").invoke_accessible_default_action();
    let FileCommand::Apply { rules, .. } = test.command() else { panic!("nothing to apply") };
    test.element("a").invoke_accessible_default_action();
    let selection = Selection { rules, ..unlocked() };
    test.ui.on_reply(Reply::Applied { folder: f(), selection, error: None });
    assert_eq!(test.element("a").accessible_checked(), Some(true));
    assert!(test.data().get_selection_dirty(), "the way back is not saved yet");
    test.element("Apply").invoke_accessible_default_action();
    let FileCommand::Apply { baseline, rules, .. } = test.command() else { panic!("not applied") };
    assert!(!baseline.is_included("a") && rules.is_empty());
}

#[test]
fn patterns_after_the_block_are_explained_and_apply_moves_it() {
    let mut rules = Rules::default();
    rules.set("a", false);
    let selection = Selection { rules, user_patterns: true, block_wins: true, ..unlocked() };
    let test = open(vec![file("a")], selection);
    assert!(test.data().get_tree_notice().contains("checkboxes win"));
    test.element("Apply").invoke_accessible_default_action();
    let FileCommand::Apply { baseline, rules, .. } = test.command() else { panic!("not applied") };
    assert_eq!(baseline, rules);
}

#[test]
fn nothing_reaches_the_window_while_it_is_hidden() {
    let test = open(vec![], unlocked());
    test.shared.set_visible(false);
    test.shared.state().folders.get_mut("g").unwrap().paused = true;
    let state = || test.data().get_folders().row_data(1).unwrap().state;
    let before = state();
    test.ui.on_notice(Notice::Changed);
    assert_eq!(state(), before);
    test.ui.show();
    assert_ne!(state(), before);
}

#[test]
fn two_hundred_thousand_rows() {
    let entries = (0..200_000).map(|at| file(&format!("file-{at:06}"))).collect();
    let test = open(entries, unlocked());
    test.focus_tree();
    let started = std::time::Instant::now();
    test.key(Key::End);
    assert_eq!(test.data().get_current_row(), 199_999);
    test.element("file-199999");
    test.key(Key::Home);
    test.element("file-000000");
    for _ in 0..100 {
        test.key(Key::PageDown);
    }
    test.key(Key::Space);
    assert!(test.data().get_selection_dirty());
    assert!(
        ElementHandle::find_by_accessible_label(&test.ui.window, "file-000000").next().is_none()
    );
    // Generous: this is a debug build. Work per row would take far longer.
    assert!(started.elapsed().as_secs() < 20, "took {:?}", started.elapsed());
}
