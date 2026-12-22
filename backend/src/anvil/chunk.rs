//! What a stored chunk says about itself.

use super::nbt::{Reader, Result, Tag};
use serde::Serialize;
use std::collections::BTreeMap;

/// Different ids that are counted, so that damaged data cannot fill the panel's memory.
const MAX_IDS: usize = 64;

/// Block entities and entities, by id.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Tally {
    pub total: usize,
    pub ids: BTreeMap<String, usize>,
}

/// Fields that are missing were not recorded, which is normal in many versions.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ChunkData {
    pub data_version: Option<i64>,
    pub status: Option<String>,
    /// Whether generation was finished.
    pub is_complete: Option<bool>,
    #[serde(skip)]
    pub position: Option<(i64, i64)>,
    pub last_update: Option<i64>,
    /// Ticks that players spent near the chunk, added up.
    pub inhabited_ticks: Option<i64>,
    pub sections: Option<usize>,
    pub block_entities: Option<Tally>,
    pub entities: Option<Tally>,
}

#[derive(Default)]
struct Raw {
    x: Option<i64>,
    z: Option<i64>,
    populated: Option<i64>,
    data: ChunkData,
}

impl ChunkData {
    pub fn parse(nbt: &[u8]) -> Result<Self> {
        let mut raw = Raw::default();
        Reader::open(nbt)?.compound(|reader, name, tag| match (name, tag) {
            // Everything was nested in here before Minecraft 1.18.
            (b"Level", Tag::Compound) => {
                reader.compound(|reader, name, tag| read_field(&mut raw, reader, name, tag))
            }
            _ => read_field(&mut raw, reader, name, tag),
        })?;

        let mut data = raw.data;
        data.position = data.position.or(raw.x.zip(raw.z));
        data.is_complete = match &data.status {
            Some(status) => Some(is_final(status)),
            None => raw.populated.map(|populated| populated != 0),
        };

        Ok(data)
    }
}

fn is_final(status: &str) -> bool {
    matches!(status, "full" | "fullchunk" | "postprocessed")
}

fn read_field(raw: &mut Raw, reader: &mut Reader<'_>, name: &[u8], tag: Tag) -> Result<()> {
    let data = &mut raw.data;
    match name {
        b"DataVersion" => data.data_version = reader.number(tag)?,
        b"xPos" => raw.x = reader.number(tag)?,
        b"zPos" => raw.z = reader.number(tag)?,
        b"Position" => data.position = reader.pair(tag)?,
        b"LastUpdate" => data.last_update = reader.number(tag)?,
        b"InhabitedTime" => data.inhabited_ticks = reader.number(tag)?,
        b"TerrainPopulated" => raw.populated = reader.number(tag)?,
        b"status" | b"Status" => {
            data.status = reader
                .text(tag)?
                .map(|status| status.trim_start_matches("minecraft:").to_string());
        }
        b"sections" | b"Sections" if tag == Tag::List => {
            data.sections = Some(reader.list(|reader, tag| reader.skip(tag))?);
        }
        b"block_entities" | b"TileEntities" if tag == Tag::List => {
            data.block_entities = Some(tally(reader)?);
        }
        b"entities" | b"Entities" if tag == Tag::List => data.entities = Some(tally(reader)?),
        _ => reader.skip(tag)?,
    }

    Ok(())
}

fn tally(reader: &mut Reader<'_>) -> Result<Tally> {
    let mut ids = BTreeMap::new();
    let total = reader.list(|reader, tag| {
        if tag != Tag::Compound {
            return reader.skip(tag);
        }

        let mut id = None;
        reader.compound(|reader, name, tag| match name {
            b"id" => {
                id = reader.text(tag)?;
                Ok(())
            }
            _ => reader.skip(tag),
        })?;
        if let Some(id) = id
            && (ids.len() < MAX_IDS || ids.contains_key(&id))
        {
            *ids.entry(id).or_default() += 1;
        }

        Ok(())
    })?;

    Ok(Tally { total, ids })
}

