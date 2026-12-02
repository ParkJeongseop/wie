//! The drawing buffer and its primitives. Pixels are RGB332 bytes; drawing goes to the drawing
//! buffer, which `present` copies out.

use alloc::{vec, vec::Vec};

use crate::palette::{self, COLORS, TRANSPARENT};

pub const QUEUE_CAPACITY: usize = 20;

/// A bitmap drawn later by the sprite queue: where its bytes start, and how it is placed.
#[derive(Clone, Copy)]
pub struct QueuedSprite {
    pub bitmap: crate::module::Location,
    pub x: i32,
    pub y: i32,
    pub mirror: bool,
}

pub struct Graphics {
    pub width: i32,
    pub height: i32,
    pub draw: Vec<u8>,
    pub backup: Vec<u8>,
    /// Inclusive clip bounds: left, top, right, bottom.
    clip: (i32, i32, i32, i32),
    color: u8,
    mapped: u8,
    bank: u8,
    phase: u8,
    pub map: [u8; COLORS],
    pub queue: Vec<QueuedSprite>,
}

impl Graphics {
    pub fn new(width: i32, height: i32) -> Self {
        let size = (width * height) as usize;
        let mut result = Self {
            width,
            height,
            draw: vec![0xff; size],
            backup: vec![0xff; size],
            clip: (0, 0, width - 1, height - 1),
            color: 3,
            mapped: 0,
            bank: 3,
            phase: 0,
            map: palette::map(3, 0),
            queue: Vec::new(),
        };
        result.set_color(3);
        result
    }

    pub fn color(&self) -> u8 {
        self.color
    }

    pub fn set_color(&mut self, color: u8) {
        self.color = color;
        self.mapped = if color == TRANSPARENT {
            self.map[0]
        } else {
            self.map[color as usize % COLORS]
        };
    }

    pub fn set_bank(&mut self, bank: i16) {
        self.bank = bank.clamp(0, palette::BANKS as i16 - 1) as u8;
        self.map = palette::map(self.bank, self.phase);
        self.set_color(self.color);
    }

    pub fn set_phase(&mut self, phase: u8) {
        self.phase = phase % 6;
        self.map = palette::map(self.bank, self.phase);
        self.set_color(self.color);
    }

    pub fn reset_clip(&mut self) {
        self.clip = (0, 0, self.width - 1, self.height - 1);
    }

    pub fn set_clip(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
        let (left, right) = (x1.min(x2), x1.max(x2));
        let (top, bottom) = (y1.min(y2), y1.max(y2));
        self.clip = (
            left.max(0),
            top.max(0),
            if right < self.width { right } else { self.width - 1 },
            if bottom < self.height { bottom } else { self.height - 1 },
        );
    }

    pub fn fill_raw(&mut self, value: u8) {
        self.draw.fill(value);
    }

    /// Fills the whole buffer with a script colour; the transparent colour fills with colour 0.
    pub fn fill(&mut self, color: u8) {
        let value = if color == TRANSPARENT { self.map[0] } else { self.map[color as usize] };
        self.draw.fill(value);
    }

    fn put(&mut self, x: i32, y: i32) {
        if self.color != TRANSPARENT {
            self.draw[(y * self.width + x) as usize] = self.mapped;
        }
    }

    fn inside_clip(&self, x: i32, y: i32) -> bool {
        let (left, top, right, bottom) = self.clip;
        left <= x && x <= right && top <= y && y <= bottom
    }

    fn put_clipped(&mut self, x: i32, y: i32) {
        if self.inside_clip(x, y) {
            self.put(x, y);
        }
    }

    /// One pixel of a script colour, without changing the drawing colour.
    pub fn plot(&mut self, x: i32, y: i32, color: u8) {
        if color != TRANSPARENT && self.inside_clip(x, y) {
            self.draw[(y * self.width + x) as usize] = self.map[color as usize];
        }
    }

    pub fn horizontal_line(&mut self, x1: i32, x2: i32, y: i32) {
        let (left, top, right, bottom) = self.clip;
        if y < top || y > bottom {
            return;
        }
        let (start, end) = (x1.min(x2), x1.max(x2));
        if start >= self.width || end < 0 {
            return;
        }
        for x in start.max(left)..=end.min(right) {
            self.put(x, y);
        }
    }

