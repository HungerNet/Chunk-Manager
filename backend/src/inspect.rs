//! Reads everything that is stored for a single chunk.

use crate::{
    anvil::{
        chunk::ChunkData,
        compression::{self, DecodeError},
        coords::ChunkPos,
        region::{Entry, Fault, HEADER, Header, Prefix, SECTOR},
    },
    logs::classify::Dimension,
    node::Files,
    store::Problem,
    verdict::{Assessment, Content, KnownError, Storage, assess},
    worlds::Folder,
};
use chrono::{DateTime, Utc};
use futures_util::future::try_join_all;
use serde::Serialize;
use std::time::Duration;

/// Time between two looks at a chunk that seems to be damaged. A running server can be in the
/// middle of writing it.
const RECHECK_DELAY: Duration = Duration::from_secs(2);
/// Formats of forks and very old versions, which keep chunks in files of another kind.
const FOREIGN_FORMATS: [&str; 3] = ["linear", "b_linear", "mcr"];

#[derive(Clone, Debug, Serialize)]
pub struct StoredChunk {
    pub storage: Storage,
    pub file: String,
    pub file_exists: bool,
    pub entry: Option<Entry>,
    pub saved: Option<DateTime<Utc>>,
    pub compression: Option<&'static str>,
    pub stored_bytes: Option<u64>,
    pub external_file: Option<String>,
    pub content: Content,
    /// Set when the data was still changing, so that a fault may only be a half-finished save.
    pub is_provisional: bool,
}

#[derive(Debug, Serialize)]
pub struct FolderReport {
    pub folder: Folder,
    pub parts: Vec<StoredChunk>,
    pub assessment: Assessment,
}

/// Where the data of a chunk was found.
struct Located {
    prefix: Prefix,
    data: Vec<u8>,
    external_file: Option<String>,
}

pub fn region_path(folder: &str, storage: Storage, chunk: ChunkPos) -> String {
    format!(
        "{folder}/{}/{}",
        storage.folder(),
        chunk.region().file_name()
    )
}

/// Judges the data of a chunk after it was read. This is the only place that calls data damaged.
pub fn examine(
    storage: Storage,
    chunk: ChunkPos,
    compression: u8,
    data: &[u8],
    limit: usize,
) -> Content {
    let nbt = match compression::decode(compression, data, limit) {
        Ok(nbt) => nbt,
        Err(DecodeError::Unsupported(id)) => {
            return Content::Unsupported {
                reason: format!("it uses compression type {id}, which only its own mod can read"),
            };
        }
        Err(DecodeError::TooLarge) => {
            return Content::Unsupported {
                reason: "it is larger than the limit in the settings".into(),
            };
        }
        Err(DecodeError::Invalid(reason)) => {
            return Content::Faulty {
                fault: Fault::Undecodable { reason },
                data: None,
            };
        }
    };
    let data = match ChunkData::parse(&nbt) {
        Ok(data) => data,
        Err(reason) => {
            return Content::Faulty {
                fault: Fault::InvalidNbt {
                    reason: reason.into(),
                },
                data: None,
            };
        }
    };

    match data.position {
        Some((x, z)) if storage != Storage::Poi && (x, z) != (chunk.x.into(), chunk.z.into()) => {
            Content::Faulty {
                fault: Fault::WrongPosition { x, z },
                data: Some(data),
            }
        }
        _ => Content::Healthy { data },
    }
}

/// The part of a region file that belongs to an entry, cut to what the chunk really uses.
pub fn payload(entry: Entry, bytes: &[u8]) -> Result<(Prefix, &[u8]), Fault> {
    let prefix = Prefix::parse(bytes, entry)?;
    if prefix.is_external {
        return Ok((prefix, &[]));
    }
    let data = &bytes[Prefix::SIZE as usize..];

    match data.get(..prefix.length as usize) {
        Some(data) => Ok((prefix, data)),
        None => Err(Fault::Truncated {
            expected: prefix.length,
            found: data.len() as u64,
        }),
    }
}

