//! The library services a script calls with opcodes 0x51 and up.

use alloc::vec::Vec;

use crate::{
    graphics::{Graphics, QUEUE_CAPACITY, QueuedSprite},
    module::{Location, Module, Region},
    palette::COLORS,
    services::{Random, Request, Timer},
    text::{TextRenderer, TextStyle},
    vm::{BAD_INDEX, BAD_RESOURCE, STACK_OVERFLOW, Services, Vm, VmResult},
};

/// A resource pointer outside both resource areas.
pub const BAD_RESOURCE_POINTER: u8 = 11;

/// The `count` operands on top of the stack in the order they were pushed.
pub fn operands<const N: usize>(vm: &Vm) -> [i32; N] {
    let mut result = [0; N];
    for (index, value) in result.iter_mut().enumerate() {
        *value = vm.slot((N - 1 - index) as i32) as i32;
    }
    result
}

fn color_index(value: i32) -> u8 {
    value.rem_euclid(COLORS as i32) as u8
}

fn low_color(value: i32) -> u8 {
    ((value as u8) as usize % COLORS) as u8
}

pub struct Host {
    pub graphics: Graphics,
    pub text: TextRenderer,
    pub text_style: TextStyle,
    /// The drawing buffer as of the last present, waiting to be shown.
    pub presented: Option<Vec<u8>>,
    pub timers: [Timer; 3],
    pub random: Random,
    /// How the script was started: 2 is a handset on its own, without a network session.
    pub mode: u8,
    /// Host milliseconds the timers count in.
    pub now: u64,
    /// Milliseconds since 1970 for the date and time services.
    pub wall_clock: u64,
    /// The saved words, as stored.
    pub saved: Vec<u8>,
    pub save_requested: bool,
    /// Sound resources to start, in order.
    pub sounds: Vec<Vec<u8>>,
    pub stop_sound: bool,
    pub vibration: Option<u64>,
    /// What the host does once the event ends.
    pub request: Option<Request>,
}

impl Host {
    /// Where resource `id` starts, checked as the original checks it.
    pub fn resource(module: &Module, id: i32) -> VmResult<Location> {
        let resource = usize::try_from(id).ok().and_then(|id| module.resources.get(id)).ok_or(BAD_RESOURCE)?;
        let (start, end) = match resource.location.region {
            Region::Image => module.image_resources,
            Region::Heap => module.heap_resources,
        };
        if resource.location.offset < start || resource.location.offset >= end {
            return Err(BAD_RESOURCE_POINTER);
        }
        Ok(resource.location)
    }

    /// The bytes from `location` to the end of its memory; the original reads past a resource's
    /// size when its data says so.
    pub fn bytes_from(module: &Module, location: Location) -> &[u8] {
        &module.bytes(location.region)[location.offset..]
    }

    /// The NUL-terminated string at `location`.
    pub fn string(module: &Module, location: Location) -> &[u8] {
        let bytes = Self::bytes_from(module, location);
        let end = bytes.iter().position(|&x| x == 0).unwrap_or(bytes.len());
        &bytes[..end]
    }

    fn draw_text(&mut self, vm: &mut Vm, module: &Module, style: Option<u8>, background: bool, flags: Option<i32>) -> VmResult<()> {
        let [x, y, id, extra] = if flags.is_some() {
            operands::<4>(vm)
        } else {
            let [x, y, id] = operands::<3>(vm);
            [x, y, id, 0]
        };
        vm.drop(if flags.is_some() { 4 } else { 3 });
        let location = Self::resource(module, id)?;
        let bytes: Vec<u8> = Self::string(module, location).to_vec();
        let mut text_style = self.text_style;
        if let Some(style) = style {
            text_style.style = style;
        }
        self.text.draw(&mut self.graphics, &bytes, x, y, text_style, background);
        if flags.is_some() && extra & 1 != 0 {
            // Bold: each ink pixel again one column right.
            self.text.draw(&mut self.graphics, &bytes, x + 1, y, text_style, false);
        }
        if flags.is_some() && extra & 4 != 0 {
            let length = bytes.len() as i32;
            let (width, height) = if text_style.style & 3 == 3 {
                (12 * length, 24)
            } else {
                (
                    [4, 6, 6][text_style.style as usize & 3] * length,
                    [6, 8, 12][text_style.style as usize & 3],
                )
            };
            let start = match text_style.alignment {
                1 => x - width / 2,
                2 => x - width,
                _ => x,
            };
            let saved = self.graphics.color();
            self.graphics.set_color(text_style.foreground);
            self.graphics.horizontal_line(start - 1, start + width - 1 + (extra & 1), y + height);
            self.graphics.set_color(saved);
        }
        Ok(())
    }