#[cfg(test)]
pub mod fixtures {
    use crate::anvil::nbt::fixtures::*;

    fn int(name: &str, value: i32) -> Vec<u8> {
        field(3, name, &value.to_be_bytes())
    }

    fn with_ids(ids: &[&str]) -> Vec<u8> {
        let elements: Vec<_> = ids
            .iter()
            .map(|id| compound(&[int("x", 1), field(8, "id", &text(id))]))
            .collect();
        list(10, &elements)
    }

    /// A chunk as of Minecraft 1.18.
    pub fn modern(x: i32, z: i32, status: &str) -> Vec<u8> {
        root(&[
            int("DataVersion", 3953),
            int("xPos", x),
            int("zPos", z),
            field(8, "Status", &text(status)),
            field(4, "InhabitedTime", &72_000i64.to_be_bytes()),
            field(4, "LastUpdate", &5i64.to_be_bytes()),
            field(9, "sections", &list(10, &[compound(&[]), compound(&[])])),
            field(
                9,
                "block_entities",
                &with_ids(&["minecraft:chest", "minecraft:chest", "minecraft:furnace"]),
            ),
        ])
    }

    /// A chunk from before Minecraft 1.13.
    pub fn legacy(x: i32, z: i32) -> Vec<u8> {
        root(&[field(
            10,
            "Level",
            &compound(&[
                int("xPos", x),
                int("zPos", z),
                field(1, "TerrainPopulated", &[1]),
                field(9, "TileEntities", &with_ids(&["Chest"])),
                field(9, "Entities", &with_ids(&["Cow", "Cow"])),
            ]),
        )])
    }

    pub fn entities(x: i32, z: i32) -> Vec<u8> {
        let position = [2i32.to_be_bytes(), x.to_be_bytes(), z.to_be_bytes()].concat();
        root(&[
            int("DataVersion", 3953),
            field(11, "Position", &position),
            field(9, "Entities", &with_ids(&["minecraft:villager"])),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_current_chunks() {
        let data = ChunkData::parse(&fixtures::modern(-98, 412, "minecraft:full")).unwrap();
        assert_eq!(data.position, Some((-98, 412)));
        assert_eq!(data.data_version, Some(3953));
        assert_eq!(data.is_complete, Some(true));
        assert_eq!(data.inhabited_ticks, Some(72_000));
        assert_eq!(data.sections, Some(2));

        let block_entities = data.block_entities.unwrap();
        assert_eq!(block_entities.total, 3);
        assert_eq!(block_entities.ids["minecraft:chest"], 2);
        assert_eq!(data.entities, None);

        let unfinished = ChunkData::parse(&fixtures::modern(0, 0, "minecraft:features")).unwrap();
        assert_eq!(unfinished.is_complete, Some(false));
        assert_eq!(unfinished.status.as_deref(), Some("features"));
    }

    #[test]
    fn reads_old_chunks_and_entity_files() {
        let data = ChunkData::parse(&fixtures::legacy(3, -4)).unwrap();
        assert_eq!(data.position, Some((3, -4)));
        assert_eq!(data.is_complete, Some(true));
        assert_eq!(data.data_version, None);
        assert_eq!(data.block_entities.unwrap().total, 1);
        assert_eq!(data.entities.unwrap().ids["Cow"], 2);

        let data = ChunkData::parse(&fixtures::entities(3, -4)).unwrap();
        assert_eq!(data.position, Some((3, -4)));
        assert_eq!(data.is_complete, None);
        assert_eq!(data.entities.unwrap().total, 1);
    }

    #[test]
    fn never_panics_on_damaged_data() {
        for chunk in [
            fixtures::modern(1, 2, "full"),
            fixtures::legacy(1, 2),
            fixtures::entities(1, 2),
        ] {
            for index in 0..chunk.len() {
                assert!(ChunkData::parse(&chunk[..index]).is_err());
                for value in [0, 1, 9, 10, 127, 255] {
                    let mut damaged = chunk.clone();
                    damaged[index] = value;
                    let _ = ChunkData::parse(&damaged);
                }
            }
        }
    }
}
