//! A value in the registry under `Run`. The Task Manager and the settings of Windows keep their switch
//! for it in a value of the same name under `StartupApproved`.

use super::{line, moved};
use std::ops::Range;

/// Whether the switch is off. It is the lowest bit of the state at the beginning, and the time when it
/// was switched off follows. A value without a whole state says nothing.
fn is_switched_off(approval: &[u8]) -> bool {
    approval.len() >= 4 && approval[0] & 1 == 1
}

/// One argument by the rules with which programs take their command line apart: only before a quote
/// does a backslash need another one.
fn quoted(text: &str) -> String {
    let mut argument = String::from("\"");
    let mut backslashes = 0;
    for char in text.chars() {
        match char {
            '\\' => backslashes += 1,
            '"' => {
                argument.extend(std::iter::repeat_n('\\', backslashes + 1));
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        argument.push(char);
    }
    argument.extend(std::iter::repeat_n('\\', backslashes));
    argument + "\""
}

/// The program in the command and where it is, with its quotes. Without them its end is not certain.
fn program(command: &str) -> Option<(String, Range<usize>)> {
    let program = command.strip_prefix('"')?.split_once('"')?.0;
    Some((program.to_owned(), 0..program.len() + 2))
}

#[cfg(target_os = "windows")]
pub use registry::{is_on, switch_off, switch_on, update};

#[cfg(target_os = "windows")]
mod registry {
    use super::*;
    use std::io;
    use windows_registry::{CURRENT_USER, Key, Result, Type};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const SWITCHED_ON: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

    /// None when there is no such key or value.
    fn found<T>(answer: Result<T>) -> io::Result<Option<T>> {
        const FILE_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;
        match answer {
            Err(error) if error.code().0 == FILE_NOT_FOUND => Ok(None),
            answer => Ok(Some(answer?)),
        }
    }

    fn read<T>(path: &str, value: impl FnOnce(&Key) -> Result<T>) -> io::Result<Option<T>> {
        found(CURRENT_USER.open(path).and_then(|key| value(&key)))
    }

    fn is_off(name: &str) -> io::Result<bool> {
        let approval = read(APPROVED, |key| key.get_value(name))?;
        Ok(approval.is_some_and(|it| is_switched_off(&it)))
    }

    pub fn is_on(name: &str) -> io::Result<bool> {
        Ok(read(RUN, |key| key.get_string(name))?.is_some() && !is_off(name)?)
    }

    pub fn switch_on(name: &str, command: &[String]) -> io::Result<()> {
        CURRENT_USER.create(RUN)?.set_string(name, line(command, quoted))?;
        if is_off(name)? {
            CURRENT_USER.create(APPROVED)?.set_bytes(name, Type::Bytes, &SWITCHED_ON)?;
        }
        Ok(())
    }

    pub fn switch_off(name: &str) -> io::Result<()> {
        let key = CURRENT_USER.options().write().open(RUN);
        found(key.and_then(|key| key.remove_value(name))).map(drop)
    }

    pub fn update(name: &str, new: &str) -> io::Result<()> {
        if is_off(name)? {
            return Ok(());
        }
        let command = read(RUN, |key| key.get_string(name))?.unwrap_or_default();
        if let Some(command) = program(&command).and_then(|old| moved(&command, old, new, quoted)) {
            CURRENT_USER.create(RUN)?.set_string(name, command)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_odd_state_is_off() {
        let with_time = |state: u8| [state, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        let without = |state: u8| [state, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        for state in [3, 1, 7] {
            assert!(is_switched_off(&with_time(state)) && is_switched_off(&without(state)));
        }
        for state in [2, 0, 6] {
            assert!(!is_switched_off(&with_time(state)) && !is_switched_off(&without(state)));
        }
        assert!(!is_switched_off(&[]) && !is_switched_off(&[3, 0, 0]));
    }

    #[test]
    fn only_the_program_changes_after_a_move() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let command =
            |program: &str| line(&[program, "--hidden", "x y"].map(str::to_owned), quoted);
        let (old, new) = (path("a b/app"), path("c/app"));
        let text = command(&old) + "  /own";
        let found = program(&text).unwrap();
        assert_eq!(found.0, old);
        assert_eq!(moved(&text, found, &new, quoted), Some(command(&new) + "  /own"));
        assert_eq!(moved(&text, program(&text).unwrap(), &old, quoted), None);
        assert_eq!(program(r"C:\Program Files\app.exe --hidden"), None);
    }

    #[test]
    fn a_path_is_one_argument() {
        assert_eq!(quoted(r"C:\a b\app.exe"), r#""C:\a b\app.exe""#);
        assert_eq!(quoted(r"C:\"), r#""C:\\""#);
        assert_eq!(quoted(r#"a\"b"#), r#""a\\\"b""#);
    }
}