async fn locate(
    files: &Files,
    folder: &str,
    storage: Storage,
    chunk: ChunkPos,
    entry: Entry,
    limit: usize,
) -> Result<Result<Located, Content>, anyhow::Error> {
    let faulty = |fault| Ok(Err(Content::Faulty { fault, data: None }));
    let too_large = || {
        Ok(Err(Content::Unsupported {
            reason: "it is larger than the limit in the settings".into(),
        }))
    };
    let path = region_path(folder, storage, chunk);

    let mut length = u64::from(entry.sectors) * SECTOR;
    if entry.is_oversized() {
        let Some(start) = files.read(&path, entry.offset(), Prefix::SIZE).await? else {
            return faulty(Fault::NoData);
        };
        match Prefix::parse(&start.bytes, entry) {
            Ok(prefix) if prefix.length > limit as u64 => return too_large(),
            Ok(prefix) => length = prefix.length + Prefix::SIZE,
            Err(fault) => return faulty(fault),
        }
    }

    let Some(part) = files.read(&path, entry.offset(), length).await? else {
        return faulty(Fault::NoData);
    };
    let (prefix, data) = match payload(entry, &part.bytes) {
        Ok(payload) => payload,
        Err(fault) => return faulty(fault),
    };
    if !prefix.is_external {
        return Ok(Ok(Located {
            prefix,
            data: data.to_vec(),
            external_file: None,
        }));
    }

    let external = format!("{folder}/{}/{}", storage.folder(), chunk.external_file());
    match files.read(&external, 0, limit as u64).await? {
        Some(part) if part.size > limit as u64 => too_large(),
        Some(part) => Ok(Ok(Located {
            prefix,
            data: part.bytes,
            external_file: Some(external),
        })),
        None => faulty(Fault::MissingExternalFile { file: external }),
    }
}

async fn read_once(
    files: &Files,
    folder: &str,
    storage: Storage,
    chunk: ChunkPos,
    limit: usize,
) -> Result<StoredChunk, anyhow::Error> {
    let file = region_path(folder, storage, chunk);
    let mut stored = StoredChunk {
        storage,
        file_exists: false,
        entry: None,
        saved: None,
        compression: None,
        stored_bytes: None,
        external_file: None,
        content: Content::Absent,
        is_provisional: false,
        file,
    };

    let Some(start) = files.read(&stored.file, 0, HEADER).await? else {
        let stem = stored.file.trim_end_matches("mca");
        let foreign = FOREIGN_FORMATS.map(|format| format!("{stem}{format}"));
        if !files.stat(&foreign).await?.is_empty() {
            stored.content = Content::Unsupported {
                reason: "this world does not use Minecraft's usual region files".into(),
            };
        }
        return Ok(stored);
    };
    stored.file_exists = true;

    let header = match Header::parse(&start.bytes, start.size) {
        Ok(header) => header,
        Err(fault) => {
            stored.content = Content::Faulty { fault, data: None };
            return Ok(stored);
        }
    };
    let Some(entry) = header.entry(chunk.slot()) else {
        return Ok(stored);
    };
    stored.entry = Some(entry);
    stored.saved = (entry.timestamp != 0)
        .then(|| DateTime::from_timestamp(entry.timestamp.into(), 0))
        .flatten();
    if let Some(fault) = entry.fault(start.size) {
        stored.content = Content::Faulty { fault, data: None };
        return Ok(stored);
    }

    match locate(files, folder, storage, chunk, entry, limit).await? {
        Err(content) => stored.content = content,
        Ok(located) => {
            stored.compression = Some(compression::name(located.prefix.compression));
            stored.stored_bytes = Some(located.data.len() as u64);
            stored.external_file = located.external_file;
            stored.content = tokio::task::spawn_blocking(move || {
                examine(
                    storage,
                    chunk,
                    located.prefix.compression,
                    &located.data,
                    limit,
                )
            })
            .await?;
        }
    }
    // Only one of the chunks that share sectors can have intact data. The other one is caught by
    // its content, but the intact one is at risk as well.
    if let Content::Healthy { data } = &stored.content
        && let Some(fault) = header.fault(chunk.slot())
    {
        stored.content = Content::Faulty {
            fault,
            data: Some(data.clone()),
        };
    }

    Ok(stored)
}

