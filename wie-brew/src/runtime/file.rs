//! Files of the module's own directory, and streams over memory.

use alloc::{
    string::{String, ToString},
    vec,
    vec::Vec,
};

use bytemuck::{Pod, Zeroable};

use wie_core_arm::ArmCore;
use wie_util::{ByteWrite, Result, read_generic, write_generic};

use super::{
    Brew, EFAILED, Interface, SUCCESS, Timer, add_ref, alloc, free, generic,
    memory::{read, read_string, write_string},
    release,
};

const MODE_READ: u32 = 1;
const MODE_CREATE: u32 = 4;
const MODE_APPEND: u32 = 8;

const EFILEEXISTS: u32 = 0x100;
const EFILENOEXISTS: u32 = 0x101;

const REMOVED_LEDGER: &str = ".removed";

const SEEK_START: u32 = 0;
const SEEK_END: u32 = 1;

/// Length of the name field of a file's description.
const NAME_LENGTH: usize = 64;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct File {
    vtable: u32,
    references: u32,
    path: u32,
    position: u32,
    mode: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MemoryStream {
    vtable: u32,
    references: u32,
    buffer: u32,
    size: u32,
    position: u32,
}

/// The key a guest path is stored under: lower case, without a leading directory marker.
pub fn normalize(path: &[u8]) -> String {
    let path = String::from_utf8_lossy(path).replace('\\', "/").to_ascii_lowercase();
    let path = path.strip_prefix("fs:/~/").unwrap_or(&path);
    path.trim_start_matches("./").trim_matches('/').to_string()
}

impl Brew {
    /// Where the file a guest path names is stored.
    pub fn storage_path(&self, key: &str) -> String {
        self.state.lock().files.get(key).cloned().unwrap_or_else(|| key.to_string())
    }

    /// Reads the ledger of deleted packaged files.
    pub async fn load_removed(&self) {
        let mut data = vec![0; 0x4000];
        if let Some(read) = self.system.filesystem().read(REMOVED_LEDGER, 0, data.len(), &mut data).await {
            let names = String::from_utf8_lossy(&data[..read])
                .lines()
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect();
            self.state.lock().removed = names;
        }
    }

    async fn save_removed(&self) {
        let ledger = self.state.lock().removed.join("\n");
        self.system.filesystem().truncate(REMOVED_LEDGER, 0).await;
        self.system.filesystem().write(REMOVED_LEDGER, 0, ledger.as_bytes()).await;
    }

    /// Deletes a file. Returns whether it was there.
    pub async fn remove_file(&self, key: &str) -> bool {
        if self.file_size(key).await.is_none() {
            return false;
        }
        let path = self.storage_path(key);
        self.system.filesystem().remove(&path).await;
        if self.system.filesystem().exists(&path).await {
            self.state.lock().removed.push(key.to_string());
            self.save_removed().await;
        }
        true
    }

    /// Makes an empty file, in place of anything deleted or packaged under that name.
    pub async fn create_file(&self, key: &str) {
        let path = self.storage_path(key);
        self.system.filesystem().write(&path, 0, &[]).await;
        self.system.filesystem().truncate(&path, 0).await;
        let restored = {
            let mut state = self.state.lock();
            state.files.entry(key.to_string()).or_insert_with(|| key.to_string());
            let before = state.removed.len();
            state.removed.retain(|x| x != key);
            before != state.removed.len()
        };
        if restored {
            self.save_removed().await;
        }
    }

    pub async fn file_size(&self, key: &str) -> Option<usize> {
        if key == REMOVED_LEDGER || self.state.lock().removed.iter().any(|x| x == key) {
            return None;
        }
        let path = self.storage_path(key);
        self.system.filesystem().size(&path).await
    }

    pub async fn read_file(&self, key: &str) -> Option<Vec<u8>> {
        let path = self.storage_path(key);
        let size = self.system.filesystem().size(&path).await?;
        let mut data = vec![0; size];
        let read = self.system.filesystem().read(&path, 0, size, &mut data).await?;
        data.truncate(read);
        Some(data)
    }
}

fn write_info(core: &mut ArmCore, info: u32, name: &str, size: u32, directory: bool) -> Result<()> {
    core.write_bytes(info, &[0; 12 + NAME_LENGTH])?;
    write_generic(core, info, if directory { 0x10u8 } else { 0u8 })?;
    write_generic(core, info + 8, size)?;
    let name = &name.as_bytes()[..name.len().min(NAME_LENGTH - 1)];
    write_string(core, info + 12, name)
}

pub async fn call_manager(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let (a, b) = (core.read_param(1)?, core.read_param(2)?);
    match method {
        0 => add_ref(core, object),
        1 => release(core, object),
        2 => {
            let key = normalize(&read_string(core, a)?);
            let mode = b & 0xff;
            let size = brew.file_size(&key).await;
            tracing::debug!("IFileMgr::OpenFile({key}, {mode}) size {size:?}");
            if mode & MODE_CREATE != 0 {
                if size.is_some() {
                    write_generic(core, object + 8, EFILEEXISTS)?;
                    return Ok(0);
                }
                brew.create_file(&key).await;
            } else if size.is_none() {
                write_generic(core, object + 8, EFILENOEXISTS)?;
                return Ok(0);
            }
            write_generic(core, object + 8, SUCCESS)?;

            let file = brew.new_object(core, Interface::File, size_of::<File>() as u32)?;
            let path = alloc(core, key.len() as u32 + 1)?;
            write_string(core, path, key.as_bytes())?;
            let mut record: File = read_generic(core, file)?;
            record.path = path;
            record.mode = mode;
            record.position = if mode & MODE_APPEND != 0 { size.unwrap_or(0) as u32 } else { 0 };
            write_generic(core, file, record)?;
            Ok(file)
        }
        3 => {
            let key = normalize(&read_string(core, a)?);
            let size = brew.file_size(&key).await;
            tracing::debug!("IFileMgr::GetInfo({key}) size {size:?}");
            let Some(size) = size else {
                write_generic(core, object + 8, EFILENOEXISTS)?;
                return Ok(EFAILED);
            };
            write_info(core, b, &key, size as u32, false)?;
            Ok(SUCCESS)
        }
        4 => {
            let key = normalize(&read_string(core, a)?);
            tracing::debug!("IFileMgr::Remove({key})");
            Ok(if brew.remove_file(&key).await { SUCCESS } else { EFAILED })
        }
        5 | 6 => {
            tracing::debug!(
                "IFileMgr::{}({})",
                if method == 5 { "MkDir" } else { "RmDir" },
                normalize(&read_string(core, a)?)
            );
            Ok(SUCCESS)
        }
        7 => {
            let key = normalize(&read_string(core, a)?);
            let exists = brew.file_size(&key).await.is_some() || {
                let prefix = alloc::format!("{key}/");
                key.is_empty() || brew.state.lock().files.keys().any(|x| x.starts_with(&prefix))
            };
            tracing::debug!("IFileMgr::Test({key}) -> {exists}");
            Ok(if exists { SUCCESS } else { EFAILED })
        }
        8 => {
            tracing::debug!("IFileMgr::GetFreeSpace({a:#x})");
            if a != 0 {
                write_generic(core, a, 0x40_0000u32)?;
            }
            Ok(0x20_0000)
        }
        9 => {
            let error: u32 = read_generic(core, object + 8)?;
            tracing::debug!("IFileMgr::GetLastError() -> {error:#x}");
            Ok(error)
        }
        10 => {
            let directory = normalize(&read_string(core, a)?);
            tracing::debug!("IFileMgr::EnumInit({directory}, {b})");
            let prefix = if directory.is_empty() {
                String::new()
            } else {
                alloc::format!("{directory}/")
            };
            let names: Vec<String> = brew
                .state
                .lock()
                .files
                .keys()
                .filter(|x| x.starts_with(&prefix) && !x[prefix.len()..].contains('/'))
                .cloned()
                .collect();
            let removed = brew.state.lock().removed.clone();
            let names: Vec<String> = names.into_iter().filter(|x| !removed.contains(x)).collect();
            // The listing is kept as one string of names, each ended by a newline.
            let listing = if b & 0xff != 0 { String::new() } else { names.join("\n") };
            let previous: u32 = read_generic(core, object + 12)?;
            free(core, previous)?;
            let buffer = alloc(core, listing.len() as u32 + 1)?;
            write_string(core, buffer, listing.as_bytes())?;
            write_generic(core, object + 12, buffer)?;
            write_generic(core, object + 16, 0u32)?;
            Ok(SUCCESS)
        }
        11 => {
            let buffer: u32 = read_generic(core, object + 12)?;
            let offset: u32 = read_generic(core, object + 16)?;
            if buffer == 0 {
                return Ok(0);
            }
            let listing = read_string(core, buffer + offset)?;
            if listing.is_empty() {
                return Ok(0);
            }
            let end = listing.iter().position(|&x| x == b'\n').unwrap_or(listing.len());
            let key = String::from_utf8_lossy(&listing[..end]).to_string();
            write_generic(core, object + 16, offset + (end as u32 + 1).min(listing.len() as u32))?;
            let size = brew.file_size(&key).await.unwrap_or(0);
            tracing::debug!("IFileMgr::EnumNext() -> {key}");
            write_info(core, a, &key, size as u32, false)?;
            Ok(1)
        }
        12 => {
            let from = normalize(&read_string(core, a)?);
            let to = normalize(&read_string(core, b)?);
            tracing::debug!("IFileMgr::Rename({from}, {to})");
            let Some(data) = brew.read_file(&from).await else {
                return Ok(EFAILED);
            };
            brew.create_file(&to).await;
            let path = brew.storage_path(&to);
            brew.system.filesystem().write(&path, 0, &data).await;
            brew.remove_file(&from).await;
            Ok(SUCCESS)
        }
        _ => generic(core, brew, Interface::FileMgr, method),
    }
}

pub async fn call_file(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let (a, b) = (core.read_param(1)?, core.read_param(2)?);
    let mut file: File = read_generic(core, object)?;
    let key = String::from_utf8_lossy(&read_string(core, file.path)?).to_string();
    match method {
        0 => add_ref(core, object),
        1 => {
            let left = release(core, object)?;
            if left == 0 {
                tracing::debug!("IFile::Release({key})");
                free(core, file.path)?;
                free(core, object)?;
            }
            Ok(left)
        }
        2 => {
            tracing::debug!("IFile::Readable({a:#x}, {b:#x})");
            let due = brew.now();
            brew.state.lock().timers.push(Timer { due, function: a, user: b });
            Ok(0)
        }
        3 => {
            let path = brew.storage_path(&key);
            let mut data = vec![0; b as usize];
            let count = brew
                .system
                .filesystem()
                .read(&path, file.position as usize, b as usize, &mut data)
                .await
                .unwrap_or(0);
            tracing::debug!("IFile::Read({key}, {a:#x}, {b}) at {} -> {count}", file.position);
            core.write_bytes(a, &data[..count])?;
            file.position += count as u32;
            write_generic(core, object, file)?;
            Ok(count as u32)
        }
        4 => Ok(0),
        5 => {
            if file.mode & MODE_READ != 0 {
                return Ok(0);
            }
            let data = read(core, a, b)?;
            let path = brew.storage_path(&key);
            let count = brew.system.filesystem().write(&path, file.position as usize, &data).await;
            tracing::debug!("IFile::Write({key}, {a:#x}, {b}) at {} -> {count}", file.position);
            file.position += count as u32;
            write_generic(core, object, file)?;
            Ok(count as u32)
        }
        6 => {
            let size = brew.file_size(&key).await.unwrap_or(0);
            tracing::debug!("IFile::GetInfo({key}) size {size}");
            write_info(core, a, &key, size as u32, false)?;
            Ok(SUCCESS)
        }
        7 => {
            let size = brew.file_size(&key).await.unwrap_or(0) as i64;
            let base = match a & 0xff {
                SEEK_START => 0,
                SEEK_END => size,
                _ => file.position as i64,
            };
            let target = base + b as i32 as i64;
            tracing::debug!("IFile::Seek({key}, {}, {}) -> {target}", a & 0xff, b as i32);
            // Seeking nowhere from the current position asks where that is.
            if a & 0xff > SEEK_END && b == 0 {
                return Ok(file.position);
            }
            if target < 0 || target > size {
                return Ok(EFAILED);
            }
            file.position = target as u32;
            write_generic(core, object, file)?;
            Ok(SUCCESS)
        }
        8 => {
            tracing::debug!("IFile::Truncate({key}, {a})");
            let path = brew.storage_path(&key);
            brew.system.filesystem().truncate(&path, a as usize).await;
            Ok(SUCCESS)
        }
        _ => generic(core, brew, Interface::File, method),
    }
}

pub async fn call_memory_stream(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let (a, b, c) = (core.read_param(1)?, core.read_param(2)?, core.read_param(3)?);
    let mut stream: MemoryStream = read_generic(core, object)?;
    match method {
        0 => add_ref(core, object),
        1 => {
            let left = release(core, object)?;
            if left == 0 {
                // The stream owns the buffer it was given.
                free(core, stream.buffer)?;
                free(core, object)?;
            }
            Ok(left)
        }
        2 => {
            tracing::debug!("IMemAStream::Readable({a:#x}, {b:#x})");
            let due = brew.now();
            brew.state.lock().timers.push(Timer { due, function: a, user: b });
            Ok(0)
        }
        3 => {
            let count = b.min(stream.size.saturating_sub(stream.position));
            tracing::debug!("IMemAStream::Read({a:#x}, {b}) -> {count}");
            let data = read(core, stream.buffer + stream.position, count)?;
            core.write_bytes(a, &data)?;
            stream.position += count;
            write_generic(core, object, stream)?;
            Ok(count)
        }
        4 => Ok(0),
        5 | 6 => {
            tracing::debug!("IMemAStream::Set({a:#x}, {b}, {c})");
            stream.buffer = a;
            stream.size = b;
            stream.position = c;
            write_generic(core, object, stream)?;
            Ok(0)
        }
        _ => generic(core, brew, Interface::MemAStream, method),
    }
}

/// The bytes left in a stream object, consuming them. Used by interfaces that take their data
/// from a stream.
pub async fn drain(core: &mut ArmCore, brew: &Brew, stream: u32) -> Result<Option<Vec<u8>>> {
    match brew.interface_of(core, stream) {
        Some(Interface::MemAStream) => {
            let mut record: MemoryStream = read_generic(core, stream)?;
            let data = read(core, record.buffer + record.position, record.size.saturating_sub(record.position))?;
            record.position = record.size;
            write_generic(core, stream, record)?;
            Ok(Some(data))
        }
        Some(Interface::File) => {
            let mut record: File = read_generic(core, stream)?;
            let key = String::from_utf8_lossy(&read_string(core, record.path)?).to_string();
            let data = brew.read_file(&key).await.unwrap_or_default();
            let rest = data.get(record.position as usize..).unwrap_or_default().to_vec();
            record.position = data.len() as u32;
            write_generic(core, stream, record)?;
            Ok(Some(rest))
        }
        _ => Ok(None),
    }
}