    fn bitmap(&mut self, vm: &mut Vm, module: &Module, mirror: bool, palette: bool) -> VmResult<()> {
        let count = 3 + mirror as usize + palette as usize;
        let values: Vec<i32> = (0..count).map(|index| vm.slot((count - 1 - index) as i32) as i32).collect();
        let (x, y, id) = (values[0], values[1], values[2]);
        let mirrored = mirror && values[3] != 0;
        let palette_bytes = if palette {
            let reference = values[count - 1] as i16;
            Some(module.dereference(reference).ok_or(BAD_INDEX)?)
        } else {
            None
        };
        vm.drop(count as i32);
        let location = Self::resource(module, id)?;
        let data = Self::bytes_from(module, location);
        let palette = palette_bytes.map(|location| Self::bytes_from(module, location));
        self.graphics.bitmap(data, x, y, mirrored, palette);
        Ok(())
    }

    /// Packs a palette described in words into the byte layout bitmaps keep their palettes in.
    fn pack_palette(&mut self, vm: &mut Vm, module: &mut Module) -> VmResult<()> {
        let [destination, source] = operands::<2>(vm);
        let destination = module.dereference(destination as i16).ok_or(BAD_INDEX)?;
        let source = module.dereference(source as i16).ok_or(BAD_INDEX)?;
        vm.drop(2);
        let word = |module: &Module, index: usize| module.read_word(source.add(index * 2)) as u8;
        let kind = module.read_word(source);
        let packed: Vec<u8> = match kind {
            2 => alloc::vec![word(module, 1) << 4 | (word(module, 2) & 15)],
            3 => (0..2)
                .map(|pair| word(module, 1 + pair * 2) << 4 | (word(module, 2 + pair * 2) & 15))
                .collect(),
            4 => (0..8)
                .map(|pair| word(module, 1 + pair * 2) << 4 | (word(module, 2 + pair * 2) & 15))
                .collect(),
            5 => (1..=2).map(|index| word(module, index)).collect(),
            6 => (1..=4).map(|index| word(module, index)).collect(),
            7 => (1..=16).map(|index| word(module, index)).collect(),
            _ => Vec::new(),
        };
        let bytes = module.bytes_mut(destination.region);
        let end = (destination.offset + packed.len()).min(bytes.len());
        bytes[destination.offset..end].copy_from_slice(&packed[..end - destination.offset]);
        Ok(())
    }