/// Reads a chunk, and looks a second time before calling it damaged.
pub async fn read_chunk(
    files: &Files,
    folder: &str,
    storage: Storage,
    chunk: ChunkPos,
    limit: usize,
) -> Result<StoredChunk, anyhow::Error> {
    let first = read_once(files, folder, storage, chunk, limit).await?;
    if !matches!(first.content, Content::Faulty { .. }) {
        return Ok(first);
    }

    tokio::time::sleep(RECHECK_DELAY).await;
    let mut second = read_once(files, folder, storage, chunk, limit).await?;
    second.is_provisional = matches!(second.content, Content::Faulty { .. })
        && (second.content != first.content || second.entry != first.entry);

    Ok(second)
}

/// The errors that count for a chunk of one dimension, including those with an unknown one.
pub fn known_errors(problems: &[Problem], dimension: Dimension) -> Vec<KnownError> {
    problems
        .iter()
        .filter(|problem| problem.dimension.is_none_or(|known| known == dimension))
        .map(|problem| KnownError {
            family: problem.family,
            has_suspects: !problem.suspects.is_empty(),
            chunks: problem.signature_chunks,
        })
        .collect()
}

pub async fn inspect_folder(
    files: &Files,
    folder: &Folder,
    chunk: ChunkPos,
    problems: &[Problem],
    limit: usize,
) -> Result<FolderReport, anyhow::Error> {
    let parts = try_join_all(
        Storage::ALL
            .into_iter()
            .map(|storage| read_chunk(files, &folder.path, storage, chunk, limit)),
    )
    .await?;
    let contents: Vec<_> = parts
        .iter()
        .map(|part| (part.storage, part.content.clone()))
        .collect();
    let mut assessment = assess(&contents, &known_errors(problems, folder.dimension));
    if parts.iter().any(|part| part.is_provisional) {
        assessment.warnings.push(
            "The file changed while it was read, so this may only be a save in progress. Inspect \
            it again, or stop the server first."
                .into(),
        );
    }

    Ok(FolderReport {
        folder: folder.clone(),
        parts,
        assessment,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anvil::{
        chunk::fixtures::{entities, modern},
        compression::fixtures::zlib,
        region::fixtures::region,
    };

    const LIMIT: usize = 1024 * 1024;
    const CHUNK: ChunkPos = ChunkPos { x: -98, z: 412 };

    fn fault(content: Content) -> Fault {
        match content {
            Content::Faulty { fault, .. } => fault,
            content => panic!("expected a fault, got {content:?}"),
        }
    }

    #[test]
    fn follows_a_chunk_through_its_region_file() {
        let data = zlib(&modern(CHUNK.x, CHUNK.z, "full"));
        let file = region(&[(3, 2, &[9; 9000]), (CHUNK.slot(), 2, &data)]);
        let header = Header::parse(&file, file.len() as u64).unwrap();
        let entry = header.entry(CHUNK.slot()).unwrap();

        let bytes = &file[entry.offset() as usize..];
        let (prefix, found) = payload(entry, bytes).unwrap();
        assert_eq!(found, data);
        assert!(matches!(
            examine(Storage::Region, CHUNK, prefix.compression, found, LIMIT),
            Content::Healthy { .. }
        ));
        assert_eq!(
            payload(entry, &bytes[..20]),
            Err(Fault::Truncated {
                expected: data.len() as u64,
                found: 15
            })
        );
    }

    #[test]
    fn names_what_is_wrong() {
        let good = modern(CHUNK.x, CHUNK.z, "full");
        let look = |storage, data: &[u8]| examine(storage, CHUNK, 3, data, LIMIT);

        assert_eq!(
            fault(look(Storage::Region, &modern(1, 2, "full"))),
            Fault::WrongPosition { x: 1, z: 2 }
        );
        assert_eq!(
            fault(look(Storage::Entities, &entities(1, 2))),
            Fault::WrongPosition { x: 1, z: 2 }
        );
        assert!(matches!(
            fault(look(Storage::Region, &good[..good.len() / 2])),
            Fault::InvalidNbt { .. }
        ));
        assert!(matches!(
            fault(examine(Storage::Region, CHUNK, 2, &good, LIMIT)),
            Fault::Undecodable { .. }
        ));
        for content in [
            examine(Storage::Region, CHUNK, 127, &good, LIMIT),
            examine(Storage::Region, CHUNK, 3, &good, 10),
        ] {
            assert!(matches!(content, Content::Unsupported { .. }));
        }
    }
}
