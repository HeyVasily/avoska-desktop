//! A LaunchAgent of the user.

use super::{remove, write};
use std::io;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_argument_is_one_string() {
        let text = entry("name", &["/a & <b>/app", "--hidden"].map(str::to_owned));
        let array =
            "<array>\n    <string>/a &amp; &lt;b&gt;/app</string>\n    <string>--hidden</string>\n";
        assert!(text.contains(array), "{text}");
    }
}
