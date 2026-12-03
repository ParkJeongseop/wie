//! The helper function table: the C library and a few system services, reached through a
//! pointer stored just before a module's first instruction.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

use encoding_rs::EUC_KR;

use wie_backend::canvas::decode_image;
use wie_core_arm::{ArmCore, ResultWriter, SvcId};
use wie_util::{ByteWrite, Result, WieError, read_generic, write_generic};

use crate::encoding::{bytes_from_wide, decode, decode_bytes, wide_from_bytes};

use super::{
    Brew, Interface, alloc, bitmap, free,
    memory::{HEAP_SIZE, read, read_string, read_wide, realloc, used_size, write_string, write_wide},
    names,
};

/// Seconds from the Unix epoch to the epoch of handset time, 6 January 1980.
const HANDSET_EPOCH: u64 = 315_964_800;
/// Handset time is local time; the handsets were sold in one zone, nine hours ahead of UTC.
const LOCAL_OFFSET: u64 = 9 * 3600;

/// Where the variable arguments of a call come from.
enum Arguments {
    /// The call's own arguments, starting at this position.
    Call(usize),
    /// A list in memory.
    List(u32),
}

impl Arguments {
    fn next(&mut self, core: &ArmCore) -> Result<u32> {
        match self {
            Self::Call(position) => {
                *position += 1;
                core.read_param(*position - 1)
            }
            Self::List(address) => {
                *address += 4;
                read_generic(core, *address - 4)
            }
        }
    }
}

fn pad(text: String, width: usize, left: bool, zero: bool) -> String {
    if text.len() >= width {
        text
    } else if left {
        format!("{text:<width$}")
    } else if zero {
        let (sign, digits) = if let Some(digits) = text.strip_prefix('-') {
            ("-", digits)
        } else {
            ("", text.as_str())
        };
        format!("{sign}{}{digits}", "0".repeat(width - text.len()))
    } else {
        format!("{text:>width$}")
    }
}

/// Expands a `printf` format. Text is carried as UTF-16 so that both the narrow and the wide
/// variants share it; `wide` says which kind `%s` arguments and the format itself are.
fn format_text(core: &ArmCore, format: &[u16], arguments: &mut Arguments, wide: bool) -> Result<Vec<u16>> {
    let mut output: Vec<u16> = Vec::new();
    let mut index = 0;
    while index < format.len() {
        let unit = format[index];
        index += 1;
        if unit != b'%' as u16 {
            output.push(unit);
            continue;
        }
        let (mut left, mut zero, mut width, mut precision) = (false, false, 0usize, None);
        let next = |index: &mut usize| {
            let unit = format.get(*index).copied().unwrap_or(0);
            *index += 1;
            char::from_u32(unit as u32).unwrap_or('\0')
        };
        let mut conversion = next(&mut index);
        loop {
            match conversion {
                '-' => left = true,
                '0' if width == 0 && precision.is_none() => zero = true,
                '+' | ' ' | '#' | 'l' | 'h' => {}
                '*' => width = arguments.next(core)? as usize,
                '.' => precision = Some(0usize),
                '0'..='9' => {
                    let digit = conversion as usize - '0' as usize;
                    match &mut precision {
                        Some(value) => *value = *value * 10 + digit,
                        None => width = width * 10 + digit,
                    }
                }
                _ => break,
            }
            conversion = next(&mut index);
        }
        let text = match conversion {
            'd' | 'i' => (arguments.next(core)? as i32).to_string(),
            'u' => arguments.next(core)?.to_string(),
            'x' => format!("{:x}", arguments.next(core)?),
            'X' => format!("{:X}", arguments.next(core)?),
            'p' => format!("{:08x}", arguments.next(core)?),
            'c' => {
                output.extend(core::iter::repeat_n(b' ' as u16, width.saturating_sub(1)));
                output.push(arguments.next(core)? as u16);
                continue;
            }
            's' | 'S' => {
                let pointer = arguments.next(core)?;
                let mut units: Vec<u16> = if wide != (conversion == 'S') {
                    read_wide(core, pointer)?
                } else {
                    read_string(core, pointer)?.into_iter().map(|x| x as u16).collect()
                };
                if let Some(precision) = precision {
                    units.truncate(precision);
                }
                let padding = core::iter::repeat_n(b' ' as u16, width.saturating_sub(units.len()));
                if left {
                    output.extend(units);
                    output.extend(padding);
                } else {
                    output.extend(padding);
                    output.extend(units);
                }
                continue;
            }
            '%' => "%".to_string(),
            '\0' => break,
            other => format!("%{other}"),
        };
        let zero = zero || (precision.is_some_and(|x| x > text.len()) && matches!(conversion, 'd' | 'i' | 'u' | 'x' | 'X'));
        let width = width.max(precision.filter(|_| conversion != 's').unwrap_or(0));
        output.extend(pad(text, width, left, zero && !left).encode_utf16());
    }
    Ok(output)
}

