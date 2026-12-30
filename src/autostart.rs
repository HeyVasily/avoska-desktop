//! The start at login on Linux: a desktop entry in the autostart directory of the user, as the XDG
//! autostart specification has it.

use std::io;
use std::path::{Path, PathBuf};

/// The lists of programs that start at login show it. No theme has it, so it needs a file.
const ICON: &[u8] = include_bytes!("../ui/icons/app.png");

struct Entry {
    file: PathBuf,
    icon: PathBuf,
    program: String,
}

impl Entry {
    fn new(app_name: &str) -> io::Result<Self> {
        let home = || std::env::home_dir().ok_or(io::ErrorKind::NotFound);
        // The specification ignores a relative path in the variables.
        let dir = |name: &str, usual: &str| -> io::Result<PathBuf> {
            let set = std::env::var_os(name).map(PathBuf::from).filter(|it| it.is_absolute());
            set.map_or_else(|| Ok(home()?.join(usual)), Ok)
        };
        let config = dir("XDG_CONFIG_HOME", ".config")?;
        let data = dir("XDG_DATA_HOME", ".local/share")?;
        let program = std::env::current_exe()?;
        // The file is text.
        let program = program.to_str().ok_or(io::ErrorKind::InvalidFilename)?.to_owned();
        Ok(Self::at(&config, &data, app_name, program))
    }

    fn at(config: &Path, data: &Path, app_name: &str, program: String) -> Self {
        Self {
            file: config.join("autostart").join(format!("{app_name}.desktop")),
            icon: data.join(app_name).join("icon.png"),
            program,
        }
    }

    fn read(&self) -> io::Result<Option<String>> {
        match std::fs::read_to_string(&self.file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            text => text.map(Some),
        }
    }

    fn is_on(&self) -> io::Result<bool> {
        Ok(self.read()?.is_some_and(|text| is_on(&text)))
    }

    fn write(&self) -> io::Result<()> {
        write(&self.icon, ICON)?;
        let text = format!(
            "[Desktop Entry]\nType=Application\nName=Avoska\nIcon={}\nExec={} --hidden\n",
            escaped(&self.icon.to_string_lossy()),
            quoted(&self.program),
        );
        write(&self.file, text.as_bytes())
    }

    fn remove(&self) -> io::Result<()> {
        for file in [&self.file, &self.icon] {
            match std::fs::remove_file(file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    /// Writes an entry that is on and starts another program again. All that the user has changed in
    /// one for this program stays.
    fn update(&self) -> io::Result<()> {
        let program = quoted(&self.program);
        match self.read()? {
            Some(text)
                if is_on(&text) && !values(&text, "Exec").any(|it| it.contains(&program)) =>
            {
                self.write()
            }
            _ => Ok(()),
        }
    }
}

/// Whether the application starts at login.
pub fn autostart(app_name: &str) -> Result<bool, String> {
    Entry::new(app_name).and_then(|it| it.is_on()).map_err(|error| error.to_string())
}

pub fn set_autostart(app_name: &str, on: bool) -> Result<(), String> {
    let entry = Entry::new(app_name);
    entry
        .and_then(|it| if on { it.write() } else { it.remove() })
        .map_err(|error| error.to_string())
}

/// The program may have been moved since the entry was written. One that is off stays off.
pub fn update_autostart(app_name: &str) -> Result<(), String> {
    Entry::new(app_name).and_then(|it| it.update()).map_err(|error| error.to_string())
}

/// The desktops switch an entry off in two ways: the specification has `Hidden`, and GNOME, MATE and
/// others have a key of their own, such as `X-GNOME-Autostart-enabled`.
fn is_on(text: &str) -> bool {
    let is_off = keys(text).any(|(key, value)| {
        key == "Hidden" && value == "true"
            || key.starts_with("X-") && key.ends_with("-Autostart-enabled") && value == "false"
    });
    !is_off && values(text, "Exec").next().is_some()
}

/// The keys in the main group of a desktop entry.
fn keys(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let lines = text.lines().map(str::trim).skip_while(|it| *it != "[Desktop Entry]").skip(1);
    let group = lines.take_while(|it| !it.starts_with('['));
    group.filter_map(|it| it.split_once('=')).map(|(key, value)| (key.trim(), value.trim()))
}

fn values<'a>(text: &'a str, key: &'a str) -> impl Iterator<Item = &'a str> {
    keys(text).filter(move |it| it.0 == key).map(|it| it.1)
}

/// A value of the type string.
fn escaped(text: &str) -> String {
    text.replace('\\', r"\\").replace('\n', r"\n").replace('\t', r"\t").replace('\r', r"\r")
}

/// The path as one argument in `Exec`. The rules of a string come on top of those of an argument.
fn quoted(path: &str) -> String {
    let mut argument = String::new();
    for char in path.chars() {
        match char {
            '"' | '`' | '$' | '\\' => argument.extend(['\\', char]),
            '%' => argument.push_str("%%"),
            _ => argument.push(char),
        }
    }
    format!("\"{}\"", escaped(&argument))
}

/// Never leaves half of a file behind.
fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap_or(path))?;
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, content)?;
    std::fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(dir: &Path, program: &str) -> Entry {
        Entry::at(&dir.join("config"), &dir.join("data"), "app", program.into())
    }

