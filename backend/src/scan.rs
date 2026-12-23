//! Looks for damaged chunks in every region file of a dimension.

use crate::{
    anvil::{
        coords::{ChunkPos, RegionPos},
        region::{Fault, HEADER, Header, SLOTS},
    },
    inspect::{StoredChunk, examine, payload, read_chunk},
    logs::{classify::Family, trace::Signature},
    node::{Files, display_error},
    settings::{self, ChunkManagerSettings},
    store::{self, Hit, MAX_FINDINGS, Scan, ScanFinding, ScanProgress, ScanStatus, ServerRow, now},
    verdict::{Content, Storage},
    worlds::{self, Folder},
};
use axum::http::StatusCode;
use futures_util::{FutureExt, StreamExt};
use sha2::{Digest, Sha256};
use shared::{
    models::{ByUuid, server::Server},
    response::extract_readable_message,
};
use std::{panic::AssertUnwindSafe, sync::Arc};

/// Files up to this size are read at once for a thorough scan, larger ones chunk by chunk.
const MAX_WHOLE_FILE: u64 = 64 * 1024 * 1024;
const BEAT: std::time::Duration = std::time::Duration::from_secs(2);

struct Target {
    storage: Storage,
    region: RegionPos,
}

/// What a look at one file found.
#[derive(Default)]
struct FileResult {
    chunks: i64,
    /// Chunks that have to be looked at again before they count as damaged.
    suspects: Vec<ChunkPos>,
    /// Damage that is not limited to single chunks.
    whole: Option<Fault>,
}

pub fn start(state: shared::State, scan: Scan) {
    tokio::spawn(async move {
        let mut findings = Vec::new();
        let result = AssertUnwindSafe(run(&state, &scan, &mut findings))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the scan panicked")));

        let (status, error) = match result {
            Ok(true) => (ScanStatus::Done, None),
            Ok(false) => (ScanStatus::Cancelled, None),
            Err(error) => {
                tracing::warn!(scan = %scan.uuid, "a scan failed: {error:?}");
                let message = extract_readable_message(&error).map_or_else(
                    || "Something went wrong inside the panel. Its log has the details.".into(),
                    |(message, _)| message.to_string(),
                );
                (ScanStatus::Failed, Some(message))
            }
        };
        if let Err(error) = scan
            .finish(&state.database, status, error.as_deref(), &findings)
            .await
        {
            tracing::error!(scan = %scan.uuid, "failed to store the result of a scan: {error:?}");
        }
    });
}

/// Returns false when the scan was cancelled.
async fn run(
    state: &shared::State,
    scan: &Scan,
    findings: &mut Vec<ScanFinding>,
) -> Result<bool, anyhow::Error> {
    let settings = settings::load(state).await?;
    let server = Server::by_uuid(&state.database, scan.server_uuid).await?;
    let files = Files::open(state, &server).await?;
    let row = ServerRow::get(&state.database, server.uuid).await?;
    let folder = worlds::discover(&files, &row.extra_worlds)
        .await?
        .iter()
        .filter(|world| world.name == scan.world)
        .flat_map(|world| world.folders(scan.dimension))
        .find(|folder| folder.is_active)
        .cloned()
        .ok_or_else(|| {
            display_error("This dimension has no region files.", StatusCode::NOT_FOUND)
        })?;

    let mut targets = Vec::new();
    for storage in Storage::ALL {
        let entries = files
            .list(&format!("{}/{}", folder.path, storage.folder()))
            .await?;
        targets.extend(
            entries
                .iter()
                .filter(|entry| entry.is_file)
                .filter_map(|entry| {
                    RegionPos::parse(&entry.name).map(|region| Target { storage, region })
                }),
        );
    }

    let mut progress = ScanProgress {
        files_total: targets.len().try_into().unwrap_or(i32::MAX),
        ..Default::default()
    };
    if !scan.beat(&state.database, progress).await? {
        return Ok(false);
    }

    let mut beat = tokio::time::interval(BEAT);
    let mut results = futures_util::stream::iter(targets)
        .map(|target| {
            let (files, folder) = (&files, &folder);
            async move {
                let result = scan_file(files, folder, &target, scan.is_thorough, &settings).await?;
                Ok::<_, anyhow::Error>((target, result))
            }
        })
        .buffer_unordered(settings.parallel_reads as usize);

    loop {
        // Large files take a while, and the scan has to stay responsive meanwhile.
        let result = tokio::select! {
            result = results.next() => result,
            _ = beat.tick() => {
                if !scan.beat(&state.database, progress).await? {
                    return Ok(false);
                }
                continue;
            }
        };
        let Some(result) = result else {
            break;
        };
        let (target, result) = result?;
        progress.files_done += 1;
        progress.chunks += result.chunks;

        let mut hits = Vec::new();
        let file = file_path(&folder, &target);
        if let Some(fault) = result.whole {
            progress.faults += 1;
            findings.push(ScanFinding {
                file: file.clone(),
                chunk: None,
                message: fault.sentence(),
                is_provisional: false,
            });
        }
        for chunk in result.suspects {
            let stored = read_chunk(
                &files,
                &folder.path,
                target.storage,
                chunk,
                settings.max_chunk_bytes(),
            )
            .await?;
            let Content::Faulty { fault, .. } = &stored.content else {
                continue;
            };
            progress.faults += 1;
            if findings.len() < MAX_FINDINGS {
                findings.push(ScanFinding {
                    file: file.clone(),
                    chunk: Some(chunk),
                    message: fault.sentence(),
                    is_provisional: stored.is_provisional,
                });
            }
            if !stored.is_provisional {
                hits.push(to_hit(scan, chunk, fault, &stored));
            }
            if !scan.beat(&state.database, progress).await? {
                return Ok(false);
            }
        }
        store::record(&state.database, server.uuid, &hits).await?;
    }

    Ok(scan.beat(&state.database, progress).await?)
}

