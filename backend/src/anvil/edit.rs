//! Changes entries of a region file in memory, and proves that nothing else changed.
//!
//! Stored chunks are never moved or rewritten. Clearing a chunk only empties its entry in the
//! header, and putting one back adds its old sectors to the end of the file.

use super::region::{Entry, Fault, HEADER, Header, Prefix, SECTOR, SLOTS};
use std::collections::BTreeMap;

/// A chunk exactly as it was stored, including damage inside of its data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawChunk {
    /// Number of sectors in the entry. Very old oversized chunks use more than it says.
    pub sectors: u8,
    pub timestamp: u32,
    /// Whole sectors, starting with the length of the chunk.
    pub data: Vec<u8>,
    pub is_external: bool,
}

fn file_header(file: &[u8]) -> Result<Header, String> {
    Header::parse(file, file.len() as u64).map_err(|fault| fault.to_string())
}

/// Takes a chunk out of a region file, or returns nothing if none is stored there.
pub fn extract(file: &[u8], slot: usize) -> Result<Option<RawChunk>, String> {
    let Some(entry) = file_header(file)?.entry(slot) else {
        return Ok(None);
    };
    if let Some(fault) = entry.fault(file.len() as u64) {
        return Err(fault.to_string());
    }

    let start = &file[entry.offset() as usize..];
    let prefix = Prefix::parse(start, entry);
    let length = match &prefix {
        Ok(prefix) if entry.is_oversized() => {
            (prefix.length + Prefix::SIZE).div_ceil(SECTOR) * SECTOR
        }
        Err(fault @ Fault::InvalidLength { .. }) if entry.is_oversized() => {
            return Err(fault.to_string());
        }
        _ => u64::from(entry.sectors) * SECTOR,
    };
    let length = usize::try_from(length).map_err(|error| error.to_string())?;
    let mut data = start[..start.len().min(length)].to_vec();
    // The last chunk of a file is not always filled up to a whole sector.
    let padded = data.len().next_multiple_of(SECTOR as usize);
    data.resize(padded, 0);

    Ok(Some(RawChunk {
        sectors: entry.sectors,
        timestamp: entry.timestamp,
        data,
        is_external: prefix.is_ok_and(|prefix| prefix.is_external),
    }))
}

fn set_entry(file: &mut [u8], slot: usize, location: u32, timestamp: u32) {
    let at = slot * 4;
    file[at..at + 4].copy_from_slice(&location.to_be_bytes());
    let at = HEADER as usize / 2 + slot * 4;
    file[at..at + 4].copy_from_slice(&timestamp.to_be_bytes());
}

/// Whether the entry's sectors reach past the end of the file, which is already a fault.
fn reaches_past(entry: Entry, sectors: u64) -> bool {
    u64::from(entry.sector) + u64::from(entry.sectors) > sectors && !entry.is_oversized()
        || u64::from(entry.sector) >= sectors
}

/// Sets each given slot to a stored chunk, or empties it. Everything else stays as it is.
///
/// An empty `file` stands for one that does not exist yet.
pub fn replace(
    file: &[u8],
    changes: &BTreeMap<usize, Option<RawChunk>>,
) -> Result<Vec<u8>, String> {
    if changes.keys().any(|slot| *slot >= SLOTS) {
        return Err("it has no such entry".into());
    }
    let header = file_header(file)?;
    let mut result = file.to_vec();
    if result.is_empty() {
        result.resize(HEADER as usize, 0);
    }

    if changes.values().any(Option::is_some) {
        let sectors = (result.len() as u64).div_ceil(SECTOR);
        // Such an entry would suddenly point to the added data.
        let is_unsafe = (0..SLOTS)
            .filter(|slot| !changes.contains_key(slot))
            .filter_map(|slot| header.entry(slot))
            .any(|entry| reaches_past(entry, sectors));
        if is_unsafe {
            return Err("other chunks in it have entries that point past its end".into());
        }
        result.resize((sectors * SECTOR) as usize, 0);
    }

    for (&slot, chunk) in changes {
        match chunk {
            None => set_entry(&mut result, slot, 0, 0),
            Some(chunk) => {
                let sector = u32::try_from(result.len() as u64 / SECTOR)
                    .ok()
                    .filter(|sector| *sector < 1 << 24)
                    .ok_or("it is too large")?;
                result.extend(&chunk.data);
                set_entry(
                    &mut result,
                    slot,
                    sector << 8 | u32::from(chunk.sectors),
                    chunk.timestamp,
                );
            }
        }
    }

    prove(file, &result, changes)?;
    Ok(result)
}

