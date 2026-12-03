//! The module heap, and helpers to move bytes and strings to and from guest memory.

use alloc::{format, vec, vec::Vec};

use wie_core_arm::ArmCore;
use wie_util::{ByteRead, ByteWrite, Result, WieError, read_generic, write_generic};

use super::{Brew, Interface, add_ref, generic, release};

/// The module heap: one stretch of memory handed out lowest address first, as a handset's small
/// heap was. Modules lean on that closeness: some tell a pointer into the heap from other words
/// by its upper bits matching those of a block they hold.
///
/// The heap starts with two words, the lowest block that may be free and the bytes in use. Each
/// block has an eight-byte header: its size with bit 0 set while in use, and the size of the
/// block before it.
pub const HEAP_BASE: u32 = 0x0200_0000;
pub const HEAP_SIZE: u32 = 0x0060_0000;
const HEAP_MARGIN: u32 = 0x0100_0000;
const FIRST_BLOCK: u32 = HEAP_BASE + 8;
const HEADER: u32 = 8;
const USED: u32 = 1;
const SLACK: u32 = 64;
/// Set in a requested size to leave the block uninitialized.
const NO_ZERO: u32 = 0x8000_0000;

pub fn init(core: &mut ArmCore) -> Result<()> {
    // Memory on either side of the heap is there too, as a handset's RAM around its heap was:
    // modules follow stale and miscomputed pointers a little way outside it and read on.
    core.map(HEAP_BASE - HEAP_MARGIN, HEAP_SIZE + HEAP_MARGIN * 2)?;
    // Modules unpack code into the heap and replace it there; their handsets' processors had no
    // instruction cache to flush.
    core.interpret_code_in(HEAP_BASE, HEAP_SIZE);
    write_generic(core, HEAP_BASE, [FIRST_BLOCK, 0u32])?;
    write_generic(core, FIRST_BLOCK, [HEAP_BASE + HEAP_SIZE - FIRST_BLOCK, 0u32])
}

/// Allocates a zeroed block the module can later free.
pub fn alloc(core: &mut ArmCore, size: u32) -> Result<u32> {
    let size = size & !NO_ZERO;
    // Spare room follows every block. Modules size a bitmap file's buffer without its row
    // padding and then write the padded rows, up to three bytes a row past the end; on a handset
    // that landed in unused heap.
    let needed = ((size + size / 4 + SLACK + 7) & !7) + HEADER;
    let [hint, used]: [u32; 2] = read_generic(core, HEAP_BASE)?;
    let end = HEAP_BASE + HEAP_SIZE;

    let mut header = hint;
    let mut lowest_free = None;
    while header < end {
        let [length, previous]: [u32; 2] = read_generic(core, header)?;
        if length & !7 < HEADER || header + (length & !7) > end {
            return Err(WieError::FatalError(format!(
                "The heap is damaged at {header:#x}: block length {length:#x}"
            )));
        }
        if length & USED == 0 {
            if length >= needed {
                // Split off the rest unless it is too small to be a block.
                let taken = if length - needed >= HEADER + 8 { needed } else { length };
                if taken < length {
                    write_generic(core, header + taken, [length - taken, taken])?;
                    if header + length < end {
                        write_generic(core, header + length + 4, length - taken)?;
                    }
                }
                write_generic(core, header, [taken | USED, previous])?;
                let next_hint = lowest_free.unwrap_or(header + taken).min(end - HEADER);
                write_generic(core, HEAP_BASE, [next_hint, used + taken])?;
                // The block is zeroed; the spare room after it is not all zero, as memory past a
                // block on a handset held whatever was there before. A scan that runs off the end
                // of a block, for the end of a string or of a line, finds either within two bytes.
                let mut contents = vec![0; (taken - HEADER) as usize];
                for (index, byte) in contents.iter_mut().enumerate().skip(size as usize) {
                    *byte = if index % 2 == 0 { 0 } else { b'\n' };
                }
                core.write_bytes(header + HEADER, &contents)?;
                return Ok(header + HEADER);
            }
            lowest_free.get_or_insert(header);
        }
        header += length & !7;
    }

    Err(WieError::AllocationFailure)
}

/// Walks the heap and returns the first block whose header does not fit its neighbours.
pub fn first_damage(core: &ArmCore) -> Option<u32> {
    let end = HEAP_BASE + HEAP_SIZE;
    let (mut header, mut before) = (FIRST_BLOCK, 0);
    while header < end {
        let [length, previous]: [u32; 2] = read_generic(core, header).ok()?;
        if length & !7 < HEADER || header + (length & !7) > end || previous != before {
            return Some(header);
        }
        before = length & !7;
        header += before;
    }
    None
}

fn live_block(core: &ArmCore, block: u32) -> Option<u32> {
    if !(FIRST_BLOCK + HEADER..HEAP_BASE + HEAP_SIZE).contains(&block) || block & 7 != 0 {
        return None;
    }
    let length: u32 = read_generic(core, block - HEADER).ok()?;
    let fits = length & !7 >= HEADER && block - HEADER + (length & !7) <= HEAP_BASE + HEAP_SIZE;
    (length & USED != 0 && fits).then_some(length & !7)
}

pub fn block_size(core: &ArmCore, block: u32) -> Result<u32> {
    Ok(live_block(core, block).map(|x| x - HEADER).unwrap_or(0))
}

