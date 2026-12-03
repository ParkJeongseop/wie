//! The module heap, and helpers to move bytes and strings to and from guest memory.

use alloc::{vec, vec::Vec};

use wie_core_arm::{Allocator, ArmCore, HEAP_SIZE};
use wie_util::{ByteRead, ByteWrite, Result, read_generic, write_generic};

use super::{Brew, Interface, add_ref, generic, release};

/// Bytes kept before a block: where the allocation starts and how long the block is.
const HEADER: u32 = 8;
/// Set in a requested size to leave the block uninitialized.
const NO_ZERO: u32 = 0x8000_0000;

/// Allocates a zeroed block the module can later free.
pub fn alloc(core: &mut ArmCore, size: u32) -> Result<u32> {
    let size = size & !NO_ZERO;
    let base = Allocator::alloc(core, size + HEADER + 4)?;
    let block = (base + HEADER + 3) & !3;
    write_generic(core, block - 8, base)?;
    write_generic(core, block - 4, size)?;
    core.write_bytes(block, &vec![0; size as usize])?;
    Ok(block)
}

pub fn block_size(core: &ArmCore, block: u32) -> Result<u32> {
    read_generic(core, block - 4)
}

pub fn free(core: &mut ArmCore, block: u32) -> Result<()> {
    if block == 0 {
        return Ok(());
    }
    let base: u32 = read_generic(core, block - 8)?;
    let size: u32 = read_generic(core, block - 4)?;
    if !Allocator::is_allocated(core, base, size + HEADER + 4).unwrap_or(false) {
        tracing::warn!("Ignoring free of {block:#x}, not a live block");
        return Ok(());
    }
    Allocator::free(core, base, size + HEADER + 4)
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
            alloc(core, a)
        }
        3 => {
            tracing::debug!("IHeap::Realloc({a:#x}, {b:#x})");
            realloc(core, a, b)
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
            Ok((a < HEAP_SIZE / 4) as u32)
        }
        7 => {
            tracing::debug!("IHeap::GetMemStats()");
            Allocator::used_size(core)
        }
        _ => generic(core, brew, Interface::Heap, method),
    }
}
