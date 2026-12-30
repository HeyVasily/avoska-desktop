//! The start at login. Each system has its own place and form for the entry of the application; this
//! has what they share.

#[cfg(target_os = "linux")]
mod linux;
// What does not need the system is tested everywhere.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod windows;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(target_os = "macos")]
use macos as system;
#[cfg(target_os = "windows")]
use windows as system;

use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// What this instance was started with and the one that starts at login needs too.
#[derive(Debug, Clone, Default)]
pub struct Login {
    pub syncthing_home: Option<PathBuf>,
    pub instance: Option<String>,
}

impl Login {
    fn name(&self) -> String {
        crate::shell::app_name(self.instance.as_deref())
    }

    /// The program and its options.
    fn command(&self) -> io::Result<Vec<String>> {
        let mut command = vec![program()?, "--hidden".into()];
        if let Some(home) = &self.syncthing_home {
            command.extend(["--syncthing-home".into(), text(std::path::absolute(home)?)?]);
        }
        if let Some(instance) = &self.instance {
            command.extend(["--instance".into(), instance.clone()]);
        }
        Ok(command)
    }

    /// Whether the application starts at login, also by what the system says.
    pub fn is_on(&self) -> io::Result<bool> {
        system::is_on(&self.name())
    }

    pub fn switch(&self, on: bool) -> io::Result<()> {
        if on {
            system::switch_on(&self.name(), &self.command()?)
        } else {
            system::switch_off(&self.name())
        }
    }

    /// The program may have been moved since the entry was written. All else in the entry stays as it
    /// is, and one that is off is not touched.
    pub fn update(&self) -> io::Result<()> {
        system::update(&self.name(), &program()?)
    }
}

fn program() -> io::Result<String> {
    text(std::env::current_exe()?)
}

/// The entries are text.
fn text(path: PathBuf) -> io::Result<String> {
    path.into_os_string().into_string().map_err(|_| io::ErrorKind::InvalidFilename.into())
}

fn line(command: &[String], quoted: fn(&str) -> String) -> String {
    let is_plain = |it: &str| it.bytes().all(|it| it.is_ascii_alphanumeric() || it == b'-');
    let parts = command.iter().map(|it| if is_plain(it) { it.clone() } else { quoted(it) });
    parts.collect::<Vec<_>>().join(" ")
}

/// The entry with the program in its new place, or None when there is nothing to change. `old` is the
/// program in the entry and where it is in the text. The user can have put another one there that
/// starts this one, such as `env`.
fn moved(
    entry: &str,
    (old, at): (String, Range<usize>),
    program: &str,
    quoted: fn(&str) -> String,
) -> Option<String> {
    let (old, new) = (Path::new(&old), Path::new(program));
    let is_ours = old.is_absolute() && (old.file_name() == new.file_name() || !old.exists());
    (old != new && is_ours)
        .then(|| format!("{}{}{}", &entry[..at.start], quoted(program), &entry[at.end..]))
}

/// Never leaves half of a file behind.
#[cfg(any(unix, test))]
fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap_or(path))?;
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, content)?;
    std::fs::rename(temporary, path)
}

/// None when there is no such file.
#[cfg(any(unix, test))]
fn read(path: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        text => text.map(Some),
    }
}

#[cfg(any(unix, test))]
fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_at_login_has_the_same_options() {
        let options = |home: Option<&str>, instance: Option<&str>| {
            let login = Login {
                syncthing_home: home.map(PathBuf::from),
                instance: instance.map(str::to_owned),
            };
            login.command().unwrap().split_off(1)
        };
        assert_eq!(options(None, None), ["--hidden"]);
        let home = std::env::current_dir().unwrap().join("a b");
        let home = home.to_str().unwrap();
        assert_eq!(
            options(Some("a b"), Some("x")),
            ["--hidden", "--syncthing-home", home, "--instance", "x"]
        );
        assert_eq!(options(Some(home), None), ["--hidden", "--syncthing-home", home]);
    }

    #[test]
    fn another_program_in_the_entry_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        std::fs::write(path("other"), "").unwrap();
        std::fs::create_dir(path("old")).unwrap();
        std::fs::write(path("old/app"), "").unwrap();
        let new = path("app");
        let moved = |old: String| moved("<x> y", (old, 0..3), &new, str::to_owned);
        // There is still a copy in the old place, or the old name is gone.
        for old in ["old/app", "gone"] {
            assert_eq!(moved(path(old)), Some(format!("{new} y")), "{old}");
        }
        for old in [path("other"), "env".into(), String::new(), new.clone()] {
            assert_eq!(moved(old.clone()), None, "{old}");
        }
    }
}
