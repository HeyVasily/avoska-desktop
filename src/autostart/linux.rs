//! A desktop entry in the autostart directory of the user, as the XDG autostart specification has it.

use super::{line, moved, read, remove, write};
use std::io;
use std::ops::Range;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::str::Chars;

/// The lists of programs that start at login show it. No theme has it, so it needs a file.
const ICON: &[u8] = include_bytes!("../../ui/icons/app.png");

struct Entry {
    file: PathBuf,
    icon: PathBuf,
    /// The names of the running desktop, with `:` between them.
    desktop: String,
}

impl Entry {
    fn new(name: &str) -> io::Result<Self> {
        let home = || std::env::home_dir().ok_or(io::ErrorKind::NotFound);
        // The specification ignores a relative path in the variables.
        let dir = |variable: &str, usual: &str| -> io::Result<PathBuf> {
            let set = std::env::var_os(variable).map(PathBuf::from).filter(|it| it.is_absolute());
            set.map_or_else(|| Ok(home()?.join(usual)), Ok)
        };
        let config = dir("XDG_CONFIG_HOME", ".config")?;
        let data = dir("XDG_DATA_HOME", ".local/share")?;
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        Ok(Self::at(&config, &data, name, desktop))
    }

    fn at(config: &Path, data: &Path, name: &str, desktop: String) -> Self {
        Self {
            file: config.join("autostart").join(format!("{name}.desktop")),
            icon: data.join(name).join("icon.png"),
            desktop,
        }
    }

    fn is_on(&self) -> io::Result<bool> {
        Ok(read(&self.file)?.is_some_and(|text| starts(&text, &self.desktop)))
    }

    fn write(&self, command: &[String]) -> io::Result<()> {
        write(&self.icon, ICON)?;
        let text = format!(
            "[Desktop Entry]\nType=Application\nName=Avoska\nIcon={}\nExec={}\n",
            escaped(&self.icon.to_string_lossy()),
            line(command, quoted),
        );
        write(&self.file, text.as_bytes())
    }

    fn remove(&self) -> io::Result<()> {
        remove(&self.file)?;
        remove(&self.icon)
    }

    fn update(&self, new: &str) -> io::Result<()> {
        let text = read(&self.file)?.filter(|it| starts(it, &self.desktop)).unwrap_or_default();
        let changed = program(&text).and_then(|old| moved(&text, old, new, quoted));
        changed.map_or(Ok(()), |it| write(&self.file, it.as_bytes()))
    }
}

pub fn is_on(name: &str) -> io::Result<bool> {
    Entry::new(name)?.is_on()
}

pub fn switch_on(name: &str, command: &[String]) -> io::Result<()> {
    Entry::new(name)?.write(command)
}

pub fn switch_off(name: &str) -> io::Result<()> {
    Entry::new(name)?.remove()
}

pub fn update(name: &str, program: &str) -> io::Result<()> {
    Entry::new(name)?.update(program)
}

/// Whether this desktop starts the entry. The desktops switch one off in two ways: the specification has
/// `Hidden`, and GNOME, MATE and others have a key of their own, such as `X-GNOME-Autostart-enabled`.
fn starts(text: &str, desktop: &str) -> bool {
    // A list ends with a separator, and the desktop can have no name.
    let is_here = |list: &str| {
        list.split(';').any(|it| !it.is_empty() && desktop.split(':').any(|name| name == it))
    };
    let is_off = keys(text).any(|(key, value)| match key {
        "Hidden" => value == "true",
        "OnlyShowIn" => !is_here(value),
        "NotShowIn" => is_here(value),
        "TryExec" => !is_installed(value),
        _ => key.starts_with("X-") && key.ends_with("-Autostart-enabled") && value == "false",
    });
    !is_off && program(text).is_some()
}