fn file_path(folder: &Folder, target: &Target) -> String {
    format!(
        "{}/{}/{}",
        folder.path,
        target.storage.folder(),
        target.region.file_name()
    )
}

fn to_hit(scan: &Scan, chunk: ChunkPos, fault: &Fault, stored: &StoredChunk) -> Hit {
    // Every chunk with the same kind of damage belongs together, whatever its details are.
    let hash = Sha256::digest(format!("scan/{}/{}", stored.storage.folder(), fault.kind()));

    Hit {
        world: Some(scan.world.clone()),
        dimension: Some(scan.dimension),
        chunk,
        family: Family::Scan,
        signature: Arc::new(Signature {
            hash: hex::encode(&hash[..16]),
            title: fault.title().into(),
            suspects: Vec::new(),
            has_trace: false,
        }),
        sample: format!("Found by a scan in {}: {fault}.", stored.file).into(),
        times: vec![(now(), 1)],
        is_approximate: false,
    }
}

async fn scan_file(
    files: &Files,
    folder: &Folder,
    target: &Target,
    is_thorough: bool,
    settings: &ChunkManagerSettings,
) -> Result<FileResult, anyhow::Error> {
    let path = file_path(folder, target);
    let length = if is_thorough { MAX_WHOLE_FILE } else { HEADER };
    let Some(part) = files.read(&path, 0, length).await? else {
        // Deleted since the folder was listed.
        return Ok(FileResult::default());
    };
    let header = match Header::parse(&part.bytes, part.size) {
        Ok(header) => header,
        Err(fault) => {
            // Minecraft creates files before it fills them, so this may only be a new one.
            tokio::time::sleep(BEAT).await;
            let is_same = files
                .read(&path, 0, 1)
                .await?
                .is_some_and(|again| again.size == part.size);
            return Ok(FileResult {
                whole: is_same.then_some(fault),
                ..Default::default()
            });
        }
    };

    let (storage, region, limit) = (target.storage, target.region, settings.max_chunk_bytes());
    let mut result = FileResult {
        chunks: header.chunks() as i64,
        suspects: header
            .faults()
            .into_iter()
            .filter_map(|(slot, _)| region.chunk(slot))
            .collect(),
        whole: None,
    };
    if !is_thorough {
        result.suspects.dedup();
        return Ok(result);
    }

    if part.size <= MAX_WHOLE_FILE {
        let damaged = tokio::task::spawn_blocking(move || {
            find_damaged(storage, region, &header, &part.bytes, limit)
        })
        .await?;
        result.suspects.extend(damaged);
    } else {
        for slot in (0..SLOTS).filter(|slot| header.entry(*slot).is_some()) {
            if let Some(chunk) = region.chunk(slot)
                && let Content::Faulty { .. } =
                    read_chunk(files, &folder.path, storage, chunk, limit)
                        .await?
                        .content
            {
                result.suspects.push(chunk);
            }
        }
    }
    result.suspects.sort_unstable();
    result.suspects.dedup();

    Ok(result)
}

fn find_damaged(
    storage: Storage,
    region: RegionPos,
    header: &Header,
    file: &[u8],
    limit: usize,
) -> Vec<ChunkPos> {
    (0..SLOTS)
        .filter_map(|slot| Some((region.chunk(slot)?, header.entry(slot)?)))
        .filter(|(chunk, entry)| {
            let start = entry.offset() as usize;
            let bytes = file.get(start..).unwrap_or_default();
            match payload(*entry, bytes) {
                // A separate file has to be looked up, which the second look does.
                Ok((prefix, _)) if prefix.is_external => true,
                Ok((prefix, data)) => matches!(
                    examine(storage, *chunk, prefix.compression, data, limit),
                    Content::Faulty { .. }
                ),
                Err(_) => true,
            }
        })
        .map(|(chunk, _)| chunk)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anvil::{
        chunk::fixtures::modern, compression::fixtures::zlib, region::fixtures::region,
    };

    #[test]
    fn finds_only_the_damaged_chunks() {
        let position = RegionPos { x: -4, z: 12 };
        let chunk = |slot| position.chunk(slot).unwrap();
        let data = |slot| {
            let chunk = chunk(slot);
            zlib(&modern(chunk.x, chunk.z, "full"))
        };
        let mut damaged = data(7);
        let middle = damaged.len() / 2;
        damaged[middle] ^= 0xff;
        let (first, wrong, last) = (data(0), data(1), data(1023));
        let file = region(&[
            (0, 2, &first),
            (7, 2, &damaged),
            // Stored in the slot of another chunk.
            (9, 2, &wrong),
            (1023, 2, &last),
            (100, 127, &[1, 2, 3]),
        ]);
        let header = Header::parse(&file, file.len() as u64).unwrap();

        assert_eq!(header.faults(), []);
        assert_eq!(
            find_damaged(Storage::Region, position, &header, &file, 1024 * 1024),
            [chunk(7), chunk(9)]
        );
    }
}
