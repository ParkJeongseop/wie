//! Resource files (`.bar`, and `.mif` which shares the layout): a table of typed, numbered
//! records.
//!
//! The header is little-endian: at +0x06 the number of ranges, +0x08 the range table, +0x10 the
//! offset table and +0x14 the number of records. A range is four 16-bit fields (type, first id,
//! count less one, index of its first record) and record `n` spans offsets `n` to `n + 1` of the
//! offset table.

use alloc::{collections::BTreeMap, string::String, vec::Vec};

use crate::encoding::{decode, wide_from_bytes};

pub const TYPE_STRING: u16 = 1;
pub const TYPE_IMAGE: u16 = 6;
pub const TYPE_BINARY: u16 = 0x5000;

/// The record of a module information file that describes an applet, and the string naming it.
const MIF_EXPORTS: u16 = 1;
const MIF_APPLET: u16 = 2;
const MIF_NAME: u16 = 1000;

pub struct ResourceFile {
    data: Vec<u8>,
    records: BTreeMap<(u16, u16), (usize, usize)>,
}

fn word(data: &[u8], offset: usize) -> Option<usize> {
    Some(u16::from_le_bytes(data.get(offset..offset + 2)?.try_into().ok()?) as usize)
}

fn long(data: &[u8], offset: usize) -> Option<usize> {
    Some(u32::from_le_bytes(data.get(offset..offset + 4)?.try_into().ok()?) as usize)
}

impl ResourceFile {
    pub fn parse(data: Vec<u8>) -> Option<Self> {
        let ranges = word(&data, 0x06)?;
        let range_table = long(&data, 0x08)?;
        let offset_table = long(&data, 0x10)?;
        let count = long(&data, 0x14)?;

        let mut records = BTreeMap::new();
        for range in 0..ranges {
            let entry = range_table + range * 8;
            let kind = word(&data, entry)? as u16;
            let first = word(&data, entry + 2)?;
            let extra = word(&data, entry + 4)?;
            let start = word(&data, entry + 6)?;
            for index in 0..=extra {
                if start + index >= count {
                    break;
                }
                let begin = long(&data, offset_table + (start + index) * 4)?;
                let end = long(&data, offset_table + (start + index + 1) * 4)?;
                if begin > end || end > data.len() {
                    return None;
                }
                records.insert((kind, (first + index) as u16), (begin, end));
            }
        }

        Some(Self { data, records })
    }

    pub fn get(&self, kind: u16, id: u16) -> Option<&[u8]> {
        let (begin, end) = *self.records.get(&(kind, id))?;
        Some(&self.data[begin..end])
    }

    /// A string record as wide units. Its first two bytes say how it is stored: `FF FE` for
    /// UTF-16, `FE FE` for the handset's multi-byte character set, anything else is the text
    /// itself, a byte to a character.
    pub fn string(&self, id: u16) -> Option<Vec<u16>> {
        let record = self.get(TYPE_STRING, id)?;
        Some(match record {
            [0xff, 0xfe, text @ ..] => text.chunks_exact(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect(),
            [0xfe, 0xfe, text @ ..] => wide_from_bytes(text),
            text => text.iter().map(|&x| x as u16).collect(),
        })
    }

    /// An image record without its header: a length byte, a zero byte and the MIME type.
    pub fn image(&self, id: u16) -> Option<&[u8]> {
        let record = self.get(TYPE_IMAGE, id)?;
        record.get(*record.first()? as usize..)
    }

    /// The largest picture in the file: for a module information file, the application's image.
    pub fn largest_image(&self) -> Option<&[u8]> {
        let id = self.records.iter().filter(|x| x.0.0 == TYPE_IMAGE).max_by_key(|x| x.1.1 - x.1.0)?.0.1;
        self.image(id)
    }

    /// The class of the first applet a module information file declares.
    pub fn applet_class(&self) -> Option<u32> {
        let record = self.get(TYPE_BINARY, MIF_APPLET)?;
        Some(u32::from_le_bytes(record.get(..4)?.try_into().ok()?))
    }

    /// The classes an extension's module information file exports.
    pub fn exported_classes(&self) -> Vec<u32> {
        let record = self.get(TYPE_BINARY, MIF_EXPORTS).unwrap_or_default();
        record
            .chunks_exact(8)
            .map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
            .filter(|x| *x != 0)
            .collect()
    }

    pub fn applet_name(&self) -> Option<String> {
        let record = self.get(TYPE_BINARY, MIF_APPLET)?;
        let id = word(record, 8).filter(|&id| id != 0).unwrap_or(MIF_NAME as usize) as u16;
        Some(decode(&self.string(id)?))
    }
}

#[cfg(test)]
mod tests {
    use alloc::{vec, vec::Vec};

    use super::{ResourceFile, TYPE_BINARY, TYPE_STRING};

    fn file(records: &[(u16, u16, &[u8])]) -> Vec<u8> {
        let range_table = 0x20;
        let offset_table = range_table + records.len() * 8;
        let mut offset = offset_table + (records.len() + 1) * 4;
        let mut data = vec![0u8; offset];
        data[0x06..0x08].copy_from_slice(&(records.len() as u16).to_le_bytes());
        data[0x08..0x0c].copy_from_slice(&(range_table as u32).to_le_bytes());
        data[0x10..0x14].copy_from_slice(&(offset_table as u32).to_le_bytes());
        data[0x14..0x18].copy_from_slice(&(records.len() as u32).to_le_bytes());
        for (index, (kind, id, body)) in records.iter().enumerate() {
            let entry = range_table + index * 8;
            data[entry..entry + 2].copy_from_slice(&kind.to_le_bytes());
            data[entry + 2..entry + 4].copy_from_slice(&id.to_le_bytes());
            data[entry + 6..entry + 8].copy_from_slice(&(index as u16).to_le_bytes());
            data[offset_table + index * 4..offset_table + index * 4 + 4].copy_from_slice(&(offset as u32).to_le_bytes());
            data.extend_from_slice(body);
            offset += body.len();
        }
        let end = offset_table + records.len() * 4;
        data[end..end + 4].copy_from_slice(&(offset as u32).to_le_bytes());
        data
    }

    #[test]
    fn strings_decode_by_their_marker() {
        let data = file(&[
            (TYPE_STRING, 1, b"On"),
            (TYPE_STRING, 2, b"\xff\xfeA\x00\x00\xac"),
            (TYPE_STRING, 3, b"\xfe\xfe\xb0\xa1"),
        ]);
        let resources = ResourceFile::parse(data).unwrap();

        assert_eq!(resources.string(1).unwrap(), [0x4f, 0x6e]);
        assert_eq!(resources.string(2).unwrap(), [0x41, 0xac00]);
        assert_eq!(resources.string(3).unwrap(), [0xa1b0]);
        assert!(resources.string(4).is_none());
    }

    #[test]
    fn applet_record_names_the_class_and_title() {
        let mut applet = vec![0u8; 20];
        applet[..4].copy_from_slice(&0x0102_cac6u32.to_le_bytes());
        applet[8..10].copy_from_slice(&1000u16.to_le_bytes());
        let data = file(&[(TYPE_STRING, 1000, b"Game"), (TYPE_BINARY, 2, &applet)]);
        let resources = ResourceFile::parse(data).unwrap();

        assert_eq!(resources.applet_class(), Some(0x0102_cac6));
        assert_eq!(resources.applet_name().as_deref(), Some("Game"));
    }
}
