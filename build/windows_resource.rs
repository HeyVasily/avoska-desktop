//! The name and the icon of the program for Windows, where the Task Manager and the settings show
//! them in the list of what starts at login. The linker of MSVC takes such a file as it is.

const LANGUAGE: u16 = 0x0409;
const UNICODE: u16 = 0x04b0;

/// A resource file with the icon, which is a PNG with sides of 128 pixels, and the version.
pub fn resource(name: &str, version: [u16; 3], icon: &[u8]) -> Vec<u8> {
    let mut group = Vec::new();
    // One icon; its size, planes and bits; the length and the number of its resource.
    words(&mut group, &[0, 1, 1, 128 | 128 << 8, 0, 1, 32]);
    group.extend((icon.len() as u32).to_le_bytes());
    words(&mut group, &[1]);

    // The file begins with an empty entry.
    let mut file = entry(0, 0, &[]);
    file.extend(entry(3, 1, icon));
    file.extend(entry(14, 1, &group));
    file.extend(entry(16, 1, &version_info(name, version)));
    file
}

fn words(to: &mut Vec<u8>, words: &[u16]) {
    to.extend(words.iter().flat_map(|it| it.to_le_bytes()));
}

fn align(to: &mut Vec<u8>) {
    to.resize(to.len().next_multiple_of(4), 0);
}

fn entry(kind: u16, number: u16, data: &[u8]) -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend((data.len() as u32).to_le_bytes());
    entry.extend(32u32.to_le_bytes());
    words(&mut entry, &[0xffff, kind, 0xffff, number]);
    // The version of the data, the flags, the language, and two more versions.
    words(&mut entry, &[0, 0, 0, if kind == 0 { 0 } else { LANGUAGE }, 0, 0, 0, 0]);
    entry.extend(data);
    align(&mut entry);
    entry
}

/// A block of the version: its length, the one of the value, whether that is text, the key, the
/// value and the blocks in it.
fn block(key: &str, value: &[u8], text: bool, inner: &[Vec<u8>]) -> Vec<u8> {
    let length = if text { value.len() / 2 } else { value.len() };
    let mut block = Vec::new();
    words(&mut block, &[0, length as u16, text.into()]);
    block.extend(wide(key));
    align(&mut block);
    block.extend(value);
    for inner in inner {
        align(&mut block);
        block.extend(inner);
    }
    let length = block.len() as u16;
    block[..2].copy_from_slice(&length.to_le_bytes());
    block
}

fn wide(text: &str) -> Vec<u8> {
    let mut wide = Vec::new();
    words(&mut wide, &text.encode_utf16().chain([0]).collect::<Vec<_>>());
    wide
}

fn version_info(name: &str, version: [u16; 3]) -> Vec<u8> {
    let [major, minor, patch] = version;
    let numbers = [minor, major, 0, patch];
    let mut fixed = Vec::new();
    // The mark and the version of this structure.
    words(&mut fixed, &[0x04bd, 0xfeef, 0, 1]);
    // The version of the file and of the product.
    words(&mut fixed, &numbers);
    words(&mut fixed, &numbers);
    // No flags; for Windows NT; an application; no date.
    words(&mut fixed, &[0x3f, 0, 0, 0, 4, 4, 1, 0, 0, 0, 0, 0, 0, 0]);

    let version = format!("{major}.{minor}.{patch}");
    let texts = [
        ("FileDescription", name),
        ("FileVersion", &version),
        ("ProductName", name),
        ("ProductVersion", &version),
    ];
    let texts = texts.map(|(key, value)| block(key, &wide(value), true, &[]));
    let table = block(&format!("{LANGUAGE:04x}{UNICODE:04x}"), &[], true, &texts);
    let mut translation = Vec::new();
    words(&mut translation, &[LANGUAGE, UNICODE]);
    let translation = block("Translation", &translation, false, &[]);
    let inner = [
        block("StringFileInfo", &[], true, &[table]),
        block("VarFileInfo", &[], true, &[translation]),
    ];
    block("VS_VERSION_INFO", &fixed, false, &inner)
}
