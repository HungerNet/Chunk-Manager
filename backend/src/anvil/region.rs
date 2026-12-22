//! The layout of a region file: a header with 1024 entries, followed by sectors of 4 KiB.

use serde::{Deserialize, Serialize};
use std::fmt;

pub const SECTOR: u64 = 4096;
pub const HEADER: u64 = 2 * SECTOR;
pub const SLOTS: usize = 1024;

/// Marks chunks whose data is in a separate file.
const EXTERNAL: u8 = 0x80;
/// Forge and CraftBukkit stored this for chunks above 1 MiB before external files existed. The
/// chunk's own length counts then.
const OVERSIZED: u8 = 255;

/// Something in a region file that Minecraft could not have written on purpose.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Fault {
    TruncatedHeader { size: u64 },
    InsideHeader { sector: u32 },
    NoSectors { sector: u32 },
    BeyondEnd { sector: u32, size: u64 },
    Overlap { with: usize },
    NoData,
    InvalidLength { length: i32, sectors: u8 },
    Truncated { expected: u64, found: u64 },
    MissingExternalFile { file: String },
    Undecodable { reason: String },
    InvalidNbt { reason: String },
    WrongPosition { x: i64, z: i64 },
}

impl Fault {
    /// Stable name that groups the same kind of damage in different chunks.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::TruncatedHeader { .. } => "truncated_header",
            Self::InsideHeader { .. } => "inside_header",
            Self::NoSectors { .. } => "no_sectors",
            Self::BeyondEnd { .. } => "beyond_end",
            Self::Overlap { .. } => "overlap",
            Self::NoData => "no_data",
            Self::InvalidLength { .. } => "invalid_length",
            Self::Truncated { .. } => "truncated",
            Self::MissingExternalFile { .. } => "missing_external_file",
            Self::Undecodable { .. } => "undecodable",
            Self::InvalidNbt { .. } => "invalid_nbt",
            Self::WrongPosition { .. } => "wrong_position",
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::TruncatedHeader { .. } => "Region file with an incomplete header",
            Self::InsideHeader { .. } => "Chunk entry pointing into the header",
            Self::NoSectors { .. } => "Chunk entry without a size",
            Self::BeyondEnd { .. } => "Chunk entry pointing past the end of the file",
            Self::Overlap { .. } => "Chunks stored on top of each other",
            Self::NoData => "Chunk entry without data",
            Self::InvalidLength { .. } => "Chunk with an impossible length",
            Self::Truncated { .. } => "Chunk data that is cut off",
            Self::MissingExternalFile { .. } => "Missing file of an oversized chunk",
            Self::Undecodable { .. } => "Chunk data that cannot be decompressed",
            Self::InvalidNbt { .. } => "Chunk data with an invalid structure",
            Self::WrongPosition { .. } => "Chunk stored in the place of another chunk",
        }
    }
}

