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
pub fn decode(units: &[u16]) -> String {
    // The bytes of a multi-byte string read two at a time: no zero byte before the end, and
    // the bytes form a valid string.
    let bytes: Vec<u8> = units.iter().flat_map(|x| x.to_le_bytes()).take_while(|&x| x != 0).collect();
    let whole = bytes.len() + 1 >= units.len() * 2;
    let mut packed = whole && units.iter().any(|x| x >> 8 != 0);
    let mut index = 0;
    while packed && index < bytes.len() {
        match bytes[index] {
            0x20..=0x7e | b'\n' | b'\r' | b'\t' => index += 1,
            first if bytes.get(index + 1).is_some_and(|second| two_byte(first, *second)) => index += 2,
            _ => packed = false,
        }
    }
    if packed {
        return decode_bytes(&bytes);
    }

    // One character to a unit, in the handset's form.
    let handset = units.iter().all(|x| x >> 8 == 0 || two_byte(*x as u8, (x >> 8) as u8)) && units.iter().any(|x| x >> 8 != 0);
    if handset {
        return decode_bytes(&bytes_from_wide(units));
    }

    String::from_utf16_lossy(units)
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

        let utf16: Vec<u16> = "가 A".encode_utf16().collect();
        assert_eq!(decode(&utf16), "가 A");
        assert_eq!(bytes_from_wide(&utf16), b"\xb0\xa1 A");
    }
}
