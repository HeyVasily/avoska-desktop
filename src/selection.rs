//! Which paths of a folder are selected, and how that is written to `.stignore`.
//!
//! The rules live in one marked block after all lines of the user. Syncthing uses the first
//! pattern that matches, so the user's own patterns keep precedence, and inside the block a
//! deeper path always comes before its parents.

use std::collections::BTreeMap;

const BEGIN: &str = "// avoska-desktop: selection begin (managed block, edit with the app)";
const END: &str = "// avoska-desktop: selection end";
/// What identifies a marker even when somebody edited the rest of its line.
const MARKER: &str = "// avoska-desktop: selection ";

/// Paths relative to the folder with `/` separators; true means included. A path without a rule
/// of its own follows its nearest parent with one, and is included by default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules(BTreeMap<String, bool>);

fn parents(path: &str) -> impl Iterator<Item = &str> {
    path.rmatch_indices('/').map(|(at, _)| &path[..at])
}

impl Rules {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn inherited(&self, path: &str) -> bool {
        parents(path).find_map(|parent| self.0.get(parent).copied()).unwrap_or(true)
    }

    pub fn is_included(&self, path: &str) -> bool {
        self.0.get(path).copied().unwrap_or_else(|| self.inherited(path))
    }

    /// Rules strictly below `dir`, with their paths relative to it. The empty path is the root.
    pub fn below<'a>(&'a self, dir: &str) -> impl Iterator<Item = &'a str> {
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        self.0
            .range(prefix.clone()..)
            .map(|(path, _)| path.as_str())
            .map_while(move |path| path.strip_prefix(prefix.as_str()))
    }

    /// True when something below the path is not in the same state as the path itself.
    pub fn is_mixed(&self, path: &str) -> bool {
        self.below(path).next().is_some()
    }

    /// Puts the path and everything below it into one state.
    pub fn set(&mut self, path: &str, included: bool) {
        let below: Vec<String> = self.below(path).map(|tail| format!("{path}/{tail}")).collect();
        for path in &below {
            self.0.remove(path);
        }
        self.0.remove(path);
        if self.inherited(path) != included {
            self.0.insert(path.to_owned(), included);
        }
    }

    /// The block for `.stignore`; nothing when there are no rules.
    pub fn emit(&self, escape: char) -> Vec<String> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut rules: Vec<_> = self.0.iter().collect();
        // Stable, so paths of the same depth stay in ascending order.
        rules.sort_by_key(|(path, _)| std::cmp::Reverse(path.matches('/').count()));
        let mut lines = vec![BEGIN.to_owned()];
        for (path, included) in rules {
            let mut line = String::from(if *included { "!/" } else { "/" });
            for c in path.chars() {
                if c == escape || is_special(c) {
                    line.push(escape);
                }
                line.push(c);
            }
            lines.push(line);
        }
        lines.push(END.to_owned());
        lines
    }

    fn parse(block: &[String], escape: char) -> Option<Self> {
        let mut rules = Self::default();
        for line in block.get(1..block.len().checked_sub(1)?)? {
            let (included, pattern) = match line.strip_prefix('!') {
                Some(rest) => (true, rest),
                None => (false, line.as_str()),
            };
            let mut path = String::new();
            let mut chars = pattern.strip_prefix('/')?.chars();
            while let Some(c) = chars.next() {
                path.push(if c == escape { chars.next()? } else { c });
            }
            rules.0.insert(path, included);
        }
        // Whatever this version would write differently was not written by it.
        (rules.emit(escape) == block).then_some(rules)
    }
}

fn is_special(c: char) -> bool {
    matches!(c, '\\' | '*' | '?' | '[' | ']' | '{' | '}')
}

/// Whether a pattern line can name exactly this path. Syncthing trims the line, and with an
/// escape character other than `\` it reads every backslash as a separator.
pub fn is_expressible(path: &str, escape: char) -> bool {
    !path.chars().any(char::is_control)
        && !path.ends_with(char::is_whitespace)
        && (escape == '\\' || !path.contains('\\'))
}

/// `.stignore` split into the user's lines and the block of this application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoreFile {
    user: Vec<String>,
    /// Patterns of the user follow the block, so the block wins over them until it is written
    /// again.
    pub block_wins: bool,
    pub escape: char,
    pub rules: Rules,
}

/// The block is there but it is not what this application wrote.
#[derive(Debug, PartialEq, Eq)]
pub struct Tampered;

impl IgnoreFile {
    pub fn parse(lines: &[String], windows: bool) -> Result<Self, Tampered> {
        let markers: Vec<usize> =
            (0..lines.len()).filter(|at| lines[*at].starts_with(MARKER)).collect();
        let (begin, end) = match markers[..] {
            [] => (lines.len(), lines.len()),
            [begin, end] if lines[begin] == BEGIN && lines[end] == END => (begin, end + 1),
            _ => return Err(Tampered),
        };
        let default_escape = if windows { '|' } else { '\\' };
        let escape = lines[..begin].iter().find_map(|line| custom_escape(line));
        let escape = escape.unwrap_or(default_escape);
        let block = &lines[begin..end];
        let rules = if block.is_empty() {
            Rules::default()
        } else {
            Rules::parse(block, escape).ok_or(Tampered)?
        };
        let after = &lines[end..];
        Ok(Self {
            user: [&lines[..begin], after].concat(),
            block_wins: after.iter().any(|line| is_pattern(line)),
            escape,
            rules,
        })
    }

    pub fn has_user_patterns(&self) -> bool {
        self.user.iter().any(|line| is_pattern(line))
    }

