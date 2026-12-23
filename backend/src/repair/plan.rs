//! Works out which files an operation will change. Nothing in here changes them.

use super::{
    backup,
    operation::{Edit, Operation, OperationFile, OperationStatus},
    writer::{Area, Writer},
};
use crate::{
    anvil::{coords::ChunkPos, edit},
    inspect::{inspect_folder, region_path},
    node::{Files, display_error},
    preview::Preview,
    verdict::{Content, Storage},
    worlds::Folder,
};
use axum::http::StatusCode;
use futures_util::{StreamExt, TryStreamExt};
use serde::Serialize;
use sha2::{Digest, Sha256};
use shared::models::server::Server;
use std::collections::{BTreeMap, BTreeSet};
use wings_api::ServerState;

/// Largest file that is changed. At most two versions of one are in memory at the same time, see
/// `run.rs`.
pub const MAX_FILE: u64 = 256 * 1024 * 1024;
const PARALLEL_CHUNKS: usize = 4;
const CONTAINER_ROOT: &str = "/home/container/";

pub fn sha256(content: &[u8]) -> String {
    hex::encode(Sha256::digest(content))
}

/// Whether a mount covers a folder of the world, or the other way around.
fn is_mounted(target: &str, folder: &str) -> bool {
    let Some(target) = target.strip_prefix(CONTAINER_ROOT) else {
        return false;
    };
    let target = target.trim_matches('/');
    let is_inside = |inner: &str, outer: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };

    !target.is_empty() && (is_inside(folder, target) || is_inside(target, folder))
}

pub fn is_offline(server: &wings_api::Server) -> bool {
    matches!(server.state, ServerState::Offline)
}

/// Everything that stands in the way of changing these files, in words for the superuser.
pub async fn blockers(
    state: &shared::State,
    files: &Files,
    server: &Server,
    folder: &str,
    changes: &[OperationFile],
) -> Result<Vec<String>, anyhow::Error> {
    let mut blockers = Vec::new();
    let details = files.server().await?;

    if !is_offline(&details) {
        blockers.push("The server is not offline. Stop it first.".into());
    }
    if server.status.is_some() || server.destination_node.is_some() {
        blockers.push("The server is being installed, restored, or transferred.".into());
    }
    if Operation::is_server_busy(&state.database, server.uuid).await? {
        blockers.push("Another change to this server is not finished.".into());
    }
    if details
        .configuration
        .mounts
        .iter()
        .any(|mount| is_mounted(&mount.target, folder))
    {
        blockers.push("The world is in a mount, which other servers may use as well.".into());
    }

    // Two copies of each file stay on the volume, and the new one is written next to them.
    let needed = changes.iter().map(|file| file.size).sum::<u64>() * 3;
    let limit = u64::try_from(server.disk).unwrap_or(0) * 1024 * 1024;
    if limit > 0 && details.utilization.disk_bytes + needed > limit {
        blockers.push(format!(
            "The backup needs up to {} MiB, which does not fit into the disk space of the server.",
            needed.div_ceil(1024 * 1024)
        ));
    }

    for file in changes.iter().filter(|file| file.before.is_some()) {
        if file.size > MAX_FILE {
            blockers.push(format!("{} is too large to be changed.", file.path));
        }
        if files
            .stat_one(&file.path)
            .await?
            .is_some_and(|info| info.is_symlink || !info.is_file)
        {
            blockers.push(format!("{} is a link or not a file.", file.path));
        }
    }

    Ok(blockers)
}

/// The changes that delete the chunks of a preview. Region files come first, because a file
/// without an entry is harmless, but an entry without its file is damage.
pub fn deletion(preview: &Preview) -> Vec<OperationFile> {
    let mut files: Vec<_> = preview
        .files
        .iter()
        .map(|file| OperationFile {
            path: file.file.clone(),
            edit: if file.is_moved {
                Edit::MoveAway
            } else {
                Edit::ClearEntries {
                    slots: file.entries.iter().map(|entry| entry.slot).collect(),
                }
            },
            size: file.size,
            before: file.sha256.clone(),
            after: None,
            is_prepared: false,
        })
        .collect();
    files.sort_by_key(|file| file.edit == Edit::MoveAway);
    files
}