fn narrow(units: &[u16]) -> Vec<u8> {
    units.iter().map(|&x| x as u8).collect()
}

fn widen(bytes: &[u8]) -> Vec<u16> {
    bytes.iter().map(|&x| x as u16).collect()
}

fn compare(left: &[u8], right: &[u8]) -> u32 {
    match left.cmp(right) {
        core::cmp::Ordering::Less => -1i32 as u32,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|x| x == needle)
}

fn parse_integer(text: &[u8], base: u32) -> (i64, usize) {
    let mut index = 0;
    while text.get(index).is_some_and(|x| x.is_ascii_whitespace()) {
        index += 1;
    }
    let negative = match text.get(index) {
        Some(b'-') => {
            index += 1;
            true
        }
        Some(b'+') => {
            index += 1;
            false
        }
        _ => false,
    };
    let mut base = base;
    if (base == 0 || base == 16) && text[index..].len() > 1 && text[index] == b'0' && (text[index + 1] | 0x20) == b'x' {
        index += 2;
        base = 16;
    } else if base == 0 {
        base = if text.get(index) == Some(&b'0') { 8 } else { 10 };
    }
    let mut value: i64 = 0;
    while let Some(digit) = text.get(index).and_then(|x| (*x as char).to_digit(base)) {
        value = value.wrapping_mul(base as i64).wrapping_add(digit as i64);
        index += 1;
    }
    (if negative { -value } else { value }, index)
}

/// A count of days since 1 January 1970 as a civil date.
fn civil(days: i64) -> (u16, u16, u16) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + (month <= 2) as i64;
    (year as u16, month as u16, day as u16)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - (month <= 2) as i64;
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468
}

/// Decodes a bitmap file held in guest memory into a display-format bitmap and describes it.
fn setup_native_image(core: &mut ArmCore, brew: &Brew, buffer: u32, info: u32, reallocated: u32) -> Result<u32> {
    let header = read(core, buffer, 2)?;
    if header != b"BM" {
        tracing::warn!("SetupNativeImage: {:02x?} is not a bitmap file", header);
        return Ok(0);
    }
    // The size a file states may leave out row padding, so take what its dimensions need.
    let header = read(core, buffer, 54)?;
    let field = |offset: usize| u32::from_le_bytes([header[offset], header[offset + 1], header[offset + 2], header[offset + 3]]);
    let (stated, pixels, width, height, depth) = (field(2), field(10), field(18), field(22) as i32, field(28) & 0xffff);
    let stride = (width * depth).div_ceil(32) * 4;
    let size = if field(30) == 0 {
        stated.max(pixels + stride * height.unsigned_abs())
    } else {
        stated
    };
    let mut data = read(core, buffer, size)?;
    data[2..6].copy_from_slice(&size.to_le_bytes());
    let Ok(image) = decode_image(&data) else {
        tracing::warn!(
            "SetupNativeImage: undecodable bitmap of {size} bytes: {:02x?}",
            &data[..data.len().min(70)]
        );
        return Ok(0);
    };
    let bitmap = bitmap::from_image(core, brew, &*image)?;
    if info != 0 {
        write_generic(core, info, [image.width() as u16, image.height() as u16, 256, 0, image.width() as u16])?;
    }
    if reallocated != 0 {
        write_generic(core, reallocated, 1u8)?;
    }
    Ok(bitmap)
}

