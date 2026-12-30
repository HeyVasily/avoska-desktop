//! The device ID as a QR code. Syncthing's own applications read exactly the text of the ID.

use qrcodegen::{QrCode, QrCodeEcc};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};

/// What the standard asks for on every side.
const MARGIN: i32 = 4;

/// Whether each module is dark, row by row, with the margin.
fn modules(id: &str) -> Vec<Vec<bool>> {
    let Ok(code) = QrCode::encode_text(id, QrCodeEcc::Medium) else { return Vec::new() };
    let range = || -MARGIN..code.size() + MARGIN;
    // Outside of the code every module is light.
    range().map(|y| range().map(|x| code.get_module(x, y)).collect()).collect()
}

/// One pixel for each module; the window enlarges it.
pub fn image(id: &str) -> Image {
    let modules = modules(id);
    let side = modules.len() as u32;
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(side, side);
    for (pixel, dark) in pixels.make_mut_slice().iter_mut().zip(modules.iter().flatten()) {
        let grey = if *dark { 0 } else { 255 };
        *pixel = Rgb8Pixel::new(grey, grey, grey);
    }
    Image::from_rgb8(pixels)
}

#[cfg(test)]
mod tests {
    use super::{MARGIN, modules};

    /// The ID from the documentation of Syncthing. An independent decoder, zbar, has read it from
    /// these rows.
    const ID: &str = "MFZWI3D-BONSGYC-YLTMRWG-C43ENR5-QXGZDMM-FZWI3DP-BONSGYY-LTMRWAD";
    const ROWS: [u64; 33] = [
        0x1fd31d87f,
        0x105de4e41,
        0x1752adf5d,
        0x175d3c15d,
        0x175bd5b5d,
        0x10430e441,
        0x1fd55557f,
        0x001d3ed00,
        0x0d6070e5f,
        0x1907dadb4,
        0x03cda7764,
        0x080a3eecf,
        0x1dd1645d7,
        0x0e8ed7f00,
        0x0e5d179ca,
        0x1bac2a687,
        0x0ad9f2392,
        0x190bfc5e7,
        0x0d6ccbf42,
        0x13b1c04e4,
        0x1ccb290e7,
        0x011d889b9,
        0x17d06f904,
        0x0e2699649,
        0x1479e41fa,
        0x00141231d,
        0x1fde5db59,
        0x104522b11,
        0x175a489fc,
        0x17474844c,
        0x175098c41,
        0x1052b9b17,
        0x1fcecfd95,
    ];

    #[test]
    fn the_code_of_an_id_can_be_read_by_others() {
        let modules = modules(ID);
        let margin = MARGIN as usize;
        let side = ROWS.len() + 2 * margin;
        assert!(modules.len() == side && modules.iter().all(|row| row.len() == side));
        let number = |row: &Vec<bool>| row.iter().fold(0, |sum, it| sum << 1 | u64::from(*it));
        for (at, row) in modules.iter().enumerate() {
            let expected = at.checked_sub(margin).and_then(|at| ROWS.get(at)).copied();
            assert_eq!(number(row), expected.unwrap_or(0) << margin, "row {at}");
        }
    }
}
