//! Text in fixed byte cells. The original player has its own bitmap fonts; glyphs here are drawn
//! from the platform font into the same cells.

use alloc::{collections::BTreeMap, vec, vec::Vec};

use wie_backend::{
    Font,
    canvas::{ArgbPixel, Canvas, Clip, Color, ImageBufferCanvas, TextAlignment, VecImageBuffer},
};

use crate::graphics::Graphics;

/// Cell width per byte and cell height, by style. Style 3 is style 2 at twice the size.
const CELL_WIDTH: [i32; 4] = [4, 6, 6, 6];
const CELL_HEIGHT: [i32; 4] = [6, 8, 12, 12];
/// The size the platform's pixel font draws at its own grid, and the rows a full-width glyph takes there.
const FONT_SIZE: f32 = 12.0;
const SOURCE_HEIGHT: i32 = 13;
/// Columns a byte of text takes at that size.
const SOURCE_BYTE_WIDTH: i32 = 7;

#[derive(Clone, Copy)]
pub struct TextStyle {
    pub style: u8,
    pub foreground: u8,
    pub background: u8,
    pub alignment: u8,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            style: 2,
            foreground: 3,
            background: 0,
            alignment: 0,
        }
    }
}

/// A glyph's ink: `width` by `height` booleans, row by row.
struct Glyph {
    width: i32,
    height: i32,
    ink: Vec<bool>,
}

pub struct TextRenderer {
    font: Font,
    cache: BTreeMap<(u8, u16), Glyph>,
}

/// The characters of `bytes` with how many bytes each takes: two-byte EUC-KR codes only in styles
/// 2 and 3.
fn characters(bytes: &[u8], style: u8) -> Vec<(u16, usize)> {
    let mut result = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte >= 0x80 && style >= 2 && index + 1 < bytes.len() {
            result.push(((byte as u16) << 8 | bytes[index + 1] as u16, 2));
            index += 2;
        } else {
            result.push((if byte >= 0x80 { 0 } else { byte as u16 }, 1));
            index += 1;
        }
    }
    result
}

impl TextRenderer {
    pub fn new(font: Font) -> Self {
        Self {
            font,
            cache: BTreeMap::new(),
        }
    }

    fn glyph(&mut self, style: u8, code: u16) -> &Glyph {
        let base_style = style.min(2) as usize;
        let font = &self.font;
        self.cache.entry((style.min(2), code)).or_insert_with(|| {
            let bytes = if code > 0xff { 2 } else { 1 };
            let width = CELL_WIDTH[base_style] * bytes - 1;
            let height = CELL_HEIGHT[base_style] - 1;
            let text = if code > 0xff {
                let pair = [(code >> 8) as u8, code as u8];
                let (decoded, _, _) = encoding_rs::EUC_KR.decode(&pair);
                decoded.into_owned()
            } else if (0x21..0x7f).contains(&code) {
                alloc::string::String::from(code as u8 as char)
            } else {
                alloc::string::String::new()
            };

            // Draw at the font's own size, then shrink into the cell keeping every stroke: a cell
            // pixel has ink when any pixel it covers has.
            let source_width = SOURCE_BYTE_WIDTH * bytes;
            let mut canvas = ImageBufferCanvas::new(VecImageBuffer::<ArgbPixel>::new(source_width as u32 + 2, SOURCE_HEIGHT as u32 + 2));
            let clip = Clip {
                x: 0,
                y: 0,
                width: source_width as u32 + 2,
                height: SOURCE_HEIGHT as u32 + 2,
            };
            if !text.is_empty() {
                let white = Color {
                    a: 0xff,
                    r: 0xff,
                    g: 0xff,
                    b: 0xff,
                };
                canvas.draw_text(font, &text, 0, 0, FONT_SIZE, TextAlignment::Left, white, clip);
            }
            let image = canvas.image();
            let source = |x: i32, y: i32| {
                let color = image.get_pixel(x, y);
                color.a >= 0x80 && color.g >= 0x80
            };
            let mut ink = vec![false; (width * height) as usize];
            for y in 0..height {
                let top = y * SOURCE_HEIGHT / height;
                let bottom = ((y + 1) * SOURCE_HEIGHT / height).max(top + 1);
                for x in 0..width {
                    // The font leaves its first column empty.
                    let left = 1 + x * source_width / width;
                    let right = (1 + (x + 1) * source_width / width).max(left + 1);
                    ink[(y * width + x) as usize] = (top..bottom).any(|sy| (left..right).any(|sx| source(sx, sy)));
                }
            }
            Glyph { width, height, ink }
        })
    }

    /// Draws `bytes` at `(x, y)`; `background` fills the text's cells with the background colour first.
    pub fn draw(&mut self, graphics: &mut Graphics, bytes: &[u8], x: i32, y: i32, style: TextStyle, background: bool) {
        if bytes.is_empty() {
            return;
        }
        let text_style = style.style & 3;
        let large = text_style == 3;
        let cell_width = CELL_WIDTH[text_style as usize];
        let cell_height = CELL_HEIGHT[text_style as usize];
        let length = bytes.len() as i32;
        let width = if large { 12 * length } else { cell_width * length };
        let start = match style.alignment {
            1 => {
                if large {
                    x - 6 * length
                } else {
                    x - width / 2
                }
            }
            2 => x - width,
            _ => x,
        };
        let saved = graphics.color();
        if background {
            graphics.set_color(style.background);
            if large {
                graphics.fill_rectangle(start - 1, y - 1, start + width, y + 24);
            } else {
                graphics.fill_rectangle(start - 1, y - 1, start + width - 1, y + cell_height - 1);
            }
        }
        graphics.set_color(style.foreground);

        let mut cursor = if large { start + 1 } else { start };
        let top = if large { y + 1 } else { y };
        for (code, size) in characters(bytes, text_style) {
            let glyph = self.glyph(text_style, code);
            for row in 0..glyph.height {
                for column in 0..glyph.width {
                    if !glyph.ink[(row * glyph.width + column) as usize] {
                        continue;
                    }
                    if large {
                        graphics.fill_rectangle(cursor + column * 2, top + row * 2, cursor + column * 2 + 1, top + row * 2 + 1);
                    } else {
                        graphics.fill_rectangle(cursor + column, top + row, cursor + column, top + row);
                    }
                }
            }
            cursor += if large { 12 } else { cell_width } * size as i32;
        }
        graphics.set_color(saved);
    }
}
