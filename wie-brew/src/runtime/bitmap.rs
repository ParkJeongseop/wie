//! Bitmaps. Every bitmap is a device-independent bitmap in guest memory, whose record a module
//! may read and whose pixels it may write directly; drawing reads the rows it touches from
//! there and writes them back.

use alloc::{vec, vec::Vec};

use bytemuck::{Pod, Zeroable};

use wie_backend::canvas::Image;
use wie_core_arm::ArmCore;
use wie_util::{ByteRead, ByteWrite, Result, read_generic, write_generic};

use super::{Brew, EBADPARM, ECLASSNOTSUPPORT, EUNSUPPORTED, Interface, SUCCESS, alloc, free, generic};

pub const ROP_OR: u32 = 0;
pub const ROP_XOR: u32 = 1;
pub const ROP_COPY: u32 = 2;
pub const ROP_NOT: u32 = 3;
/// The first name of the transparent copy, kept for modules built against it.
pub const ROP_OLD_MASK: u32 = 4;
pub const ROP_MERGENOT: u32 = 5;
pub const ROP_ANDNOT: u32 = 6;
pub const ROP_TRANSPARENT: u32 = 7;
pub const ROP_AND: u32 = 8;
pub const ROP_BLEND: u32 = 9;

/// Interface identifiers a bitmap answers to: itself and its record, in both numberings.
const IID_BITMAP: u32 = 0x0100_1021;
const IID_DIB: u32 = 0x0100_1045;
const IID_DIB_20: u32 = 0x0100_102c;

/// Pixel layouts of a 16-bit bitmap.
const SCHEME_555: u8 = 15;
const SCHEME_565: u8 = 16;
const SCHEME_888: u8 = 24;

/// The colour a transparent copy leaves out unless the bitmap names another: magenta.
pub const MAGENTA: u32 = 0xf81f;

/// The record of a bitmap, as modules see it, followed by the reference count.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Dib {
    vtable: u32,
    palette_map: u32,
    pub pixels: u32,
    pub palette: u32,
    pub transparent: u32,
    pub width: u16,
    pub height: u16,
    pub pitch: i16,
    pub palette_count: u16,
    pub depth: u8,
    pub scheme: u8,
    reserved: [u8; 6],
    references: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    pub fn intersect(&self, other: &Rect) -> Rect {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        Rect::new(x, y, (right - x).max(0), (bottom - y).max(0))
    }

    pub fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    /// Reads the four 16-bit fields of a guest rectangle.
    pub fn read(core: &ArmCore, address: u32) -> Result<Rect> {
        let raw: [i16; 4] = read_generic(core, address)?;
        Ok(Rect::new(raw[0] as i32, raw[1] as i32, raw[2] as i32, raw[3] as i32))
    }

    pub fn write(&self, core: &mut ArmCore, address: u32) -> Result<()> {
        write_generic(core, address, [self.x as i16, self.y as i16, self.width as i16, self.height as i16])
    }
}

/// Rows of a bitmap copied out of guest memory.
pub struct Rows {
    pub dib: Dib,
    first: i32,
    count: i32,
    stride: usize,
    data: Vec<u8>,
    palette: Vec<u32>,
}

/// Packs 8-bit components as a 16-bit 5-6-5 pixel.
pub fn pack565(red: u8, green: u8, blue: u8) -> u32 {
    ((red as u32 >> 3) << 11) | ((green as u32 >> 2) << 5) | (blue as u32 >> 3)
}

pub fn unpack565(value: u32) -> (u8, u8, u8) {
    let (red, green, blue) = ((value >> 11) & 0x1f, (value >> 5) & 0x3f, value & 0x1f);
    (
        (red << 3 | red >> 2) as u8,
        (green << 2 | green >> 4) as u8,
        (blue << 3 | blue >> 2) as u8,
    )
}

/// A colour value of the interfaces, `0xBBGGRR00`, as components.
pub fn rgb_components(rgb: u32) -> (u8, u8, u8) {
    ((rgb >> 8) as u8, (rgb >> 16) as u8, (rgb >> 24) as u8)
}

