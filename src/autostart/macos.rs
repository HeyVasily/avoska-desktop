//! A LaunchAgent of the user.

use super::{moved, read, remove, write};
use std::io;
use std::ops::Range;
use std::path::PathBuf;

fn file(name: &str) -> io::Result<PathBuf> {
    let home = std::env::home_dir().ok_or(io::ErrorKind::NotFound)?;
    Ok(home.join("Library/LaunchAgents").join(format!("{name}.plist")))
}

pub fn is_on(name: &str) -> io::Result<bool> {
    file(name)?.try_exists()
}

pub fn switch_on(name: &str, command: &[String]) -> io::Result<()> {
    write(&file(name)?, entry(name, command).as_bytes())
}

pub fn switch_off(name: &str) -> io::Result<()> {
    remove(&file(name)?)
}

pub fn update(name: &str, new: &str) -> io::Result<()> {
    let file = file(name)?;
    let text = read(&file)?.unwrap_or_default();
    let changed = program(&text).and_then(|old| moved(&text, old, new, string));
    changed.map_or(Ok(()), |it| write(&file, it.as_bytes()))
}

fn entry(name: &str, command: &[String]) -> String {
    let command: String = command.iter().map(|it| format!("\n    {}", string(it))).collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  {}
  <key>ProgramArguments</key>
  <array>{command}
  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#,
        string(name)
    )
}

fn string(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!("<string>{text}</string>")
}

/// The program and where its element is in the text.
fn program(text: &str) -> Option<(String, Range<usize>)> {
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    let document = roxmltree::Document::parse_with_options(text, options).ok()?;
    let is_key =
        |it: &roxmltree::Node| it.has_tag_name("key") && it.text() == Some("ProgramArguments");
    let key = document.descendants().find(is_key)?;
    let program = key.next_sibling_element()?.first_element_child()?;
    Some((program.text()?.to_owned(), program.range()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_program_changes_after_a_move() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let (old, new) = (path("a & <b>/app"), path("c & d/app"));
        let entry = |program: &str| {
            let command = [program, "--hidden", "--instance", "x & y"].map(str::to_owned);
            // What the user has added.
            entry("name", &command)
                .replace("<true/>", "<true/>\n  <!-- & --><key>Nice</key><integer>5</integer>")
        };
        let text = entry(&old);
        let found = program(&text).unwrap();
        assert_eq!(found.0, old);
        assert_eq!(moved(&text, found, &new, string), Some(entry(&new)));
        let text = entry(&new);
        assert_eq!(moved(&text, program(&text).unwrap(), &new, string), None);
        assert_eq!(program("bplist00"), None);
    }
}
