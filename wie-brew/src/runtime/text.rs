//! Text, drawn with the platform font into bitmaps.

use alloc::{string::String, vec::Vec};

use encoding_rs::EUC_KR;

use wie_backend::{
    Font,
    canvas::{ArgbPixel, Canvas, Clip, Color, Image, ImageBufferCanvas, TextAlignment, VecImageBuffer, string_width},
};
use wie_core_arm::ArmCore;
use wie_util::Result;

use super::bitmap::{Dib, Rect};

pub const FONT_LARGE: u32 = 0x8002;

/// The point size and the line's ascent and descent of a font.
pub fn metrics(font: u32) -> (f32, i32, i32) {
    // The platform font is drawn on a 16-pixel grid at 12 points and a 12-pixel one at 9.
    if font == FONT_LARGE { (12.0, 14, 2) } else { (9.0, 10, 2) }
}

/// The text a string of 16-bit units stands for. Modules hand over either real wide characters
/// or, as handsets with a Korean character set took them, the bytes of an EUC-KR string read two
/// at a time. The second is assumed when the bytes form such a string with no zero byte inside.
pub fn decode(units: &[u16]) -> String {
    let bytes: Vec<u8> = units.iter().flat_map(|x| x.to_le_bytes()).take_while(|&x| x != 0).collect();
    let whole = bytes.len() + 1 >= units.len() * 2;
    let mut packed = whole && units.iter().any(|x| x >> 8 != 0);
    let mut index = 0;
    while packed && index < bytes.len() {
        match bytes[index] {
            0x20..=0x7e | b'\n' | b'\r' | b'\t' => index += 1,
            0xa1..=0xfe if bytes.get(index + 1).is_some_and(|x| (0xa1..=0xfe).contains(x)) => index += 2,
            _ => packed = false,
        }
    }
    if packed {
        EUC_KR.decode(&bytes).0.into_owned()
    } else {
        String::from_utf16_lossy(units)
    }
}

/// The text of a byte string in the handset's character set.
pub fn decode_bytes(bytes: &[u8]) -> String {
    EUC_KR.decode(bytes).0.into_owned()
}

pub fn width(font: &Font, kind: u32, text: &[u16]) -> i32 {
    string_width(font, &decode(text), metrics(kind).0) as i32
}

/// How many leading characters of `text` fit in `limit` pixels, and their width.
pub fn fit(font: &Font, kind: u32, text: &[u16], limit: i32) -> (usize, i32) {
    let mut total = 0;
    for count in 1..=text.len() {
        let longer = width(font, kind, &text[..count]);
        if longer > limit {
            return (count - 1, total);
        }
        total = longer;
    }
    (text.len(), total)
}

/// Draws `text` with its top left corner at (x, y) of the bitmap.
#[allow(clippy::too_many_arguments)]
pub fn draw(core: &mut ArmCore, font: &Font, kind: u32, bitmap: u32, clip: Rect, text: &[u16], x: i32, y: i32, color: u32) -> Result<()> {
    let (size, ascent, descent) = metrics(kind);
    let (width, height) = (width(font, kind, text) + 2, ascent + descent + 2);
    let dib = Dib::read(core, bitmap)?;
    let area = Rect::new(x, y, width, height).intersect(&clip).intersect(&dib.bounds());
    if area.is_empty() {
        return Ok(());
    }

    let mut canvas = ImageBufferCanvas::new(VecImageBuffer::<ArgbPixel>::new(width as u32, height as u32));
    let ink = Color {
        a: 255,
        r: 255,
        g: 255,
        b: 255,
    };
    let whole = Clip {
        x: 0,
        y: 0,
        width: width as u32,
        height: height as u32,
    };
    canvas.draw_text(font, &decode(text), 0, 0, size, TextAlignment::Left, ink, whole);
    let glyphs = canvas.into_inner();

    let mut rows = dib.rows(core, area.y, area.height)?;
    let mut line: Vec<Color> = alloc::vec![Color { a: 0, r: 0, g: 0, b: 0 }; area.width as usize];
    for row in area.y..area.y + area.height {
        glyphs.get_pixels(area.x - x, row - y, &mut line);
        for (column, pixel) in line.iter().enumerate() {
            if pixel.a != 0 && pixel.r >= 128 {
                rows.set(area.x + column as i32, row, color);
            }
        }
    }
    rows.store(core)
}
