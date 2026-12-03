//! The 2D graphics interface: points, lines and outlined or filled shapes drawn onto the
//! display's destination bitmap.

use alloc::vec::Vec;

use bytemuck::{Pod, Zeroable};

use wie_core_arm::ArmCore;
use wie_util::{Result, read_generic, write_generic};

use super::{
    Brew, Interface, SUCCESS, add_ref,
    bitmap::{self, Dib, ROP_COPY, ROP_XOR, Rect, pack565, rgb_value},
    display::{self, Display},
    generic, release,
};

const CLIP_RECT: u8 = 1;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Graphics {
    vtable: u32,
    references: u32,
    destination: u32,
    background: [u8; 4],
    color: [u8; 4],
    fill_color: [u8; 4],
    fill: u8,
    point_size: u8,
    paint_mode: u8,
    initialized: u8,
    translate: [i16; 2],
    viewport: [i16; 4],
    clip: [i16; 4],
    stroke: u8,
    hint: u8,
    padding: [u8; 2],
}

/// A horizontal run of pixels: row, first and last column.
type Span = (i32, i32, i32);

fn line(spans: &mut Vec<Span>, x0: i32, y0: i32, x1: i32, y1: i32) {
    let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
    let (step_x, step_y) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
    let (mut x, mut y, mut error) = (x0, y0, dx + dy);
    // Lines far outside any bitmap are not worth walking pixel by pixel.
    if dx > 4096 || dy < -4096 {
        return;
    }
    loop {
        spans.push((y, x, x));
        if x == x1 && y == y1 {
            return;
        }
        let doubled = 2 * error;
        if doubled >= dy {
            error += dy;
            x += step_x;
        }
        if doubled <= dx {
            error += dx;
            y += step_y;
        }
    }
}

/// The closed outline through `points`.
fn outline(spans: &mut Vec<Span>, points: &[(i32, i32)], closed: bool) {
    for pair in points.windows(2) {
        line(spans, pair[0].0, pair[0].1, pair[1].0, pair[1].1);
    }
    if closed && points.len() > 2 {
        let (first, last) = (points[0], points[points.len() - 1]);
        line(spans, last.0, last.1, first.0, first.1);
    }
}

/// The inside of the polygon through `points`, by the even-odd rule.
fn polygon(spans: &mut Vec<Span>, points: &[(i32, i32)]) {
    let Some(top) = points.iter().map(|x| x.1).min() else { return };
    let bottom = points.iter().map(|x| x.1).max().unwrap_or(top);
    for y in top.max(-4096)..=bottom.min(4096) {
        let mut crossings: Vec<i32> = Vec::new();
        for index in 0..points.len() {
            let (a, b) = (points[index], points[(index + 1) % points.len()]);
            if (a.1 <= y) != (b.1 <= y) {
                crossings.push(a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1));
            }
        }
        crossings.sort_unstable();
        for pair in crossings.chunks_exact(2) {
            spans.push((y, pair[0], pair[1]));
        }
    }
}

/// Sine of an angle in degrees, by its series.
fn sine(degrees: i32) -> f64 {
    let degrees = degrees.rem_euclid(360);
    let (sign, degrees) = if degrees >= 180 { (-1.0, degrees - 180) } else { (1.0, degrees) };
    let degrees = if degrees > 90 { 180 - degrees } else { degrees };
    let x = degrees as f64 * core::f64::consts::PI / 180.0;
    let square = x * x;
    sign * x * (1.0 - square / 6.0 * (1.0 - square / 20.0 * (1.0 - square / 42.0 * (1.0 - square / 72.0))))
}

fn cosine(degrees: i32) -> f64 {
    sine(degrees + 90)
}