/// Frees what a module hands back: a bitmap made by the image helper, or a heap block.
fn system_free(core: &mut ArmCore, brew: &Brew, pointer: u32) -> Result<()> {
    if brew.interface_of(core, pointer) == Some(Interface::Bitmap) {
        bitmap::release(core, pointer)?;
        Ok(())
    } else {
        free(core, pointer)
    }
}

pub async fn handle(core: &mut ArmCore, brew: &mut Brew, id: SvcId) -> Result<()> {
    let (_, lr) = core.read_pc_lr()?;
    let name = names::HELPERS.get(id.0 as usize).copied().unwrap_or("?");
    let a = [core.read_param(0)?, core.read_param(1)?, core.read_param(2)?, core.read_param(3)?];
    tracing::trace!("helper {name}({:#x}, {:#x}, {:#x}, {:#x}) from {lr:#x}", a[0], a[1], a[2], a[3]);

    let result: u32 = match name {
        "memmove" | "memset" | "strcpy" | "strcat" | "wstrcpy" | "wstrcat" | "strncpy" if a[0] == 0 => {
            tracing::warn!("{name} to a null destination from {lr:#x}");
            0
        }
        "memmove" => {
            let data = read(core, a[1], a[2])?;
            core.write_bytes(a[0], &data)?;
            a[0]
        }
        "memset" => {
            core.write_bytes(a[0], &alloc::vec![a[1] as u8; a[2] as usize])?;
            a[0]
        }
        "strcpy" => {
            let text = read_string(core, a[1])?;
            write_string(core, a[0], &text)?;
            a[0]
        }
        "strcat" => {
            let length = read_string(core, a[0])?.len() as u32;
            let text = read_string(core, a[1])?;
            write_string(core, a[0] + length, &text)?;
            a[0]
        }
        "strcmp" => {
            let (left, right) = (read_string(core, a[0])?, read_string(core, a[1])?);
            tracing::trace!("strcmp({:?}, {:?})", decode_bytes(&left), decode_bytes(&right));
            compare(&left, &right)
        }
        "strlen" => read_string(core, a[0])?.len() as u32,
        "strchr" | "strrchr" => {
            let text = read_string(core, a[0])?;
            let wanted = a[1] as u8;
            let found = if wanted == 0 {
                Some(text.len())
            } else if name == "strchr" {
                text.iter().position(|&x| x == wanted)
            } else {
                text.iter().rposition(|&x| x == wanted)
            };
            found.map(|x| a[0] + x as u32).unwrap_or(0)
        }
        "sprintf" | "snprintf" | "vsprintf" | "vsnprintf" => {
            let bounded = name.ends_with("nprintf");
            let format_position = if bounded { 2 } else { 1 };
            let format = widen(&read_string(core, a[format_position])?);
            let mut arguments = if name.starts_with('v') {
                Arguments::List(core.read_param(format_position + 1)?)
            } else {
                Arguments::Call(format_position + 1)
            };
            let mut text = narrow(&format_text(core, &format, &mut arguments, false)?);
            let length = text.len() as u32;
            if bounded {
                text.truncate((a[1] as usize).saturating_sub(1));
            }
            if !bounded || a[1] != 0 {
                write_string(core, a[0], &text)?;
            }
            tracing::debug!("{name}() -> {:?}", String::from_utf8_lossy(&text));
            length
        }
        "wstrcpy" => {
            let text = read_wide(core, a[1])?;
            write_wide(core, a[0], &text)?;
            a[0]
        }
        "wstrcat" => {
            let length = read_wide(core, a[0])?.len() as u32;
            let text = read_wide(core, a[1])?;
            write_wide(core, a[0] + length * 2, &text)?;
            a[0]
        }
        "wstrcmp" | "wstrncmp" | "wstricmp" | "wstrnicmp" => {
            let (mut left, mut right) = (read_wide(core, a[0])?, read_wide(core, a[1])?);
            if name.contains('n') {
                left.truncate(a[2] as usize);
                right.truncate(a[2] as usize);
            }
            if name.contains('i') {
                let lower = |x: &mut u16| {
                    if (b'A' as u16..=b'Z' as u16).contains(x) {
                        *x += 32
                    }
                };
                left.iter_mut().for_each(lower);
                right.iter_mut().for_each(lower);
            }
            match left.cmp(&right) {
                core::cmp::Ordering::Less => -1i32 as u32,
                core::cmp::Ordering::Equal => 0,
                core::cmp::Ordering::Greater => 1,
            }
        }
        "wstrlen" => read_wide(core, a[0])?.len() as u32,
        "wstrsize" => read_wide(core, a[0])?.len() as u32 * 2 + 2,
        "wstrchr" | "wstrrchr" => {
            let text = read_wide(core, a[0])?;
            let wanted = a[1] as u16;
            let found = if name == "wstrchr" {
                text.iter().position(|&x| x == wanted)
            } else {
                text.iter().rposition(|&x| x == wanted)
            };
            found.map(|x| a[0] + x as u32 * 2).unwrap_or(0)
        }
        "wsprintf" => {
            let format = read_wide(core, a[2])?;
            let mut text = format_text(core, &format, &mut Arguments::Call(3), true)?;
            text.truncate((a[1] as usize / 2).saturating_sub(1));
            if a[1] >= 2 {
                write_wide(core, a[0], &text)?;
            }
            tracing::debug!("wsprintf() -> {:?}", decode(&text));
            0
        }
        "strtowstr" | "strexpand" => {
            let (source, destination, size) = if name == "strtowstr" { (a[0], a[1], a[2]) } else { (a[0], a[2], a[3]) };
            let mut bytes = read_string(core, source)?;
            if name == "strexpand" && (a[1] as i32) >= 0 {
                bytes.truncate(a[1] as usize);
            }
            let mut text = wide_from_bytes(&bytes);
            text.truncate((size as usize / 2).saturating_sub(1));
            if size >= 2 {
                write_wide(core, destination, &text)?;
            }
            destination
        }
        "wstrtostr" | "wstrcompress" => {
            let (source, destination, size) = if name == "wstrtostr" { (a[0], a[1], a[2]) } else { (a[0], a[2], a[3]) };
            let mut units = read_wide(core, source)?;
            if name == "wstrcompress" && (a[1] as i32) >= 0 {
                units.truncate(a[1] as usize);
            }
            let mut bytes = bytes_from_wide(&units);
            // Cut at a character boundary: a lone lead byte must not end the string.
            let limit = (size as usize).saturating_sub(1);
            if bytes.len() > limit {
                let mut end = 0;
                while end < limit {
                    let step = if bytes[end] >= 0x80 { 2 } else { 1 };
                    if end + step > limit {
                        break;
                    }
                    end += step;
                }
                bytes.truncate(end);
            }
            if size >= 1 {
                write_string(core, destination, &bytes)?;
            }
            destination
        }
        "utf8towstr" => {
            let bytes = read(core, a[0], a[1])?;
            let mut text: Vec<u16> = String::from_utf8_lossy(&bytes).trim_end_matches('\0').encode_utf16().collect();
            text.truncate((a[3] as usize / 2).saturating_sub(1));
            write_wide(core, a[2], &text)?;
            1
        }
        "wstrtoutf8" => {
            let mut units = read_wide(core, a[0])?;
            units.truncate(a[1] as usize);
            let mut bytes = String::from_utf16_lossy(&units).into_bytes();
            bytes.truncate((a[3] as usize).saturating_sub(1));
            write_string(core, a[2], &bytes)?;
            1
        }
        "wstrlower" | "wstrupper" => {
            let mut text = read_wide(core, a[0])?;
            for unit in text.iter_mut() {
                if name == "wstrlower" && (b'A' as u16..=b'Z' as u16).contains(unit) {
                    *unit += 32;
                } else if name == "wstrupper" && (b'a' as u16..=b'z' as u16).contains(unit) {
                    *unit -= 32;
                }
            }
            write_wide(core, a[0], &text)?;
            0
        }
        "strlower" | "strupper" => {
            let mut text = read_string(core, a[0])?;
            if name == "strlower" {
                text.make_ascii_lowercase();
            } else {
                text.make_ascii_uppercase();
            }
            write_string(core, a[0], &text)?;
            a[0]
        }
        "SetupNativeImage" => {
            tracing::debug!("SetupNativeImage({:#x}, {:#x}, {:#x}, {:#x})", a[0], a[1], a[2], a[3]);
            setup_native_image(core, brew, a[1], a[2], a[3])?
        }
        "malloc" => {
            // Running out is an answer, not a fault: modules ask for more than there is to learn
            // how much there is.
            let block = match alloc(core, a[0]) {
                Err(WieError::AllocationFailure) => 0,
                other => other?,
            };
            tracing::debug!("malloc({:#x}) -> {block:#x}", a[0]);
            block
        }
        "free" | "sysfree" => {
            tracing::debug!("{name}({:#x})", a[0]);
            system_free(core, brew, a[0])?;
            0
        }
        "realloc" => {
            let block = match realloc(core, a[0], a[1]) {
                Err(WieError::AllocationFailure) => 0,
                other => other?,
            };
            tracing::debug!("realloc({:#x}, {:#x}) -> {block:#x}", a[0], a[1]);
            block
        }
        "wstrdup" => {
            let text = read_wide(core, a[0])?;
            let copy = alloc(core, text.len() as u32 * 2 + 2)?;
            write_wide(core, copy, &text)?;
            copy
        }
        "strdup" => {
            if a[0] == 0 {
                0
            } else {
                let text = read_string(core, a[0])?;
                let copy = alloc(core, text.len() as u32 + 1)?;
                write_string(core, copy, &text)?;
                copy
            }
        }
        "OEMStrLen" => read_string(core, a[0])?.len() as u32,
        "OEMStrSize" => read_string(core, a[0])?.len() as u32 + 1,
        "GetAEEVersion" => {
            tracing::debug!("GetAEEVersion({:#x}, {}, {:#x})", a[0], a[1], a[2]);
            // The text is written for the two plain forms only. A module asking for another form
            // has been seen to pass a size larger than its buffer and use only the number.
            if a[0] != 0 && a[1] != 0 {
                if a[2] == 1 {
                    write_string(core, a[0], &b"2.1.3"[..(a[1] as usize - 1).min(5)])?;
                } else if a[2] == 0 {
                    write_wide(core, a[0], &widen(b"2.1.3")[..(a[1] as usize / 2).saturating_sub(1).min(5)])?;
                }
            }
            0x0201_0003
        }
        "atoi" => parse_integer(&read_string(core, a[0])?, 10).0 as u32,
        "strtoul" => {
            let text = read_string(core, a[0])?;
            let (value, used) = parse_integer(&text, a[2]);
            if a[1] != 0 {
                write_generic(core, a[1], a[0] + used as u32)?;
            }
            value as u32
        }
        "dbgprintf" => {
            let format = widen(&read_string(core, a[0])?);
            let text = narrow(&format_text(core, &format, &mut Arguments::Call(1), false)?);
            tracing::info!("dbgprintf: {}", EUC_KR.decode(&text).0.trim_end());
            0
        }
        "LocalTimeOffset" => {
            if a[0] != 0 {
                write_generic(core, a[0], 0u8)?;
            }
            LOCAL_OFFSET as u32
        }
        "GetRand" => {
            tracing::debug!("GetRand({:#x}, {})", a[0], a[1]);
            let mut state = brew.system.random_state();
            let bytes: Vec<u8> = (0..a[1])
                .map(|_| {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (state >> 16) as u8
                })
                .collect();
            brew.system.set_random_state(state);
            core.write_bytes(a[0], &bytes)?;
            0
        }
        "GetTimeMS" => (((brew.now() / 1000 + LOCAL_OFFSET) % 86_400) * 1000 + brew.now() % 1000) as u32,
        "GetUpTimeMS" => (brew.now() - brew.state.lock().started) as u32 + 60_000,
        "GetSeconds" => (brew.now() / 1000 + LOCAL_OFFSET).saturating_sub(HANDSET_EPOCH) as u32,
        "GetUTCSeconds" => (brew.now() / 1000).saturating_sub(HANDSET_EPOCH) as u32,
        "GetJulianDate" => {
            let seconds = if a[0] == 0 {
                (brew.now() / 1000 + LOCAL_OFFSET).saturating_sub(HANDSET_EPOCH)
            } else {
                a[0] as u64
            } + HANDSET_EPOCH;
            let days = (seconds / 86_400) as i64;
            let (year, month, day) = civil(days);
            let time = seconds % 86_400;
            // Day of the week counts from Monday.
            let weekday = (days + 3).rem_euclid(7) as u16;
            write_generic(
                core,
                a[1],
                [
                    year,
                    month,
                    day,
                    (time / 3600) as u16,
                    (time / 60 % 60) as u16,
                    (time % 60) as u16,
                    weekday,
                ],
            )?;
            0
        }
        "JulianToSeconds" => {
            let date: [u16; 7] = read_generic(core, a[0])?;
            let days = days_from_civil(date[0] as i64, date[1] as i64, date[2] as i64);
            let seconds = days * 86_400 + date[3] as i64 * 3600 + date[4] as i64 * 60 + date[5] as i64;
            (seconds - HANDSET_EPOCH as i64) as u32
        }
        "GetAppInstance" => brew.applet(core),
        "strncpy" => {
            let mut text = read_string(core, a[1])?;
            text.resize(a[2] as usize, 0);
            core.write_bytes(a[0], &text)?;
            a[0]
        }
        "strlcpy" => {
            let text = read_string(core, a[1])?;
            if a[2] != 0 {
                write_string(core, a[0], &text[..text.len().min(a[2] as usize - 1)])?;
            }
            text.len() as u32
        }
        "strlcat" => {
            let existing = read_string(core, a[0])?.len();
            let text = read_string(core, a[1])?;
            if (a[2] as usize) > existing + 1 {
                let room = a[2] as usize - existing - 1;
                write_string(core, a[0] + existing as u32, &text[..text.len().min(room)])?;
            }
            (existing + text.len()) as u32
        }
        "wstrlcpy" => {
            let text = read_wide(core, a[1])?;
            if a[2] != 0 {
                write_wide(core, a[0], &text[..text.len().min(a[2] as usize - 1)])?;
            }
            text.len() as u32
        }
        "wstrlcat" => {
            let existing = read_wide(core, a[0])?.len();
            let text = read_wide(core, a[1])?;
            if (a[2] as usize) > existing + 1 {
                let room = a[2] as usize - existing - 1;
                write_wide(core, a[0] + existing as u32 * 2, &text[..text.len().min(room)])?;
            }
            (existing + text.len()) as u32
        }
        "wstrncopyn" => {
            let mut text = read_wide(core, a[2])?;
            if (a[3] as i32) >= 0 {
                text.truncate(a[3] as usize);
            }
            text.truncate((a[1] as usize / 2).saturating_sub(1));
            if a[1] >= 2 {
                write_wide(core, a[0], &text)?;
            }
            text.len() as u32
        }
        "strncmp" | "stricmp" | "strnicmp" => {
            let (mut left, mut right) = (read_string(core, a[0])?, read_string(core, a[1])?);
            if name.contains('n') {
                left.truncate(a[2] as usize);
                right.truncate(a[2] as usize);
            }
            if name.contains('i') {
                left.make_ascii_lowercase();
                right.make_ascii_lowercase();
            }
            compare(&left, &right)
        }
        "strstr" | "stristr" => {
            let (mut haystack, mut needle) = (read_string(core, a[0])?, read_string(core, a[1])?);
            if name == "stristr" {
                haystack.make_ascii_lowercase();
                needle.make_ascii_lowercase();
            }
            find(&haystack, &needle).map(|x| a[0] + x as u32).unwrap_or(0)
        }
        "memstr" => {
            let haystack = read(core, a[0], a[2])?;
            find(&haystack, &read_string(core, a[1])?).map(|x| a[0] + x as u32).unwrap_or(0)
        }
        "memcmp" => compare(&read(core, a[0], a[2])?, &read(core, a[1], a[2])?),
        "memchr" => read(core, a[0], a[2])?
            .iter()
            .position(|&x| x == a[1] as u8)
            .map(|x| a[0] + x as u32)
            .unwrap_or(0),
        "strbegins" => read_string(core, a[1])?.starts_with(&read_string(core, a[0])?) as u32,
        "strends" => read_string(core, a[1])?.ends_with(&read_string(core, a[0])?) as u32,
        "swapl" => a[0].swap_bytes(),
        "swaps" => (a[0] as u16).swap_bytes() as u32,
        "GetFSFree" => {
            if a[0] != 0 {
                write_generic(core, a[0], 0x40_0000u32)?;
            }
            0x20_0000
        }
        "GetRAMFree" => {
            let free = HEAP_SIZE - used_size(core)?;
            if a[0] != 0 {
                write_generic(core, a[0], HEAP_SIZE)?;
            }
            if a[1] != 0 {
                write_generic(core, a[1], free)?;
            }
            free
        }
        "wwritelong" | "wwritelongex" => {
            let text: Vec<u16> = (a[1] as i32).to_string().encode_utf16().collect();
            write_wide(core, a[0], &text)?;
            a[0] + text.len() as u32 * 2
        }
        "dbgheapmark" => a[0],
        "lockmem" | "unlockmem" | "dumpheap" | "dbgevent" | "getlasterror" => 0,
        "setstaticptr" => {
            tracing::debug!("setstaticptr({}, {:#x})", a[0], a[1]);
            0
        }
        "sleep" => {
            tracing::debug!("sleep({})", a[0]);
            brew.system.sleep(a[0] as u64).await;
            0
        }
        "f_op" | "f_cmp" | "f_assignstr" | "f_assignint" | "f_calc" | "f_toint" | "f_get" | "trunc" | "utrunc" | "strtod" | "wstrtofloat"
        | "floattowstr" => {
            return float(core, brew, name, a, lr).await;
        }
        _ => {
            brew.stub(0, id.0, &format!("helper {name}"), core);
            0
        }
    };

    brew.check_heap(core, || format!("helper {name}"));
    result.write(core, lr)
}

