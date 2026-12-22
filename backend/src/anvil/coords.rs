use serde::{Deserialize, Serialize};

/// Furthest chunk inside Minecraft's largest world border.
pub const MAX_CHUNK: i32 = 1_875_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ChunkPos {
    pub x: i32,
    pub z: i32,
}

impl ChunkPos {
    pub fn new(x: i32, z: i32) -> Option<Self> {
        let is_inside = |value: i32| (-MAX_CHUNK..=MAX_CHUNK).contains(&value);

        (is_inside(x) && is_inside(z)).then_some(Self { x, z })
    }

    pub fn region(self) -> RegionPos {
        RegionPos {
            x: self.x >> 5,
            z: self.z >> 5,
        }
    }

    /// Index of the chunk's entry in the header of its region file.
    pub fn slot(self) -> usize {
        (self.x & 31) as usize + (self.z & 31) as usize * 32
    }

    /// Name of the separate file that holds the chunk when it is too large for its region file.
    pub fn external_file(self) -> String {
        format!("c.{}.{}.mcc", self.x, self.z)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct RegionPos {
    pub x: i32,
    pub z: i32,
}

impl RegionPos {
    pub fn file_name(self) -> String {
        format!("r.{}.{}.mca", self.x, self.z)
    }

    pub fn parse(file_name: &str) -> Option<Self> {
        let mut parts = file_name
            .strip_prefix("r.")?
            .strip_suffix(".mca")?
            .split('.');
        let region = Self {
            x: parts.next()?.parse().ok()?,
            z: parts.next()?.parse().ok()?,
        };

        // Comparing the name rules out forms such as "+1" and "01", which Minecraft never writes.
        (parts.next().is_none() && region.file_name() == file_name).then_some(region)
    }

    pub fn chunk(self, slot: usize) -> Option<ChunkPos> {
        ChunkPos::new(
            self.x.checked_mul(32)?.checked_add((slot % 32) as i32)?,
            self.z.checked_mul(32)?.checked_add((slot / 32) as i32)?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_chunks_in_negative_regions() {
        for (x, z, file, slot) in [
            (-98, 412, "r.-4.12.mca", 926),
            (-79, 427, "r.-3.13.mca", 369),
            (-60, 407, "r.-2.12.mca", 740),
            (0, 0, "r.0.0.mca", 0),
            (-1, -1, "r.-1.-1.mca", 1023),
        ] {
            let chunk = ChunkPos::new(x, z).unwrap();
            assert_eq!(chunk.region().file_name(), file);
            assert_eq!(chunk.slot(), slot);
            assert_eq!(chunk.region().chunk(slot), Some(chunk));
        }
    }

    #[test]
    fn refuses_chunks_outside_the_world() {
        assert!(ChunkPos::new(MAX_CHUNK, -MAX_CHUNK).is_some());
        assert!(ChunkPos::new(MAX_CHUNK + 1, 0).is_none());
        assert!(ChunkPos::new(0, i32::MIN).is_none());
        assert!(
            RegionPos {
                x: i32::MAX,
                z: i32::MIN
            }
            .chunk(0)
            .is_none()
        );
    }

    #[test]
    fn only_accepts_names_that_minecraft_writes() {
        assert_eq!(
            RegionPos::parse("r.-4.12.mca"),
            Some(RegionPos { x: -4, z: 12 })
        );
        for name in [
            "r.1.mca",
            "r.1.2.3.mca",
            "r.01.2.mca",
            "r.+1.2.mca",
            "r.-0.2.mca",
            "r.1.2.mcr",
            "r.1.2.mca.bak",
            "r.1.2.linear",
            "r.99999999999.0.mca",
            "../r.1.2.mca",
        ] {
            assert_eq!(RegionPos::parse(name), None, "{name}");
        }
    }
}