    pub fn vertical_line(&mut self, x: i32, y1: i32, y2: i32) {
        let (left, top, right, bottom) = self.clip;
        if x < left || x > right {
            return;
        }
        let (start, end) = (y1.min(y2), y1.max(y2));
        if start >= self.height || end < 0 {
            return;
        }
        for y in start.max(top)..=end.min(bottom) {
            self.put(x, y);
        }
    }

    pub fn line(&mut self, mut x1: i32, mut y1: i32, mut x2: i32, mut y2: i32) {
        let (left, top, right, bottom) = self.clip;
        if x1 > x2 {
            core::mem::swap(&mut x1, &mut x2);
            core::mem::swap(&mut y1, &mut y2);
        }
        if x2 < left || x1 > right {
            return;
        }
        if x1 < left {
            y1 = y2 + (y2 - y1) * (x2 - left) / (x1 - x2);
            x1 = left;
        }
        if x2 > right {
            y2 = y2 + (y2 - y1) * (x2 - right) / (x1 - x2);
            x2 = right;
        }
        if y1 > y2 {
            core::mem::swap(&mut x1, &mut x2);
            core::mem::swap(&mut y1, &mut y2);
        }
        if y2 < top || y1 > bottom {
            return;
        }
        if y1 < top {
            x1 = x2 + (y2 - top) * (x2 - x1) / (y1 - y2);
            y1 = top;
        }
        if y2 > bottom {
            x2 = x2 + (y2 - bottom) * (x2 - x1) / (y1 - y2);
            y2 = bottom;
        }

        if x1 == x2 {
            for y in y1.min(y2)..=y1.max(y2) {
                self.put_clipped(x1, y);
            }
            return;
        }
        if y1 == y2 {
            for x in x1.min(x2)..=x1.max(x2) {
                self.put_clipped(x, y1);
            }
            return;
        }
        let (dx, dy) = ((x2 - x1).abs(), (y2 - y1).abs());
        if dx > dy {
            let ((mut x, mut y), (end_x, end_y)) = if x1 < x2 { ((x1, y1), (x2, y2)) } else { ((x2, y2), (x1, y1)) };
            let step = (end_y - y).signum();
            let mut d = 2 * dy - dx;
            self.put_clipped(x, y);
            while x < end_x {
                x += 1;
                if d < 0 {
                    d += 2 * dy;
                } else {
                    d += 2 * (dy - dx);
                    y += step;
                }
                self.put_clipped(x, y);
            }
        } else {
            let ((mut x, mut y), (end_x, end_y)) = if y1 < y2 { ((x1, y1), (x2, y2)) } else { ((x2, y2), (x1, y1)) };
            let step = (end_x - x).signum();
            let mut d = 2 * dx - dy;
            self.put_clipped(x, y);
            while y < end_y {
                y += 1;
                if d < 0 {
                    d += 2 * dx;
                } else {
                    d += 2 * (dx - dy);
                    x += step;
                }
                self.put_clipped(x, y);
            }
        }
    }

    pub fn rectangle(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
        self.vertical_line(x1, y1, y2);
        self.vertical_line(x2, y1, y2);
        self.horizontal_line(x1, x2, y1);
        self.horizontal_line(x1, x2, y2);
    }

    pub fn fill_rectangle(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
        let (left, top, right, bottom) = self.clip;
        for y in y1.min(y2).max(top)..=y1.max(y2).min(bottom) {
            for x in x1.min(x2).max(left)..=x1.max(x2).min(right) {
                self.put(x, y);
            }
        }
    }

    fn span(&mut self, cx: i32, cy: i32, x: i32, y: i32) {
        self.horizontal_line(cx - x, cx + x, cy + y);
        if y != 0 {
            self.horizontal_line(cx - x, cx + x, cy - y);
        }
    }

    fn points(&mut self, cx: i32, cy: i32, x: i32, y: i32) {
        for (px, py) in [(cx + x, cy + y), (cx + x, cy - y), (cx - x, cy + y), (cx - x, cy - y)] {
            self.put_clipped(px, py);
        }
    }