pub fn rgb_value(red: u8, green: u8, blue: u8) -> u32 {
    (red as u32) << 8 | (green as u32) << 16 | (blue as u32) << 24
}

impl Dib {
    pub fn read(core: &ArmCore, bitmap: u32) -> Result<Dib> {
        read_generic(core, bitmap)
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    fn stride(&self) -> usize {
        (self.width as usize * self.depth as usize).div_ceil(8)
    }

    /// Copies rows `first..first + count` out of guest memory.
    pub fn rows(&self, core: &ArmCore, first: i32, count: i32) -> Result<Rows> {
        let stride = self.stride();
        let mut data = vec![0u8; stride * count.max(0) as usize];
        if self.pitch as usize == stride {
            if !data.is_empty() {
                core.read_bytes(self.pixels.wrapping_add((first * self.pitch as i32) as u32), &mut data)?;
            }
        } else {
            for row in 0..count.max(0) {
                let address = self.pixels.wrapping_add(((first + row) * self.pitch as i32) as u32);
                core.read_bytes(address, &mut data[row as usize * stride..(row as usize + 1) * stride])?;
            }
        }
        let mut palette = Vec::new();
        if self.depth <= 8 && self.palette != 0 {
            for index in 0..self.palette_count.min(256) as u32 {
                palette.push(read_generic(core, self.palette + index * 4)?);
            }
        }
        Ok(Rows {
            dib: *self,
            first,
            count: count.max(0),
            stride,
            data,
            palette,
        })
    }

    pub fn native_color(&self, red: u8, green: u8, blue: u8, palette: &[u32]) -> u32 {
        match (self.depth, self.scheme) {
            (16, SCHEME_555) => ((red as u32 >> 3) << 10) | ((green as u32 >> 3) << 5) | (blue as u32 >> 3),
            (16, _) => pack565(red, green, blue),
            (24 | 32, _) => (red as u32) << 16 | (green as u32) << 8 | blue as u32,
            _ => {
                let distance = |entry: &u32| {
                    let (r, g, b) = ((entry >> 16) as u8, (entry >> 8) as u8, *entry as u8);
                    (r as i32 - red as i32).pow(2) + (g as i32 - green as i32).pow(2) + (b as i32 - blue as i32).pow(2)
                };
                palette.iter().enumerate().min_by_key(|x| distance(x.1)).map(|x| x.0 as u32).unwrap_or(0)
            }
        }
    }

    pub fn components(&self, native: u32, palette: &[u32]) -> (u8, u8, u8) {
        match (self.depth, self.scheme) {
            (16, SCHEME_555) => {
                let (red, green, blue) = ((native >> 10) & 0x1f, (native >> 5) & 0x1f, native & 0x1f);
                (
                    (red << 3 | red >> 2) as u8,
                    (green << 3 | green >> 2) as u8,
                    (blue << 3 | blue >> 2) as u8,
                )
            }
            (16, _) => unpack565(native),
            (24 | 32, _) => ((native >> 16) as u8, (native >> 8) as u8, native as u8),
            _ => {
                let entry = palette.get(native as usize).copied().unwrap_or(0);
                ((entry >> 16) as u8, (entry >> 8) as u8, entry as u8)
            }
        }
    }
}

impl Rows {
    pub fn get(&self, x: i32, y: i32) -> u32 {
        let row = &self.data[(y - self.first) as usize * self.stride..];
        let x = x as usize;
        match self.dib.depth {
            1 => (row[x / 8] >> (7 - x % 8)) as u32 & 1,
            2 => (row[x / 4] >> (6 - (x % 4) * 2)) as u32 & 3,
            4 => (row[x / 2] >> (4 - (x % 2) * 4)) as u32 & 15,
            8 => row[x] as u32,
            16 => u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]) as u32,
            24 => (row[x * 3 + 2] as u32) << 16 | (row[x * 3 + 1] as u32) << 8 | row[x * 3] as u32,
            32 => u32::from_le_bytes([row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]]) & 0xff_ffff,
            _ => 0,
        }
    }

    pub fn set(&mut self, x: i32, y: i32, value: u32) {
        let row = &mut self.data[(y - self.first) as usize * self.stride..];
        let x = x as usize;
        match self.dib.depth {
            1 => {
                let shift = 7 - x % 8;
                row[x / 8] = row[x / 8] & !(1 << shift) | ((value as u8 & 1) << shift);
            }
            2 => {
                let shift = 6 - (x % 4) * 2;
                row[x / 4] = row[x / 4] & !(3 << shift) | ((value as u8 & 3) << shift);
            }
            4 => {
                let shift = 4 - (x % 2) * 4;
                row[x / 2] = row[x / 2] & !(15 << shift) | ((value as u8 & 15) << shift);
            }
            8 => row[x] = value as u8,
            16 => row[x * 2..x * 2 + 2].copy_from_slice(&(value as u16).to_le_bytes()),
            24 => row[x * 3..x * 3 + 3].copy_from_slice(&value.to_le_bytes()[..3]),
            32 => row[x * 4..x * 4 + 4].copy_from_slice(&value.to_le_bytes()),
            _ => {}
        }
    }

    pub fn rgb(&self, x: i32, y: i32) -> (u8, u8, u8) {
        self.dib.components(self.get(x, y), &self.palette)
    }

    pub fn native(&self, red: u8, green: u8, blue: u8) -> u32 {
        self.dib.native_color(red, green, blue, &self.palette)
    }

    /// The value with every bit of a pixel set.
    fn mask(&self) -> u32 {
        match self.dib.depth {
            32 | 24 => 0xff_ffff,
            depth => (1u32 << depth) - 1,
        }
    }

    /// Combines `value` into the pixel at (x, y) the way a raster operation asks.
    pub fn combine(&mut self, x: i32, y: i32, value: u32, rop: u32) {
        let mask = self.mask();
        let result = match rop {
            ROP_OR => self.get(x, y) | value,
            ROP_XOR => self.get(x, y) ^ value,
            ROP_NOT => !value & mask,
            ROP_MERGENOT => self.get(x, y) | (!value & mask),
            ROP_ANDNOT => self.get(x, y) & !value,
            ROP_AND => self.get(x, y) & value,
            ROP_BLEND => {
                let (r1, g1, b1) = self.rgb(x, y);
                let (r2, g2, b2) = self.dib.components(value, &self.palette);
                self.native(
                    ((r1 as u16 + r2 as u16) / 2) as u8,
                    ((g1 as u16 + g2 as u16) / 2) as u8,
                    ((b1 as u16 + b2 as u16) / 2) as u8,
                )
            }
            _ => value,
        };
        self.set(x, y, result);
    }

    pub fn store(&self, core: &mut ArmCore) -> Result<()> {
        if self.data.is_empty() {
            return Ok(());
        }
        let dib = &self.dib;
        if dib.pitch as usize == self.stride {
            core.write_bytes(dib.pixels.wrapping_add((self.first * dib.pitch as i32) as u32), &self.data)
        } else {
            for row in 0..self.count {
                let address = dib.pixels.wrapping_add(((self.first + row) * dib.pitch as i32) as u32);
                core.write_bytes(address, &self.data[row as usize * self.stride..(row as usize + 1) * self.stride])?;
            }
            Ok(())
        }
    }
}

