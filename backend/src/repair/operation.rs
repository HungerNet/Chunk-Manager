//! The journal: what an operation will do, how far it is, and where its backups are.

use crate::{anvil::coords::ChunkPos, logs::classify::Dimension, store::now};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shared::database::Database;
use sqlx::types::Json;
use std::collections::HashSet;

const MAX_LISTED: i64 = 50;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum OperationKind {
    Delete,
    Restore,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum OperationStatus {
    Running,
    Done,
    /// The world is as it was before, and the server is unlocked.
    Failed,
    /// Left as it was by a superuser after it was interrupted, with only some files changed.
    Kept,
    /// Nobody works on it, and the server is still locked until a superuser decides.
    Interrupted,
    /// Undone by a superuser after it was interrupted.
    RolledBack,
}

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize, sqlx::Type,
)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Step {
    Locking,
    BackingUp,
    /// The first step that changes the world.
    Swapping,
    Verifying,
    Unlocking,
}

/// How a file gets its new content.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Edit {
    /// Empties entries of a region file.
    ClearEntries { slots: Vec<usize> },
    /// Moves the separate file of an oversized chunk into the backup.
    MoveAway,
    /// Sets entries to what the backup of the source operation has for them.
    RestoreEntries { slots: Vec<usize> },
    /// Puts the file from the backup of the source operation back.
    RestoreFile,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OperationFile {
    pub path: String,
    pub edit: Edit,
    pub size: u64,
    /// SHA-256 before the operation, or nothing if the file did not exist.
    pub before: Option<String>,
    /// SHA-256 after the operation, or nothing if the file is gone then. Only counts once the
    /// file is prepared.
    pub after: Option<String>,
    pub is_prepared: bool,
}

#[derive(Clone, sqlx::FromRow)]
pub struct Operation {
    pub uuid: uuid::Uuid,
    pub server_uuid: Option<uuid::Uuid>,
    pub server_name: String,
    pub kind: OperationKind,
    pub source_uuid: Option<uuid::Uuid>,
    pub world: String,
    pub dimension: Dimension,
    pub folder: String,
    pub chunks: Json<Vec<ChunkPos>>,
    pub files: Json<Vec<OperationFile>>,
    pub status: OperationStatus,
    pub step: Step,
    pub files_done: i32,
    /// Whether the server was already suspended. Missing until the operation touches that.
    pub was_suspended: Option<bool>,
    pub error: Option<String>,
    pub created_by_name: String,
    pub created: NaiveDateTime,
    pub ended: Option<NaiveDateTime>,
    pub backup_deleted: Option<NaiveDateTime>,
    /// Errors about the same chunks since the operation ended.
    pub returned: i64,
    /// Those that were already known before it.
    pub returned_known: i64,
}

pub struct NewOperation<'a> {
    pub server_uuid: uuid::Uuid,
    pub server_name: &'a str,
    pub kind: OperationKind,
    pub source_uuid: Option<uuid::Uuid>,
    pub world: &'a str,
    pub dimension: Dimension,
    pub folder: &'a str,
    pub chunks: &'a [ChunkPos],
    pub files: &'a [OperationFile],
    pub created_by: (uuid::Uuid, &'a str),
}

macro_rules! select_operations {
    ($rest:literal) => {
        concat!(
            "SELECT operations.*, errors.returned, errors.returned_known
            FROM chunk_manager_operations AS operations
            CROSS JOIN LATERAL (
                SELECT COUNT(*) AS returned,
                    COUNT(*) FILTER (WHERE problems.first_seen < operations.created)
                        AS returned_known
                FROM chunk_manager_problems AS problems
                WHERE problems.server_uuid = operations.server_uuid
                    AND problems.state = 'open' AND problems.last_seen > operations.ended
                    AND COALESCE(problems.world, operations.world) = operations.world
                    AND COALESCE(problems.dimension, operations.dimension) = operations.dimension
                    AND EXISTS (
                        SELECT 1 FROM jsonb_array_elements(operations.chunks) AS chunk
                        WHERE (chunk->>'x')::int = problems.x AND (chunk->>'z')::int = problems.z
                    )
            ) AS errors ",
            $rest
        )
    };
}

