//! Library services other than drawing: resources and strings, formatting, timers, numbers, saved
//! words, sound and the host requests a handset without a network answers itself.

use alloc::{format, string::String, vec, vec::Vec};

use crate::{
    host::{Host, operands},
    module::{Location, Module, Region},
    vm::{BAD_INDEX, BAD_OPCODE, BAD_RESOURCE, DIVIDE_BY_ZERO, REMAINDER_BY_ZERO, STACK_OVERFLOW, Vm, VmResult},
};

/// The heap cannot hold a resized resource.
pub const OUT_OF_MEMORY: u8 = 4;
/// Bytes a format result holds at most.
const FORMAT_LIMIT: usize = 255;
/// Words the saved data holds.
pub const SAVED_WORDS: usize = 32;

/// Requests a service leaves for the host once the event ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Request {
    /// Deliver the system event with this code.
    SystemEvent(i16),
    /// The script asked to quit.
    Exit,
}

#[derive(Clone, Copy, Default)]
pub struct Timer {
    pub period: i16,
    pub repeat: bool,
    /// When it fires next, in host milliseconds; `None` when not running.
    pub due: Option<u64>,
}

pub fn resource_index(module: &Module, id: i32) -> VmResult<usize> {
    usize::try_from(id).ok().filter(|&id| id < module.resources.len()).ok_or(BAD_RESOURCE)
}

/// Resizes heap resource `id` to hold `want` bytes the way the original allocator does: growth is
/// rounded up to an even count, and shrinking by 16 bytes or less keeps the old size.
pub fn resize(module: &mut Module, id: i32, want: i32) -> VmResult<()> {
    let index = resource_index(module, id)?;
    let current = module.resources[index].size as i32;
    let mut delta = want.max(0) - current;
    if delta > 0 && delta % 2 != 0 {
        delta += 1;
    }
    if (-16..=0).contains(&delta) {
        return Ok(());
    }
    let resource = module.resources[index];
    if resource.location.region != Region::Heap {
        return Err(OUT_OF_MEMORY);
    }
    let (heap_start, heap_end) = module.heap_resources;
    let new_end = heap_end as i64 + delta as i64;
    if new_end > crate::module::HEAP_SIZE as i64 || new_end < heap_start as i64 {
        return Err(OUT_OF_MEMORY);
    }
    let end = resource.location.offset + resource.size;
    let moved = heap_end - end;
    let destination = (end as i64 + delta as i64) as usize;
    module.heap.copy_within(end..end + moved, destination);
    for later in module.resources[index + 1..].iter_mut() {
        if later.location.region == Region::Heap {
            later.location.offset = (later.location.offset as i64 + delta as i64) as usize;
        }
    }
    module.resources[index].size = ((current + delta) & 0xffff) as usize;
    module.heap_resources.1 = new_end as usize;
    Ok(())
}

/// The bytes of resource `id`, up to the end of its memory.
fn resource_bytes(module: &Module, id: i32) -> VmResult<(Location, usize)> {
    let index = resource_index(module, id)?;
    let resource = module.resources[index];
    Ok((resource.location, resource.size))
}

fn string_of(module: &Module, id: i32) -> VmResult<Vec<u8>> {
    let (location, _) = resource_bytes(module, id)?;
    Ok(Host::string(module, location).to_vec())
}

/// Replaces resource `id` with `bytes` and a terminating NUL, resizing it first.
fn store_string(module: &mut Module, id: i32, bytes: &[u8]) -> VmResult<()> {
    resize(module, id, bytes.len() as i32 + 1)?;
    write_string(module, id, bytes)
}

/// Writes `bytes` and a terminating NUL at the start of resource `id`.
fn write_string(module: &mut Module, id: i32, bytes: &[u8]) -> VmResult<()> {
    let (location, _) = resource_bytes(module, id)?;
    let memory = module.bytes_mut(location.region);
    let end = (location.offset + bytes.len()).min(memory.len() - 1);
    memory[location.offset..end].copy_from_slice(&bytes[..end - location.offset]);
    memory[end] = 0;
    Ok(())
}

/// Byte `index` of the words starting at `location`: words keep their low byte first.
fn word_byte(location: Location, index: i32) -> Option<Location> {
    let offset = location.offset as i64 + index as i64;
    (offset >= 0).then_some(Location {
        region: location.region,
        offset: offset as usize,
    })
}

fn checked_byte(module: &Module, location: Location) -> VmResult<Location> {
    (location.offset < module.bytes(location.region).len())
        .then_some(location)
        .ok_or(BAD_INDEX)
}

