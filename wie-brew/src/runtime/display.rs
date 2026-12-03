//! The display: text, rectangles and bitmap copies onto its destination bitmap, and showing
//! the screen bitmap.

use alloc::vec::Vec;

use bytemuck::{Pod, Zeroable};

use wie_backend::canvas::{ArgbPixel, VecImageBuffer};
use wie_core_arm::ArmCore;
use wie_util::{Result, read_generic, write_generic};

use super::{
    Brew, EBADPARM, Interface, SUCCESS, add_ref,
    bitmap::{self, Dib, ROP_COPY, Rect, rgb_components, unpack565},
    generic,
    memory::read_wide,
    release, text,
};

/// Words of the device record that point at the screen's pixels, and those that hold its width.
const DEVICE_PIXELS: [u32; 6] = [3, 4, 5, 8, 0x1a, 0x1b];
const DEVICE_WIDTH: [u32; 2] = [1, 0x18];
const DEVICE_SIZE: u32 = 0x80;

const COLOR_TEXT: usize = 1;
const COLOR_BACKGROUND: usize = 2;
const COLOR_LINE: usize = 3;
const COLORS: usize = 20;
const RGB_NONE: u32 = 0xffff_ffff;
const RGB_WHITE: u32 = 0xffff_ff00;

const RECT_FRAME: u32 = 0x1;
const RECT_FILL: u32 = 0x2;
const RECT_INVERT: u32 = 0x4;
const ALIGN_CENTER: u32 = 0x20;
const ALIGN_RIGHT: u32 = 0x40;
const ALIGN_MIDDLE: u32 = 0x200;
const ALIGN_BOTTOM: u32 = 0x400;
const TEXT_UNDERLINE: u32 = 0x2000;
const TEXT_INVERTED: u32 = 0x4000;
const TEXT_TRANSPARENT: u32 = 0x8000;

/// The display's record. Besides this platform's own fields it carries what modules that
/// draw straight to the screen look for inside a handset's display object, each kind of
/// handset at its own place: a pointer to a device record at 0x0c and 0x70, the screen's width
/// at 0x10 and 0x5c, and the screen bitmap at 0x60.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Display {
    vtable: u32,
    references: u32,
    pub destination: u32,
    device: u32,
    width: u32,
    clip: [i16; 4],
    reserved: [u32; 16],
    width_again: u32,
    screen: u32,
    padding: [u32; 3],
    device_again: u32,
    colors: [u32; COLORS],
}

impl Display {
    pub fn read(core: &ArmCore, display: u32) -> Result<Display> {
        read_generic(core, display)
    }

    pub fn clip(&self) -> Rect {
        Rect::new(self.clip[0] as i32, self.clip[1] as i32, self.clip[2] as i32, self.clip[3] as i32)
    }

    /// A colour value as a pixel of the destination.
    pub fn native(&self, rgb: u32) -> u32 {
        let (red, green, blue) = rgb_components(rgb);
        bitmap::pack565(red, green, blue)
    }
}

/// Creates the display and the screen bitmap it draws to.
pub fn create(core: &mut ArmCore, brew: &Brew) -> Result<u32> {
    // The handset's screen is the size the host's is when the module starts.
    let (width, height) = brew.screen_size();
    let screen = bitmap::create(core, brew, width, height)?;
    bitmap::fill(
        core,
        screen,
        Dib::read(core, screen)?.bounds(),
        Dib::read(core, screen)?.bounds(),
        0xffff,
        ROP_COPY,
    )?;
    let display = brew.new_object(core, Interface::Display, size_of::<Display>() as u32)?;
    let mut record = Display::read(core, display)?;
    record.destination = screen;
    // The device record: the screen's width at 0x04 and 0x60, and a pointer to its pixels
    // wherever one kind of handset or another kept it.
    let device = super::alloc(core, DEVICE_SIZE)?;
    let pixels = Dib::read(core, screen)?.pixels;
    for word in DEVICE_PIXELS {
        write_generic(core, device + word * 4, pixels)?;
    }
    for word in DEVICE_WIDTH {
        write_generic(core, device + word * 4, width)?;
    }
    record.device = device;
    record.device_again = device;
    record.width = width;
    record.width_again = width;
    record.screen = screen;
    record.clip = [0, 0, width as i16, height as i16];
    record.colors = [0; COLORS];
    for index in [COLOR_BACKGROUND, 4, 6, 10] {
        record.colors[index] = RGB_WHITE;
    }
    write_generic(core, display, record)?;
    brew.state.lock().screen = screen;
    Ok(display)
}