/// Points along an elliptical arc, a degree or so apart. Angles run counterclockwise from the
/// positive x axis.
fn arc_points(cx: i32, cy: i32, rx: i32, ry: i32, start: i32, sweep: i32) -> Vec<(i32, i32)> {
    let sweep = sweep.clamp(-360, 360);
    let steps = sweep.abs().max(1);
    (0..=steps)
        .map(|step| {
            let angle = start + sweep * step / steps;
            let (x, y) = (cx as f64 + rx as f64 * cosine(angle), cy as f64 - ry as f64 * sine(angle));
            (
                (x + if x < 0.0 { -0.5 } else { 0.5 }) as i32,
                (y + if y < 0.0 { -0.5 } else { 0.5 }) as i32,
            )
        })
        .collect()
}

impl Graphics {
    fn native(color: [u8; 4]) -> u32 {
        pack565(color[0], color[1], color[2])
    }

    /// Paints an outline and, in fill mode, the inside first.
    fn paint(&self, core: &mut ArmCore, brew: &Brew, inside: &[Span], edge: &[Span]) -> Result<()> {
        let display = Display::read(core, brew.state.lock().display)?;
        let target = if self.destination != 0 { self.destination } else { display.destination };
        let mut clip = Dib::read(core, target)?.bounds();
        if self.viewport[2] > 0 {
            clip = clip.intersect(&Rect::new(
                self.viewport[0] as i32,
                self.viewport[1] as i32,
                self.viewport[2] as i32,
                self.viewport[3] as i32,
            ));
        }
        if self.clip[2] > 0 {
            clip = clip.intersect(&Rect::new(
                self.clip[0] as i32,
                self.clip[1] as i32,
                self.clip[2] as i32,
                self.clip[3] as i32,
            ));
        }
        let rop = if self.paint_mode == 1 { ROP_XOR } else { ROP_COPY };
        let (dx, dy) = (self.translate[0] as i32, self.translate[1] as i32);
        let moved = |spans: &[Span]| spans.iter().map(|x| (x.0 + dy, x.1 + dx, x.2 + dx)).collect::<Vec<_>>();
        if self.fill != 0 && !inside.is_empty() {
            bitmap::spans(core, target, clip, &moved(inside), Self::native(self.fill_color), rop)?;
        }
        bitmap::spans(core, target, clip, &moved(edge), Self::native(self.color), rop)
    }
}

fn points(core: &ArmCore, address: u32, count: u32) -> Result<Vec<(i32, i32)>> {
    (0..count.min(1024))
        .map(|index| {
            let point: [i16; 2] = read_generic(core, address + index * 4)?;
            Ok((point[0] as i32, point[1] as i32))
        })
        .collect()
}