#[derive(Serialize)]
pub struct RestoredChunk {
    pub chunk: ChunkPos,
    /// Whether something is stored for the chunk now, which the restore replaces.
    pub is_replaced: bool,
    /// What would be lost with it.
    pub warnings: Vec<String>,
}

pub struct Restore {
    /// Whether the files become exactly what they were, down to the last byte.
    pub is_exact: bool,
    pub chunks: Vec<RestoredChunk>,
    pub files: Vec<OperationFile>,
    pub blockers: Vec<String>,
}

/// Reads one file of a backup, from whichever copy is intact.
pub async fn read_backup(
    state: &shared::State,
    files: &Files,
    operation: &Operation,
    index: usize,
) -> Result<Vec<u8>, anyhow::Error> {
    let file = &operation.files[index];
    let expected = file.before.as_deref().unwrap_or_default();

    let volume = Writer::new(files.clone(), operation.uuid).path(Area::Backup, &file.path);
    match files.read_all(&volume, MAX_FILE).await {
        Ok(content) if sha256(&content) == expected => return Ok(content),
        Ok(_) => tracing::warn!(operation = %operation.uuid, "{volume} was changed"),
        Err(error) => tracing::warn!(operation = %operation.uuid, "cannot read {volume}: {error}"),
    }
    match backup::read(state, operation.uuid, index, MAX_FILE).await {
        Ok(content) if sha256(&content) == expected => return Ok(content),
        Ok(_) => tracing::warn!(operation = %operation.uuid, "the panel's copy {index} is damaged"),
        Err(error) => {
            tracing::warn!(operation = %operation.uuid, "cannot read the panel's copy: {error:?}")
        }
    }

    Err(display_error(
        format!("Neither copy of {} in the backup is intact.", file.path),
        StatusCode::CONFLICT,
    ))
}