struct FormatSpec {
    left: bool,
    zero: bool,
    sign: Option<u8>,
    alternate: bool,
    width: usize,
    precision: Option<usize>,
}

fn pad(output: &mut Vec<u8>, spec: &FormatSpec, prefix: &[u8], body: &[u8]) {
    let total = prefix.len() + body.len();
    let padding = spec.width.saturating_sub(total);
    if !spec.left && !spec.zero {
        output.extend(core::iter::repeat_n(b' ', padding));
    }
    output.extend_from_slice(prefix);
    if spec.zero && !spec.left {
        output.extend(core::iter::repeat_n(b'0', padding));
    }
    output.extend_from_slice(body);
    if spec.left {
        output.extend(core::iter::repeat_n(b' ', padding));
    }
}

/// Formats `format` with numbers (`%d`, `%x`, `%X`, `%c`) or, when `string` is given, with that
/// string for every `%s`.
pub fn format(format: &[u8], arguments: &[i32], string: Option<&[u8]>) -> Vec<u8> {
    let mut output = Vec::new();
    let mut next = 0;
    let mut index = 0;
    while index < format.len() && output.len() < FORMAT_LIMIT {
        let byte = format[index];
        index += 1;
        if byte != b'%' {
            output.push(byte);
            continue;
        }
        let mut spec = FormatSpec {
            left: false,
            zero: false,
            sign: None,
            alternate: false,
            width: 0,
            precision: None,
        };
        while let Some(&byte) = format.get(index) {
            index += 1;
            match byte {
                b'-' => spec.left = true,
                b'0' => spec.zero = true,
                b'+' if string.is_none() => spec.sign = Some(b'+'),
                b' ' if string.is_none() => {
                    spec.sign.get_or_insert(b' ');
                }
                b'#' if string.is_none() => spec.alternate = true,
                b'1'..=b'9' => {
                    let mut width = (byte - b'0') as usize;
                    while let Some(&digit @ b'0'..=b'9') = format.get(index) {
                        width = width.saturating_mul(10).saturating_add((digit - b'0') as usize);
                        index += 1;
                    }
                    spec.width = width.min(FORMAT_LIMIT);
                }
                b'.' => {
                    let mut precision = 0usize;
                    while let Some(&digit @ b'0'..=b'9') = format.get(index) {
                        precision = precision.saturating_mul(10).saturating_add((digit - b'0') as usize);
                        index += 1;
                    }
                    spec.precision = Some(precision);
                    spec.zero = false;
                }
                b's' if string.is_some() => {
                    let source = string.unwrap_or_default();
                    let source = &source[..spec.precision.unwrap_or(source.len()).min(source.len())];
                    pad(&mut output, &spec, &[], source);
                    break;
                }
                b'd' | b'x' | b'X' | b'c' if string.is_none() => {
                    let value = arguments.get(next).copied().unwrap_or(0);
                    next += 1;
                    match byte {
                        b'd' => {
                            let sign = if value < 0 { Some(b'-') } else { spec.sign };
                            let digits = format!("{}", (value as i64).unsigned_abs());
                            pad(&mut output, &spec, sign.as_slice(), digits.as_bytes());
                        }
                        b'c' => pad(&mut output, &spec, &[], &[value as u8]),
                        _ => {
                            let digits = if byte == b'x' {
                                format!("{:x}", value as u32)
                            } else {
                                format!("{:X}", value as u32)
                            };
                            let prefix: &[u8] = match (spec.alternate && value != 0, byte) {
                                (true, b'x') => b"0x",
                                (true, _) => b"0X",
                                _ => b"",
                            };
                            pad(&mut output, &spec, prefix, digits.as_bytes());
                        }
                    }
                    break;
                }
                _ => {
                    output.push(byte);
                    break;
                }
            }
        }
    }
    output.truncate(FORMAT_LIMIT);
    if let Some(end) = output.iter().position(|&x| x == 0) {
        output.truncate(end);
    }
    output
}

/// The C runtime's random sequence the original uses.
pub struct Random(u32);

impl Random {
    pub fn new(seed: u32) -> Self {
        Self(seed)
    }

    pub fn seed(&mut self, seed: u32) {
        self.0 = seed;
    }

    pub fn next(&mut self) -> i32 {
        self.0 = self.0.wrapping_mul(214013).wrapping_add(2531011);
        ((self.0 >> 16) & 0x7fff) as i32
    }
}

fn rounded(value: f64) -> i32 {
    libm_round(value) as i32
}