    /// An ellipse around `(cx, cy)` with radii `rx` and `ry`, by the midpoint method.
    pub fn ellipse(&mut self, cx: i32, cy: i32, rx: i32, ry: i32, fill: bool) {
        let (a, b) = (rx.abs() as f64, ry.abs() as f64);
        let (a2, b2) = (a * a, b * b);
        let (mut x, mut y) = (0f64, b);
        if fill {
            self.span(cx, cy, 0, b as i32);
        } else {
            self.points(cx, cy, 0, b as i32);
        }
        // The first term of the original's starting value uses a² where the method has b².
        let mut d1 = (1.0 - b) * a2 + ((a2 as i64) >> 2) as f64;
        if (b - 0.5) * a2 > b2 {
            loop {
                if d1 < 0.0 {
                    d1 += b2 * (2.0 * x + 3.0);
                    x += 1.0;
                    if !fill {
                        self.points(cx, cy, x as i32, y as i32);
                    }
                } else {
                    if fill {
                        self.span(cx, cy, x as i32, y as i32);
                    }
                    d1 += b2 * (2.0 * x + 3.0) + a2 * (2.0 - 2.0 * y);
                    x += 1.0;
                    y -= 1.0;
                    if !fill {
                        self.points(cx, cy, x as i32, y as i32);
                    }
                }
                if b2 * (x + 1.0) >= a2 * (y - 0.5) {
                    break;
                }
            }
        }
        if fill {
            self.span(cx, cy, x as i32, y as i32);
        }
        let mut d2 = b2 * (x + 0.5) * (x + 0.5) + a2 * (y - 1.0) * (y - 1.0) - a2 * b2;
        while y > 0.0 {
            if d2 < 0.0 {
                d2 += b2 * (2.0 * x + 2.0) + a2 * (3.0 - 2.0 * y);
                x += 1.0;
            } else {
                d2 += a2 * (3.0 - 2.0 * y);
            }
            y -= 1.0;
            if fill {
                self.span(cx, cy, x as i32, y as i32);
            } else {
                self.points(cx, cy, x as i32, y as i32);
            }
        }
    }

    /// Corner points of a circle of radius `r`, an eighth at a time.
    fn corner(r: i32) -> Vec<(i32, i32)> {
        let (mut x, mut y, mut d) = (0, r, r);
        let mut result = Vec::new();
        while y >= x {
            result.push((x, y));
            d -= 2 * x + 1;
            if d < 0 {
                d += 2 * y - 2;
                y -= 1;
            }
            x += 1;
        }
        result
    }

    pub fn round_rectangle(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, radius: i32, fill: bool) {
        let (xa, xb, ya, yb) = (x1.min(x2), x1.max(x2), y1.min(y2), y1.max(y2));
        let mut r = radius.abs();
        if xb - xa < 2 * r {
            r = (xb - xa) >> 1;
        }
        if yb - ya < 2 * r {
            r = (yb - ya) >> 1;
        }
        if !fill {
            self.vertical_line(xa, ya + r, yb - r);
            self.vertical_line(xb, ya + r, yb - r);
            self.horizontal_line(xa + r, xb - r, ya);
            self.horizontal_line(xa + r, xb - r, yb);
        }
        for (x, y) in Self::corner(r) {
            if fill {
                self.horizontal_line(xa + r - x, xb - r + x, ya + r - y);
                self.horizontal_line(xa + r - y, xb - r + y, ya + r - x);
                self.horizontal_line(xa + r - x, xb - r + x, yb - r + y);
                self.horizontal_line(xa + r - y, xb - r + y, yb - r + x);
            } else {
                for (px, py) in [
                    (xb - r + y, yb - r + x),
                    (xb - r + x, yb - r + y),
                    (xb - r + y, ya + r - x),
                    (xb - r + x, ya + r - y),
                    (xa + r - y, yb - r + x),
                    (xa + r - x, yb - r + y),
                    (xa + r - y, ya + r - x),
                    (xa + r - x, ya + r - y),
                ] {
                    self.put_clipped(px, py);
                }
            }
        }
        if fill {
            self.fill_rectangle(xa, ya + r + 1, xb, yb - r - 1);
        }
    }

    pub fn invert(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
        let (left, top, right, bottom) = self.clip;
        for y in y1.min(y2).max(top)..=y1.max(y2).min(bottom) {
            for x in x1.min(x2).max(left)..=x1.max(x2).min(right) {
                let index = (y * self.width + x) as usize;
                self.draw[index] = !self.draw[index];
            }
        }
    }