impl Operation {
    pub async fn by_uuid(
        database: &Database,
        uuid: uuid::Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(select_operations!("WHERE operations.uuid = $1"))
            .bind(uuid)
            .fetch_optional(database.write())
            .await
    }

    pub async fn list(
        database: &Database,
        server_uuid: Option<uuid::Uuid>,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(select_operations!(
            "WHERE $1 IS NULL OR operations.server_uuid = $1
            ORDER BY operations.status IN ('running', 'interrupted') DESC, operations.created DESC
            LIMIT $2"
        ))
        .bind(server_uuid)
        .bind(MAX_LISTED)
        .fetch_all(database.write())
        .await
    }

    /// Chunks whose newest change is a restore from the backup of this operation.
    pub async fn restored_chunks(&self, database: &Database) -> Result<Vec<ChunkPos>, sqlx::Error> {
        let changes: Vec<(Json<Vec<ChunkPos>>, bool)> = sqlx::query_as(
            "SELECT chunks, source_uuid IS NOT DISTINCT FROM $1
            FROM chunk_manager_operations
            WHERE server_uuid = $2 AND folder = $3 AND status = 'done' AND created > $4
            ORDER BY created",
        )
        .bind(self.uuid)
        .bind(self.server_uuid)
        .bind(&self.folder)
        .bind(self.created)
        .fetch_all(database.write())
        .await?;

        let mut restored = HashSet::new();
        for (Json(chunks), is_restore) in changes {
            if is_restore {
                restored.extend(chunks);
            } else {
                for chunk in &chunks {
                    restored.remove(chunk);
                }
            }
        }

        Ok(restored.into_iter().collect())
    }