fn libm_round(value: f64) -> f64 {
    let truncated = value as i64 as f64;
    if (value - truncated).abs() >= 0.5 {
        truncated + value.signum()
    } else {
        truncated
    }
}

fn degrees(value: f64) -> f64 {
    value * 180.0 / core::f64::consts::PI
}

fn sine(degrees: i32) -> i32 {
    rounded(100.0 * libm::sin(degrees as f64 * core::f64::consts::PI / 180.0))
}

fn cosine(degrees: i32) -> i32 {
    rounded(100.0 * libm::cos(degrees as f64 * core::f64::consts::PI / 180.0))
}

fn tangent(degrees: i32) -> i32 {
    if degrees == 90 {
        0
    } else {
        rounded(100.0 * libm::tan(degrees as f64 * core::f64::consts::PI / 180.0))
    }
}

mod libm {
    pub fn sin(x: f64) -> f64 {
        sin_cos(x).0
    }
    pub fn cos(x: f64) -> f64 {
        sin_cos(x).1
    }
    pub fn tan(x: f64) -> f64 {
        let (s, c) = sin_cos(x);
        s / c
    }
    /// Sine and cosine for angles of at most a quarter turn, by series.
    fn sin_cos(x: f64) -> (f64, f64) {
        let x2 = x * x;
        let (mut sine, mut cosine) = (0.0, 0.0);
        let (mut s_term, mut c_term) = (x, 1.0);
        for n in 0..12 {
            sine += s_term;
            cosine += c_term;
            let k = (2 * n + 2) as f64;
            s_term *= -x2 / (k * (k + 1.0));
            c_term *= -x2 / ((k - 1.0) * k);
        }
        (sine, cosine)
    }
    pub fn atan(x: f64) -> f64 {
        // Reduce to |x| <= 0.5 with atan(x) = 2 atan(x / (1 + sqrt(1 + x²))), then a series.
        let mut value = x;
        let mut factor = 1.0;
        while value.abs() > 0.25 {
            value /= 1.0 + sqrt(1.0 + value * value);
            factor *= 2.0;
        }
        let (mut sum, mut term, v2) = (0.0, value, value * value);
        for n in 0..20 {
            sum += term / (2 * n + 1) as f64;
            term *= -v2;
        }
        sum * factor
    }
    pub fn asin(x: f64) -> f64 {
        if x >= 1.0 {
            return core::f64::consts::FRAC_PI_2;
        }
        atan(x / sqrt(1.0 - x * x))
    }
    pub fn sqrt(x: f64) -> f64 {
        if x <= 0.0 {
            return 0.0;
        }
        let mut guess = if x > 1.0 { x } else { 1.0 };
        for _ in 0..60 {
            guess = 0.5 * (guess + x / guess);
        }
        guess
    }
}

fn vector_operation(operation: i32, left: i16, right: i16) -> VmResult<i16> {
    Ok(match operation {
        0 => right,
        1 => left.wrapping_add(right),
        2 => left.wrapping_sub(right),
        3 => left.wrapping_mul(right),
        4 => {
            if right == 0 {
                return Err(DIVIDE_BY_ZERO);
            }
            (left as i32 / right as i32) as i16
        }
        5 => {
            if right == 0 {
                return Err(REMAINDER_BY_ZERO);
            }
            (left as i32 % right as i32) as i16
        }
        6 => left & right,
        7 => left | right,
        8 => !right,
        9 => left ^ right,
        10 => ((left as i32) >> (right as u8 & 0x1f)) as i16,
        11 => ((left as i32) << (right as u8 & 0x1f)) as i16,
        _ => return Err(BAD_OPCODE),
    })
}

/// Days since 1970-01-01 as (year, month, day).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (month <= 2) as i64, month, day)
}

/// Handsets kept Korean time.
const LOCAL_OFFSET_MS: i64 = 9 * 3600 * 1000;

impl Host {
    fn write_words(module: &mut Module, reference: i32, values: &[i16]) -> VmResult<()> {
        let location = module.dereference(reference as i16).ok_or(BAD_INDEX)?;
        for (index, &value) in values.iter().enumerate() {
            let word = location.add(index * 2);
            if word.offset + 2 > module.bytes(word.region).len() {
                return Err(BAD_INDEX);
            }
            module.write_word(word, value);
        }
        Ok(())
    }

    fn read_words(module: &Module, reference: i32, count: usize) -> VmResult<Vec<i16>> {
        let location = module.dereference(reference as i16).ok_or(BAD_INDEX)?;
        (0..count)
            .map(|index| {
                let word = location.add(index * 2);
                (word.offset + 2 <= module.bytes(word.region).len())
                    .then(|| module.read_word(word))
                    .ok_or(BAD_INDEX)
            })
            .collect()
    }