/// Shows the screen bitmap.
pub fn present(core: &ArmCore, brew: &Brew) -> Result<()> {
    let screen = brew.state.lock().screen;
    let dib = Dib::read(core, screen)?;
    let rows = dib.rows(core, 0, dib.height as i32)?;
    let mut pixels: Vec<u32> = Vec::with_capacity(dib.width as usize * dib.height as usize);
    for y in 0..dib.height as i32 {
        for x in 0..dib.width as i32 {
            let (red, green, blue) = unpack565(rows.get(x, y));
            pixels.push(0xff00_0000 | (red as u32) << 16 | (green as u32) << 8 | blue as u32);
        }
    }
    let image = VecImageBuffer::<ArgbPixel>::from_raw(dib.width as u32, dib.height as u32, pixels);
    brew.system.platform().screen().paint(&image);
    Ok(())
}

/// Draws the outline of a rectangle, one pixel wide.
pub fn frame(core: &mut ArmCore, bitmap: u32, clip: Rect, rect: Rect, color: u32) -> Result<()> {
    let Rect { x, y, width, height } = rect;
    if rect.is_empty() {
        return Ok(());
    }
    bitmap::fill(core, bitmap, Rect::new(x, y, width, 1), clip, color, ROP_COPY)?;
    bitmap::fill(core, bitmap, Rect::new(x, y + height - 1, width, 1), clip, color, ROP_COPY)?;
    bitmap::fill(core, bitmap, Rect::new(x, y, 1, height), clip, color, ROP_COPY)?;
    bitmap::fill(core, bitmap, Rect::new(x + width - 1, y, 1, height), clip, color, ROP_COPY)
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    core: &mut ArmCore,
    brew: &Brew,
    record: &Display,
    font: u32,
    string: u32,
    count: i32,
    x: i32,
    y: i32,
    background: u32,
    flags: u32,
) -> Result<u32> {
    let mut characters = read_wide(core, string)?;
    if count >= 0 {
        characters.truncate(count as usize);
    }
    tracing::debug!("text {:04x?}", &characters[..characters.len().min(24)]);
    let platform_font = brew.system.platform().font().clone();
    let (_, ascent, descent) = text::metrics(font);
    let (width, height) = (text::width(&platform_font, font, &characters), ascent + descent);

    let mut clip = record.clip();
    let (mut x, mut y) = (x, y);
    let mut area = Rect::new(x, y, width, height);
    if background != 0 {
        let rect = Rect::read(core, background)?;
        clip = clip.intersect(&rect);
        if flags & ALIGN_CENTER != 0 {
            x = rect.x + (rect.width - width) / 2;
        } else if flags & ALIGN_RIGHT != 0 {
            x = rect.x + rect.width - width;
        }
        if flags & ALIGN_MIDDLE != 0 {
            y = rect.y + (rect.height - height) / 2;
        } else if flags & ALIGN_BOTTOM != 0 {
            y = rect.y + rect.height - height;
        }
        area = if flags & RECT_FILL != 0 { rect } else { Rect::new(x, y, width, height) };
    }

    let (mut ink, mut paper) = (record.colors[COLOR_TEXT], record.colors[COLOR_BACKGROUND]);
    if flags & TEXT_INVERTED != 0 {
        (ink, paper) = (paper, ink);
    }
    if flags & TEXT_TRANSPARENT == 0 {
        bitmap::fill(core, record.destination, area, clip, record.native(paper), ROP_COPY)?;
    }
    text::draw(
        core,
        &platform_font,
        font,
        record.destination,
        clip,
        &characters,
        x,
        y,
        record.native(ink),
    )?;
    if flags & TEXT_UNDERLINE != 0 {
        bitmap::fill(
            core,
            record.destination,
            Rect::new(x, y + height - 1, width, 1),
            clip,
            record.native(ink),
            ROP_COPY,
        )?;
    }
    if background != 0 && flags & RECT_FRAME != 0 {
        frame(
            core,
            record.destination,
            record.clip(),
            Rect::read(core, background)?,
            record.native(record.colors[COLOR_LINE]),
        )?;
    }
    Ok(SUCCESS)
}