impl Fault {
    /// The explanation as a whole sentence, for the interface.
    pub fn sentence(&self) -> String {
        let text = self.to_string();
        let mut characters = text.chars();
        let first = characters.next().map(|first| first.to_ascii_uppercase());

        first.into_iter().chain(characters).chain(['.']).collect()
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader { size } => {
                write!(
                    formatter,
                    "the file has only {size} bytes, its header alone needs {HEADER}"
                )
            }
            Self::InsideHeader { sector } => {
                write!(
                    formatter,
                    "its entry points to sector {sector}, which is part of the header"
                )
            }
            Self::NoSectors { sector } => {
                write!(
                    formatter,
                    "its entry points to sector {sector} but has a size of 0"
                )
            }
            Self::BeyondEnd { sector, size } => write!(
                formatter,
                "its entry points to sector {sector}, which is past the end of the file ({size} bytes)"
            ),
            Self::Overlap { with } => write!(
                formatter,
                "it shares sectors with the chunk in slot {with} of the same file"
            ),
            Self::NoData => write!(
                formatter,
                "space is reserved for it, but nothing is stored there"
            ),
            Self::InvalidLength { length, sectors } => write!(
                formatter,
                "its length of {length} bytes does not fit into its {sectors} sectors"
            ),
            Self::Truncated { expected, found } => {
                write!(
                    formatter,
                    "{expected} bytes should be stored, only {found} are there"
                )
            }
            Self::MissingExternalFile { file } => {
                write!(
                    formatter,
                    "its data should be in {file}, which does not exist"
                )
            }
            Self::Undecodable { reason } => {
                write!(formatter, "its data cannot be decompressed: {reason}")
            }
            Self::InvalidNbt { reason } => {
                write!(formatter, "its data has an invalid structure: {reason}")
            }
            Self::WrongPosition { x, z } => {
                write!(
                    formatter,
                    "the stored data says that it belongs to chunk {x}, {z}"
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Entry {
    pub sector: u32,
    pub sectors: u8,
    /// Unix time of the last save, 0 when it was never set.
    pub timestamp: u32,
}

impl Entry {
    pub fn offset(self) -> u64 {
        u64::from(self.sector) * SECTOR
    }

    pub fn is_oversized(self) -> bool {
        self.sectors == OVERSIZED
    }

    /// Checks the entry by itself, without looking at the data it points to.
    pub fn fault(self, file_size: u64) -> Option<Fault> {
        let sector = self.sector;
        if u64::from(sector) < HEADER / SECTOR {
            Some(Fault::InsideHeader { sector })
        } else if self.sectors == 0 {
            Some(Fault::NoSectors { sector })
        } else if self.offset() >= file_size {
            Some(Fault::BeyondEnd {
                sector,
                size: file_size,
            })
        } else {
            None
        }
    }
}

pub struct Header {
    entries: Vec<Option<Entry>>,
    file_size: u64,
}

impl Header {
    /// `bytes` is the start of the file. An empty file is valid and holds no chunks.
    pub fn parse(bytes: &[u8], file_size: u64) -> Result<Self, Fault> {
        if file_size == 0 {
            return Ok(Self {
                entries: vec![None; SLOTS],
                file_size,
            });
        }
        if bytes.len() < HEADER as usize {
            return Err(Fault::TruncatedHeader { size: file_size });
        }

        let word = |index: usize| {
            let start = index * 4;
            u32::from_be_bytes([
                bytes[start],
                bytes[start + 1],
                bytes[start + 2],
                bytes[start + 3],
            ])
        };
        let entries = (0..SLOTS)
            .map(|slot| {
                let location = word(slot);
                (location != 0).then(|| Entry {
                    sector: location >> 8,
                    sectors: location as u8,
                    timestamp: word(SLOTS + slot),
                })
            })
            .collect();

        Ok(Self { entries, file_size })
    }

    pub fn entry(&self, slot: usize) -> Option<Entry> {
        self.entries.get(slot).copied().flatten()
    }

    pub fn chunks(&self) -> usize {
        self.entries.iter().flatten().count()
    }

    /// Everything wrong with the header, by slot.
    pub fn faults(&self) -> Vec<(usize, Fault)> {
        let mut faults = Vec::new();
        let mut ranges = Vec::new();

        for (slot, entry) in self.entries.iter().enumerate() {
            let Some(entry) = entry else { continue };
            match entry.fault(self.file_size) {
                Some(fault) => faults.push((slot, fault)),
                None => ranges.push((entry.sector, entry.sector + u32::from(entry.sectors), slot)),
            }
        }

        ranges.sort_unstable();
        // The range that reaches furthest so far, because a long one can cover several others.
        let mut furthest: Option<(u32, usize)> = None;
        for (start, end, slot) in ranges {
            if let Some((furthest_end, other)) = furthest
                && start < furthest_end
            {
                faults.push((slot, Fault::Overlap { with: other }));
                faults.push((other, Fault::Overlap { with: slot }));
            }
            if furthest.is_none_or(|(furthest_end, _)| end > furthest_end) {
                furthest = Some((end, slot));
            }
        }

        faults.sort_by_key(|(slot, _)| *slot);
        faults
    }

    pub fn fault(&self, slot: usize) -> Option<Fault> {
        self.faults()
            .into_iter()
            .find(|(faulty, _)| *faulty == slot)
            .map(|(_, fault)| fault)
    }
}

/// The first bytes of a stored chunk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Prefix {
    /// Bytes of data after the prefix.
    pub length: u64,
    pub compression: u8,
    pub is_external: bool,
}

impl Prefix {
    pub const SIZE: u64 = 5;

    pub fn parse(bytes: &[u8], entry: Entry) -> Result<Self, Fault> {
        let &[a, b, c, d, compression, ..] = bytes else {
            return Err(Fault::Truncated {
                expected: Self::SIZE,
                found: bytes.len() as u64,
            });
        };
        let length = i32::from_be_bytes([a, b, c, d]);
        if length == 0 {
            return Err(Fault::NoData);
        }

        let is_too_long = !entry.is_oversized()
            && i64::from(length) + 4 > i64::from(entry.sectors) * SECTOR as i64;
        if length < 0 || is_too_long {
            return Err(Fault::InvalidLength {
                length,
                sectors: entry.sectors,
            });
        }

        Ok(Self {
            length: length as u64 - 1,
            compression: compression & !EXTERNAL,
            is_external: compression & EXTERNAL != 0,
        })
    }
}

#[cfg(test)]
pub mod fixtures {
    use super::*;

    /// Builds a region file the way Minecraft does, with chunks in the order given.
    pub fn region(chunks: &[(usize, u8, &[u8])]) -> Vec<u8> {
        let mut file = vec![0; HEADER as usize];
        for &(slot, compression, data) in chunks {
            let sector = file.len() as u64 / SECTOR;
            let sectors = (data.len() as u64 + Prefix::SIZE).div_ceil(SECTOR);
            let location = (sector as u32) << 8 | sectors as u32;
            file[slot * 4..slot * 4 + 4].copy_from_slice(&location.to_be_bytes());
            let timestamp = HEADER as usize / 2 + slot * 4;
            file[timestamp..timestamp + 4].copy_from_slice(&1_700_000_000u32.to_be_bytes());
            file.extend((data.len() as u32 + 1).to_be_bytes());
            file.push(compression);
            file.extend(data);
            file.resize(((sector + sectors) * SECTOR) as usize, 0);
        }
        file
    }

    pub fn set_entry(file: &mut [u8], slot: usize, sector: u32, sectors: u8) {
        file[slot * 4..slot * 4 + 4]
            .copy_from_slice(&(sector << 8 | u32::from(sectors)).to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::{fixtures::*, *};

    fn header(file: &[u8]) -> Header {
        Header::parse(file, file.len() as u64).unwrap()
    }

    #[test]
    fn reads_entries() {
        let file = region(&[(926, 2, &[1; 5000]), (0, 2, &[2; 10])]);
        let header = header(&file);

        assert_eq!(header.chunks(), 2);
        assert_eq!(
            header.entry(926),
            Some(Entry {
                sector: 2,
                sectors: 2,
                timestamp: 1_700_000_000
            })
        );
        assert_eq!(header.entry(0).unwrap().sector, 4);
        assert_eq!(header.entry(1), None);
        assert_eq!(header.faults(), []);
    }

    #[test]
    fn accepts_empty_files_and_reports_short_ones() {
        assert_eq!(Header::parse(&[], 0).unwrap().chunks(), 0);
        assert_eq!(
            Header::parse(&[0; 100], 100).err(),
            Some(Fault::TruncatedHeader { size: 100 })
        );
    }

    #[test]
    fn reports_impossible_entries() {
        let mut file = region(&[(5, 2, &[1; 10])]);
        let size = file.len() as u64;
        set_entry(&mut file, 1, 1, 1);
        set_entry(&mut file, 2, 2, 0);
        set_entry(&mut file, 3, 3, 1);

        assert_eq!(
            header(&file).faults(),
            [
                (1, Fault::InsideHeader { sector: 1 }),
                (2, Fault::NoSectors { sector: 2 }),
                (3, Fault::BeyondEnd { sector: 3, size }),
            ]
        );
    }

    #[test]
    fn reports_both_sides_of_an_overlap_even_when_not_adjacent() {
        let mut file = region(&[(1, 2, &[1; 20_000]), (2, 2, &[1; 10]), (3, 2, &[1; 10])]);
        // Sectors 3 and 5 are both inside the first chunk, which uses 2 to 6.
        set_entry(&mut file, 2, 3, 1);
        set_entry(&mut file, 3, 5, 1);

        let faults = header(&file).faults();
        assert!(faults.contains(&(2, Fault::Overlap { with: 1 })));
        assert!(faults.contains(&(3, Fault::Overlap { with: 1 })));
        assert!(faults.contains(&(1, Fault::Overlap { with: 2 })));
    }

    #[test]
    fn checks_the_length_against_the_sectors() {
        let entry = Entry {
            sector: 2,
            sectors: 1,
            timestamp: 0,
        };
        let parse = |length: i32, compression: u8| {
            let mut bytes = length.to_be_bytes().to_vec();
            bytes.push(compression);
            Prefix::parse(&bytes, entry)
        };

        assert_eq!(
            parse(4092, 2),
            Ok(Prefix {
                length: 4091,
                compression: 2,
                is_external: false
            })
        );
        assert!(parse(1, 0x82).unwrap().is_external);
        assert_eq!(parse(0, 2), Err(Fault::NoData));
        assert!(matches!(parse(4093, 2), Err(Fault::InvalidLength { .. })));
        assert!(matches!(parse(-1, 2), Err(Fault::InvalidLength { .. })));
        assert!(matches!(
            Prefix::parse(&[0, 0], entry),
            Err(Fault::Truncated { .. })
        ));

        let oversized = Entry {
            sectors: 255,
            ..entry
        };
        let bytes = [&3_000_000i32.to_be_bytes()[..], &[2]].concat();
        assert_eq!(Prefix::parse(&bytes, oversized).unwrap().length, 2_999_999);
    }
}