    #[test]
    fn an_entry_is_on_until_it_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let entry = entry(dir.path(), "/opt/a b/app");
        assert!(!entry.is_on().unwrap());
        entry.write().unwrap();
        let text =
            std::fs::read_to_string(dir.path().join("config/autostart/app.desktop")).unwrap();
        assert!(entry.is_on().unwrap() && text.contains("\nName=Avoska\n"), "{text}");
        assert!(text.contains("\nExec=\"/opt/a b/app\" --hidden\n"), "{text}");
        let icon = values(&text, "Icon").next().unwrap();
        assert_eq!(std::fs::read(icon).unwrap(), ICON);
        entry.remove().unwrap();
        assert!(!entry.is_on().unwrap() && !Path::new(icon).exists());
        entry.remove().unwrap();
    }

    #[test]
    fn an_entry_that_the_desktop_has_switched_off_stays_off() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (entry(dir.path(), "/old/app"), entry(dir.path(), "/new/app"));
        for mark in
            ["Hidden=true", "X-GNOME-Autostart-enabled=false", "X-MATE-Autostart-enabled = false"]
        {
            old.write().unwrap();
            let text = std::fs::read_to_string(&old.file).unwrap() + mark + "\n";
            std::fs::write(&old.file, &text).unwrap();
            assert!(!new.is_on().unwrap(), "{mark}");
            new.update().unwrap();
            assert_eq!(std::fs::read_to_string(&old.file).unwrap(), text);
            // Only the user of this application switches it on again.
            new.write().unwrap();
            assert!(new.is_on().unwrap());
        }
    }

    #[test]
    fn only_the_entry_of_a_moved_program_is_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (entry(dir.path(), "/new/app-old"), entry(dir.path(), "/new/app"));
        new.update().unwrap();
        assert!(!new.file.exists());
        old.write().unwrap();
        new.update().unwrap();
        let text = std::fs::read_to_string(&new.file).unwrap();
        assert_eq!(values(&text, "Exec").next(), Some("\"/new/app\" --hidden"));
        let changed = text + "X-GNOME-Autostart-enabled=true\nX-GNOME-Autostart-Delay=9\n";
        std::fs::write(&new.file, &changed).unwrap();
        new.update().unwrap();
        assert_eq!(std::fs::read_to_string(&new.file).unwrap(), changed);
        // As earlier builds of this application wrote it.
        std::fs::write(&new.file, "[Desktop Entry]\nName=app\nExec=/new/app --hidden\n").unwrap();
        new.update().unwrap();
        assert!(std::fs::read_to_string(&new.file).unwrap().contains("Name=Avoska"));
    }

    #[test]
    fn keys_of_other_groups_say_nothing() {
        assert!(is_on("[Desktop Entry]\nExec=a\n[Desktop Action x]\nHidden=true\n"));
        assert!(is_on("# Hidden=true\n[Desktop Entry]\nHidden=false\nExec=a\n"));
        assert!(!is_on("[Desktop Entry]\nName=a\n") && !is_on("") && !is_on("Exec=a"));
    }

    #[test]
    fn a_path_is_one_argument() {
        assert_eq!(quoted("/a b/ü"), "\"/a b/ü\"");
        // Four backslashes for one, as the specification says.
        assert_eq!(quoted(r"/a\b"), r#""/a\\\\b""#);
        assert_eq!(quoted("/$a`b\"%f"), r#""/\\$a\\`b\\"%%f""#);
    }
}