/// Checks a changed file against the original without relying on how it was made.
pub fn prove(
    before: &[u8],
    after: &[u8],
    changes: &BTreeMap<usize, Option<RawChunk>>,
) -> Result<(), String> {
    let header = HEADER as usize;
    if after.len() < header.max(before.len())
        || after.len() % SECTOR as usize != 0 && !changes.values().all(Option::is_none)
    {
        return Err("the changed file has a wrong size".into());
    }

    if !before.is_empty() {
        for at in 0..header {
            if before[at] != after[at] && !changes.contains_key(&(at % (header / 2) / 4)) {
                return Err("the entry of another chunk would change".into());
            }
        }
        if before[header..] != after[header..before.len()] {
            return Err("the data of another chunk would change".into());
        }
    } else if (0..header)
        .any(|at| after[at] != 0 && !changes.contains_key(&(at % (header / 2) / 4)))
    {
        return Err("the entry of another chunk would change".into());
    }

    for (slot, chunk) in changes {
        if extract(after, *slot)? != *chunk {
            return Err("a changed chunk is not what it should be".into());
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        super::region::fixtures::{region, set_entry as set_location},
        *,
    };

    fn clear(slots: &[usize]) -> BTreeMap<usize, Option<RawChunk>> {
        slots.iter().map(|slot| (*slot, None)).collect()
    }

    /// A small generator, so that a failure can be repeated.
    fn numbers(mut seed: u64) -> impl FnMut(usize) -> usize {
        move |limit| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % limit as u64) as usize
        }
    }

    fn random_region(next: &mut impl FnMut(usize) -> usize) -> Vec<u8> {
        let mut chunks = BTreeMap::new();
        for _ in 0..next(60) + 1 {
            let data: Vec<u8> = (0..next(9000) + 1).map(|_| next(256) as u8).collect();
            chunks.insert(next(SLOTS), data);
        }
        let chunks: Vec<_> = chunks
            .iter()
            .map(|(slot, data)| (*slot, 2, data.as_slice()))
            .collect();
        region(&chunks)
    }

    #[test]
    fn clearing_only_changes_the_chosen_entries() {
        let mut next = numbers(42);
        for _ in 0..60 {
            let file = random_region(&mut next);
            let slots: Vec<_> = (0..next(20) + 1).map(|_| next(SLOTS)).collect();
            let result = replace(&file, &clear(&slots)).unwrap();

            assert_eq!(result.len(), file.len());
            for at in 0..file.len() {
                let is_chosen = at < 8192 && slots.contains(&(at % 4096 / 4));
                assert!(is_chosen && result[at] == 0 || result[at] == file[at]);
            }
        }
    }

    #[test]
    fn putting_back_returns_every_byte_of_the_chunk() {
        let mut next = numbers(7);
        for _ in 0..60 {
            let file = random_region(&mut next);
            let slots: Vec<_> = (0..next(20) + 1).map(|_| next(SLOTS)).collect();
            let old: BTreeMap<_, _> = slots
                .iter()
                .map(|slot| (*slot, extract(&file, *slot).unwrap()))
                .collect();
            let cleared = replace(&file, &clear(&slots)).unwrap();
            let restored = replace(&cleared, &old).unwrap();

            for slot in 0..SLOTS {
                assert_eq!(
                    extract(&restored, slot).unwrap(),
                    extract(&file, slot).unwrap()
                );
            }
            assert_eq!(
                Header::parse(&restored, restored.len() as u64)
                    .unwrap()
                    .faults(),
                []
            );
        }
    }

    #[test]
    fn puts_chunks_into_missing_files_and_over_newer_ones() {
        let old = region(&[(5, 2, &[1; 5000])]);
        let chunk = extract(&old, 5).unwrap();
        let changes = BTreeMap::from([(5, chunk.clone())]);

        let created = replace(&[], &changes).unwrap();
        assert_eq!(extract(&created, 5).unwrap(), chunk);

        let newer = region(&[(5, 2, &[2; 100]), (6, 2, &[3; 100])]);
        let replaced = replace(&newer, &changes).unwrap();
        assert_eq!(extract(&replaced, 5).unwrap(), chunk);
        assert_eq!(extract(&replaced, 6).unwrap(), extract(&newer, 6).unwrap());
    }

    #[test]
    fn keeps_damage_and_unpadded_ends_as_they_are() {
        // A length that makes no sense is copied like everything else.
        let mut file = region(&[(1, 2, &[1; 10])]);
        file[8192..8196].copy_from_slice(&[0; 4]);
        assert_eq!(&extract(&file, 1).unwrap().unwrap().data, &file[8192..]);

        let mut file = region(&[(1, 2, &[1; 10])]);
        file.truncate(8192 + 15);
        let chunk = extract(&file, 1).unwrap();
        assert_eq!(chunk.as_ref().unwrap().data.len(), 4096);
        let added = replace(&file, &BTreeMap::from([(2, chunk)])).unwrap();
        assert_eq!(added.len(), 8192 + 2 * 4096);
        assert_eq!(&added[8192..8192 + 15], &file[8192..]);
        // Clearing leaves even an odd size alone.
        assert_eq!(replace(&file, &clear(&[1])).unwrap().len(), file.len());
    }

    #[test]
    fn copies_the_whole_length_of_old_oversized_chunks() {
        let data = vec![3; 1_500_000];
        let mut file = region(&[(9, 2, &data)]);
        set_location(&mut file, 9, 2, 255);
        let chunk = extract(&file, 9).unwrap().unwrap();
        assert_eq!(chunk.data.len(), file.len() - 8192);

        let result = replace(&[], &BTreeMap::from([(9, Some(chunk.clone()))])).unwrap();
        assert_eq!(extract(&result, 9).unwrap(), Some(chunk));
    }

    #[test]
    fn refuses_what_would_touch_other_chunks() {
        let chunk = extract(&region(&[(5, 2, &[1; 50])]), 5).unwrap();
        let mut file = region(&[(1, 2, &[1; 10])]);
        set_location(&mut file, 8, 3, 1);
        assert!(replace(&file, &BTreeMap::from([(5, chunk.clone())])).is_err());
        // It is fine when the broken entry itself is replaced, or when nothing is added.
        assert!(replace(&file, &BTreeMap::from([(8, chunk)])).is_ok());
        assert!(replace(&file, &clear(&[1])).is_ok());
        assert!(replace(&[0; 100], &clear(&[1])).is_err());
        assert!(replace(&file, &clear(&[SLOTS])).is_err());
    }

    #[test]
    fn the_proof_catches_every_other_change() {
        let file = region(&[(1, 2, &[1; 10]), (2, 2, &[2; 10])]);
        let changes = clear(&[1]);
        let good = replace(&file, &changes).unwrap();
        prove(&file, &good, &changes).unwrap();

        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert!(
                prove(&file, &bad, &changes).is_err() || at / 4 == 1025,
                "{at}"
            );
        }
        assert!(prove(&file, &good[..good.len() - 1], &changes).is_err());
        assert!(prove(&file, &file, &changes).is_err());
    }
}