/// Whether there is such a program, by its path or in the directories for programs.
fn is_installed(value: &str) -> bool {
    let mut chars = value.chars();
    let program: String = std::iter::from_fn(|| next_char(&mut chars)).collect();
    let is_program = |it: PathBuf| {
        it.metadata().is_ok_and(|it| it.is_file() && it.permissions().mode() & 0o111 != 0)
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    // A full path stays as it is.
    std::env::split_paths(&path).any(|dir| is_program(dir.join(&program)))
}

/// The keys in the main group of a desktop entry.
fn keys(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let lines = text.lines().map(str::trim).skip_while(|it| *it != "[Desktop Entry]").skip(1);
    let group = lines.take_while(|it| !it.starts_with('['));
    group.filter_map(|it| it.split_once('=')).map(|(key, value)| (key.trim(), value.trim()))
}

/// The next character of a value of the type string.
fn next_char(chars: &mut Chars) -> Option<char> {
    match chars.next()? {
        '\\' => chars.next().map(|it| match it {
            's' => ' ',
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            other => other,
        }),
        other => Some(other),
    }
}

/// The program in `Exec` and where it is in the text, with its quotes.
fn program(text: &str) -> Option<(String, Range<usize>)> {
    let value = keys(text).find(|it| it.0 == "Exec")?.1;
    let start = value.as_ptr().addr() - text.as_ptr().addr();
    let (mut program, mut is_quoted) = (String::new(), false);
    let mut chars = value.chars();
    loop {
        let end = start + value.len() - chars.as_str().len();
        match next_char(&mut chars) {
            Some('"') => is_quoted = !is_quoted,
            Some('\\') if is_quoted => program.extend(next_char(&mut chars)),
            Some('%') => program.extend(next_char(&mut chars)),
            Some(char) if is_quoted || !char.is_whitespace() => program.push(char),
            _ => return Some((program, start..end)),
        }
    }
}

/// A value of the type string.
fn escaped(text: &str) -> String {
    text.replace('\\', r"\\").replace('\n', r"\n").replace('\t', r"\t").replace('\r', r"\r")
}

/// One argument in `Exec`. The rules of a string come on top of those of an argument.
fn quoted(text: &str) -> String {
    let mut argument = String::new();
    for char in text.chars() {
        match char {
            '"' | '`' | '$' | '\\' => argument.extend(['\\', char]),
            '%' => argument.push_str("%%"),
            _ => argument.push(char),
        }
    }
    format!("\"{}\"", escaped(&argument))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(dir: &Path) -> Entry {
        Entry::at(&dir.join("config"), &dir.join("data"), "app", "ubuntu:GNOME".into())
    }

    fn command(program: &str) -> Vec<String> {
        vec![program.into(), "--hidden".into()]
    }

    #[test]
    fn an_entry_is_on_until_it_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let entry = entry(dir.path());
        assert!(!entry.is_on().unwrap());
        entry.write(&["/opt/a b/app", "--hidden", "--instance", "x y"].map(str::to_owned)).unwrap();
        let text =
            std::fs::read_to_string(dir.path().join("config/autostart/app.desktop")).unwrap();
        assert!(entry.is_on().unwrap() && text.contains("\nName=Avoska\n"), "{text}");
        assert!(text.contains("\nExec=\"/opt/a b/app\" --hidden --instance \"x y\"\n"), "{text}");
        let icon = keys(&text).find(|it| it.0 == "Icon").unwrap().1;
        assert_eq!(std::fs::read(icon).unwrap(), ICON);
        entry.remove().unwrap();
        assert!(!entry.is_on().unwrap() && !Path::new(icon).exists());
        entry.remove().unwrap();
    }

    #[test]
    fn an_entry_that_is_off_is_not_touched() {
        let dir = tempfile::tempdir().unwrap();
        let entry = entry(dir.path());
        for line in [
            "Hidden=true",
            "X-GNOME-Autostart-enabled=false",
            "X-MATE-Autostart-enabled = false",
            "OnlyShowIn=KDE;XFCE;",
            "NotShowIn=KDE;GNOME;",
            "TryExec=/old/app",
        ] {
            entry.write(&command("/old/app")).unwrap();
            let text = std::fs::read_to_string(&entry.file).unwrap() + line + "\n";
            std::fs::write(&entry.file, &text).unwrap();
            assert!(!entry.is_on().unwrap(), "{line}");
            entry.update("/new/app").unwrap();
            assert_eq!(std::fs::read_to_string(&entry.file).unwrap(), text);
            // Only the user of this application switches it on again.
            entry.write(&command("/new/app")).unwrap();
            assert!(entry.is_on().unwrap());
        }
    }

    #[test]
    fn only_the_program_changes_after_a_move() {
        let dir = tempfile::tempdir().unwrap();
        let entry = entry(dir.path());
        entry.update("/new/app").unwrap();
        assert!(!entry.file.exists());
        entry.write(&command("/old/my \"$app\\")).unwrap();
        let text = |program: &str| {
            format!(
                "# mine\n[Desktop Entry]\r\nOnlyShowIn=GNOME;\nNotShowIn=KDE;\nTryExec=sh\n\
                 X-GNOME-Autostart-Delay=9\nExec = {program}  --hidden \"a b\" %%  \nHidden=false\n\
                 [Desktop Action x]\nExec=/old/app\n"
            )
        };
        let old = quoted("/old/my \"$app\\ 5%");
        for old in [old.as_str(), "/old/app"] {
            std::fs::write(&entry.file, text(old)).unwrap();
            entry.update("/new/the app").unwrap();
            let now = std::fs::read_to_string(&entry.file).unwrap();
            assert_eq!(now, text("\"/new/the app\""), "{old}");
        }
        // Nothing is written when it is the same program.
        let same = text("/new/app");
        std::fs::write(&entry.file, &same).unwrap();
        entry.update("/new/app").unwrap();
        assert_eq!(std::fs::read_to_string(&entry.file).unwrap(), same);
    }

    #[test]
    fn keys_of_other_groups_say_nothing() {
        let starts = |text| starts(text, "GNOME");
        assert!(starts("[Desktop Entry]\nExec=a\n[Desktop Action x]\nHidden=true\n"));
        assert!(starts("# Hidden=true\n[Desktop Entry]\nHidden=false\nExec=a\n"));
        assert!(!starts("[Desktop Entry]\nName=a\n") && !starts("") && !starts("Exec=a"));
    }

    #[test]
    fn a_desktop_without_a_name_is_in_no_list() {
        let with = |line| format!("[Desktop Entry]\nExec=a\n{line}\n");
        assert!(!starts(&with("OnlyShowIn=GNOME;"), ""));
        assert!(starts(&with("NotShowIn=GNOME;"), ""));
    }

    #[test]
    fn a_path_is_one_argument() {
        assert_eq!(quoted("/a b/ü"), "\"/a b/ü\"");
        // Four backslashes for one, as the specification says.
        assert_eq!(quoted(r"/a\b"), r#""/a\\\\b""#);
        assert_eq!(quoted("/$a`b\"%f"), r#""/\\$a\\`b\\"%%f""#);
    }
}