pub fn used_size(core: &ArmCore) -> Result<u32> {
    read_generic(core, HEAP_BASE + 4)
}

pub fn free(core: &mut ArmCore, block: u32) -> Result<()> {
    if block == 0 {
        return Ok(());
    }
    let Some(mut length) = live_block(core, block) else {
        tracing::debug!("Ignoring free of {block:#x}, not a live block");
        return Ok(());
    };
    let end = HEAP_BASE + HEAP_SIZE;
    let [hint, used]: [u32; 2] = read_generic(core, HEAP_BASE)?;
    let mut header = block - HEADER;
    let freed = length;
    let mut previous: u32 = read_generic(core, header + 4)?;

    // Join with the free blocks on either side.
    if header + length < end {
        let [next, before]: [u32; 2] = read_generic(core, header + length)?;
        if before != length {
            tracing::warn!("The block at {block:#x} ({length:#x} bytes) was written past its end");
        }
        if next & USED == 0 {
            // An absorbed header is wiped, so that a stale pointer to its block is not taken
            // for a live one: modules free blocks twice.
            write_generic(core, header + length, [0u32, 0])?;
            length += next;
        }
    }
    if previous != 0 {
        let [before, further]: [u32; 2] = read_generic(core, header - previous)?;
        if before & USED == 0 {
            write_generic(core, header, [0u32, 0])?;
            header -= previous;
            length += before;
            previous = further;
        }
    }
    write_generic(core, header, [length, previous])?;
    if header + length < end {
        write_generic(core, header + length + 4, length)?;
    }
    write_generic(core, HEAP_BASE, [hint.min(header), used.saturating_sub(freed)])
}

pub fn realloc(core: &mut ArmCore, block: u32, size: u32) -> Result<u32> {
    if block == 0 {
        return alloc(core, size);
    }
    if size & !NO_ZERO == 0 {
        free(core, block)?;
        return Ok(0);
    }
    let old = block_size(core, block)?;
    let new = alloc(core, size)?;
    let kept = read(core, block, old.min(size & !NO_ZERO))?;
    core.write_bytes(new, &kept)?;
    free(core, block)?;
    Ok(new)
}

pub fn read(core: &ArmCore, address: u32, length: u32) -> Result<Vec<u8>> {
    let mut result = vec![0; length as usize];
    if length != 0 {
        core.read_bytes(address, &mut result)?;
    }
    Ok(result)
}

/// A NUL-terminated byte string, without the terminator.
pub fn read_string(core: &ArmCore, address: u32) -> Result<Vec<u8>> {
    if address == 0 {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    let mut chunk = [0u8; 32];
    loop {
        // A chunk may end at the edge of mapped memory, so read up to the next 32-byte boundary.
        let at = address + result.len() as u32;
        let length = 32 - (at & 31) as usize;
        core.read_bytes(at, &mut chunk[..length])?;
        if let Some(end) = chunk[..length].iter().position(|&x| x == 0) {
            result.extend_from_slice(&chunk[..end]);
            return Ok(result);
        }
        result.extend_from_slice(&chunk[..length]);
    }
}

/// A NUL-terminated string of 16-bit characters, without the terminator.
pub fn read_wide(core: &ArmCore, address: u32) -> Result<Vec<u16>> {
    let mut result = Vec::new();
    if address == 0 {
        return Ok(result);
    }
    loop {
        let unit: u16 = read_generic(core, address + result.len() as u32 * 2)?;
        if unit == 0 {
            return Ok(result);
        }
        result.push(unit);
    }
}

pub fn write_string(core: &mut ArmCore, address: u32, bytes: &[u8]) -> Result<()> {
    core.write_bytes(address, bytes)?;
    core.write_bytes(address + bytes.len() as u32, &[0])
}

pub fn write_wide(core: &mut ArmCore, address: u32, units: &[u16]) -> Result<()> {
    let mut bytes: Vec<u8> = units.iter().flat_map(|x| x.to_le_bytes()).collect();
    bytes.extend_from_slice(&[0, 0]);
    core.write_bytes(address, &bytes)
}

pub async fn call_heap(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let (a, b) = (core.read_param(1)?, core.read_param(2)?);
    match method {
        0 => add_ref(core, object),
        1 => release(core, object),
        2 => {
            tracing::debug!("IHeap::Malloc({a:#x})");
            match alloc(core, a) {
                Err(WieError::AllocationFailure) => Ok(0),
                other => other,
            }
        }
        3 => {
            tracing::debug!("IHeap::Realloc({a:#x}, {b:#x})");
            match realloc(core, a, b) {
                Err(WieError::AllocationFailure) => Ok(0),
                other => other,
            }
        }
        4 => {
            tracing::debug!("IHeap::Free({a:#x})");
            free(core, a)?;
            Ok(0)
        }
        5 => {
            tracing::debug!("IHeap::StrDup({a:#x})");
            let text = read_wide(core, a)?;
            let copy = alloc(core, text.len() as u32 * 2 + 2)?;
            write_wide(core, copy, &text)?;
            Ok(copy)
        }
        6 => {
            tracing::debug!("IHeap::CheckAvail({a:#x})");
            Ok((a < HEAP_SIZE - used_size(core)?) as u32)
        }
        7 => {
            tracing::debug!("IHeap::GetMemStats()");
            used_size(core)
        }
        _ => generic(core, brew, Interface::Heap, method),
    }
}
