//! Script colours: 182 indices mapped to RGB332 through one of seven brightness banks and one of six
//! animation phases that the timer advances.

pub const COLORS: usize = 182;
pub const TRANSPARENT: u8 = 4;
pub const BANKS: u8 = 7;

const GRAY: [u8; 4] = [0xff, 0x92, 0x49, 0x00];
const TRIANGLE: [usize; 6] = [0, 1, 2, 3, 2, 1];
const PULSE: [usize; 6] = [0, 1, 1, 2, 1, 1];

/// Colours 140 to 181: per-hue blinks (140..157, two phases) and ramps (158..181, four steps).
const ANIMATED: [[u8; 4]; 42] = [
    [0x00, 0xe0, 0x00, 0xe0],
    [0xe0, 0xff, 0xe0, 0xff],
    [0x1c, 0xe0, 0x1c, 0xe0],
    [0x00, 0xfc, 0x00, 0xfc],
    [0xfc, 0xff, 0xfc, 0xff],
    [0x48, 0xfc, 0x48, 0xfc],
    [0x00, 0x1c, 0x00, 0x1c],
    [0x1c, 0xff, 0x1c, 0xff],
    [0x08, 0x1c, 0x08, 0x1c],
    [0x00, 0x1f, 0x00, 0x1f],
    [0x1f, 0xff, 0x1f, 0xff],
    [0x09, 0x1f, 0x09, 0x1f],
    [0x00, 0x03, 0x00, 0x03],
    [0x03, 0xff, 0x03, 0xff],
    [0x01, 0x03, 0x01, 0x03],
    [0x00, 0xe3, 0x00, 0xe3],
    [0xe3, 0xff, 0xe3, 0xff],
    [0x41, 0xe3, 0x41, 0xe3],
    [0x00, 0x40, 0x80, 0xe0],
    [0xe0, 0xe9, 0xf2, 0xff],
    [0x40, 0x80, 0x80, 0xe0],
    [0xe0, 0xe8, 0xf0, 0xfc],
    [0x00, 0x48, 0x90, 0xfd],
    [0xfc, 0xfd, 0xfe, 0xff],
    [0x48, 0x90, 0x90, 0xfd],
    [0xfd, 0x9c, 0x5c, 0x1c],
    [0x00, 0x08, 0x08, 0x1c],
    [0x1c, 0x5d, 0x9e, 0xff],
    [0x08, 0x10, 0x10, 0x1c],
    [0x1c, 0x1d, 0x1e, 0x1f],
    [0x00, 0x09, 0x12, 0x1f],
    [0x1f, 0x5c, 0x9d, 0xff],
    [0x09, 0x12, 0x12, 0x1f],
    [0x1f, 0x13, 0x0b, 0x03],
    [0x00, 0x01, 0x02, 0x03],
    [0x03, 0x4b, 0x93, 0xff],
    [0x01, 0x02, 0x02, 0x03],
    [0x03, 0x43, 0x83, 0xe3],
    [0x00, 0x41, 0x82, 0xe3],
    [0xe3, 0xe9, 0xf1, 0xff],
    [0x41, 0x82, 0x82, 0xe3],
    [0xe3, 0xe2, 0xe1, 0xe0],
];

/// Per bank: red and green levels, then blue levels.
const BANK_LEVELS: [([u8; 8], [u8; 4]); 7] = [
    ([5, 5, 6, 6, 7, 7, 7, 7], [3, 3, 3, 3]),
    ([4, 4, 5, 5, 6, 7, 7, 7], [2, 3, 3, 3]),
    ([2, 3, 4, 4, 5, 6, 7, 7], [1, 2, 3, 3]),
    ([0, 1, 2, 3, 4, 5, 6, 7], [0, 1, 2, 3]),
    ([0, 0, 1, 1, 1, 2, 2, 2], [0, 0, 1, 1]),
    ([0, 0, 0, 1, 1, 1, 1, 1], [0, 0, 0, 0]),
    ([0; 8], [0; 4]),
];

/// The RGB332 values of the colour cube: red levels 0, 2, 4 and 7 in ascending byte order, without
/// the grays the first four colours already are.
fn cube() -> impl Iterator<Item = u8> {
    (0u8..=0xff).filter(|value| matches!(value >> 5, 0 | 2 | 4 | 7) && !GRAY.contains(value))
}

fn base(phase: usize, index: usize) -> u8 {
    let blink = phase & 1;
    match index {
        0..=3 => GRAY[index],
        4 => 0,
        5..=7 => GRAY[index - 5 + blink],
        8..=10 => GRAY[index - 8 + 1 - blink],
        11 | 12 => GRAY[index - 11 + PULSE[phase]],
        13 | 14 => GRAY[index - 11 - PULSE[phase]],
        15 => GRAY[TRIANGLE[phase]],
        // The cube, which `map` walks in order.
        16..=139 => 0,
        153 => {
            if phase == 1 {
                0xff
            } else {
                0x03
            }
        }
        140..=157 => ANIMATED[index - 140][blink],
        _ => ANIMATED[index - 140][TRIANGLE[phase]],
    }
}

fn in_bank(bank: usize, value: u8) -> u8 {
    let (levels, blue) = &BANK_LEVELS[bank];
    levels[(value >> 5) as usize] << 5 | levels[((value >> 2) & 7) as usize] << 2 | blue[(value & 3) as usize]
}

/// The RGB332 value of every script colour in `bank` at `phase`.
pub fn map(bank: u8, phase: u8) -> [u8; COLORS] {
    let mut result = [0; COLORS];
    let mut cube = cube();
    for (index, value) in result.iter_mut().enumerate() {
        let base = if (16..140).contains(&index) {
            cube.next().unwrap_or(0)
        } else {
            base(phase as usize, index)
        };
        *value = in_bank(bank as usize, base);
    }
    result
}