/// Creates a bitmap of the display's own format: 16 bits a pixel, 5-6-5.
pub fn create(core: &mut ArmCore, brew: &Brew, width: u32, height: u32) -> Result<u32> {
    create_with(core, brew, width, height, 16, 0)
}

pub fn create_with(core: &mut ArmCore, brew: &Brew, width: u32, height: u32, depth: u8, palette_count: u32) -> Result<u32> {
    // The pixels follow the record in one block: modules that probe a bitmap's layout look for
    // a pointer to memory next to the record.
    let pitch = ((width * depth as u32).div_ceil(8) + 3) & !3;
    let header = size_of::<Dib>() as u32;
    let bitmap = brew.new_object(core, Interface::Bitmap, header + pitch * height.max(1))?;
    let vtable: u32 = read_generic(core, bitmap)?;
    let pixels = bitmap + header;
    let palette = if depth <= 8 {
        alloc(core, palette_count.max(1 << depth) * 4)?
    } else {
        0
    };
    let dib = Dib {
        vtable,
        palette_map: 0,
        pixels,
        palette,
        transparent: if depth == 16 { MAGENTA } else { 0 },
        width: width as u16,
        height: height as u16,
        pitch: pitch as i16,
        palette_count: if depth <= 8 { palette_count.max(1 << depth) as u16 } else { 0 },
        depth,
        scheme: match depth {
            16 => SCHEME_565,
            24 | 32 => SCHEME_888,
            _ => 0,
        },
        reserved: [0; 6],
        references: 1,
    };
    write_generic(core, bitmap, dib)?;
    Ok(bitmap)
}

