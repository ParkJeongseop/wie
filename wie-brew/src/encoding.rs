//! Text as the handsets held it. Their character set was KS C 5601, and a "wide" string kept
//! one character to a 16-bit unit: an ASCII character as its code, a two-byte character as its
//! two bytes, the first in the low half. Modules also hand over two other things where a wide
//! string is expected: real UTF-16, and the bytes of a multi-byte string read two at a time.

use alloc::{string::String, vec::Vec};

use encoding_rs::EUC_KR;

fn two_byte(first: u8, second: u8) -> bool {
    (0xa1..=0xfe).contains(&first) && (0xa1..=0xfe).contains(&second)
}

/// A multi-byte string as wide units.
pub fn wide_from_bytes(bytes: &[u8]) -> Vec<u16> {
    let mut units = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if index + 1 < bytes.len() && two_byte(bytes[index], bytes[index + 1]) {
            units.push(u16::from_le_bytes([bytes[index], bytes[index + 1]]));
            index += 2;
        } else {
            units.push(bytes[index] as u16);
            index += 1;
        }
    }
    units
}

/// Wide units as a multi-byte string. Units that are not in the handset's form are taken as
/// UTF-16.
pub fn bytes_from_wide(units: &[u16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for &unit in units {
        let [low, high] = unit.to_le_bytes();
        if high == 0 {
            bytes.push(low);
        } else if two_byte(low, high) {
            bytes.extend_from_slice(&[low, high]);
        } else {
            let character = char::from_u32(unit as u32).unwrap_or('?');
            let mut buffer = [0u8; 4];
            bytes.extend_from_slice(&EUC_KR.encode(character.encode_utf8(&mut buffer)).0);
        }
    }
    bytes
}

pub fn decode_bytes(bytes: &[u8]) -> String {
    EUC_KR.decode(bytes).0.into_owned()
}

/// The text a string of 16-bit units stands for, whichever of the three forms it is in.
///
/// Both handset forms are the same bytes once each unit is written out as one byte when its
/// high half is zero and as two otherwise, low half first; a module may even mix them in one
/// string. Units whose bytes do not make a string in the handset's character set are UTF-16.
pub fn decode(units: &[u16]) -> String {
    let bytes: Vec<u8> = units
        .iter()
        .flat_map(|x| {
            let [low, high] = x.to_le_bytes();
            [Some(low), (high != 0).then_some(high)]
        })
        .flatten()
        .collect();

    let mut handset = units.iter().any(|x| x >> 8 != 0);
    let mut index = 0;
    while handset && index < bytes.len() {
        match bytes[index] {
            0x20..=0x7e | b'\n' | b'\r' | b'\t' => index += 1,
            first if bytes.get(index + 1).is_some_and(|second| two_byte(first, *second)) => index += 2,
            _ => handset = false,
        }
    }
    if handset {
        decode_bytes(&bytes)
    } else {
        String::from_utf16_lossy(units)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::{bytes_from_wide, decode, wide_from_bytes};

    #[test]
    fn the_three_forms_decode_to_the_same_text() {
        // "가A" in EUC-KR is B0 A1 41.
        let handset = wide_from_bytes(b"\xb0\xa1A");
        assert_eq!(handset, [0xa1b0, 0x41]);
        assert_eq!(decode(&handset), "가A");
        assert_eq!(bytes_from_wide(&handset), b"\xb0\xa1A");

        // The same bytes followed by another, read two at a time.
        assert_eq!(decode(&[0xa1b0, 0x4241]), "가AB");

        // Both in one string, with a unit that holds a single byte in the middle.
        assert_eq!(decode(&[0xa1b0, 0x2020, 0x0020, 0xa1b0]), "가   가");

        let utf16: Vec<u16> = "가 A".encode_utf16().collect();
        assert_eq!(decode(&utf16), "가 A");
        assert_eq!(bytes_from_wide(&utf16), b"\xb0\xa1 A");
    }
}