/// Helpers that take or return doubles. A double travels as two words, low word first.
async fn float(core: &mut ArmCore, _brew: &Brew, name: &str, a: [u32; 4], lr: u32) -> Result<()> {
    let double = |low: u32, high: u32| f64::from_bits((high as u64) << 32 | low as u64);
    let (first, second) = (double(a[0], a[1]), double(a[2], a[3]));
    let kind = core.read_param(4).unwrap_or(0);
    tracing::debug!("{name}({first}, {second}, {kind})");
    let result: f64 = match name {
        "f_op" => match kind {
            0 => first + second,
            1 => first - second,
            2 => first * second,
            3 => first / second,
            9 => pow(first, second),
            _ => 0.0,
        },
        "f_cmp" => {
            let answer = match kind {
                4 => first < second,
                5 => first <= second,
                6 => first == second,
                7 => first > second,
                8 => first >= second,
                _ => false,
            };
            return (answer as u32).write(core, lr);
        }
        "f_assignint" => a[0] as i32 as f64,
        "f_assignstr" | "strtod" => {
            let text = read_string(core, a[0])?;
            String::from_utf8_lossy(&text).trim().parse().unwrap_or(0.0)
        }
        "wstrtofloat" => String::from_utf16_lossy(&read_wide(core, a[0])?).trim().parse().unwrap_or(0.0),
        "f_calc" => match a[2] {
            10 => floor(first),
            11 => -floor(-first),
            12 => sqrt(first),
            _ => 0.0,
        },
        "f_get" => {
            if a[0] == 14 {
                f32::MAX as f64
            } else {
                f64::MAX
            }
        }
        "f_toint" | "trunc" | "utrunc" => return (first as i64 as u32).write(core, lr),
        "floattowstr" => {
            let text: Vec<u16> = format!("{first}").encode_utf16().collect();
            write_wide(core, a[2], &text[..text.len().min((a[3] as usize / 2).saturating_sub(1))])?;
            return 1u32.write(core, lr);
        }
        _ => 0.0,
    };
    result.write(core, lr)
}

fn floor(value: f64) -> f64 {
    let truncated = value as i64 as f64;
    if truncated > value { truncated - 1.0 } else { truncated }
}

fn sqrt(value: f64) -> f64 {
    if value <= 0.0 {
        return 0.0;
    }
    let mut guess = value.max(1.0);
    for _ in 0..64 {
        guess = (guess + value / guess) / 2.0;
    }
    guess
}

fn pow(base: f64, exponent: f64) -> f64 {
    // Whole exponents cover what modules ask for; others fall back to the base itself.
    let whole = exponent as i32;
    if whole as f64 != exponent {
        return base;
    }
    let mut result = 1.0;
    for _ in 0..whole.unsigned_abs() {
        result *= base;
    }
    if whole < 0 { 1.0 / result } else { result }
}
