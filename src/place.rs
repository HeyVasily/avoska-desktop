//! Where a folder goes on this computer.

use crate::display;
use std::io;
use std::path::{Component, Path, PathBuf};

/// What Syncthing keeps in a folder for itself and never syncs.
const INTERNAL: [&str; 3] = [".stfolder", ".stignore", ".stversions"];

/// The path without `.` and `..`. Syncthing removes them from the text, before it looks for `~` and
/// follows links.
pub fn cleaned(path: &str) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in Path::new(path).components() {
        match (part, clean.components().next_back()) {
            (Component::CurDir, _) | (Component::ParentDir, Some(Component::RootDir)) => {}
            (Component::ParentDir, Some(Component::Normal(_))) => drop(clean.pop()),
            _ => clean.push(part),
        }
    }
    clean
}

/// The cleaned path with the home directory in the place of `~`.
pub fn in_home(home: &str, path: &Path) -> PathBuf {
    path.strip_prefix("~").map_or_else(|_| path.into(), |rest| Path::new(home).join(rest))
}

/// A name for the directory of an offered folder. Label and ID are what the other device says, so
/// the result has to be one plain name on every system: no way to another directory, nothing hidden,
/// and nothing that Windows takes for a device or cannot store.
pub fn directory_name(label: &str, id: &str) -> String {
    [label, id].iter().find_map(|it| plain_name(it)).unwrap_or_else(|| "folder".into())
}

fn plain_name(text: &str) -> Option<String> {
    // Most file systems have room for 255 bytes, and Syncthing adds to the name in some places.
    const LONGEST: usize = 200;
    let text = display::line(text).replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
    let mut text = text.trim_start_matches(['.', ' ']);
    if text.len() > LONGEST {
        text = &text[..text.floor_char_boundary(LONGEST)];
    }
    let text = text.trim_end_matches(['.', ' ']);
    if text.chars().all(|it| it == '_' || it.is_whitespace()) {
        return None;
    }
    // Windows takes `con.txt` for the device too.
    let stem = text.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let is_device = match stem.strip_prefix("COM").or(stem.strip_prefix("LPT")) {
        Some(number) => {
            let mut digits = number.chars();
            matches!((digits.next(), digits.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
        }
        None => ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&&*stem),
    };
    Some(if is_device { format!("_{text}") } else { text.to_owned() })
}

/// Whether there are files in the directory that would be synced. One that does not exist has none.
pub fn has_files(directory: &Path) -> io::Result<bool> {
    let entries = match directory.read_dir() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        entries => entries?,
    };
    for entry in entries {
        if !INTERNAL.iter().any(|it| entry.as_ref().is_ok_and(|entry| entry.file_name() == *it)) {
            return entry.map(|_| true);
        }
    }
    Ok(false)
}

/// Whether the directory has the marker of the folder with this ID. The usual marker is a directory
/// with a text that names the folder; older ones, and those with another name, say nothing.
pub fn has_marker(directory: &Path, marker: &str, folder: &str) -> bool {
    let marker = directory.join(marker);
    let Ok(entries) = marker.read_dir() else { return marker.is_file() };
    let texts = entries.flatten().filter_map(|it| std::fs::read_to_string(it.path()).ok());
    let mut named = texts.flat_map(|text| {
        let names = text.lines().filter_map(|it| it.strip_prefix("folderID: "));
        names.map(|it| it == folder).collect::<Vec<_>>()
    });
    named.all(|is_this| is_this)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_can_belong_to_another_folder() {
        let dir = tempfile::tempdir().unwrap();
        let has = |folder| has_marker(dir.path(), ".stfolder", folder);
        assert!(!has("a"));
        let marker = dir.path().join(".stfolder");
        std::fs::create_dir(&marker).unwrap();
        assert!(has("a") && has("b"), "made by an older Syncthing");
        std::fs::write(marker.join("syncthing-folder-1.txt"), "# Text\n\nfolderID: a\n").unwrap();
        assert!(has("a") && !has("b"));
        std::fs::write(dir.path().join("file"), "").unwrap();
        assert!(has_marker(dir.path(), "file", "a"));
    }

    #[test]
    fn a_name_from_another_device_is_one_plain_name() {
        for (label, expected) in [
            ("Photos 2026", "Photos 2026"),
            ("Отчёты.v1", "Отчёты.v1"),
            ("../../etc/passwd", "_.._etc_passwd"),
            ("..\\..\\Windows", "_.._Windows"),
            ("/etc", "_etc"),
            ("C:\\Users", "C__Users"),
            ("..", "abcd-1234"),
            (" . . ", "abcd-1234"),
            ("///", "abcd-1234"),
            ("", "abcd-1234"),
            (".ssh", "ssh"),
            ("~", "~"),
            ("a\nb\0c\u{1b}\u{202e}d", "a bcd"),
            ("dots and spaces . .", "dots and spaces"),
            ("nul", "_nul"),
            ("Con.txt", "_Con.txt"),
            ("aux .d", "_aux .d"),
            ("COM1", "_COM1"),
            ("lpt².log", "_lpt².log"),
            ("COM10", "COM10"),
            ("console", "console"),
            ("a*?\"<>|b", "a______b"),
        ] {
            assert_eq!(directory_name(label, "abcd-1234"), expected, "{label:?}");
        }
        assert_eq!(directory_name("..", "../.."), "folder");
        assert_eq!(directory_name("..", "."), "folder");
        let long = directory_name(&"я".repeat(300), "id");
        assert_eq!(long, "я".repeat(100));
        // The end after the cut is checked too.
        assert_eq!(directory_name(&format!("{} x", "a".repeat(199)), "id"), "a".repeat(199));
        for name in ["../../etc", "..", "/etc", "C:\\x", "\\\\server\\share"] {
            let base = Path::new("base");
            let path = base.join(directory_name(name, "../.."));
            assert_eq!(path.parent(), Some(base), "{name}");
        }
    }

    #[test]
    fn a_path_in_the_home_directory() {
        let home = Path::new("home");
        for (path, expected) in [
            ("~", home.to_owned()),
            ("~/a/b", home.join("a/b")),
            ("./a/../~//b/.", home.join("b")),
            ("~user", "~user".into()),
            ("/a/~", "/a/~".into()),
            ("/../a", "/a".into()),
            // Not in the home directory, but relative.
            ("~/../a", "a".into()),
            ("~/b/../../a", "a".into()),
            ("../~/a", "../~/a".into()),
        ] {
            assert_eq!(in_home("home", &cleaned(path)), expected, "{path}");
        }
    }

    #[test]
    fn only_files_that_would_be_synced_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("folder");
        assert!(!has_files(&path).unwrap(), "it does not exist");
        std::fs::create_dir_all(path.join(".stfolder")).unwrap();
        std::fs::write(path.join(".stignore"), "a").unwrap();
        assert!(!has_files(&path).unwrap());
        std::fs::create_dir(path.join("empty")).unwrap();
        assert!(has_files(&path).unwrap());
        assert!(has_files(&path.join(".stignore")).is_err(), "it is a file");
    }
}