/// Creates a display-format bitmap holding a decoded image.
pub fn from_image(core: &mut ArmCore, brew: &Brew, image: &dyn Image) -> Result<u32> {
    let bitmap = create(core, brew, image.width(), image.height())?;
    let dib = Dib::read(core, bitmap)?;
    let mut rows = dib.rows(core, 0, 0)?;
    rows.count = dib.height as i32;
    rows.data = vec![0; rows.stride * dib.height as usize];
    for y in 0..dib.height as i32 {
        for x in 0..dib.width as i32 {
            let color = image.get_pixel(x, y);
            rows.set(x, y, pack565(color.r, color.g, color.b));
        }
    }
    rows.store(core)?;
    Ok(bitmap)
}

pub fn add_reference(core: &mut ArmCore, bitmap: u32) -> Result<u32> {
    let mut dib = Dib::read(core, bitmap)?;
    dib.references += 1;
    write_generic(core, bitmap, dib)?;
    Ok(dib.references)
}

pub fn release(core: &mut ArmCore, bitmap: u32) -> Result<u32> {
    let mut dib = Dib::read(core, bitmap)?;
    dib.references = dib.references.saturating_sub(1);
    write_generic(core, bitmap, dib)?;
    if dib.references == 0 {
        free(core, dib.palette)?;
        free(core, bitmap)?;
    }
    Ok(dib.references)
}

pub fn fill(core: &mut ArmCore, bitmap: u32, rect: Rect, clip: Rect, color: u32, rop: u32) -> Result<()> {
    let dib = Dib::read(core, bitmap)?;
    let area = rect.intersect(&clip).intersect(&dib.bounds());
    if area.is_empty() {
        return Ok(());
    }
    let mut rows = dib.rows(core, area.y, area.height)?;
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            if rop == ROP_COPY {
                rows.set(x, y, color);
            } else {
                rows.combine(x, y, color, rop);
            }
        }
    }
    rows.store(core)
}

/// Sets single pixels, each given in destination coordinates.
pub fn plot(core: &mut ArmCore, bitmap: u32, clip: Rect, points: &[(i32, i32)], color: u32, rop: u32) -> Result<()> {
    let dib = Dib::read(core, bitmap)?;
    let area = clip.intersect(&dib.bounds());
    let inside = points
        .iter()
        .filter(|(x, y)| *x >= area.x && *x < area.x + area.width && *y >= area.y && *y < area.y + area.height);
    let Some(top) = inside.clone().map(|x| x.1).min() else {
        return Ok(());
    };
    let bottom = inside.clone().map(|x| x.1).max().unwrap_or(top);
    let mut rows = dib.rows(core, top, bottom - top + 1)?;
    for (x, y) in inside {
        rows.combine(*x, *y, color, rop);
    }
    rows.store(core)
}