    pub async fn is_server_busy(
        database: &Database,
        server_uuid: uuid::Uuid,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM chunk_manager_operations
                WHERE server_uuid = $1 AND status IN ('running', 'interrupted')
            )",
        )
        .bind(server_uuid)
        .fetch_one(database.write())
        .await
    }

    /// Returns nothing when another operation on this server is not finished.
    pub async fn create(
        database: &Database,
        new: NewOperation<'_>,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(
            "INSERT INTO chunk_manager_operations
                (server_uuid, server_name, kind, source_uuid, world, dimension, folder, chunks,
                    files, status, step, created_by, created_by_name, heartbeat, created)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'running', 'locking', $10, $11, $12, $12)
            ON CONFLICT (server_uuid) WHERE status IN ('running', 'interrupted') DO NOTHING
            RETURNING *, 0::bigint AS returned, 0::bigint AS returned_known",
        )
        .bind(new.server_uuid)
        .bind(new.server_name)
        .bind(new.kind)
        .bind(new.source_uuid)
        .bind(new.world)
        .bind(new.dimension)
        .bind(new.folder)
        .bind(Json(new.chunks))
        .bind(Json(new.files))
        .bind(new.created_by.0)
        .bind(new.created_by.1)
        .bind(now())
        .fetch_optional(database.write())
        .await
    }

    /// Writes everything that is known to the journal. Fails if the operation was taken away, for
    /// example because the panel lost contact to its database for a while.
    pub async fn save(&self, database: &Database) -> Result<(), anyhow::Error> {
        let result = sqlx::query(
            "UPDATE chunk_manager_operations
            SET step = $2, files = $3, files_done = $4, was_suspended = $5, heartbeat = $6
            WHERE uuid = $1 AND status = 'running'",
        )
        .bind(self.uuid)
        .bind(self.step)
        .bind(&self.files)
        .bind(self.files_done)
        .bind(self.was_suspended)
        .bind(now())
        .execute(database.write())
        .await?;
        if result.rows_affected() != 1 {
            anyhow::bail!("the operation is not running anymore");
        }

        Ok(())
    }

    pub async fn beat(database: &Database, uuid: uuid::Uuid) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_operations SET heartbeat = $2
            WHERE uuid = $1 AND status = 'running'",
        )
        .bind(uuid)
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(())
    }

    pub async fn finish(
        database: &Database,
        uuid: uuid::Uuid,
        status: OperationStatus,
        error: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_operations
            SET status = $2, error = $3,
                ended = CASE WHEN $2 = 'interrupted' THEN NULL ELSE $4 END
            WHERE uuid = $1 AND status = 'running'",
        )
        .bind(uuid)
        .bind(status)
        .bind(error)
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(())
    }

    /// Takes over an interrupted operation. Only one caller can.
    pub async fn take_over(database: &Database, uuid: uuid::Uuid) -> Result<bool, sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_operations SET status = 'running', heartbeat = $2
            WHERE uuid = $1 AND status = 'interrupted'",
        )
        .bind(uuid)
        .bind(now())
        .execute(database.write())
        .await
        .map(|result| result.rows_affected() == 1)
    }

    /// Marks operations that nothing works on anymore, for example after a restart of the panel.
    /// Their servers stay locked.
    pub async fn interrupt_lost(
        database: &Database,
        silent_since: NaiveDateTime,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_operations
            SET status = 'interrupted', error = 'The panel stopped during this operation.'
            WHERE status = 'running' AND heartbeat < $1",
        )
        .bind(silent_since)
        .execute(database.write())
        .await?;

        Ok(())
    }

    /// Claims the backup for deletion. Refuses while an operation is unfinished or reads from it.
    pub async fn mark_backup_deleted(
        database: &Database,
        uuid: uuid::Uuid,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_operations AS operations SET backup_deleted = $2
            WHERE uuid = $1 AND status NOT IN ('running', 'interrupted') AND NOT EXISTS (
                SELECT 1 FROM chunk_manager_operations
                WHERE source_uuid = operations.uuid AND status IN ('running', 'interrupted')
            )",
        )
        .bind(uuid)
        .bind(now())
        .execute(database.write())
        .await
        .map(|result| result.rows_affected() == 1)
    }

    pub async fn unmark_backup_deleted(
        database: &Database,
        uuid: uuid::Uuid,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE chunk_manager_operations SET backup_deleted = NULL WHERE uuid = $1")
            .bind(uuid)
            .execute(database.write())
            .await?;

        Ok(())
    }

    /// Resolves the known problems of deleted chunks, so that a new error stands out.
    pub async fn resolve_problems(&self, database: &Database) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_problems AS problems
            SET state = 'resolved', resolved = $5, verdict = NULL, inspected = NULL
            FROM jsonb_array_elements($4) AS chunk
            WHERE problems.server_uuid = $1 AND problems.world = $2 AND problems.dimension = $3
                AND problems.state = 'open'
                AND problems.x = (chunk->>'x')::int AND problems.z = (chunk->>'z')::int",
        )
        .bind(self.server_uuid)
        .bind(&self.world)
        .bind(self.dimension)
        .bind(&self.chunks)
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(())
    }

    pub fn has_backup(&self) -> bool {
        self.backup_deleted.is_none()
            && !self.files.is_empty()
            && self.files.iter().all(|file| file.is_prepared)
    }

    /// Whether chunks can be put back from the backup. Files that were kept may be changed too.
    pub fn is_restorable(&self) -> bool {
        matches!(self.status, OperationStatus::Done | OperationStatus::Kept)
            && self.has_backup()
            && self.server_uuid.is_some()
    }

    pub fn into_api(self) -> Value {
        // An operation that failed early may have left copies as well.
        let has_copies = self.backup_deleted.is_none()
            && self.step > Step::Locking
            && !matches!(
                self.status,
                OperationStatus::Running | OperationStatus::Interrupted
            );
        let is_restorable = self.is_restorable();

        json!({
            "uuid": self.uuid,
            "server": { "uuid": self.server_uuid, "name": self.server_name },
            "kind": self.kind,
            "source": self.source_uuid,
            "world": self.world,
            "dimension": self.dimension,
            "chunks": self.chunks,
            "files": self.files,
            "status": self.status,
            "step": self.step,
            "files_done": self.files_done,
            "error": self.error,
            "created_by": self.created_by_name,
            "created": self.created.and_utc(),
            "ended": self.ended.map(|date| date.and_utc()),
            "backup_deleted": self.backup_deleted.map(|date| date.and_utc()),
            "has_backup": has_copies,
            "is_restorable": is_restorable,
            "returned": self.returned,
            "returned_known": self.returned_known,
        })
    }
}