pub async fn call(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let a: [u32; 6] = [
        core.read_param(1)?,
        core.read_param(2)?,
        core.read_param(3)?,
        core.read_param(4).unwrap_or(0),
        core.read_param(5).unwrap_or(0),
        core.read_param(6).unwrap_or(0),
    ];
    let mut record: Graphics = read_generic(core, object)?;
    if record.initialized == 0 {
        record.initialized = 1;
        record.background = [255, 255, 255, 0];
        record.point_size = 1;
        write_generic(core, object, record)?;
    }
    let name = Interface::Graphics.methods().get(method as usize).copied().unwrap_or("?");
    let shape: [i16; 6] = if matches!(method, 20..=27 | 30) && a[0] != 0 {
        let mut shape = [0i16; 6];
        let words = match method {
            20 => 2,
            23 => 3,
            24 | 25 => 5,
            27 => 6,
            _ => 4,
        };
        for (index, value) in shape.iter_mut().enumerate().take(words) {
            *value = read_generic(core, a[0] + index as u32 * 2)?;
        }
        shape
    } else {
        [0; 6]
    };
    let s = shape.map(|x| x as i32);
    if method >= 20 {
        tracing::debug!("IGraphics::{name}({shape:?}, {:#x}, {:#x})", a[1], a[2]);
    }
    let (mut inside, mut edge): (Vec<Span>, Vec<Span>) = (Vec::new(), Vec::new());
    match method {
        0 => return add_ref(core, object),
        1 => return release(core, object),
        2 | 4 | 8 => {
            let color = [a[0] as u8, a[1] as u8, a[2] as u8, a[3] as u8];
            tracing::debug!("IGraphics::{name}({color:?})");
            let previous = match method {
                2 => core::mem::replace(&mut record.background, color),
                4 => core::mem::replace(&mut record.color, color),
                _ => core::mem::replace(&mut record.fill_color, color),
            };
            write_generic(core, object, record)?;
            return Ok(rgb_value(previous[0], previous[1], previous[2]));
        }
        3 | 5 | 9 => {
            let color = match method {
                3 => record.background,
                5 => record.color,
                _ => record.fill_color,
            };
            for (index, pointer) in a.iter().take(if method == 3 { 3 } else { 4 }).enumerate() {
                if *pointer != 0 {
                    write_generic(core, *pointer, color[index])?;
                }
            }
            return Ok(0);
        }
        6 => {
            tracing::debug!("IGraphics::SetFillMode({})", a[0] & 0xff);
            let previous = record.fill;
            record.fill = (a[0] & 0xff != 0) as u8;
            write_generic(core, object, record)?;
            return Ok(previous as u32);
        }
        7 => return Ok(record.fill as u32),
        10 => {
            let previous = record.point_size;
            record.point_size = (a[0] as u8).max(1);
            write_generic(core, object, record)?;
            return Ok(previous as u32);
        }
        11 => return Ok(record.point_size as u32),
        12 => {
            tracing::debug!("IGraphics::SetClip({:#x}, {})", a[0], a[1]);
            record.clip = [0; 4];
            if a[0] != 0 {
                let kind: u8 = read_generic(core, a[0])?;
                if kind == CLIP_RECT {
                    record.clip = read_generic(core, a[0] + 4)?;
                }
            }
            write_generic(core, object, record)?;
            return Ok(1);
        }
        14 => {
            tracing::debug!("IGraphics::SetViewport({:#x}, {})", a[0], a[1]);
            record.viewport = if a[0] != 0 { read_generic(core, a[0])? } else { [0; 4] };
            write_generic(core, object, record)?;
            return Ok(1);
        }
        15 => {
            let display = Display::read(core, brew.state.lock().display)?;
            let bounds = Dib::read(core, display.destination)?.bounds();
            let viewport = if record.viewport[2] > 0 {
                record.viewport
            } else {
                [0, 0, bounds.width as i16, bounds.height as i16]
            };
            if a[0] != 0 {
                write_generic(core, a[0], viewport)?;
            }
            if a[1] != 0 {
                write_generic(core, a[1], 0u8)?;
            }
            return Ok(1);
        }
        16 => {
            tracing::debug!("IGraphics::ClearViewport()");
            let mut cleared = record;
            cleared.fill = 1;
            cleared.fill_color = record.background;
            cleared.color = record.background;
            cleared.translate = [0, 0];
            cleared.paint_mode = 0;
            let area: Vec<Span> = (0..4096).map(|y| (y, 0, 4096)).collect();
            cleared.paint(core, brew, &area, &[])?;
            return Ok(0);
        }
        17 => {
            let previous = record.paint_mode;
            record.paint_mode = a[0] as u8 & 1;
            write_generic(core, object, record)?;
            return Ok(previous as u32);
        }
        18 => return Ok(record.paint_mode as u32),
        19 => return Ok(16),
        20 => {
            let size = record.point_size as i32;
            let offset = size / 2;
            for row in 0..size {
                edge.push((s[1] - offset + row, s[0] - offset, s[0] - offset + size - 1));
            }
        }
        21 => line(&mut edge, s[0], s[1], s[2], s[3]),
        22 | 30 => {
            let corners = [
                (s[0], s[1]),
                (s[0] + s[2] - 1, s[1]),
                (s[0] + s[2] - 1, s[1] + s[3] - 1),
                (s[0], s[1] + s[3] - 1),
            ];
            if s[2] > 0 && s[3] > 0 {
                inside.extend((s[1]..s[1] + s[3]).map(|y| (y, s[0], s[0] + s[2] - 1)));
                if method == 22 {
                    outline(&mut edge, &corners, true);
                }
            }
            if method == 30 {
                let mut cleared = record;
                cleared.fill = 1;
                cleared.fill_color = record.background;
                cleared.paint(core, brew, &inside, &[])?;
                return Ok(SUCCESS);
            }
        }
        23 | 26 => {
            let (rx, ry) = if method == 23 { (s[2], s[2]) } else { (s[2], s[3]) };
            let ring = arc_points(s[0], s[1], rx, ry, 0, 360);
            polygon(&mut inside, &ring);
            outline(&mut edge, &ring, true);
        }
        24 => outline(&mut edge, &arc_points(s[0], s[1], s[2], s[2], s[3], s[4]), false),
        25 => {
            let mut ring = arc_points(s[0], s[1], s[2], s[2], s[3], s[4]);
            ring.push((s[0], s[1]));
            polygon(&mut inside, &ring);
            outline(&mut edge, &ring, true);
        }
        27 => {
            let corners = [(s[0], s[1]), (s[2], s[3]), (s[4], s[5])];
            polygon(&mut inside, &corners);
            outline(&mut edge, &corners, true);
        }
        28 | 29 => {
            let count: i16 = read_generic(core, a[0])?;
            let address: u32 = read_generic(core, a[0] + 4)?;
            let corners = points(core, address, count.max(0) as u32)?;
            if method == 28 {
                polygon(&mut inside, &corners);
            }
            outline(&mut edge, &corners, method == 28);
        }
        31 => return Ok(1),
        32 => {
            tracing::debug!("IGraphics::Update()");
            display::present(core, brew)?;
            return Ok(0);
        }
        33 => {
            tracing::debug!("IGraphics::Translate({}, {})", a[0] as i16, a[1] as i16);
            record.translate = [
                record.translate[0].wrapping_add(a[0] as i16),
                record.translate[1].wrapping_add(a[1] as i16),
            ];
            write_generic(core, object, record)?;
            return Ok(0);
        }
        36 => {
            record.hint = a[0] as u8;
            write_generic(core, object, record)?;
            return Ok(0);
        }
        37 => return Ok(record.hint as u32),
        38 => {
            tracing::debug!("IGraphics::SetDestination({:#x})", a[0]);
            record.destination = a[0];
            write_generic(core, object, record)?;
            return Ok(SUCCESS);
        }
        40 => {
            let previous = record.stroke;
            record.stroke = a[0] as u8;
            write_generic(core, object, record)?;
            return Ok(previous as u32);
        }
        41 => return Ok(record.stroke as u32),
        42 => {
            let rect = Rect::read(core, a[0])?;
            let ring = arc_points(
                rect.x + rect.width / 2,
                rect.y + rect.height / 2,
                rect.width / 2,
                rect.height / 2,
                a[1] as i16 as i32,
                a[2] as i16 as i32,
            );
            outline(&mut edge, &ring, false);
        }
        43 => {
            let rect = Rect::read(core, a[0])?;
            let corners = [
                (rect.x, rect.y),
                (rect.x + rect.width - 1, rect.y),
                (rect.x + rect.width - 1, rect.y + rect.height - 1),
                (rect.x, rect.y + rect.height - 1),
            ];
            inside.extend((rect.y..rect.y + rect.height).map(|y| (y, rect.x, rect.x + rect.width - 1)));
            outline(&mut edge, &corners, true);
        }
        _ => return generic(core, brew, Interface::Graphics, method),
    }
    record.paint(core, brew, &inside, &edge)?;
    Ok(SUCCESS)
}
