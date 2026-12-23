//! Decides what an entry says about which chunks.

use super::{
    entry::{Entry, Level},
    trace::Signature,
};
use crate::anvil::coords::{ChunkPos, RegionPos};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

/// Chunks taken from a single entry.
const MAX_CHUNKS: usize = 8;
/// How far into an entry to look for its dimension.
const DIMENSION_WINDOW: usize = 16 * 1024;

macro_rules! pattern {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("the pattern is valid"));
    };
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Family {
    /// The chunk did not become ready, for whatever reason.
    Load,
    /// Reading the stored data failed.
    Read,
    /// Data was read, but is incomplete or misplaced.
    Content,
    /// The latest state may not be on disk.
    Save,
    /// Generation code failed.
    Generation,
    /// The server already changed the region file by itself.
    Rewritten,
    /// Something mentioned the chunk in an error.
    Unknown,
    /// Found by a scan rather than in a log.
    Scan,
}

impl Family {
    pub fn name(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Read => "read",
            Self::Content => "content",
            Self::Save => "save",
            Self::Generation => "generation",
            Self::Rewritten => "rewritten",
            Self::Unknown => "unknown",
            Self::Scan => "scan",
        }
    }
}

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, sqlx::Type,
)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Dimension {
    Overworld,
    Nether,
    End,
}

impl Dimension {
    pub const ALL: [Self; 3] = [Self::Overworld, Self::Nether, Self::End];

