//! Shows exactly what deleting chunks touches. Nothing in here can delete anything.

use crate::{
    anvil::coords::ChunkPos,
    inspect::{StoredChunk, inspect_folder},
    node::Files,
    store::Problem,
    verdict::{Content, Verdict},
    worlds::Folder,
};
use futures_util::{StreamExt, TryStreamExt};
use serde::Serialize;
use std::collections::BTreeMap;

pub const MAX_CHUNKS: usize = 100;
const PARALLEL_CHUNKS: usize = 4;

#[derive(Serialize)]
pub struct PreviewChunk {
    pub chunk: ChunkPos,
    pub verdict: Verdict,
    pub summary: String,
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
pub struct PreviewEntry {
    pub chunk: ChunkPos,
    /// Position in the header of the region file.
    pub slot: usize,
    pub bytes: Option<u64>,
    /// The chunk's own file, for chunks that are too large for a region file.
    pub external_file: Option<String>,
    pub is_damaged: bool,
}

#[derive(Serialize)]
pub struct PreviewFile {
    pub file: String,
    pub sha256: Option<String>,
    pub size: u64,
    /// Whether the whole file belongs to a deleted chunk and moves into the backup.
    pub is_moved: bool,
    pub entries: Vec<PreviewEntry>,
}

#[derive(Serialize)]
pub struct Preview {
    pub chunks: Vec<PreviewChunk>,
    pub files: Vec<PreviewFile>,
    /// Chunks that have nothing stored, so that a deletion would do nothing.
    pub absent: usize,
    /// Chunks that must not be touched, because it is unclear how they are stored.
    pub blockers: Vec<String>,
}

fn to_entry(chunk: ChunkPos, part: &StoredChunk) -> Option<PreviewEntry> {
    part.entry.map(|_| PreviewEntry {
        chunk,
        slot: chunk.slot(),
        bytes: part.stored_bytes,
        external_file: part.external_file.clone(),
        is_damaged: matches!(part.content, Content::Faulty { .. }),
    })
}

pub async fn build(
    state: &shared::State,
    files: &Files,
    server_uuid: uuid::Uuid,
    world: &str,
    folder: &Folder,
    chunks: Vec<ChunkPos>,
    limit: usize,
) -> Result<Preview, anyhow::Error> {
    let reports: Vec<_> = futures_util::stream::iter(chunks)
        .map(|chunk| async move {
            let problems = Problem::of_chunk(&state.database, server_uuid, world, chunk).await?;
            let report = inspect_folder(files, folder, chunk, &problems, limit).await?;
            Ok::<_, anyhow::Error>((chunk, report))
        })
        .buffered(PARALLEL_CHUNKS)
        .try_collect()
        .await?;

    let mut entries: BTreeMap<String, Vec<PreviewEntry>> = BTreeMap::new();
    let mut moved = Vec::new();
    let mut blockers = Vec::new();
    let mut absent = 0;
    let mut chunks = Vec::new();
    for (chunk, report) in reports {
        let mut is_stored = false;
        for part in &report.parts {
            if let Content::Unsupported { reason } = &part.content {
                blockers.push(format!(
                    "Chunk {}, {} cannot be deleted, because {reason}.",
                    chunk.x, chunk.z
                ));
            }
            moved.extend(part.external_file.clone());
            if let Some(entry) = to_entry(chunk, part) {
                is_stored = true;
                entries.entry(part.file.clone()).or_default().push(entry);
            }
        }
        absent += usize::from(!is_stored);
        chunks.push(PreviewChunk {
            chunk,
            verdict: report.assessment.verdict,
            summary: report.assessment.summary,
            warnings: report.assessment.warnings,
        });
    }

    let files_to_show: Vec<_> = entries
        .into_iter()
        .map(|(file, entries)| (file, entries, false))
        .chain(moved.into_iter().map(|file| (file, Vec::new(), true)))
        .collect();
    let paths: Vec<_> = files_to_show
        .iter()
        .map(|(file, ..)| file.clone())
        .collect();
    let mut hashes = files.hashes(&paths).await?;
    let mut previewed = Vec::new();
    for (file, entries, is_moved) in files_to_show {
        previewed.push(PreviewFile {
            sha256: hashes.remove(&file).flatten(),
            size: files.stat_one(&file).await?.map_or(0, |info| info.size),
            is_moved,
            file,
            entries,
        });
    }

    Ok(Preview {
        chunks,
        files: previewed,
        absent,
        blockers,
    })
}