pub async fn call(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let display = core.read_param(0)?;
    let mut a: [u32; 8] = [
        core.read_param(1)?,
        core.read_param(2)?,
        core.read_param(3)?,
        core.read_param(4).unwrap_or(0),
        core.read_param(5).unwrap_or(0),
        core.read_param(6).unwrap_or(0),
        core.read_param(7).unwrap_or(0),
        core.read_param(8).unwrap_or(0),
    ];
    let mut record = Display::read(core, display)?;
    let font = brew.system.platform().font().clone();
    match method {
        0 => add_ref(core, display),
        1 => release(core, display),
        2 => {
            tracing::debug!("IDisplay::GetFontMetrics({:#x}, {:#x}, {:#x})", a[0], a[1], a[2]);
            let (_, ascent, descent) = text::metrics(a[0]);
            if a[1] != 0 {
                write_generic(core, a[1], ascent)?;
            }
            if a[2] != 0 {
                write_generic(core, a[2], descent)?;
            }
            Ok((ascent + descent) as u32)
        }
        3 => {
            let mut characters = read_wide(core, a[1])?;
            if (a[2] as i32) >= 0 {
                characters.truncate(a[2] as usize);
            }
            tracing::debug!(
                "IDisplay::MeasureTextEx({:#x}, {:#x}, {}, {}, {:#x})",
                a[0],
                a[1],
                a[2] as i32,
                a[3] as i32,
                a[4]
            );
            let limit = if (a[3] as i32) < 0 { i32::MAX } else { a[3] as i32 };
            let (fits, width) = text::fit(&font, a[0], &characters, limit);
            if a[4] != 0 {
                write_generic(core, a[4], fits as u32)?;
            }
            Ok(width as u32)
        }
        4 => {
            tracing::debug!(
                "IDisplay::DrawText({:#x}, {:#x}, {}, {}, {}, {:#x}, {:#x})",
                a[0],
                a[1],
                a[2] as i32,
                a[3] as i32,
                a[4] as i32,
                a[5],
                a[6]
            );
            draw_text(core, brew, &record, a[0], a[1], a[2] as i32, a[3] as i32, a[4] as i32, a[5], a[6])
        }
        5 => {
            // No rectangle means the whole destination, and no fill colour the background.
            let rect = if a[0] == 0 {
                Dib::read(core, record.destination)?.bounds()
            } else {
                Rect::read(core, a[0])?
            };
            if a[3] & RECT_FILL != 0 && a[2] == RGB_NONE {
                a[2] = record.colors[COLOR_BACKGROUND];
            }
            tracing::debug!("IDisplay::DrawRect({rect:?}, {:#x}, {:#x}, {:#x})", a[1], a[2], a[3]);
            if a[3] & RECT_FILL != 0 && a[2] != RGB_NONE {
                bitmap::fill(core, record.destination, rect, record.clip(), record.native(a[2]), ROP_COPY)?;
            }
            if a[3] & RECT_INVERT != 0 {
                bitmap::fill(core, record.destination, rect, record.clip(), 0xffff, bitmap::ROP_XOR)?;
            }
            if a[3] & RECT_FRAME != 0 && a[1] != RGB_NONE {
                frame(core, record.destination, record.clip(), rect, record.native(a[1]))?;
            }
            Ok(0)
        }
        6 => {
            let (x, y, width, height) = (a[0] as i32, a[1] as i32, a[2] as i32, a[3] as i32);
            let (source, sx, sy, rop) = (a[4], a[5] as i32, a[6] as i32, a[7] & 0xff);
            tracing::debug!("IDisplay::BitBlt({x}, {y}, {width}, {height}, {source:#x}, {sx}, {sy}, {rop})");
            if brew.interface_of(core, source) != Some(Interface::Bitmap) {
                tracing::warn!("IDisplay::BitBlt from {source:#x}, which is not a bitmap");
                return Ok(0);
            }
            bitmap::blit(core, record.destination, record.clip(), x, y, width, height, source, sx, sy, rop)?;
            Ok(0)
        }
        7 => {
            tracing::debug!("IDisplay::Update({})", a[0]);
            present(core, brew)?;
            Ok(0)
        }
        8 => {
            tracing::debug!("IDisplay::SetAnnunciators({:#x}, {:#x})", a[0], a[1]);
            Ok(0)
        }
        9 => {
            tracing::debug!("IDisplay::Backlight({})", a[0]);
            Ok(0)
        }
        10 => {
            tracing::debug!("IDisplay::SetColor({}, {:#x})", a[0], a[1]);
            let index = (a[0] & 0xff) as usize;
            if index >= COLORS {
                return Ok(RGB_NONE);
            }
            let previous = record.colors[index];
            if a[1] != RGB_NONE {
                record.colors[index] = a[1];
                write_generic(core, display, record)?;
            }
            Ok(previous)
        }
        12 => {
            let rect = Rect::read(core, a[0])?;
            tracing::debug!("IDisplay::DrawFrame({rect:?}, {}, {:#x})", a[1], a[2]);
            if a[2] != RGB_NONE {
                bitmap::fill(core, record.destination, rect, record.clip(), record.native(a[2]), ROP_COPY)?;
            }
            if a[1] & 0xff != 0 {
                frame(core, record.destination, record.clip(), rect, 0)?;
                Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2).write(core, a[0])?;
            }
            Ok(SUCCESS)
        }
        13 => {
            tracing::debug!("IDisplay::CreateDIBitmap({:#x}, {}, {}, {})", a[0], a[1], a[2], a[3]);
            let depth = a[1] as u8;
            if !matches!(depth, 1 | 2 | 4 | 8 | 16 | 24 | 32) {
                return Ok(EBADPARM);
            }
            let created = bitmap::create_with(core, brew, a[2] & 0xffff, a[3] & 0xffff, depth, 0)?;
            write_generic(core, a[0], created)?;
            Ok(SUCCESS)
        }
        14 => {
            tracing::debug!("IDisplay::SetDestination({:#x})", a[0]);
            let target = if a[0] == 0 { brew.state.lock().screen } else { a[0] };
            let bounds = Dib::read(core, target)?.bounds();
            record.destination = target;
            record.clip = [0, 0, bounds.width as i16, bounds.height as i16];
            write_generic(core, display, record)?;
            Ok(SUCCESS)
        }
        15 => {
            tracing::debug!("IDisplay::GetDestination()");
            bitmap::add_reference(core, record.destination)?;
            Ok(record.destination)
        }
        16 => {
            tracing::debug!("IDisplay::GetDeviceBitmap({:#x})", a[0]);
            let screen = brew.state.lock().screen;
            bitmap::add_reference(core, screen)?;
            write_generic(core, a[0], screen)?;
            Ok(SUCCESS)
        }
        18 => {
            let bounds = Dib::read(core, record.destination)?.bounds();
            let clip = if a[0] == 0 { bounds } else { Rect::read(core, a[0])?.intersect(&bounds) };
            tracing::debug!("IDisplay::SetClipRect({clip:?})");
            record.clip = [clip.x as i16, clip.y as i16, clip.width as i16, clip.height as i16];
            write_generic(core, display, record)?;
            Ok(0)
        }
        19 => {
            tracing::debug!("IDisplay::GetClipRect({:#x})", a[0]);
            record.clip().write(core, a[0])?;
            Ok(0)
        }
        22 => Ok(1),
        _ => generic(core, brew, Interface::Display, method),
    }
}