    pub fn id(self) -> &'static str {
        match self {
            Self::Overworld => "minecraft:overworld",
            Self::Nether => "minecraft:the_nether",
            Self::End => "minecraft:the_end",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|dimension| dimension.id() == id)
    }
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum Place {
    #[default]
    Unknown,
    /// Named by the world folder of a Bukkit server.
    World(String),
    Known(Dimension),
    /// A dimension added by a mod or datapack, which is out of scope.
    Custom,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Finding {
    pub family: Family,
    pub place: Place,
    pub chunks: Vec<ChunkPos>,
    pub signature: Signature,
}

/// The wording of vanilla from 1.7 to 26.x, C2ME, and Paper. The first match counts.
static MESSAGES: LazyLock<Vec<(Regex, Family)>> = LazyLock::new(|| {
    [
        (
            r"could not be recovered in regionfile|Failed to allocate space for local chunk|Failed to write new external chunk stub|data will be lost",
            Family::Rewritten,
        ),
        (
            r"Exception generating new chunk|Feature placement|Error upgrading chunk|Not saving partially generated broken chunk",
            Family::Generation,
        ),
        (
            r"Failed to (?:save|write|store) (?:entity |poi )?chunk|Couldn't save chunk|Chunk save failure|Serialization task for chunk data failed",
            Family::Save,
        ),
        (
            r"missing level data|wrong location|wrong chunk location|missing block data|Recoverable errors when loading section|got chunk data for|Failed to (?:parse|deserialize) (?:poi )?chunk|Ignoring absolute chunk",
            Family::Content,
        ),
        (
            r"(?i)Failed to (?:read|decompress) chunk|Error reading chunk|header is truncated|stream is (?:truncated|missing)|invalid chunk stream version|Declared size .* of chunk .* is negative|External chunk path",
            Family::Read,
        ),
        (
            r"(?i)(?:Couldn't|Could not|Failed to) load (?:entity )?chunk|Chunk load failure|Chunk system error at chunk",
            Family::Load,
        ),
    ]
    .into_iter()
    .map(|(pattern, family)| (Regex::new(pattern).expect("the pattern is valid"), family))
    .collect()
});

// Reading and generating both end in the same "failed to load" message. The trace tells them apart.
pattern!(
    GENERATING,
    r"Exception generating new chunk|Feature placement|Error upgrading chunk|Chunk to be generated|ChunkGenerator\b|ChunkStatusTasks|ChunkStep\.|ConfiguredFeature|PlacedFeature|StructureStart"
);
pattern!(
    READING,
    r"RegionFile|RegionStorage|NbtIo|NbtException|ZipException|DataFormatException|LZ4Exception|EOFException|Stream is corrupted"
);

pattern!(
    SECTION,
    r"section \[(-?\d{1,8}), ?-?\d{1,4}, ?(-?\d{1,8})\]"
);
pattern!(
    LOCAL,
    r"local chunk (?:\([^)]*\) at )?\((\d{1,2}),(\d{1,2})\)|at \((\d{1,2}),(\d{1,2})\) in regionfile"
);
pattern!(REGION_FILE, r"\br\.(-?\d{1,6})\.(-?\d{1,6})\.mca");
pattern!(
    FIELDS,
    r"(?i)chunk_?x\s*[=:]\s*(-?\d{1,8})\W{1,4}chunk_?z\s*[=:]\s*(-?\d{1,8})"
);
pattern!(
    CHUNK,
    r"(?i)\bchunk(?:pos|holder)?\b[^\[\](){}\d\n\-]{0,40}[\[({]?\s*(?:x\s*[=:]\s*)?(-?\d{1,8})\s*,\s*(?:z\s*[=:]\s*)?(-?\d{1,8})\b"
);
pattern!(LOCATION, r"(?m)^\s*Location: (-?\d{1,8}),(-?\d{1,8})\s*$");
pattern!(
    POSITION,
    r"(?m)^\s*Position: \[(-?\d{1,8}), ?(-?\d{1,8})\]\s*$"
);

pattern!(
    DIMENSION_ID,
    r"(?:Chunk System of |minecraft:dimension / |(?i:dimension)\W{1,3})([a-z0-9_.\-]+:[a-z0-9_./\-]+)"
);
pattern!(VANILLA_ID, r"minecraft:(?:overworld|the_nether|the_end)\b");
pattern!(
    DIMENSION_FOLDER,
    r"dimensions[/\\]([a-z0-9_.\-]+)[/\\]([a-z0-9_.\-/\\]+?)[/\\](?:region|entities|poi)\b"
);
pattern!(OLD_FOLDER, r"\bDIM(-?\d+)[/\\]");
pattern!(
    STORAGE_FOLDER,
    r"([\w.\- ]+)[/\\](?:region|entities|poi)[/\\][rc]\.-?\d"
);
pattern!(WORLD, r"\bworld(?:\s*[=:]\s*|\s+)'?([A-Za-z0-9_.\-]+)");

/// Looks at one log entry. Entries that do not concern a chunk give nothing.
pub fn classify(entry: &Entry) -> Option<Finding> {
    // Almost every line stops here, which keeps large logs cheap.
    if entry.level == Level::Other || !mentions_chunk(&entry.text) {
        return None;
    }

    let message = entry.message();
    let known = MESSAGES
        .iter()
        .find(|(pattern, _)| pattern.is_match(message))
        .map(|(_, family)| *family);
    let mut chunks = chunks_in(message);
    if chunks.is_empty() {
        chunks = chunks_in(&entry.text);
    }

    finding(
        known.unwrap_or(Family::Unknown),
        message,
        &entry.text,
        chunks,
    )
}

/// Looks at a crash report or one of the reports in the `debug` folder.
pub fn classify_report(text: &str) -> Option<Finding> {
    let description = text
        .lines()
        .find_map(|line| line.strip_prefix("Description: "))?
        .trim();
    let position =
        |pattern: &Regex, family| Some((family, position(&pattern.captures(text)?, 1, 2)?));
    let (family, chunk) = if text.contains("-- Chunk to be generated --") {
        position(&LOCATION, Family::Generation)?
    } else if text.contains("-- Chunk Info --") {
        let family = match description.contains("save") {
            true => Family::Save,
            false => Family::Load,
        };
        position(&POSITION, family)?
    } else {
        // Other crashes mention chunks only because something happened to be inside one.
        return None;
    };

    // Everything after this describes the whole server.
    let text = text
        .split("-- System Details --")
        .next()
        .unwrap_or_default();
    finding(family, description, text, vec![chunk])
}

fn mentions_chunk(text: &str) -> bool {
    ["chunk", "Chunk", "when loading section"]
        .iter()
        .any(|word| text.contains(word))
}

fn finding(family: Family, message: &str, text: &str, chunks: Vec<ChunkPos>) -> Option<Finding> {
    if chunks.is_empty() {
        return None;
    }

    let family = match family {
        Family::Load | Family::Unknown | Family::Generation if GENERATING.is_match(text) => {
            Family::Generation
        }
        Family::Load | Family::Unknown | Family::Generation if READING.is_match(text) => {
            Family::Read
        }
        family => family,
    };

    Some(Finding {
        family,
        place: place(message, text),
        chunks,
        signature: Signature::of(family.name(), message, text),
    })
}

fn position(captures: &regex::Captures<'_>, x: usize, z: usize) -> Option<ChunkPos> {
    ChunkPos::new(
        captures.get(x)?.as_str().parse().ok()?,
        captures.get(z)?.as_str().parse().ok()?,
    )
}

fn chunks_in(text: &str) -> Vec<ChunkPos> {
    // Paper names the slot inside a region file instead of the chunk.
    if let Some(local) = LOCAL.captures(text) {
        let region = REGION_FILE.captures(text).and_then(|region| {
            Some(RegionPos {
                x: region[1].parse().ok()?,
                z: region[2].parse().ok()?,
            })
        });
        let slot = [(1, 2), (3, 4)].into_iter().find_map(|(x, z)| {
            let x: usize = local.get(x)?.as_str().parse().ok()?;
            let z: usize = local.get(z)?.as_str().parse().ok()?;
            (x < 32 && z < 32).then_some(x + z * 32)
        });
        return region
            .zip(slot)
            .and_then(|(region, slot)| region.chunk(slot))
            .into_iter()
            .collect();
    }
    // The number in the middle is a height.
    if let Some(section) = SECTION.captures(text) {
        return position(&section, 1, 2).into_iter().collect();
    }

    let mut chunks = Vec::new();
    for captures in FIELDS.captures_iter(text).chain(CHUNK.captures_iter(text)) {
        let end = captures.get(0).map_or(0, |found| found.end());
        // Three numbers are a block or a section, and it is unclear which one is the height.
        let is_triple = text[end..]
            .trim_start()
            .strip_prefix(',')
            .is_some_and(|rest| {
                rest.trim_start()
                    .starts_with(|next: char| next == '-' || next.is_ascii_digit())
            });
        if let Some(chunk) = position(&captures, 1, 2)
            && !is_triple
            && !chunks.contains(&chunk)
        {
            chunks.push(chunk);
        }
        if chunks.len() == MAX_CHUNKS {
            break;
        }
    }

    chunks
}

/// The message itself counts more than the rest, which can mention other places.
fn place(message: &str, text: &str) -> Place {
    // The logger's name is in front of the message.
    let first_line = text.lines().next().unwrap_or_default();
    let window = text
        .char_indices()
        .nth(DIMENSION_WINDOW)
        .map_or(text, |(end, _)| &text[..end]);

    [message, first_line, window]
        .into_iter()
        .map(place_in)
        .find(|place| *place != Place::Unknown)
        .unwrap_or_default()
}

fn place_in(text: &str) -> Place {
    if let Some(captures) = DIMENSION_ID.captures(text) {
        return Dimension::from_id(&captures[1]).map_or(Place::Custom, Place::Known);
    }
    if let Some(captures) = DIMENSION_FOLDER.captures(text) {
        return Dimension::from_id(&format!("{}:{}", &captures[1], &captures[2]))
            .map_or(Place::Custom, Place::Known);
    }
    if let Some(captures) = OLD_FOLDER.captures(text) {
        return match &captures[1] {
            "-1" => Place::Known(Dimension::Nether),
            "1" => Place::Known(Dimension::End),
            _ => Place::Custom,
        };
    }
    if let Some(found) = VANILLA_ID.find(text) {
        return Dimension::from_id(found.as_str()).map_or(Place::Unknown, Place::Known);
    }
    // Without a dimension folder in between, the files belong to the world's own dimension.
    [&STORAGE_FOLDER, &WORLD]
        .into_iter()
        .find_map(|pattern| pattern.captures(text))
        .map_or(Place::Unknown, |captures| {
            Place::World(captures[1].trim().to_string())
        })
}

#[cfg(test)]
mod tests {
    use super::{super::entry::split, *};

    fn find(text: &str) -> Option<Finding> {
        classify(&split(text)[0])
    }

    fn chunk(x: i32, z: i32) -> Vec<ChunkPos> {
        vec![ChunkPos { x, z }]
    }

    #[test]
    fn recognizes_messages_of_every_generation() {
        use Dimension::*;
        for (message, family, chunks, place) in [
            // Vanilla
            (
                "Couldn't load chunk [-98, 412]",
                Family::Load,
                chunk(-98, 412),
                Place::Unknown,
            ),
            (
                "Failed to load chunk -98,412",
                Family::Load,
                chunk(-98, 412),
                Place::Unknown,
            ),
            (
                "Failed to save chunk 5,-6",
                Family::Save,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Failed to save chunk [5, -6]",
                Family::Save,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Failed to read chunk [5, -6]",
                Family::Read,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Failed to load entity chunk [5, -6]",
                Family::Load,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Chunk [5, -6] header is truncated: expected 4096 but read 12",
                Family::Read,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Chunk [5, -6] stream is truncated: expected 900 but read 12",
                Family::Read,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Chunk [5, -6] is allocated, but stream is missing",
                Family::Read,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Chunk [5, -6] has invalid chunk stream version 77",
                Family::Read,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Declared size -4 of chunk [5, -6] is negative",
                Family::Read,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Chunk file at 5,-6 is missing level data, skipping",
                Family::Content,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Chunk file at [5, -6] is in the wrong location; relocating. (Expected [5, -6], got [7, 8])",
                Family::Content,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Recoverable errors when loading section [5, -4, -6]: Unknown block",
                Family::Content,
                chunk(5, -6),
                Place::Unknown,
            ),
            // C2ME
            (
                "(Chunk System of minecraft:the_nether) Error upgrading chunk [5, -6] to \"minecraft:features\"",
                Family::Generation,
                chunk(5, -6),
                Place::Known(Nether),
            ),
            // Paper and Moonrise
            (
                "Chunk system error at chunk (5,-6), holder: NewChunkHolder{world=ResourceKey[minecraft:dimension / minecraft:the_end], chunkX=5}, exception:",
                Family::Load,
                chunk(5, -6),
                Place::Known(End),
            ),
            (
                "Failed to read chunk data for task: ChunkDataLoadTask{class: a.B, world: ResourceKey[minecraft:dimension / minecraft:the_nether], chunk: (5,-6), hashcode: 12}",
                Family::Read,
                chunk(5, -6),
                Place::Known(Nether),
            ),
            (
                "Failed to load chunk data for task: ChunkLoadTask{class: a.B, world: world_nether, chunk: (5,-6), hashcode: 12}, chunk data will be lost",
                Family::Rewritten,
                chunk(5, -6),
                Place::World("world_nether".into()),
            ),
            (
                "Data for local chunk (30,28) could not be recovered in regionfile /home/container/world/region/r.-4.12.mca, it will be regenerated",
                Family::Rewritten,
                chunk(-98, 412),
                Place::World("world".into()),
            ),
            (
                "Failed to allocate space for local chunk (overlapping data??) at (30,28) in regionfile /home/container/world/DIM1/region/r.-4.12.mca, chunk will be regenerated",
                Family::Rewritten,
                chunk(-98, 412),
                Place::Known(End),
            ),
            (
                "Data for local chunk (0,0) could not be recovered in regionfile /w/dimensions/minecraft/overworld/region/r.0.0.mca, it will be regenerated",
                Family::Rewritten,
                chunk(0, 0),
                Place::Known(Overworld),
            ),
            // Mods nobody has listed
            (
                "[somemod] Exploded while decorating chunk at x=5, z=-6",
                Family::Unknown,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Bad data in ChunkPos[x=5, z=-6]",
                Family::Unknown,
                chunk(5, -6),
                Place::Unknown,
            ),
            (
                "Tick failed, chunkX=5, chunkZ=-6 in dimension 'mymod:void'",
                Family::Unknown,
                chunk(5, -6),
                Place::Custom,
            ),
            (
                "Broken file /w/DIM7/region/r.0.0.mca at chunk 5, -6",
                Family::Unknown,
                chunk(5, -6),
                Place::Custom,
            ),
        ] {
            let finding = find(&format!("[12:00:00] [Server thread/ERROR]: {message}"))
                .unwrap_or_else(|| panic!("nothing found in {message}"));
            assert_eq!(finding.family, family, "{message}");
            assert_eq!(finding.chunks, chunks, "{message}");
            assert_eq!(finding.place, place, "{message}");
        }
    }

    #[test]
    fn ignores_everything_else() {
        for line in [
            "[12:00:00] [Server thread/INFO]: Failed to load chunk 1,2",
            "[12:00:00] [Server thread/ERROR]: Failed to load level",
            "[12:00:00] [Server thread/WARN]: Loaded 12, 13 chunks",
            "[12:00:00] [Server thread/WARN]: Chunk at block 100, 64, -200 is odd",
            "[12:00:00] [Server thread/WARN]: Found chunk 99999999,1",
            "[12:00:00] [Server thread/WARN]: Can't keep up! Running 2000ms or 40 ticks behind",
        ] {
            assert_eq!(find(line), None, "{line}");
        }
    }

    #[test]
    fn the_trace_decides_between_reading_and_generating() {
        let entry = |trace: &str| {
            find(&format!(
                "[12:00:00] [Server thread/ERROR]: Failed to load chunk 5,-6\n{trace}"
            ))
            .unwrap()
        };

        assert_eq!(
            entry("java.util.zip.ZipException: invalid block type\n\tat a.b(C.java:1)").family,
            Family::Read
        );
        let generation = entry(
            "net.minecraft.ReportedException: Exception generating new chunk\n\
            \tat net.minecraft.server.level.ChunkMap.a(ChunkMap.java:1)\n\
            Caused by: java.lang.NullPointerException\n\tat com.example.mod.Tree.place(Tree.java:4)",
        );
        assert_eq!(generation.family, Family::Generation);
        assert_eq!(generation.signature.suspects, ["com.example.mod"]);
        assert_eq!(
            entry("java.lang.Error\n\tat a.b(C.java:1)").family,
            Family::Load
        );
    }

    #[test]
    fn finds_the_chunk_in_the_trace_when_the_message_has_none() {
        let finding = find(
            "[12:00:00] [Server thread/ERROR]: Encountered an unexpected exception\n\
            java.lang.IllegalStateException: Chunk [5, -6] is broken\n\tat a.b(C.java:1)",
        )
        .unwrap();
        assert_eq!(finding.chunks, chunk(5, -6));
        assert_eq!(finding.family, Family::Unknown);
    }

    #[test]
    fn reads_reports() {
        let generation = "---- Minecraft Crash Report ----\n// Oops\n\nTime: 2026-12-22 15:00:00\n\
            Description: Exception generating new chunk\n\njava.lang.NullPointerException: x\n\
            \tat com.example.mod.Tree.place(Tree.java:4)\n\n-- Chunk to be generated --\nDetails:\n\
            \tStatus being generated: minecraft:features\n\tLocation: -98,412\n\tPosition hash: 1\n\n\
            -- System Details --\nDetails:\n\tMinecraft Version: 1.21\n\tDimension: mymod:void\n";
        let finding = classify_report(generation).unwrap();
        assert_eq!(finding.family, Family::Generation);
        assert_eq!(finding.chunks, chunk(-98, 412));
        assert_eq!(finding.place, Place::Unknown);

        let load = "---- Chunk IO Error Report ----\n\nTime: 2026-12-22 15:00:00\n\
            Description: Chunk load failure\n\njava.util.zip.ZipException: bad\n\tat a.b(C.java:1)\n\n\
            -- Chunk Info --\nDetails:\n\tLevel: world\n\tDimension: minecraft:the_nether\n\
            \tStorage: chunk\n\tPosition: [-98, 412]\n";
        let finding = classify_report(load).unwrap();
        assert_eq!(finding.family, Family::Read);
        assert_eq!(finding.place, Place::Known(Dimension::Nether));

        assert_eq!(
            classify_report("Description: Ticking entity\n\tLocation: 1,2\n"),
            None
        );
    }
}
