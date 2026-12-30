//! Text that other devices or Syncthing have written, made safe to show.

/// Longer than any name of a file, so that only texts of an unusual length are cut.
pub const LIMIT: usize = 500;
/// About three lines in a dialog, so that the buttons stay in the smallest window.
const NAME_LIMIT: usize = 150;

/// One line without control characters and without those that change the direction of the text
/// around them. Only for the eye and the screen reader: requests need the original.
pub fn line(text: &str) -> String {
    cut(text, LIMIT)
}

/// The same for the name of a folder or a device in the configuration, or of an offered folder.
pub fn name(text: &str) -> String {
    cut(text.trim(), NAME_LIMIT).trim().to_owned()
}

fn cut(text: &str, limit: usize) -> String {
    let is_direction = |it: char| matches!(it, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let is_break = |it: char| matches!(it, '\t' | '\n' | '\r' | '\u{2028}' | '\u{2029}');
    let mut chars = text
        .chars()
        .map(|it| if is_break(it) { ' ' } else { it })
        .filter(|it| !it.is_control() && !is_direction(*it));
    let mut line: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        line.push('…');
    }
    line
}

#[cfg(test)]
mod tests {
    use super::{line, name};

    #[test]
    fn a_line_shows_no_more_than_its_text() {
        assert_eq!(line("two\nlines\u{7}\u{1b}[1m"), "two lines[1m");
        assert_eq!(line("photo\u{202e}gpj.exe\u{2066}"), "photogpj.exe");
        assert_eq!(line(&"я".repeat(500)), "я".repeat(500));
        assert_eq!(line(&"я".repeat(501)), "я".repeat(500) + "…");
        assert_eq!(name(&format!(" {} ", "я".repeat(150))), "я".repeat(150));
        assert_eq!(name(&"я".repeat(151)), "я".repeat(150) + "…");
    }
}