    /// All lines of the file with new rules. The block always goes to the end: Syncthing uses
    /// the first pattern that matches, and the user's own patterns have to win.
    pub fn with_rules(&self, rules: &Rules) -> Vec<String> {
        [&self.user[..], &rules.emit(self.escape)].concat()
    }
}

fn is_pattern(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty() && !line.starts_with("//") && !line.starts_with("#escape")
}

fn custom_escape(line: &str) -> Option<char> {
    let value = line.trim().strip_prefix("#escape")?.trim_start().strip_prefix('=')?;
    let mut chars = value.trim().chars();
    chars.next().filter(|_| chars.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(list: &[&str]) -> Vec<String> {
        list.iter().map(|line| (*line).to_owned()).collect()
    }

    fn rules(list: &[(&str, bool)]) -> Rules {
        let mut rules = Rules::default();
        for (path, included) in list {
            rules.set(path, *included);
        }
        rules
    }

    #[test]
    fn nearest_rule_wins_and_redundant_rules_disappear() {
        let mut rules = rules(&[("a/b", false), ("a/b/c", true), ("a/b/c/d", false)]);
        assert!(rules.is_included("a"));
        assert!(rules.is_mixed("a"));
        assert!(!rules.is_included("a/b/x"));
        assert!(rules.is_included("a/b/c/x"));
        assert!(!rules.is_included("a/b/c/d/e"));
        assert!(!rules.is_mixed("a/b/c/d"));
        assert!(!rules.is_mixed("a/b/"), "a sibling with the same prefix is not below");
        rules.set("a/b/c", false);
        assert_eq!(rules, self::rules(&[("a/b", false)]));
        rules.set("a", true);
        assert!(rules.is_empty());
    }

    #[test]
    fn siblings_with_a_common_prefix_are_independent() {
        let mut rules = rules(&[("ab/x", false), ("a", false)]);
        assert!(!rules.is_mixed("a"));
        rules.set("a", true);
        assert!(!rules.is_included("ab/x"));
    }

    #[test]
    fn deeper_rules_are_written_first_after_the_user_lines() {
        let user = lines(&["// mine", "", "*.tmp"]);
        let file = IgnoreFile::parse(&user, false).unwrap();
        assert!(file.has_user_patterns());
        let written = file.with_rules(&rules(&[
            ("a/b", false),
            ("a/b/c", true),
            ("a/b/c/d", false),
            ("z", false),
        ]));
        let expected = ["// mine", "", "*.tmp", BEGIN, "/a/b/c/d", "!/a/b/c", "/a/b", "/z", END];
        assert_eq!(written, lines(&expected));
        let again = IgnoreFile::parse(&written, false).unwrap();
        assert_eq!(again.with_rules(&again.rules), written);
        assert_eq!(again.with_rules(&Rules::default()), user);
    }

    #[test]
    fn the_block_moves_behind_lines_that_were_added_after_it() {
        let file = lines(&["one", BEGIN, "/a", END, "// note", "two"]);
        let parsed = IgnoreFile::parse(&file, false).unwrap();
        assert!(parsed.block_wins && parsed.has_user_patterns());
        let written = parsed.with_rules(&parsed.rules);
        assert_eq!(written, lines(&["one", "// note", "two", BEGIN, "/a", END]));
        assert!(!IgnoreFile::parse(&written, false).unwrap().block_wins);
        let note = lines(&[BEGIN, "/a", END, "", "// note"]);
        assert!(!IgnoreFile::parse(&note, false).unwrap().block_wins, "no pattern to win over");
    }

    #[test]
    fn special_characters_round_trip() {
        let path = "!we[ir]d/{a,b}/st*r?/back\\slash/pipe|x";
        for escape in ['\\', '|', '^'] {
            let rules = rules(&[(path, false)]);
            assert_eq!(Rules::parse(&rules.emit(escape), escape), Some(rules));
        }
        let emitted = rules(&[(path, false)]).emit('\\');
        assert_eq!(emitted[1], r"/!we\[ir\]d/\{a,b\}/st\*r\?/back\\slash/pipe|x");
    }

    #[test]
    fn escape_character() {
        let escape =
            |list: &[&str], windows| IgnoreFile::parse(&lines(list), windows).unwrap().escape;
        assert_eq!(escape(&[], false), '\\');
        assert_eq!(escape(&[], true), '|');
        assert_eq!(escape(&["#escape = ^", "x"], true), '^');
        let only_escape = IgnoreFile::parse(&lines(&["#escape=^", "// c"]), false).unwrap();
        assert!(!only_escape.has_user_patterns());
    }

    #[test]
    fn foreign_blocks_are_refused() {
        for file in [
            vec![BEGIN, "/a"],
            vec![END, BEGIN],
            vec![BEGIN, "/a", END, BEGIN, "/b", END],
            vec![BEGIN, "/a", "/a/b", END],
            vec![BEGIN, "(?d)/a", END],
            vec![BEGIN, "/a*", END],
            vec![BEGIN, END],
            vec!["// avoska-desktop: selection begin", "/a", END],
        ] {
            assert_eq!(IgnoreFile::parse(&lines(&file), false), Err(Tampered), "{file:?}");
        }
    }

    #[test]
    fn inexpressible_paths() {
        assert!(is_expressible("a b/ c", '\\'));
        assert!(is_expressible("back\\slash", '\\'));
        assert!(!is_expressible("back\\slash", '|'));
        assert!(!is_expressible("a/trailing ", '\\'));
        assert!(!is_expressible("new\nline", '\\'));
    }
}
