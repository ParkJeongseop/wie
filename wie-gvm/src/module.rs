use alloc::{format, vec, vec::Vec};

use wie_util::{Result, WieError};

/// The image a script is loaded into; a script larger than this does not load.
pub const IMAGE_SIZE: usize = 0x20000;
/// The memory that holds the variable and resource tables, the variables and resources kept out of the
/// image, and nothing else.
pub const HEAP_SIZE: usize = 0x4000;

const VARIABLE_TABLE: usize = 0x2c;
const RESOURCE_TABLE: usize = 0x30;
const ENTRIES: usize = 0x1c;
const VARIABLE_RECORD: usize = 6;
const RESOURCE_RECORD: usize = 8;

/// The events a script handles, in the order of their entries in the header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Entry {
    Start = 0,
    Exit = 1,
    Timer = 2,
    Key = 3,
    DataA = 4,
    DataB = 5,
    System = 6,
    DataC = 7,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Region {
    Image,
    Heap,
}

/// A byte position in the image or in the heap.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Location {
    pub region: Region,
    pub offset: usize,
}

impl Location {
    pub fn add(self, bytes: usize) -> Self {
        Self {
            region: self.region,
            offset: self.offset + bytes,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Variable {
    /// 0: kept in the image where its initial words are; otherwise kept in the heap.
    pub kind: u8,
    /// Number of words.
    pub count: u8,
    pub location: Location,
}

#[derive(Clone, Copy, Debug)]
pub struct Resource {
    /// 0: kept in the image; otherwise copied to the heap, where it can be resized.
    pub kind: u8,
    pub kind_detail: u8,
    /// Number of bytes.
    pub size: usize,
    pub location: Location,
}

/// A loaded script: its image, its heap and the tables that locate its variables and resources.
pub struct Module {
    pub image: Vec<u8>,
    pub heap: Vec<u8>,
    pub variables: Vec<Variable>,
    pub resources: Vec<Resource>,
    entries: [u16; 8],
    /// Image bytes that hold variable words.
    image_words: (usize, usize),
    /// Heap bytes that hold variable words.
    heap_words: (usize, usize),
    /// Image bytes that hold resources.
    pub image_resources: (usize, usize),
    /// Heap bytes that hold resources; the end moves as resources are resized.
    pub heap_resources: (usize, usize),
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16> {
    data.get(offset..offset + 2)
        .map(|x| u16::from_le_bytes([x[0], x[1]]))
        .ok_or_else(|| WieError::FatalError(format!("Truncated script at {offset:#x}")))
}

impl Module {
    pub fn load(script: &[u8]) -> Result<Self> {
        if script.len() > IMAGE_SIZE || script.len() < ENTRIES + 0x18 {
            return Err(WieError::FatalError(format!("Unsupported script size {}", script.len())));
        }
        let mut image = vec![0; IMAGE_SIZE];
        image[..script.len()].copy_from_slice(script);
        let mut heap = vec![0; HEAP_SIZE];

        let mut entries = [0; 8];
        for (index, entry) in entries.iter_mut().enumerate() {
            *entry = read_u16(&image, ENTRIES + index * 2)?;
        }
        let variable_table = read_u16(&image, VARIABLE_TABLE)? as usize;
        let variable_data = read_u16(&image, VARIABLE_TABLE + 2)? as usize;
        let resource_table = read_u16(&image, RESOURCE_TABLE)? as usize;
        let resource_data = read_u16(&image, RESOURCE_TABLE + 2)? as usize;
        let variable_count = variable_data.saturating_sub(variable_table) / 4;
        let resource_count = resource_data.saturating_sub(resource_table) / 4;

        let overflow = || WieError::FatalError("Script does not fit in its memory".into());
        let mut allocation = variable_count * VARIABLE_RECORD + resource_count * RESOURCE_RECORD;
        if allocation > HEAP_SIZE {
            return Err(overflow());
        }
        let heap_start = allocation;

        let mut stream = variable_data;
        let mut variables = Vec::with_capacity(variable_count);
        for index in 0..variable_count {
            let record = &image[variable_table + index * 4..variable_table + index * 4 + 4];
            let (kind, count, initialized) = (record[0], record[1], record[2]);
            let bytes = count as usize * 2;
            let location = if kind == 0 {
                let location = Location {
                    region: Region::Image,
                    offset: stream,
                };
                stream += bytes;
                location
            } else {
                if allocation + bytes > HEAP_SIZE {
                    return Err(overflow());
                }
                if initialized != 0 {
                    let source = image.get(stream..stream + bytes).ok_or_else(overflow)?;
                    heap[allocation..allocation + bytes].copy_from_slice(source);
                    stream += bytes;
                }
                let location = Location {
                    region: Region::Heap,
                    offset: allocation,
                };
                allocation += bytes;
                location
            };
            variables.push(Variable {
                kind: if kind == 0 { 0 } else { 1 },
                count,
                location,
            });
        }
        let image_words = (variable_data, stream);
        let heap_words = (heap_start, allocation);

        let mut stream = resource_data;
        let mut resources = Vec::with_capacity(resource_count);
        for index in 0..resource_count {
            let record = &image[resource_table + index * 4..resource_table + index * 4 + 4];
            let (kind, kind_detail) = (record[0], record[1]);
            let size = u16::from_le_bytes([record[2], record[3]]) as usize;
            let location = if kind == 0 {
                Location {
                    region: Region::Image,
                    offset: stream,
                }
            } else {
                if allocation + size > HEAP_SIZE {
                    return Err(overflow());
                }
                let source = image.get(stream..stream + size).ok_or_else(overflow)?;
                heap[allocation..allocation + size].copy_from_slice(source);
                let location = Location {
                    region: Region::Heap,
                    offset: allocation,
                };
                allocation += size;
                location
            };
            stream += size;
            resources.push(Resource {
                kind: if kind == 0 { 0 } else { 1 },
                kind_detail,
                size,
                location,
            });
        }

        Ok(Self {
            image,
            heap,
            variables,
            resources,
            entries,
            image_words,
            heap_words,
            image_resources: (resource_data, stream),
            heap_resources: (heap_words.1, allocation),
        })
    }

    pub fn entry(&self, entry: Entry) -> u16 {
        self.entries[entry as usize]
    }

    pub fn bytes(&self, region: Region) -> &[u8] {
        match region {
            Region::Image => &self.image,
            Region::Heap => &self.heap,
        }
    }

    pub fn bytes_mut(&mut self, region: Region) -> &mut [u8] {
        match region {
            Region::Image => &mut self.image,
            Region::Heap => &mut self.heap,
        }
    }

    /// Whether the word at `location` is variable storage.
    pub fn holds_word(&self, location: Location) -> bool {
        let (start, end) = match location.region {
            Region::Image => self.image_words,
            Region::Heap => self.heap_words,
        };
        start <= location.offset && location.offset < end
    }

    pub fn read_word(&self, location: Location) -> i16 {
        let bytes = self.bytes(location.region);
        i16::from_le_bytes([bytes[location.offset], bytes[location.offset + 1]])
    }

    pub fn write_word(&mut self, location: Location, value: i16) {
        let bytes = self.bytes_mut(location.region);
        bytes[location.offset..location.offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    /// The reference a script holds to a variable word: image words are counted from the start of
    /// the image's variable words with bit 14 set, heap words from the start of the heap's.
    pub fn reference(&self, location: Location) -> i16 {
        match location.region {
            Region::Image => (0x4000 | ((location.offset - self.image_words.0) / 2)) as i16,
            Region::Heap => ((location.offset - self.heap_words.0) / 2) as i16,
        }
    }

    pub fn dereference(&self, reference: i16) -> Option<Location> {
        if reference & 0x4000 != 0 {
            let index = (reference & !0x4000) as i32;
            let words = (self.image_words.1 - self.image_words.0) / 2;
            (index >= 0 && (index as usize) < words).then(|| Location {
                region: Region::Image,
                offset: self.image_words.0 + index as usize * 2,
            })
        } else {
            let words = (self.heap_words.1 - self.heap_words.0) / 2;
            (reference >= 0 && (reference as usize) < words).then(|| Location {
                region: Region::Heap,
                offset: self.heap_words.0 + reference as usize * 2,
            })
        }
    }

    /// The heap word `index` words past the start of the heap's variable words, unchecked by the
    /// original; outside the heap it is refused.
    pub fn heap_word(&self, index: i16) -> Option<Location> {
        let offset = self.heap_words.0 as isize + index as isize * 2;
        (offset >= 0 && (offset as usize) + 2 <= HEAP_SIZE).then_some(Location {
            region: Region::Heap,
            offset: offset as usize,
        })
    }
}
