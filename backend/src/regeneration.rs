//! Follows deleted chunks until Minecraft has generated them again. Only reads.
//!
//! Nothing here makes a server generate a chunk. The only command for that, `/forceload`, marks
//! the chunk before it generates it. If that crashes the server, current versions of Minecraft
//! keep the mark, and crash again on every start.

use crate::{
    anvil::coords::ChunkPos,
    inspect::{StoredChunk, read_chunk},
    logs::classify::Dimension,
    node::Files,
    repair::operation::Operation,
    store::{Problem, ProblemState},
    verdict::{Content, Storage},
};
use futures_util::{StreamExt, TryStreamExt};
use serde::Serialize;
use serde_json::{Value, json};

const PARALLEL_CHUNKS: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Progress {
    /// Nothing is stored yet.
    Missing,
    /// Generation started, but did not finish.
    Unfinished,
    Generated,
    /// Put back from the backup of the deletion.
    Restored,
    Damaged,
    Unsupported,
}

/// What the stored terrain of a chunk says about it after a deletion.
fn progress(part: &StoredChunk, is_restored: bool) -> Progress {
    match &part.content {
        Content::Absent => Progress::Missing,
        Content::Unsupported { .. } => Progress::Unsupported,
        _ if is_restored => Progress::Restored,
        // A running server may be in the middle of saving it.
        Content::Faulty { .. } if part.is_provisional => Progress::Unfinished,
        Content::Faulty { .. } => Progress::Damaged,
        Content::Healthy { data } if data.is_complete == Some(false) => Progress::Unfinished,
        Content::Healthy { .. } => Progress::Generated,
    }
}

/// Brings a player to a chunk. Only for the main world, because the ids of others are unknown.
pub fn teleport(dimension: Dimension, chunk: ChunkPos) -> String {
    let center = |chunk: i32| chunk * 16 + 8;

    format!(
        "/execute in {} run tp @s {} ~ {}",
        dimension.id(),
        center(chunk.x),
        center(chunk.z)
    )
}

pub async fn follow(
    state: &shared::State,
    files: &Files,
    operation: &Operation,
    server_uuid: uuid::Uuid,
    is_main_world: bool,
    limit: usize,
) -> Result<Vec<Value>, anyhow::Error> {
    let restored = operation.restored_chunks(&state.database).await?;
    let restored = &restored;
    let ended = operation.ended.unwrap_or(operation.created);

    futures_util::stream::iter(operation.chunks.0.clone())
        .map(|chunk| async move {
            let part = read_chunk(files, &operation.folder, Storage::Region, chunk, limit).await?;
            let errors: Vec<_> =
                Problem::of_chunk(&state.database, server_uuid, &operation.world, chunk)
                    .await?
                    .into_iter()
                    .filter(|problem| {
                        problem.state == ProblemState::Open
                            && problem.last_seen > ended
                            && problem
                                .dimension
                                .is_none_or(|dimension| dimension == operation.dimension)
                    })
                    .map(|problem| {
                        json!({
                            "uuid": problem.uuid,
                            "title": problem.title,
                            "is_known": problem.first_seen < operation.created,
                        })
                    })
                    .collect();

            Ok(json!({
                "chunk": chunk,
                "progress": progress(&part, restored.contains(&chunk)),
                "saved": part.saved,
                "teleport": is_main_world.then(|| teleport(operation.dimension, chunk)),
                "errors": errors,
            }))
        })
        .buffered(PARALLEL_CHUNKS)
        .try_collect()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anvil::{chunk::ChunkData, region::Fault};

    fn part(content: Content, is_provisional: bool) -> StoredChunk {
        StoredChunk {
            storage: Storage::Region,
            file: String::new(),
            file_exists: true,
            entry: None,
            saved: None,
            compression: None,
            stored_bytes: None,
            external_file: None,
            content,
            is_provisional,
        }
    }

    #[test]
    fn tells_new_chunks_from_restored_ones() {
        let healthy = |is_complete| Content::Healthy {
            data: ChunkData {
                is_complete,
                ..Default::default()
            },
        };
        let faulty = || Content::Faulty {
            fault: Fault::WrongPosition { x: 1, z: 2 },
            data: None,
        };

        for (content, is_restored, is_provisional, expected) in [
            (Content::Absent, false, false, Progress::Missing),
            // Deleted once more after it was restored.
            (Content::Absent, true, false, Progress::Missing),
            (healthy(Some(true)), false, false, Progress::Generated),
            (healthy(None), false, false, Progress::Generated),
            (healthy(Some(false)), false, false, Progress::Unfinished),
            (healthy(Some(true)), true, false, Progress::Restored),
            (faulty(), true, false, Progress::Restored),
            (faulty(), false, false, Progress::Damaged),
            (faulty(), false, true, Progress::Unfinished),
        ] {
            assert_eq!(
                progress(&part(content, is_provisional), is_restored),
                expected
            );
        }
    }

    #[test]
    fn teleports_into_the_chunk() {
        assert_eq!(
            teleport(Dimension::Nether, ChunkPos { x: -98, z: 412 }),
            "/execute in minecraft:the_nether run tp @s -1560 ~ 6600"
        );
    }
}