    fn graphics_service(&mut self, opcode: u8, vm: &mut Vm, module: &mut Module) -> VmResult<Option<()>> {
        match opcode {
            0x55 => self.graphics.fill_raw(0xff),
            0x56 => self.graphics.fill_raw(0),
            0x57 => {
                let color = color_index(vm.pop() as i32);
                self.graphics.fill(color);
            }
            0x58 => {
                let [x, y, color] = operands::<3>(vm);
                vm.drop(3);
                self.graphics.plot(x, y, color_index(color));
            }
            0x59 => {
                let bank = vm.pop();
                self.graphics.set_bank(bank);
            }
            0x5a..=0x5d => {
                if vm.depth() >= 0x40 {
                    return Err(STACK_OVERFLOW);
                }
                vm.push([0, 3, 4, 5][(opcode - 0x5a) as usize])?;
            }
            0x5e => {
                let color = low_color(vm.pop() as i32);
                self.graphics.set_color(color);
            }
            0x5f => {
                let [x1, y1, x2, y2] = operands::<4>(vm);
                vm.drop(4);
                self.graphics.line(x1, y1, x2, y2);
            }
            0x60 => {
                let [x1, x2, y] = operands::<3>(vm);
                vm.drop(3);
                self.graphics.horizontal_line(x1, x2, y);
            }
            0x61 => {
                let [x, y1, y2] = operands::<3>(vm);
                vm.drop(3);
                self.graphics.vertical_line(x, y1, y2);
            }
            0x62 | 0x63 | 0xcd | 0xc8 => {
                let [x1, y1, x2, y2] = operands::<4>(vm);
                vm.drop(4);
                match opcode {
                    0x62 => self.graphics.rectangle(x1, y1, x2, y2),
                    0x63 => self.graphics.fill_rectangle(x1, y1, x2, y2),
                    0xcd => self.graphics.invert(x1, y1, x2, y2),
                    _ => self.graphics.set_clip(x1, y1, x2, y2),
                }
            }
            0x64 | 0x65 => {
                let [cx, cy, rx, ry] = operands::<4>(vm);
                vm.drop(4);
                self.graphics.ellipse(cx, cy, rx, ry, opcode == 0x65);
            }
            0x66 => {
                let [style, foreground, background, alignment] = operands::<4>(vm);
                vm.drop(4);
                self.text_style = TextStyle {
                    style: style as u8 & 3,
                    foreground: low_color(foreground),
                    background: low_color(background),
                    alignment: (alignment as u8) % 3,
                };
            }
            0x67 => self.text_style.style = vm.pop() as u8 & 3,
            0x68 => {
                let [foreground, background] = operands::<2>(vm);
                vm.drop(2);
                self.text_style.foreground = low_color(foreground);
                self.text_style.background = low_color(background);
            }
            0x69 => self.text_style.alignment = (vm.pop() as u8) % 3,
            0x6a => self.draw_text(vm, module, None, false, None)?,
            0x6b => self.draw_text(vm, module, None, true, None)?,
            0x6c => self.draw_text(vm, module, Some(2), false, None)?,
            0x6d => self.draw_text(vm, module, Some(2), true, None)?,
            0xcf => {
                let flags = vm.top() as i32;
                self.draw_text(vm, module, None, false, Some(flags))?
            }
            0xd0 => {
                let flags = vm.top() as i32;
                self.draw_text(vm, module, None, true, Some(flags))?
            }
            0x6e => self.pack_palette(vm, module)?,
            0x6f => self.bitmap(vm, module, false, false)?,
            0x70 => self.bitmap(vm, module, true, false)?,
            0x71 => self.bitmap(vm, module, false, true)?,
            0x72 => self.bitmap(vm, module, true, true)?,
            0x73 => self.graphics.queue.clear(),
            0x74 => {
                let [_, x, y, id, mirror] = operands::<5>(vm);
                let bitmap = Self::resource(module, id)?;
                let added = self.graphics.queue.len() < QUEUE_CAPACITY;
                if added {
                    self.graphics.queue.push(QueuedSprite {
                        bitmap,
                        x,
                        y,
                        mirror: mirror != 0,
                    });
                }
                vm.set_slot(4, added as i16);
                vm.drop(5);
            }
            0x75 => {
                let mode = vm.pop() as u16;
                let mut order: Vec<QueuedSprite> = self.graphics.queue.clone();
                // A stable sort: entries that compare equal keep their order.
                match mode {
                    0 => order.sort_by_key(|sprite| sprite.x),
                    1 => order.sort_by_key(|sprite| core::cmp::Reverse(sprite.x)),
                    2 => order.sort_by_key(|sprite| sprite.y),
                    3 => order.sort_by_key(|sprite| core::cmp::Reverse(sprite.y)),
                    _ => {}
                }
                for sprite in order {
                    let data = Self::bytes_from(module, sprite.bitmap);
                    self.graphics.bitmap(data, sprite.x, sprite.y, sprite.mirror, None);
                }
            }
            0x76 => {
                let draw = &self.graphics.draw;
                self.graphics.backup.copy_from_slice(draw);
            }
            0x77 => {
                let backup = &self.graphics.backup;
                self.graphics.draw.copy_from_slice(backup);
            }
            0x78 => self.presented = Some(self.graphics.draw.clone()),
            0xc9 => self.graphics.reset_clip(),
            0xca => {
                let [x, y] = operands::<2>(vm);
                vm.drop(1);
                vm.set_slot(0, self.graphics.read_pixel(x, y));
            }
            0xcb | 0xcc => {
                let [x1, y1, x2, y2, radius] = operands::<5>(vm);
                vm.drop(5);
                self.graphics.round_rectangle(x1, y1, x2, y2, radius, opcode == 0xcc);
            }
            0xce => {
                let [buffer, dx, dy, mode] = operands::<4>(vm);
                vm.drop(4);
                if matches!(buffer, 0 | 1) && matches!(mode, 0 | 1) {
                    self.graphics.scroll(buffer == 1, dx, dy, mode == 1);
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(()))
    }
}

impl Services for Host {
    fn call(&mut self, opcode: u8, vm: &mut Vm, module: &mut Module) -> VmResult<bool> {
        if self.graphics_service(opcode, vm, module)?.is_some() {
            return Ok(true);
        }
        self.other_service(opcode, vm, module)?.ok_or(crate::vm::UNSUPPORTED)
    }
}
