//! The selection against a real Syncthing: what is written, and what it does to the files.

mod common;

use avoska_desktop::problem::Problem;
use avoska_desktop::selection::Rules;
use avoska_desktop::worker::{apply, load_selection, write_checked};
use common::{Syncthing, wait_for, wait_until};

const WINDOWS: bool = cfg!(windows);

fn ignore_file(syncthing: &Syncthing) -> Vec<String> {
    syncthing.client().ignores("f").unwrap().ignore.unwrap_or_default()
}

fn set_user_lines(syncthing: &Syncthing, lines: &[&str]) {
    let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    syncthing.client().set_ignores("f", &lines).unwrap();
}

fn excluded(paths: &[&str]) -> Rules {
    let mut rules = Rules::default();
    paths.iter().for_each(|path| rules.set(path, false));
    rules
}

fn save(syncthing: &Syncthing, baseline: &Rules, rules: &Rules) -> Result<(), Problem> {
    apply(&syncthing.session(), WINDOWS, &syncthing.folder_ref("f"), baseline, rules)
}

#[test]
fn user_lines_survive_and_the_selection_reads_back() {
    let syncthing = Syncthing::start();
    syncthing.write("extra.txt", "*.bak\n");
    syncthing.add_folder(&[]);
    let user = ["// mine", "", "#include extra.txt", "*.tmp", "!keep"];
    set_user_lines(&syncthing, &user);

    let rules = excluded(&["a/b", "[x] {y} *?"]);
    save(&syncthing, &Rules::default(), &rules).unwrap();
    assert_eq!(ignore_file(&syncthing)[..user.len()], user);
    let loaded = load_selection(&syncthing.session(), WINDOWS, &syncthing.folder_ref("f")).unwrap();
    assert_eq!((&loaded.rules, loaded.user_patterns), (&rules, true));

    // User lines changed outside are carried over.
    let mut lines = ignore_file(&syncthing);
    lines.insert(0, "*.log".into());
    syncthing.client().set_ignores("f", &lines).unwrap();
    save(&syncthing, &rules, &Rules::default()).unwrap();
    assert_eq!(ignore_file(&syncthing)[1..], user);
}

#[test]
fn patterns_added_after_the_block_win_after_apply() {
    let (one, two) = Syncthing::pair();
    let mut rules = excluded(&["Documents"]);
    rules.set("Documents/Reports", true);
    save(&one, &Rules::default(), &rules).unwrap();
    let mut lines = ignore_file(&one);
    lines.push("*.secret".into());
    one.client().set_ignores("f", &lines).unwrap();
    assert!(load_selection(&one.session(), WINDOWS, &one.folder_ref("f")).unwrap().block_wins);

    save(&one, &rules, &rules).unwrap();
    assert_eq!(ignore_file(&one)[0], "*.secret");
    assert!(!load_selection(&one.session(), WINDOWS, &one.folder_ref("f")).unwrap().block_wins);
    for name in ["a.secret", "Documents/Reports/a.secret", "Documents/Reports/sent"] {
        one.write(name, "text");
    }
    one.scan();
    wait_for("the other file", || two.read("Documents/Reports/sent").is_some());
    two.wait_idle();
    let known = one.client().browse("f", "Documents/Reports").unwrap();
    assert_eq!(known.len(), 1, "{known:?}");
    assert_eq!(two.read("Documents/Reports/a.secret"), None);
    assert_eq!(two.read("a.secret"), None);
}

/// Loading and saving fail, and the file stays as it is.
fn assert_locked(syncthing: &Syncthing, file: Option<&str>) {
    load_selection(&syncthing.session(), WINDOWS, &syncthing.folder_ref("f")).unwrap_err();
    save(syncthing, &Rules::default(), &excluded(&["a"])).unwrap_err();
    assert_eq!(syncthing.read(".stignore").as_deref(), file);
}

#[test]
fn an_encrypted_folder_is_locked() {
    let syncthing = Syncthing::start();
    syncthing.write(".stignore", "*.tmp\n// mine\n");
    syncthing.add_folder_of_type("receiveencrypted", &[]);
    assert_eq!(syncthing.client().ignores("f").unwrap().ignore, None, "or this test is useless");
    assert_locked(&syncthing, Some("*.tmp\n// mine\n"));
}