    /// Services other than drawing. `Ok(None)` for opcodes this does not have.
    pub fn other_service(&mut self, opcode: u8, vm: &mut Vm, module: &mut Module) -> VmResult<Option<bool>> {
        match opcode {
            0x51 => {
                let reference = vm.pop() as i32;
                let (width, height) = (self.graphics.width, self.graphics.height);
                let class = if width < 120 || height < 80 {
                    1
                } else if width < 128 || height < 128 {
                    2
                } else if width < 176 || height < 176 {
                    4
                } else {
                    8
                };
                // Audio type 2: SMAF.
                Self::write_words(module, reference, &[class, 4, 4, 1])?;
            }
            0x52 => {
                let id = vm.pop() as i32;
                store_string(module, id, b"")?;
            }
            0x53 => {
                let id = vm.top() as i32;
                store_string(module, id, b"")?;
                vm.set_slot(0, 1);
            }
            0x54 => {
                let reference = vm.pop() as i32;
                Self::write_words(module, reference, &[0; 5])?;
            }
            0x79 => {
                let index = resource_index(module, vm.top() as i32)?;
                vm.set_slot(0, module.resources[index].size as i16);
            }
            0x7a => {
                let [id, size] = operands::<2>(vm);
                vm.drop(1);
                let ok = resize(module, id, size).is_ok();
                vm.set_slot(0, ok as i16);
            }
            0x7b => {
                let [id, size] = operands::<2>(vm);
                vm.drop(2);
                resize(module, id, size)?;
                let (location, capacity) = resource_bytes(module, id)?;
                let count = (size.max(0) as usize).min(capacity);
                module.bytes_mut(location.region)[location.offset..location.offset + count].fill(0);
            }
            0x7c => {
                let length = string_of(module, vm.top() as i32)?.len();
                vm.set_slot(0, length as i16);
            }
            0x7d => {
                let [destination, source] = operands::<2>(vm);
                vm.drop(2);
                let text = string_of(module, source)?;
                let (_, capacity) = resource_bytes(module, source)?;
                resize(module, destination, capacity as i32)?;
                write_string(module, destination, &text)?;
            }
            0x7e => {
                let [destination, source, offset, length] = operands::<4>(vm);
                vm.drop(4);
                let (location, _) = resource_bytes(module, source)?;
                let start = location.add(offset.max(0) as usize);
                let bytes = module.bytes(start.region);
                let length = length.max(0) as usize;
                let mut text = vec![0u8; length];
                for (index, byte) in text.iter_mut().enumerate() {
                    match bytes.get(start.offset + index) {
                        Some(0) | None => break,
                        Some(&value) => *byte = value,
                    }
                }
                resize(module, destination, length as i32 + 1)?;
                let (location, _) = resource_bytes(module, destination)?;
                let memory = module.bytes_mut(location.region);
                let end = (location.offset + length).min(memory.len() - 1);
                memory[location.offset..end].copy_from_slice(&text[..end - location.offset]);
                memory[end] = 0;
            }
            0x7f => {
                let [destination, source] = operands::<2>(vm);
                vm.drop(2);
                let mut text = string_of(module, destination)?;
                text.extend_from_slice(&string_of(module, source)?);
                store_string(module, destination, &text)?;
            }
            0x80 => {
                let [left, right] = operands::<2>(vm);
                vm.drop(1);
                let ordering = string_of(module, left)?.cmp(&string_of(module, right)?);
                vm.set_slot(0, ordering as i16);
            }
            0x81 => {
                let [id, offset] = operands::<2>(vm);
                vm.drop(1);
                let (location, _) = resource_bytes(module, id)?;
                let byte = checked_byte(module, word_byte(location, offset).ok_or(BAD_INDEX)?)?;
                vm.set_slot(0, module.bytes(byte.region)[byte.offset] as i8 as i16);
            }
            0x82 => {
                let [id, offset, value] = operands::<3>(vm);
                vm.drop(3);
                let (location, _) = resource_bytes(module, id)?;
                let byte = checked_byte(module, word_byte(location, offset).ok_or(BAD_INDEX)?)?;
                module.bytes_mut(byte.region)[byte.offset] = value as u8;
            }
            0x83 => {
                let text = string_of(module, vm.top() as i32)?;
                let mut bytes = text.iter().copied().skip_while(|byte| matches!(byte, 0x09..=0x0d | 0x20)).peekable();
                let negative = match bytes.peek() {
                    Some(b'-') => {
                        bytes.next();
                        true
                    }
                    Some(b'+') => {
                        bytes.next();
                        false
                    }
                    _ => false,
                };
                let mut value = 0i32;
                for byte in bytes.take_while(u8::is_ascii_digit) {
                    value = value.wrapping_mul(10).wrapping_add((byte - b'0') as i32);
                }
                vm.set_slot(0, if negative { value.wrapping_neg() } else { value } as i16);
            }
            0x84 => {
                let [id, value] = operands::<2>(vm);
                vm.drop(2);
                store_string(module, id, format!("{value}").as_bytes())?;
            }
            0x85 | 0x86 => {
                let count = if opcode == 0x85 { 2 } else { 3 };
                let values: Vec<i32> = (0..count).map(|index| vm.slot(count - 1 - index) as i32).collect();
                let location = module.dereference(values[0] as i16).ok_or(BAD_INDEX)?;
                let byte = checked_byte(module, word_byte(location, values[1]).ok_or(BAD_INDEX)?)?;
                if opcode == 0x85 {
                    vm.drop(1);
                    vm.set_slot(0, module.bytes(byte.region)[byte.offset] as i16);
                } else {
                    vm.drop(3);
                    module.bytes_mut(byte.region)[byte.offset] = values[2] as u8;
                }
            }
            0x87 | 0x88 => {
                let [reference, offset, id, count] = operands::<4>(vm);
                vm.drop(4);
                let location = module.dereference(reference as i16).ok_or(BAD_INDEX)?;
                let start = word_byte(location, offset).ok_or(BAD_INDEX)?;
                let count = count.max(0) as usize;
                if start.offset + count > module.bytes(start.region).len() {
                    return Err(BAD_INDEX);
                }
                if opcode == 0x87 {
                    resize(module, id, count as i32)?;
                    let (target, _) = resource_bytes(module, id)?;
                    let data = module.bytes(start.region)[start.offset..start.offset + count].to_vec();
                    let memory = module.bytes_mut(target.region);
                    let end = (target.offset + count).min(memory.len());
                    memory[target.offset..end].copy_from_slice(&data[..end - target.offset]);
                } else {
                    let (source, _) = resource_bytes(module, id)?;
                    let memory = module.bytes(source.region);
                    let end = (source.offset + count).min(memory.len());
                    let data = memory[source.offset..end].to_vec();
                    module.bytes_mut(start.region)[start.offset..start.offset + data.len()].copy_from_slice(&data);
                }
            }
            0x89 => {
                let [destination, format_id, source] = operands::<3>(vm);
                vm.drop(3);
                let text = format(&string_of(module, format_id)?, &[], Some(&string_of(module, source)?));
                store_string(module, destination, &text)?;
            }
            0x8a..=0x8e => {
                let count = (opcode - 0x8a + 1) as usize;
                let values: Vec<i32> = (0..count + 2).map(|index| vm.slot((count + 1 - index) as i32) as i32).collect();
                vm.drop(count as i32 + 2);
                let text = format(&string_of(module, values[1])?, &values[2..], None);
                store_string(module, values[0], &text)?;
            }
            0xf0 => {
                let [format_id, first, second, third] = operands::<4>(vm);
                vm.drop(4);
                let text = format(&string_of(module, format_id)?, &[first, second, third], None);
                tracing::info!("Trace: {}", String::from_utf8_lossy(&text));
            }
            0xf1 => {
                let [format_id, source] = operands::<2>(vm);
                vm.drop(2);
                let text = format(&string_of(module, format_id)?, &[], Some(&string_of(module, source)?));
                tracing::info!("Trace: {}", String::from_utf8_lossy(&text));
            }
            0x8f => {
                // No text entry here: the original delivers system event 2 once input is confirmed.
                vm.drop(2);
                self.stop_timers();
                self.request = Some(Request::SystemEvent(2));
                return Ok(Some(false));
            }
            0xd1 => {
                let [_, destination, _, mode] = operands::<4>(vm);
                vm.drop(4);
                if mode as u8 != 0 {
                    let (location, _) = resource_bytes(module, destination)?;
                    module.bytes_mut(location.region)[location.offset] = 0;
                }
                self.stop_timers();
                self.request = Some(Request::SystemEvent(2));
                return Ok(Some(false));
            }
            0x90 => {
                let id = vm.pop() as i32;
                let (location, size) = resource_bytes(module, id)?;
                let bytes = Host::bytes_from(module, location);
                let data = bytes[..size.min(bytes.len())].to_vec();
                self.sounds.push(data);
            }
            0x91 => self.stop_sound = true,
            0x92 | 0x96 | 0x97 | 0xba | 0xbb | 0xdc | 0xdd => {
                vm.drop(1);
            }
            0x93 | 0x95 => {}
            0x94 => {
                let seconds = vm.pop().max(0) as u64;
                self.vibration = Some(seconds * 1000);
            }
            0x98 | 0x99 => {
                let [reference, count] = operands::<2>(vm);
                vm.drop(2);
                let count = (count.max(0) as usize).min(SAVED_WORDS);
                if opcode == 0x98 {
                    let words: Vec<i16> = (0..count)
                        .map(|index| {
                            self.saved
                                .get(index * 2..index * 2 + 2)
                                .map(|x| i16::from_le_bytes([x[0], x[1]]))
                                .unwrap_or(0)
                        })
                        .collect();
                    Self::write_words(module, reference, &words)?;
                } else {
                    let words = Self::read_words(module, reference, count)?;
                    let mut data = self.saved.clone();
                    data.resize(SAVED_WORDS * 2, 0);
                    for (index, word) in words.iter().enumerate() {
                        data[index * 2..index * 2 + 2].copy_from_slice(&word.to_le_bytes());
                    }
                    self.saved = data;
                    self.save_requested = true;
                }
            }
            0x9a..=0x9c => {
                let [period, repeat] = operands::<2>(vm);
                vm.drop(2);
                let timer = &mut self.timers[(opcode - 0x9a) as usize];
                timer.period = period as i16;
                timer.repeat = repeat != 0;
                if period >= 10 {
                    timer.due = Some(self.now + period as u64);
                }
            }
            0x9d..=0x9f => {
                let timer = &mut self.timers[(opcode - 0x9d) as usize];
                timer.period = 0;
                timer.due = None;
            }
            0xa0 => {
                let seed = vm.pop() as i32 as u32;
                self.random.seed(seed);
            }
            0xa1 => {
                let [a, b] = operands::<2>(vm);
                vm.drop(1);
                let value = if a == b {
                    a
                } else {
                    let (low, high) = (a.min(b), a.max(b));
                    low + self.random.next() % (high - low)
                };
                vm.set_slot(0, value as i16);
            }
            0xa2 => {
                let percent = vm.top() as i32;
                let value = (self.random.next() % 100) < percent;
                vm.set_slot(0, value as i16);
            }
            0xa3 => vm.set_slot(0, vm.top().wrapping_abs()),
            0xa4 => vm.set_slot(0, vm.top().signum()),
            0xa5 | 0xa6 => {
                let angle = (vm.top() as i32).rem_euclid(360);
                let value = if opcode == 0xa5 {
                    match angle {
                        0..=90 => sine(angle),
                        91..=180 => sine(180 - angle),
                        181..=270 => -sine(angle - 180),
                        _ => -sine(360 - angle),
                    }
                } else {
                    match angle {
                        0..=90 => cosine(angle),
                        91..=180 => -cosine(180 - angle),
                        181..=270 => -cosine(angle - 180),
                        _ => cosine(360 - angle),
                    }
                };
                vm.set_slot(0, value as i16);
            }
            0xa7 => {
                let angle = (vm.top() as i32).rem_euclid(180);
                let value = if angle <= 90 { tangent(angle) } else { -tangent(180 - angle) };
                vm.set_slot(0, value as i16);
            }
            0xa8..=0xaa => {
                let value = vm.top() as i32;
                let valid = if opcode == 0xaa {
                    (-99..=100).contains(&value)
                } else {
                    (-100..=100).contains(&value)
                };
                let result = if !valid {
                    32767
                } else {
                    let magnitude = value.abs() as f64 / 100.0;
                    let angle = |v: f64| match opcode {
                        0xa8 => rounded(degrees(libm::asin(v))),
                        0xa9 => rounded(90.0 - degrees(libm::asin(v))),
                        _ => rounded(degrees(libm::atan(v))),
                    };
                    match (opcode, value < 0) {
                        (0xa9, true) => 180 - angle(magnitude),
                        (_, true) => -angle(magnitude),
                        _ => angle(magnitude),
                    }
                };
                vm.set_slot(0, result as i16);
            }
            0xab | 0xad | 0xaf => {
                let [a, b] = operands::<2>(vm);
                vm.drop(1);
                let value = match opcode {
                    0xab => (a + b) / 2,
                    0xad => a.max(b),
                    _ => a.min(b),
                };
                vm.set_slot(0, value as i16);
            }
            0xac | 0xae | 0xb0 => {
                let [a, b, c] = operands::<3>(vm);
                vm.drop(2);
                let value = match opcode {
                    0xac => (a + b + c) / 3,
                    0xae => a.max(b).max(c),
                    _ => a.min(b).min(c),
                };
                vm.set_slot(0, value as i16);
            }
            0xb1 | 0xb2 => {
                let [reference, count] = operands::<2>(vm);
                vm.drop(1);
                let words = Self::read_words(module, reference, count.max(1) as usize)?;
                let mut best = 0;
                for (index, &word) in words.iter().enumerate().skip(1) {
                    if (opcode == 0xb1 && word > words[best]) || (opcode == 0xb2 && word < words[best]) {
                        best = index;
                    }
                }
                vm.set_slot(0, best as i16);
            }
            0xb3 => {
                let [reference, count, target] = operands::<3>(vm);
                vm.drop(2);
                let words = Self::read_words(module, reference, count.max(1) as usize)?;
                let mut best = 0;
                let mut distance = (words[0] as i32 - target).abs();
                for (index, &word) in words.iter().enumerate().skip(1) {
                    if distance == 0 {
                        break;
                    }
                    let candidate = (word as i32 - target).abs();
                    if candidate < distance {
                        best = index;
                        distance = candidate;
                    }
                }
                vm.set_slot(0, best as i16);
            }
            0xb4..=0xb6 => {
                let count = if opcode == 0xb6 { 5 } else { 4 };
                let values: Vec<i32> = (0..count).map(|index| vm.slot(count - 1 - index) as i32).collect();
                let (length, operation) = (values[count as usize - 2], values[count as usize - 1]);
                if opcode == 0xb4 && values[1] == 0 && matches!(operation, 4 | 5) {
                    return Err(if operation == 4 { DIVIDE_BY_ZERO } else { REMAINDER_BY_ZERO });
                }
                vm.drop(count);
                let destination = module.dereference(values[0] as i16).ok_or(BAD_INDEX)?;
                let sources: Vec<Location> = match opcode {
                    0xb5 => vec![module.dereference(values[1] as i16).ok_or(BAD_INDEX)?],
                    0xb6 => vec![
                        module.dereference(values[1] as i16).ok_or(BAD_INDEX)?,
                        module.dereference(values[2] as i16).ok_or(BAD_INDEX)?,
                    ],
                    _ => Vec::new(),
                };
                for index in 0..length.max(0) as usize {
                    let word = |location: Location| location.add(index * 2);
                    let in_range = |module: &Module, location: Location| location.offset + 2 <= module.bytes(location.region).len();
                    let target = word(destination);
                    if !in_range(module, target) || sources.iter().any(|&source| !in_range(module, word(source))) {
                        return Err(BAD_INDEX);
                    }
                    let (left, right) = match opcode {
                        0xb4 => (module.read_word(target), values[1] as i16),
                        0xb5 => (module.read_word(target), module.read_word(word(sources[0]))),
                        _ => (module.read_word(word(sources[0])), module.read_word(word(sources[1]))),
                    };
                    let (left, right) = if opcode == 0xb6 && matches!(operation, 0 | 8) {
                        (left, left)
                    } else {
                        (left, right)
                    };
                    module.write_word(target, vector_operation(operation, left, right)?);
                }
            }
            0xb7 => {
                let [center, value, radius] = operands::<3>(vm);
                vm.drop(2);
                vm.set_slot(0, (center - radius < value && value < center + radius) as i16);
            }
            0xb8 | 0xb9 => {
                let reference = vm.pop() as i32;
                let local = self.wall_clock as i64 + LOCAL_OFFSET_MS;
                let days = local.div_euclid(86_400_000);
                let in_day = local.rem_euclid(86_400_000);
                let words = if opcode == 0xb8 {
                    let (year, month, day) = civil(days);
                    [year as i16, month as i16, day as i16, (days + 4).rem_euclid(7) as i16]
                } else {
                    [
                        (in_day / 3_600_000) as i16,
                        (in_day / 60_000 % 60) as i16,
                        (in_day / 1000 % 60) as i16,
                        (in_day % 1000) as i16,
                    ]
                };
                Self::write_words(module, reference, &words)?;
            }
            0xbc | 0xd3 => {
                vm.drop(2);
                self.stop_timers();
                self.request = Some(Request::SystemEvent(0));
                return Ok(Some(false));
            }
            0xbd => {
                vm.drop(2);
                if let Some(variable) = module.variables.first() {
                    module.write_word(variable.location, 0);
                }
            }
            0xbe => {
                vm.drop(1);
                vm.set_slot(0, 0);
            }
            0xbf => {
                let id = vm.top();
                vm.set_slot(0, if id == -1 { 1 } else { 4 });
            }
            0xc0 => vm.drop(3),
            0xc1 | 0xdb => vm.drop(2),
            0xc2 => {
                vm.drop(2);
                vm.set_slot(0, 0);
            }
            0xc3 | 0xda => {
                vm.drop(6);
                self.stop_timers();
                return Ok(Some(false));
            }
            0xc4 | 0xc5 => {
                if opcode == 0xc4 {
                    vm.drop(1);
                }
                self.request = Some(Request::Exit);
                return Ok(Some(false));
            }
            0xc6 | 0xc7 => {
                vm.drop(if opcode == 0xc6 { 2 } else { 1 });
                if let Some(variable) = module.variables.first() {
                    module.write_word(variable.location, 0);
                }
            }
            0xd2 => {
                if vm.depth() >= 0x40 {
                    return Err(STACK_OVERFLOW);
                }
                vm.push(self.mode as i16)?;
            }
            0xd4..=0xd9 => {
                vm.drop(match opcode {
                    0xd5 => 2,
                    0xd6 => 1,
                    _ => 0,
                });
                self.stop_timers();
                let code = match opcode {
                    0xd4 => 0x0a,
                    0xd5 => 0x0b,
                    0xd9 => 0x0f,
                    _ => 0x0d,
                };
                if opcode != 0xd9 || self.mode != 2 {
                    self.request = Some(Request::SystemEvent(code));
                }
                return Ok(Some(false));
            }
            0xde | 0xdf => {
                vm.drop(3);
                vm.set_slot(0, 1);
            }
            0xe0 => vm.drop(6),
            0xe1 => vm.set_slot(0, if vm.top() == 1 { 0 } else { -1 }),
            0xe2 | 0xe6 | 0xe7 | 0xe8 => {
                vm.drop(6);
                vm.set_slot(0, -1);
            }
            0xe3..=0xe5 | 0xe9..=0xef | 0xf2 => {}
            _ => return Ok(None),
        }
        Ok(Some(true))
    }