/// Paints horizontal runs of pixels, each a row with its first and last column.
pub fn spans(core: &mut ArmCore, bitmap: u32, clip: Rect, spans: &[(i32, i32, i32)], color: u32, rop: u32) -> Result<()> {
    let dib = Dib::read(core, bitmap)?;
    let area = clip.intersect(&dib.bounds());
    let (left, right) = (area.x, area.x + area.width - 1);
    let visible =
        |span: &&(i32, i32, i32)| span.0 >= area.y && span.0 < area.y + area.height && span.1.min(span.2) <= right && span.1.max(span.2) >= left;
    let Some(top) = spans.iter().filter(visible).map(|x| x.0).min() else {
        return Ok(());
    };
    let bottom = spans.iter().filter(visible).map(|x| x.0).max().unwrap_or(top);
    let mut rows = dib.rows(core, top, bottom - top + 1)?;
    for (y, first, last) in spans.iter().filter(visible) {
        for x in (*first).min(*last).max(left)..=(*first).max(*last).min(right) {
            if rop == ROP_COPY {
                rows.set(x, *y, color);
            } else {
                rows.combine(x, *y, color, rop);
            }
        }
    }
    rows.store(core)
}

/// Copies a rectangle of `source` to (x, y) of `destination`.
#[allow(clippy::too_many_arguments)]
pub fn blit(
    core: &mut ArmCore,
    destination: u32,
    clip: Rect,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    source: u32,
    sx: i32,
    sy: i32,
    rop: u32,
) -> Result<()> {
    let target = Dib::read(core, destination)?;
    let origin = Dib::read(core, source)?;

    // Clip the source side first, then the destination side, keeping the two in step.
    let from = Rect::new(sx, sy, width, height).intersect(&origin.bounds());
    let (x, y) = (x + from.x - sx, y + from.y - sy);
    let area = Rect::new(x, y, from.width, from.height).intersect(&clip).intersect(&target.bounds());
    if area.is_empty() {
        return Ok(());
    }
    let (sx, sy) = (from.x + area.x - x, from.y + area.y - y);

    let rop = if rop == ROP_OLD_MASK { ROP_TRANSPARENT } else { rop };
    let input = origin.rows(core, sy, area.height)?;
    let mut output = target.rows(core, area.y, area.height)?;
    let same = origin.depth == target.depth && origin.scheme == target.scheme && origin.depth > 8;
    for row in 0..area.height {
        for column in 0..area.width {
            let value = input.get(sx + column, sy + row);
            if rop == ROP_TRANSPARENT && value == origin.transparent {
                continue;
            }
            let value = if same {
                value
            } else {
                let (red, green, blue) = input.rgb(sx + column, sy + row);
                output.native(red, green, blue)
            };
            if rop == ROP_COPY || rop == ROP_TRANSPARENT {
                output.set(area.x + column, area.y + row, value);
            } else {
                output.combine(area.x + column, area.y + row, value, rop);
            }
        }
    }
    output.store(core)
}