#[test]
fn a_missing_folder_is_locked_and_not_created() {
    let assert_missing = |syncthing: &Syncthing| {
        let known = syncthing.client().ignores("f").unwrap().ignore;
        assert_eq!(known, None, "or this test is useless");
        assert_locked(syncthing, None);
    };
    let mut syncthing = Syncthing::start();
    syncthing.write(".stignore", "*.tmp\n");
    // Syncthing creates the directory of a folder again as long as it knows no file in it.
    syncthing.write("a.txt", "text");
    syncthing.add_folder(&[]);
    let elsewhere = syncthing.dir.path().join("elsewhere");
    // As with a disk that is absent at the start. Syncthing 2.2.0 keeps the directory open after it
    // has created the marker, so Windows does not allow this while it runs.
    syncthing.stop();
    std::fs::rename(syncthing.folder_path(), &elsewhere).unwrap();
    syncthing.run();
    assert_missing(&syncthing);
    assert!(!syncthing.folder_path().exists());
    // The mount point of a disk that is not there: a directory without the marker.
    std::fs::create_dir(syncthing.folder_path()).unwrap();
    assert_missing(&syncthing);
}

#[cfg(unix)]
#[test]
fn a_folder_in_the_home_directory_can_be_used() {
    let mut syncthing = Syncthing::stopped();
    // `~` is the home of Syncthing, whatever the application takes for its own.
    syncthing.run_with(&[("HOME", syncthing.dir.path().as_os_str().to_owned())]);
    for (path, id) in [("~", "f"), ("~/sub", "sub")] {
        let folder = serde_json::json!({
            "id": id, "path": path, "type": "sendreceive", "fsWatcherEnabled": false,
        });
        syncthing.request("POST", "/rest/config/folders", folder);
        wait_for("the folder", || syncthing.client().folder_status(id).is_ok());
        assert_eq!(syncthing.client().ignores(id).unwrap().ignore, None);
        load_selection(&syncthing.session(), WINDOWS, &syncthing.folder_ref(id)).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_link_to_a_missing_ignore_file_is_locked() {
    let syncthing = Syncthing::start();
    syncthing.add_folder(&[]);
    let link = syncthing.folder_path().join(".stignore");
    std::os::unix::fs::symlink("nowhere", &link).unwrap();
    assert_locked(&syncthing, None);
    assert!(link.is_symlink());
}

#[test]
fn an_empty_ignore_file_can_be_used() {
    let syncthing = Syncthing::start();
    syncthing.write(".stignore", "");
    syncthing.add_folder(&[]);
    save(&syncthing, &Rules::default(), &excluded(&["a"])).unwrap();
    assert_eq!(ignore_file(&syncthing).len(), 3);
}

#[test]
fn an_empty_selection_leaves_no_file() {
    let syncthing = Syncthing::start();
    syncthing.add_folder(&[]);
    let rules = excluded(&["a"]);
    save(&syncthing, &Rules::default(), &rules).unwrap();
    assert!(syncthing.folder_path().join(".stignore").exists());
    save(&syncthing, &rules, &Rules::default()).unwrap();
    assert!(!syncthing.folder_path().join(".stignore").exists());
}

#[test]
fn a_selection_changed_elsewhere_is_not_overwritten() {
    let syncthing = Syncthing::start();
    syncthing.add_folder(&[]);
    let theirs = excluded(&["theirs"]);
    save(&syncthing, &Rules::default(), &theirs).unwrap();
    save(&syncthing, &Rules::default(), &excluded(&["mine"])).unwrap_err();
    assert_eq!(
        load_selection(&syncthing.session(), WINDOWS, &syncthing.folder_ref("f")).unwrap().rules,
        theirs
    );
}

#[test]
fn a_refused_write_is_rolled_back() {
    let syncthing = Syncthing::start();
    syncthing.add_folder(&[]);
    set_user_lines(&syncthing, &["*.tmp"]);
    let old = ignore_file(&syncthing);
    let bad = [old.clone(), vec!["[".to_owned()]].concat();
    write_checked(&syncthing.session(), &syncthing.folder_ref("f"), &old, &bad).unwrap_err();
    assert_eq!(ignore_file(&syncthing), old);
    syncthing.wait_idle();

    // What comes back is not what was sent: somebody else wrote it, so it stays.
    let sent = ["/a ".to_owned()];
    write_checked(&syncthing.session(), &syncthing.folder_ref("f"), &old, &sent).unwrap_err();
    assert_eq!(ignore_file(&syncthing), ["/a"]);

    // A broken file of the user is reported and left alone.
    set_user_lines(&syncthing, &["["]);
    load_selection(&syncthing.session(), WINDOWS, &syncthing.folder_ref("f")).unwrap_err();
    save(&syncthing, &Rules::default(), &excluded(&["a"])).unwrap_err();
    assert_eq!(ignore_file(&syncthing), ["["]);
}

/// Names that Windows does not allow are only used elsewhere.
fn unusual_names() -> Vec<&'static str> {
    let mut names = vec!["we[ir]d", "cur{l,y}", "!bang", "#hash", "(d)", " lead", "comma,x", "ok"];
    if !WINDOWS {
        names.extend(["st*ar", "qu?es", "back\\slash", "pipe|x", "(?d)pref"]);
    }
    names
}

#[test]
fn unusual_names_match_only_themselves() {
    let syncthing = Syncthing::start();
    let names = unusual_names();
    for name in names.iter().chain(&["weird", "curl", "star", "ques"]) {
        syncthing.write(name, "text");
    }
    syncthing.add_folder(&[]);
    save(&syncthing, &Rules::default(), &excluded(&names)).unwrap();
    syncthing.scan();
    // A file that only this device has disappears from the global tree when it is ignored.
    let left = || {
        let entries = syncthing.client().browse("f", "").unwrap();
        entries.into_iter().map(|entry| entry.name).collect::<Vec<_>>()
    };
    wait_for("the scan", || left().len() == 4);
    assert_eq!(left(), ["curl", "ques", "star", "weird"]);
}

#[test]
fn unchecking_deletes_nothing_and_checking_again_loses_nothing() {
    let (one, two) = Syncthing::pair();
    let names = ["d/stays", "d/edited", "d/deleted", "d/keep/in", "other"];
    for name in names {
        one.write(name, "old");
    }
    one.scan();
    // All of them: a file that is still missing would never come after the selection.
    let read = |names: &[&str]| names.iter().map(|it| two.read(it)).collect::<Vec<_>>();
    let is = |text: &'static str| {
        move |seen: &Vec<Option<String>>| seen.iter().all(|it| it.as_deref() == Some(text))
    };
    wait_until("the first sync", || read(&names), is("old"));
    two.wait_idle();

    let mut rules = excluded(&["d"]);
    rules.set("d/keep", true);
    save(&two, &Rules::default(), &rules).unwrap();
    two.scan();

    one.write("d/edited", "new and longer");
    one.write("d/keep/in", "changed content");
    std::fs::remove_file(one.folder_path().join("d/deleted")).unwrap();
    one.write("other", "changed too");
    one.scan();
    wait_until("the first selected file", || read(&["other"]), is("changed too"));
    wait_until("the other selected file", || read(&["d/keep/in"]), is("changed content"));
    two.wait_idle();
    for name in ["d/stays", "d/edited", "d/deleted"] {
        assert_eq!(two.read(name).as_deref(), Some("old"), "{name} was touched while unchecked");
    }
    assert_eq!(one.read("d/stays").as_deref(), Some("old"));
    assert_eq!(one.read("d/edited").as_deref(), Some("new and longer"));

    save(&two, &rules, &Rules::default()).unwrap();
    two.scan();
    wait_until("the update", || read(&["d/edited"]), is("new and longer"));
    // Deleted there and unchecked here: the copy comes back under a conflict name.
    let files = |syncthing: &Syncthing| -> Vec<(String, String)> {
        let entries = std::fs::read_dir(syncthing.folder_path().join("d")).unwrap().flatten();
        let named = entries.map(|it| (it.file_name().to_string_lossy().into_owned(), it.path()));
        named
            .map(|(name, path)| (name, std::fs::read_to_string(path).unwrap_or_default()))
            .collect()
    };
    wait_until(
        "the kept copy on both devices",
        || {
            one.scan();
            two.scan();
            let status = two.client().folder_status("f").unwrap();
            (files(&one), files(&two), status)
        },
        |(one, two, _)| {
            let is_kept =
                |(name, text): &(String, String)| name.starts_with("deleted") && text == "old";
            one.iter().any(is_kept) && two.iter().any(is_kept)
        },
    );
    assert_eq!(two.read("d/stays").as_deref(), Some("old"));
}
