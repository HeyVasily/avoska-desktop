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
use std::path::PathBuf;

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
}

fn program() -> io::Result<String> {
    text(std::env::current_exe()?)
}

/// The entries are text.
fn text(path: PathBuf) -> io::Result<String> {
    path.into_os_string().into_string().map_err(|_| io::ErrorKind::InvalidFilename.into())
}

#[cfg(any(not(target_os = "macos"), test))]
fn line(command: &[String], quoted: fn(&str) -> String) -> String {
    let is_plain =
        |it: &str| !it.is_empty() && it.bytes().all(|it| it.is_ascii_alphanumeric() || it == b'-');
    let parts = command.iter().map(|it| if is_plain(it) { it.clone() } else { quoted(it) });
    parts.collect::<Vec<_>>().join(" ")
}

/// Never leaves half of a file behind.
#[cfg(any(unix, test))]
fn write(path: &std::path::Path, content: &[u8]) -> io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap_or(path))?;
    let temporary = path.with_extension("tmp");
    // One that was left behind can be a link.
    remove(&temporary)?;
    io::Write::write_all(&mut std::fs::File::create_new(&temporary)?, content)?;
    std::fs::rename(temporary, path)
}

#[cfg(any(unix, test))]
fn remove(path: &std::path::Path) -> io::Result<()> {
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
    fn an_empty_argument_is_still_one() {
        let command = ["--instance", "", "a-1", "b c"].map(str::to_owned);
        assert_eq!(line(&command, |it| format!("<{it}>")), "--instance <> a-1 <b c>");
    }

    #[test]
    fn what_was_left_behind_is_not_written_to() {
        let dir = tempfile::tempdir().unwrap();
        let (entry, temporary) = (dir.path().join("a.entry"), dir.path().join("a.tmp"));
        std::fs::write(&temporary, "half of it").unwrap();
        write(&entry, b"one").unwrap();
        assert_eq!(std::fs::read(&entry).unwrap(), b"one");
        #[cfg(unix)]
        {
            let other = dir.path().join("other");
            std::fs::write(&other, "of the user").unwrap();
            std::os::unix::fs::symlink(&other, &temporary).unwrap();
            write(&entry, b"two").unwrap();
            assert!(entry.symlink_metadata().unwrap().is_file());
            assert_eq!(std::fs::read(&other).unwrap(), b"of the user");
        }
        assert!(!temporary.exists());
    }
}