    /// Cancels the running timers but keeps their periods, so a later system event restarts them.
    pub fn stop_timers(&mut self) {
        for timer in self.timers.iter_mut() {
            timer.due = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    #[test]
    fn numbers_format_with_flags_and_widths() {
        assert_eq!(
            format(b"%04d|%-3d|%+d|%x|%#X|%c%%", &[-7, 5, 3, -1, 255, b'A' as i32], None),
            b"-007|5  |+3|ffffffff|0XFF|A%"
        );
        // A conversion past the arguments reads 0.
        assert_eq!(format(b"%d,%d", &[1], None), b"1,0");
    }

    #[test]
    fn strings_substitute_every_conversion() {
        assert_eq!(format(b"[%5s][%-4s][%.2s]", &[], Some(b"ab")), b"[   ab][ab  ][ab]");
    }

    fn module_with_resources(sizes: &[usize]) -> Module {
        let mut data = vec![0u8; 0x40];
        let table = data.len();
        for &size in sizes {
            data.extend_from_slice(&[1, 0, size as u8, 0]);
        }
        let stream = data.len();
        for (index, &size) in sizes.iter().enumerate() {
            data.extend(core::iter::repeat_n(index as u8 + 1, size));
        }
        data[0x2c..0x2e].copy_from_slice(&(table as u16).to_le_bytes());
        data[0x2e..0x30].copy_from_slice(&(table as u16).to_le_bytes());
        data[0x30..0x32].copy_from_slice(&(table as u16).to_le_bytes());
        data[0x32..0x34].copy_from_slice(&(stream as u16).to_le_bytes());
        Module::load(&data).unwrap()
    }

    #[test]
    fn resizing_moves_later_heap_resources() {
        let mut module = module_with_resources(&[4, 2]);
        resize(&mut module, 0, 7).unwrap();
        // Growth is rounded up to an even count, and the next resource moves with its bytes.
        assert_eq!(module.resources[0].size, 8);
        let next = module.resources[1].location;
        assert_eq!(&module.heap[next.offset..next.offset + 2], &[2, 2]);
        // Shrinking by 16 bytes or less keeps the size.
        resize(&mut module, 0, 0).unwrap();
        assert_eq!(module.resources[0].size, 8);
        assert_eq!(resize(&mut module, 0, 0x4000), Err(OUT_OF_MEMORY));
    }
}