/// Finds the way back to what an operation backed up, for some of its chunks.
pub async fn restore(
    state: &shared::State,
    files: &Files,
    source: &Operation,
    chunks: &[ChunkPos],
    limit: usize,
) -> Result<Restore, anyhow::Error> {
    let folder = Folder {
        dimension: source.dimension,
        path: source.folder.clone(),
        modified: None,
        is_active: true,
    };
    let mut blockers = Vec::new();
    let reports: Vec<_> = futures_util::stream::iter(chunks.to_vec())
        .map(|chunk| {
            let folder = &folder;
            async move {
                inspect_folder(files, folder, chunk, &[], limit)
                    .await
                    .map(|report| (chunk, report))
            }
        })
        .buffered(PARALLEL_CHUNKS)
        .try_collect()
        .await?;

    let mut restored = Vec::new();
    for (chunk, report) in &reports {
        let is_replaced = report.parts.iter().any(|part| part.entry.is_some());
        for part in &report.parts {
            if let Content::Unsupported { reason } = &part.content {
                blockers.push(format!(
                    "Chunk {}, {} cannot be replaced, because {reason}.",
                    chunk.x, chunk.z
                ));
            }
        }
        restored.push(RestoredChunk {
            chunk: *chunk,
            is_replaced,
            warnings: if is_replaced {
                report.assessment.warnings.clone()
            } else {
                Vec::new()
            },
        });
    }

    let paths: Vec<_> = source.files.iter().map(|file| file.path.clone()).collect();
    let current = files.hashes(&paths).await?;
    let is_untouched = source
        .files
        .iter()
        .all(|file| current.get(&file.path) == Some(&file.after));
    if is_untouched
        && chunks.len() == source.chunks.len()
        && restored.iter().all(|chunk| !chunk.is_replaced)
    {
        let mut changes: Vec<_> = source
            .files
            .iter()
            .map(|file| OperationFile {
                path: file.path.clone(),
                edit: match file.before {
                    Some(_) => Edit::RestoreFile,
                    None => Edit::MoveAway,
                },
                size: file.size,
                before: file.after.clone(),
                after: None,
                is_prepared: false,
            })
            .collect();
        // The files of oversized chunks have to exist before the entries that point to them.
        changes.reverse();

        return Ok(Restore {
            is_exact: true,
            chunks: restored,
            files: changes,
            blockers,
        });
    }

    let mut slots: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut external = Vec::new();
    let mut lost = BTreeSet::new();
    let mut loaded: Option<(usize, Vec<u8>)> = None;
    let backed_up = |path: &str| {
        source
            .files
            .iter()
            .position(|file| file.path == path && file.before.is_some())
    };
    // Sorted by file, so that each backup is only loaded once and one at a time.
    let mut parts: Vec<_> = reports
        .iter()
        .flat_map(|(chunk, report)| {
            report.parts.iter().map(|part| {
                (
                    region_path(&source.folder, part.storage, *chunk),
                    *chunk,
                    part,
                )
            })
        })
        .collect();
    parts.sort_by(|(a, ..), (b, ..)| a.cmp(b));
    for (path, chunk, part) in parts {
        // An interruption between moving a file away and putting its new version into place leaves
        // nothing behind, so all of it has to come back and not only these chunks.
        let is_lost = source.status == OperationStatus::Kept
            && current.get(&path) == Some(&None)
            && backed_up(&path).is_some();
        let old = match backed_up(&path) {
            _ if is_lost => None,
            None => None,
            Some(index) => {
                if loaded.as_ref().is_none_or(|(known, _)| *known != index) {
                    drop(loaded.take());
                    loaded = Some((index, read_backup(state, files, source, index).await?));
                }
                let content = loaded.as_ref().map_or(&[][..], |(_, content)| content);
                match edit::extract(content, chunk.slot()) {
                    Ok(old) => old,
                    Err(reason) => {
                        blockers.push(format!(
                            "Chunk {}, {} cannot be taken out of the backup by itself: {reason}.",
                            chunk.x, chunk.z
                        ));
                        continue;
                    }
                }
            }
        };
        if is_lost {
            lost.insert(path);
        } else if old.is_some() || part.entry.is_some() {
            slots.entry(path).or_default().insert(chunk.slot());
        }

        let own = external_path(&source.folder, part.storage, chunk);
        if (is_lost || old.is_some_and(|old| old.is_external)) && backed_up(&own).is_some() {
            external.push((own, Edit::RestoreFile));
        } else if files.stat_one(&own).await?.is_some() {
            external.push((own, Edit::MoveAway));
        }
    }

    let mut edits: Vec<(String, Edit)> = external;
    edits.extend(lost.into_iter().map(|path| (path, Edit::RestoreFile)));
    edits.extend(slots.into_iter().map(|(path, slots)| {
        let slots = slots.into_iter().collect();
        (path, Edit::RestoreEntries { slots })
    }));
    edits.sort_by_key(|(_, edit)| match edit {
        Edit::RestoreFile => 0,
        Edit::MoveAway => 2,
        _ => 1,
    });

    let paths: Vec<_> = edits.iter().map(|(path, _)| path.clone()).collect();
    let mut hashes = files.hashes(&paths).await?;
    let mut changes = Vec::new();
    for (path, edit) in edits {
        let size = match files.stat_one(&path).await? {
            Some(info) => info.size,
            None => backed_up(&path).map_or(0, |index| source.files[index].size),
        };
        changes.push(OperationFile {
            before: hashes.remove(&path).flatten(),
            path,
            edit,
            size,
            after: None,
            is_prepared: false,
        });
    }

    Ok(Restore {
        is_exact: false,
        chunks: restored,
        files: changes,
        blockers,
    })
}

pub fn external_path(folder: &str, storage: Storage, chunk: ChunkPos) -> String {
    format!("{folder}/{}/{}", storage.folder(), chunk.external_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_mounted_worlds() {
        for (target, folder, expected) in [
            ("/home/container/world", "world", true),
            ("/home/container/world/", "world/DIM-1", true),
            ("/home/container/world/DIM-1/region", "world/DIM-1", true),
            ("/home/container/world", "world_nether/DIM-1", false),
            ("/home/container/mods", "world", false),
            ("/home/container", "world", false),
            ("/mnt/world", "world", false),
        ] {
            assert_eq!(is_mounted(target, folder), expected, "{target} {folder}");
        }
    }
}