pub async fn call(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let bitmap = core.read_param(0)?;
    let a: [u32; 9] = [
        core.read_param(1)?,
        core.read_param(2)?,
        core.read_param(3)?,
        core.read_param(4).unwrap_or(0),
        core.read_param(5).unwrap_or(0),
        core.read_param(6).unwrap_or(0),
        core.read_param(7).unwrap_or(0),
        core.read_param(8).unwrap_or(0),
        core.read_param(9).unwrap_or(0),
    ];
    let dib = Dib::read(core, bitmap)?;
    match method {
        0 => add_reference(core, bitmap),
        1 => release(core, bitmap),
        2 => {
            tracing::debug!("IBitmap::QueryInterface({bitmap:#x}, {:#x}, {:#x})", a[0], a[1]);
            if matches!(a[0], IID_BITMAP | IID_DIB | IID_DIB_20) {
                add_reference(core, bitmap)?;
                write_generic(core, a[1], bitmap)?;
                Ok(SUCCESS)
            } else {
                write_generic(core, a[1], 0u32)?;
                Ok(ECLASSNOTSUPPORT)
            }
        }
        3 => {
            let (red, green, blue) = rgb_components(a[0]);
            let palette = dib.rows(core, 0, 0)?.palette;
            Ok(dib.native_color(red, green, blue, &palette))
        }
        4 => {
            let palette = dib.rows(core, 0, 0)?.palette;
            let (red, green, blue) = dib.components(a[0], &palette);
            Ok(rgb_value(red, green, blue))
        }
        5 => {
            tracing::debug!("IBitmap::DrawPixel({bitmap:#x}, {}, {}, {:#x}, {})", a[0], a[1], a[2], a[3]);
            plot(core, bitmap, dib.bounds(), &[(a[0] as i32, a[1] as i32)], a[2], a[3] & 0xff)?;
            Ok(SUCCESS)
        }
        6 => {
            let (x, y) = (a[0] as i32, a[1] as i32);
            if x < 0 || y < 0 || x >= dib.width as i32 || y >= dib.height as i32 {
                return Ok(EBADPARM);
            }
            let value = dib.rows(core, y, 1)?.get(x, y);
            write_generic(core, a[2], value)?;
            Ok(SUCCESS)
        }
        7 => {
            tracing::debug!("IBitmap::SetPixels({bitmap:#x}, {}, {:#x}, {:#x}, {})", a[0], a[1], a[2], a[3]);
            let mut points = Vec::new();
            for index in 0..a[0] {
                let point: [i16; 2] = read_generic(core, a[1] + index * 4)?;
                points.push((point[0] as i32, point[1] as i32));
            }
            plot(core, bitmap, dib.bounds(), &points, a[2], a[3] & 0xff)?;
            Ok(SUCCESS)
        }
        8 => {
            tracing::debug!("IBitmap::DrawHScanline({bitmap:#x}, {}, {}, {}, {:#x}, {})", a[0], a[1], a[2], a[3], a[4]);
            let rect = Rect::new(a[1] as i32, a[0] as i32, a[2] as i32 - a[1] as i32 + 1, 1);
            fill(core, bitmap, rect, dib.bounds(), a[3], a[4] & 0xff)?;
            Ok(SUCCESS)
        }
        9 => {
            let rect = Rect::read(core, a[0])?;
            tracing::debug!("IBitmap::FillRect({bitmap:#x}, {rect:?}, {:#x}, {})", a[1], a[2]);
            fill(core, bitmap, rect, dib.bounds(), a[1], a[2] & 0xff)?;
            Ok(SUCCESS)
        }
        10 | 11 => {
            let (x, y, width, height) = (a[0] as i32, a[1] as i32, a[2] as i32, a[3] as i32);
            let (other, sx, sy, rop) = (a[4], a[5] as i32, a[6] as i32, a[7] & 0xff);
            tracing::debug!(
                "IBitmap::Blt{}({bitmap:#x}, {x}, {y}, {width}, {height}, {other:#x}, {sx}, {sy}, {rop})",
                if method == 10 { "In" } else { "Out" }
            );
            if brew.interface_of(core, other) != Some(Interface::Bitmap) {
                return Ok(EUNSUPPORTED);
            }
            let (destination, source) = if method == 10 { (bitmap, other) } else { (other, bitmap) };
            let bounds = Dib::read(core, destination)?.bounds();
            blit(core, destination, bounds, x, y, width, height, source, sx, sy, rop)?;
            Ok(SUCCESS)
        }
        12 => {
            tracing::debug!("IBitmap::GetInfo({bitmap:#x}, {:#x}, {})", a[0], a[1]);
            write_generic(core, a[0], [dib.width as u32, dib.height as u32, dib.depth as u32])?;
            Ok(SUCCESS)
        }
        13 => {
            tracing::debug!("IBitmap::CreateCompatibleBitmap({bitmap:#x}, {:#x}, {}, {})", a[0], a[1], a[2]);
            let created = create(core, brew, a[1] & 0xffff, a[2] & 0xffff)?;
            write_generic(core, a[0], created)?;
            Ok(SUCCESS)
        }
        14 => {
            tracing::debug!("IBitmap::SetTransparencyColor({bitmap:#x}, {:#x})", a[0]);
            let mut dib = dib;
            dib.transparent = a[0];
            write_generic(core, bitmap, dib)?;
            Ok(SUCCESS)
        }
        15 => {
            write_generic(core, a[0], dib.transparent)?;
            Ok(SUCCESS)
        }
        _ => generic(core, brew, Interface::Bitmap, method),
    }
}