    pub fn read_pixel(&self, x: i32, y: i32) -> i16 {
        if (0..self.width).contains(&x) && (0..self.height).contains(&y) {
            self.draw[(y * self.width + x) as usize] as i16
        } else {
            -1
        }
    }

    /// Moves a whole buffer by `(dx, dy)`: mode 0 fills what is uncovered with white, mode 1 wraps.
    pub fn scroll(&mut self, backup: bool, dx: i32, dy: i32, wrap: bool) {
        let (width, height) = (self.width, self.height);
        if !wrap && (dx.abs() > width || dy.abs() > height) {
            self.fill_raw(0xff);
            return;
        }
        let buffer = if backup { &mut self.backup } else { &mut self.draw };
        let source = buffer.clone();
        for y in 0..height {
            for x in 0..width {
                let (sx, sy) = (x - dx, y - dy);
                buffer[(y * width + x) as usize] = if wrap {
                    source[(sy.rem_euclid(height) * width + sx.rem_euclid(width)) as usize]
                } else if (0..width).contains(&sx) && (0..height).contains(&sy) {
                    source[(sy * width + sx) as usize]
                } else {
                    0xff
                };
            }
        }
    }

    /// Draws a bitmap resource whose bytes are `data`, with its palette from `palette` when given.
    pub fn bitmap(&mut self, data: &[u8], x: i32, y: i32, mirror: bool, palette: Option<&[u8]>) {
        let Some(&kind) = data.first() else { return };
        let (bits, entries, offset): (u32, usize, usize) = match kind {
            2 => (1, 2, 6),
            3 => (2, 4, 7),
            4 => (4, 16, 5),
            5 => (1, 2, 7),
            6 => (2, 4, 9),
            7 => (4, 16, 21),
            8 => (8, 0, 5),
            _ => return,
        };
        if data.len() < 5 {
            return;
        }
        let (width, height) = (data[1] as i32, data[2] as i32);
        let (origin_x, origin_y) = (data[3] as i8 as i32, data[4] as i8 as i32);
        if width == 0 || height == 0 {
            return;
        }

        let raw_palette = palette.unwrap_or(&data[5.min(data.len())..]);
        let mut colors = [0u8; 256];
        let mut transparent = None;
        match kind {
            2 | 3 => {
                for (index, color) in colors[..entries].iter_mut().enumerate() {
                    let byte = raw_palette.get(index / 2).copied().unwrap_or(0);
                    *color = if index % 2 == 0 { byte >> 4 } else { byte & 15 };
                }
            }
            5..=7 => colors[..entries].copy_from_slice(&raw_palette[..entries.min(raw_palette.len())]),
            _ => {
                for (index, color) in colors.iter_mut().enumerate() {
                    *color = index as u8;
                }
            }
        }
        if matches!(kind, 4 | 8) {
            transparent = Some(TRANSPARENT);
        } else {
            for (index, &color) in colors[..entries].iter().enumerate() {
                if color == TRANSPARENT {
                    transparent = Some(index as u8);
                }
            }
        }
        let mut mapped = [0u8; 256];
        for (index, &color) in colors.iter().enumerate() {
            mapped[index] = self.map.get(color as usize).copied().unwrap_or(0);
        }

        let pixels = &data[offset.min(data.len())..];
        let origin_x = if mirror {
            (x + origin_x - width) as i16 as i32
        } else {
            (x - origin_x) as i16 as i32
        };
        let origin_y = (y - origin_y) as i16 as i32;
        let (left, top, right, bottom) = self.clip;
        for sy in 0..height {
            let py = origin_y + sy;
            if py < top || py > bottom {
                continue;
            }
            for sx in 0..width {
                let px = if mirror { origin_x + width - 1 - sx } else { origin_x + sx };
                if px < left || px > right {
                    continue;
                }
                let bit = ((sy * width + sx) as u32) * bits;
                let byte = pixels.get((bit / 8) as usize).copied().unwrap_or(0);
                let value = (byte >> (8 - bits - bit % 8)) & ((1u16 << bits) - 1) as u8;
                if Some(value) != transparent {
                    self.draw[(py * self.width + px) as usize] = mapped[value as usize];
                }
            }
        }
    }
}
