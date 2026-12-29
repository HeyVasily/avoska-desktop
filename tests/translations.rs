//! Every text of the window has a Russian translation, and there is none that nothing uses.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The first string literal in the text and what comes after it.
fn literal(text: &str) -> Option<(String, &str)> {
    let start = text.find('"')? + 1;
    let mut value = String::new();
    let mut chars = text[start..].char_indices();
    while let Some((at, char)) = chars.next() {
        match char {
            '"' => return Some((value, &text[start + at + 1..])),
            '\\' => value.push(chars.next()?.1),
            _ => value.push(char),
        }
    }
    None
}

/// The texts in the source as (singular, plural).
fn used() -> BTreeSet<(String, String)> {
    let mut used = BTreeSet::new();
    for file in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("ui")).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|it| it != "slint") {
            continue;
        }
        let source = std::fs::read_to_string(path).unwrap();
        for call in source.split("@tr(").skip(1) {
            let (text, rest) = literal(call).unwrap();
            let plural = match rest.trim_start().strip_prefix('|') {
                Some(rest) => literal(rest).unwrap().0,
                None => String::new(),
            };
            used.insert((text, plural));
        }
    }
    used
}

/// The entries of the catalogue as (singular, plural) with their translations.
fn translated() -> BTreeMap<(String, String), Vec<String>> {
    let path = "translations/ru/LC_MESSAGES/avoska-desktop.po";
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    let catalogue = std::fs::read_to_string(file).unwrap();
    let mut entries = BTreeMap::new();
    // The first entry is the header.
    for entry in catalogue.split("\n\n").skip(1) {
        let (mut text, mut plural, mut translations) = Default::default();
        for line in entry.lines().filter(|line| !line.starts_with('#')) {
            let value = literal(line).unwrap().0;
            match line.split_once(' ').unwrap().0 {
                "msgid" => text = value,
                "msgid_plural" => plural = value,
                _ => Vec::push(&mut translations, value),
            }
        }
        assert!(entries.insert((text, plural), translations).is_none(), "twice: {entry}");
    }
    entries
}

fn placeholders(text: &str) -> Vec<&str> {
    let mut found: Vec<_> =
        text.split('{').skip(1).map(|it| it.split_once('}').unwrap().0).collect();
    found.sort_unstable();
    found
}

#[test]
fn every_text_has_a_russian_translation() {
    let (used, translated) = (used(), translated());
    assert!(used.len() > 100, "the texts were not found");
    let known: BTreeSet<_> = translated.keys().cloned().collect();
    let missing: Vec<_> = used.difference(&known).collect();
    let unused: Vec<_> = known.difference(&used).collect();
    assert!(missing.is_empty() && unused.is_empty(), "missing {missing:?}, unused {unused:?}");
    for ((text, plural), translations) in &translated {
        assert_eq!(translations.len(), if plural.is_empty() { 1 } else { 3 }, "{text}");
        for translation in translations {
            assert!(!translation.is_empty(), "{text}");
            assert_eq!(placeholders(translation), placeholders(text), "{text}");
        }
    }
}
