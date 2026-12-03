//! Text, drawn with the platform font into bitmaps.

use alloc::vec::Vec;

use wie_backend::{
    Font,
    canvas::{ArgbPixel, Canvas, Clip, Color, Image, ImageBufferCanvas, TextAlignment, VecImageBuffer, string_width},
};
use wie_core_arm::ArmCore;
use wie_util::Result;

use crate::encoding::decode;

use super::bitmap::{Dib, Rect};

pub const FONT_LARGE: u32 = 0x8002;

/// The point size and the line's ascent and descent of a font.
pub fn metrics(font: u32) -> (f32, i32, i32) {
    // The platform font is drawn on a 16-pixel grid at 12 points and a 12-pixel one at 9.
    if font == FONT_LARGE { (12.0, 14, 2) } else { (9.0, 10, 2) }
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
    let white = Color {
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
    canvas.draw_text(font, &decode(text), 0, 0, size, TextAlignment::Left, white, whole);
    let glyphs = canvas.into_inner();

    let mut rows = dib.rows(core, area.y, area.height)?;
    let ink = rows.dib.components(color, &[]);
    let mut line: Vec<Color> = alloc::vec![Color { a: 0, r: 0, g: 0, b: 0 }; area.width as usize];
    for row in area.y..area.y + area.height {
        glyphs.get_pixels(area.x - x, row - y, &mut line);
        for (column, pixel) in line.iter().enumerate() {
            // The glyph is white on clear: its red level is how much of the pixel the ink covers.
            let coverage = if pixel.a == 0 { 0 } else { pixel.r as u32 };
            let at = area.x + column as i32;
            if coverage >= 224 {
                rows.set(at, row, color);
            } else if coverage >= 32 {
                let (red, green, blue) = rows.rgb(at, row);
                let mix = |ink: u8, paper: u8| ((ink as u32 * coverage + paper as u32 * (255 - coverage)) / 255) as u8;
                let blended = rows.native(mix(ink.0, red), mix(ink.1, green), mix(ink.2, blue));
                rows.set(at, row, blended);
            }
        }
    }
    rows.store(core)
}
