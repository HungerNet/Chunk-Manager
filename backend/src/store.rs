//! The extension's tables.

use crate::{
    anvil::coords::ChunkPos,
    logs::{
        classify::{Dimension, Family},
        trace::Signature,
    },
    verdict::Verdict,
};
use chrono::{NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shared::database::Database;
use sqlx::types::Json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

/// Problems kept per server, so that a flood of errors cannot fill the database.
pub const MAX_PROBLEMS: usize = 5000;
/// Bytes kept of a stack trace.
pub const MAX_SAMPLE: usize = 32 * 1024;
pub const MAX_FINDINGS: usize = 500;

pub fn now() -> NaiveDateTime {
    Utc::now().naive_utc()
}

/// How far the logs of a server were read.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Cursor {
    /// Start of the first line in `latest.log` that still has to be read.
    pub offset: u64,
    /// Hash of the first bytes, which tells a new log from a longer one.
    pub head: String,
    pub head_length: u64,
    /// Size at the last look. If it stays the same, the last entry is finished.
    pub size: u64,
    /// Older logs that do not have to be read anymore.
    pub archives: Vec<String>,
    /// Reports changed after the first and up to the second time were read.
    pub reports: Option<(NaiveDateTime, NaiveDateTime)>,
    pub is_behind: bool,
    /// Older logs and reports that an import still has to read.
    pub import_remaining: usize,
    pub minecraft: Option<String>,
    pub software: Option<String>,
}

#[derive(Clone, sqlx::FromRow)]
pub struct ServerRow {
    pub server_uuid: uuid::Uuid,
    pub monitoring: bool,
    pub import_requested: bool,
    pub extra_worlds: Json<Vec<String>>,
    pub cursor: Json<Cursor>,
    pub last_run: Option<NaiveDateTime>,
    pub last_error: Option<String>,
}

impl ServerRow {
    pub async fn get(database: &Database, server_uuid: uuid::Uuid) -> Result<Self, sqlx::Error> {
        let row = sqlx::query_as("SELECT * FROM chunk_manager_servers WHERE server_uuid = $1")
            .bind(server_uuid)
            .fetch_optional(database.write())
            .await?;

        Ok(row.unwrap_or_else(|| Self {
            server_uuid,
            monitoring: false,
            import_requested: false,
            extra_worlds: Json(Vec::new()),
            cursor: Json(Cursor::default()),
            last_run: None,
            last_error: None,
        }))
    }

    pub async fn configure(
        database: &Database,
        server_uuid: uuid::Uuid,
        monitoring: bool,
        extra_worlds: &[String],
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO chunk_manager_servers (server_uuid, monitoring, extra_worlds)
            VALUES ($1, $2, $3)
            ON CONFLICT (server_uuid) DO UPDATE
            SET monitoring = excluded.monitoring, extra_worlds = excluded.extra_worlds,
                last_error = NULL",
        )
        .bind(server_uuid)
        .bind(monitoring)
        .bind(Json(extra_worlds))
        .execute(database.write())
        .await?;

        Ok(())
    }

    pub async fn request_import(
        database: &Database,
        server_uuid: uuid::Uuid,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO chunk_manager_servers (server_uuid, import_requested)
            VALUES ($1, true)
            ON CONFLICT (server_uuid) DO UPDATE SET import_requested = true, last_error = NULL",
        )
        .bind(server_uuid)
        .execute(database.write())
        .await?;

        Ok(())
    }

    /// Servers whose logs should be looked at now.
    pub async fn due(
        database: &Database,
        checked_before: NaiveDateTime,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(
            "SELECT * FROM chunk_manager_servers
            WHERE (monitoring AND (last_run IS NULL OR last_run < $1)) OR import_requested
            ORDER BY last_run NULLS FIRST",
        )
        .bind(checked_before)
        .fetch_all(database.write())
        .await
    }

    pub async fn finish_round(
        &self,
        database: &Database,
        result: Result<(&Cursor, bool), &str>,
    ) -> Result<(), sqlx::Error> {
        let (cursor, is_import_done, error) = match result {
            Ok((cursor, is_import_done)) => (Some(Json(cursor)), is_import_done, None),
            // An import that fails is not repeated forever.
            Err(error) => (None, true, Some(error)),
        };
        sqlx::query(
            "UPDATE chunk_manager_servers
            SET cursor = COALESCE($2, cursor), last_run = $3, last_error = $4,
                import_requested = import_requested AND NOT $5
            WHERE server_uuid = $1",
        )
        .bind(self.server_uuid)
        .bind(cursor)
        .bind(now())
        .bind(error)
        .bind(is_import_done)
        .execute(database.write())
        .await?;

        Ok(())
    }
}

/// Occurrences of one error in one chunk that were found together.
#[derive(Clone, Debug)]
pub struct Hit {
    pub world: Option<String>,
    pub dimension: Option<Dimension>,
    pub chunk: ChunkPos,
    pub family: Family,
    pub signature: Arc<Signature>,
    pub sample: Arc<str>,
    /// Each time comes with how often it happened then.
    pub times: Vec<(NaiveDateTime, u64)>,
    pub is_approximate: bool,
}

fn storable(text: &str, length: usize) -> String {
    // PostgreSQL cannot store this character in text.
    text.chars()
        .filter(|&character| character != '\0')
        .take(length)
        .collect()
}

/// Stores hits, adding them to problems that are already known.
pub async fn record(
    database: &Database,
    server_uuid: uuid::Uuid,
    hits: &[Hit],
) -> Result<(), sqlx::Error> {
    if hits.is_empty() {
        return Ok(());
    }

    let mut transaction = database.write().begin().await?;
    let mut signatures: HashMap<&str, uuid::Uuid> = HashMap::new();
    for hit in hits {
        let times = || hit.times.iter().map(|(time, _)| time);
        let (Some(first), Some(last)) = (times().min(), times().max()) else {
            continue;
        };
        let signature_uuid = match signatures.get(hit.signature.hash.as_str()) {
            Some(uuid) => *uuid,
            None => {
                let uuid = sqlx::query_scalar(
                    "INSERT INTO chunk_manager_signatures (hash, family, suspects)
                    VALUES ($1, $2, $3)
                    ON CONFLICT (hash) DO UPDATE SET hash = excluded.hash
                    RETURNING uuid",
                )
                .bind(&hit.signature.hash)
                .bind(hit.family)
                .bind(Json(&hit.signature.suspects))
                .fetch_one(&mut *transaction)
                .await?;
                // Each server has its own example, because one can name its players.
                sqlx::query(
                    "INSERT INTO chunk_manager_samples AS known
                        (server_uuid, signature_uuid, title, sample)
                    VALUES ($1, $2, $3, $4)
                    ON CONFLICT (server_uuid, signature_uuid) DO UPDATE
                    SET title = excluded.title, sample = excluded.sample, is_foreign = false
                    WHERE known.is_foreign",
                )
                .bind(server_uuid)
                .bind(uuid)
                .bind(storable(&hit.signature.title, 300))
                .bind(storable(&hit.sample, MAX_SAMPLE))
                .execute(&mut *transaction)
                .await?;
                signatures.insert(&hit.signature.hash, uuid);
                uuid
            }
        };
        let mut daily: BTreeMap<NaiveDate, i64> = BTreeMap::new();
        for (time, count) in &hit.times {
            *daily.entry(time.date()).or_default() += *count as i64;
        }

        // Older occurrences that an import finds do not reopen what was resolved since.
        sqlx::query(
            "INSERT INTO chunk_manager_problems AS known
                (server_uuid, world, dimension, x, z, signature_uuid, count, daily, first_seen,
                    last_seen, is_approximate)
            SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11
            WHERE (SELECT COUNT(*) FROM chunk_manager_problems WHERE server_uuid = $1) < $12
                OR EXISTS (
                    SELECT 1 FROM chunk_manager_problems
                    WHERE server_uuid = $1 AND world IS NOT DISTINCT FROM $2
                        AND dimension IS NOT DISTINCT FROM $3 AND x = $4 AND z = $5
                        AND signature_uuid = $6
                )
            ON CONFLICT ON CONSTRAINT chunk_manager_problems_unique DO UPDATE
            SET count = known.count + excluded.count,
                daily = (
                    SELECT jsonb_object_agg(day, total) FROM (
                        SELECT day, SUM(amount::bigint) AS total FROM (
                            SELECT * FROM jsonb_each_text(known.daily) AS old (day, amount)
                            UNION ALL
                            SELECT * FROM jsonb_each_text(excluded.daily) AS new (day, amount)
                        ) AS every GROUP BY day ORDER BY day DESC LIMIT 30
                    ) AS latest
                ),
                first_seen = LEAST(known.first_seen, excluded.first_seen),
                last_seen = GREATEST(known.last_seen, excluded.last_seen),
                is_approximate = known.is_approximate OR excluded.is_approximate,
                state = CASE
                    WHEN known.state = 'resolved' AND excluded.last_seen > known.resolved
                        THEN 'open'
                    ELSE known.state
                END",
        )
        .bind(server_uuid)
        .bind(&hit.world)
        .bind(hit.dimension)
        .bind(hit.chunk.x)
        .bind(hit.chunk.z)
        .bind(signature_uuid)
        .bind(daily.values().sum::<i64>())
        .bind(Json(daily))
        .bind(first)
        .bind(last)
        .bind(hit.is_approximate)
        .bind(MAX_PROBLEMS as i64)
        .execute(&mut *transaction)
        .await?;
    }

    transaction.commit().await
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum ProblemState {
    Open,
    Ignored,
    Resolved,
}

/// A problem together with its server and its kind of error.
#[derive(Clone, sqlx::FromRow)]
pub struct Problem {
    pub uuid: uuid::Uuid,
    pub server_uuid: uuid::Uuid,
    pub server_name: String,
    pub world: Option<String>,
    pub dimension: Option<Dimension>,
    pub x: i32,
    pub z: i32,
    pub signature_uuid: uuid::Uuid,
    pub family: Family,
    pub title: String,
    pub sample: String,
    /// Whether the title and the sample may come from another server.
    pub is_foreign: bool,
    pub suspects: Json<Vec<String>>,
    /// Chunks of this server with the same error.
    pub signature_chunks: i64,
    pub count: i64,
    pub daily: Json<BTreeMap<NaiveDate, i64>>,
    pub first_seen: NaiveDateTime,
    pub last_seen: NaiveDateTime,
    pub is_approximate: bool,
    pub state: ProblemState,
    pub verdict: Option<Verdict>,
    pub inspected: Option<NaiveDateTime>,
}

#[derive(Default)]
pub struct Filter {
    pub server_uuid: Option<uuid::Uuid>,
    pub world: Option<String>,
    /// The name of a dimension, or "unknown".
    pub dimension: Option<String>,
    pub family: Option<Family>,
    /// The name of a verdict, or "none".
    pub verdict: Option<String>,
    pub state: Option<ProblemState>,
    pub signature_uuid: Option<uuid::Uuid>,
    pub chunk: Option<(i32, i32)>,
    pub region: Option<(i32, i32)>,
    pub search: Option<String>,
}

macro_rules! problems {
    ($columns:literal, $rest:literal) => {
        concat!(
            "SELECT ",
            $columns,
            " FROM chunk_manager_problems AS problems
            JOIN chunk_manager_signatures AS signatures
                ON signatures.uuid = problems.signature_uuid
            JOIN chunk_manager_samples AS samples
                ON samples.server_uuid = problems.server_uuid
                AND samples.signature_uuid = problems.signature_uuid
            JOIN servers ON servers.uuid = problems.server_uuid ",
            $rest
        )
    };
}

macro_rules! filtered {
    ($columns:literal, $rest:literal) => {
        concat!(
            problems!(
                $columns,
                "WHERE ($1::uuid IS NULL OR problems.server_uuid = $1)
                    AND ($2::text IS NULL OR problems.world = $2)
                    AND ($3::text IS NULL OR COALESCE(problems.dimension, 'unknown') = $3)
                    AND ($4::text IS NULL OR signatures.family = $4)
                    AND ($5::text IS NULL OR COALESCE(problems.verdict, 'none') = $5)
                    AND ($6::text IS NULL OR problems.state = $6)
                    AND ($7::uuid IS NULL OR problems.signature_uuid = $7)
                    AND ($8::integer IS NULL OR (problems.x = $8 AND problems.z = $9))
                    AND ($10::integer IS NULL
                        OR (problems.x >> 5 = $10 AND problems.z >> 5 = $11))
                    AND ($12::text IS NULL OR STRPOS(
                        LOWER(CONCAT_WS(' ', samples.title, servers.name,
                            signatures.suspects::text)),
                        LOWER($12)
                    ) > 0) "
            ),
            $rest
        )
    };
}

/// Every column of a [`Problem`]. A macro, because `concat!` only takes literals.
macro_rules! select_problems {
    ($macro:ident, $rest:literal) => {
        $macro!(
            "problems.*, servers.name AS server_name, signatures.family, samples.title,
            samples.sample, samples.is_foreign, signatures.suspects,
            (SELECT COUNT(DISTINCT (other.dimension, other.x, other.z))
                FROM chunk_manager_problems AS other
                WHERE other.signature_uuid = problems.signature_uuid
                    AND other.server_uuid = problems.server_uuid) AS signature_chunks",
            $rest
        )
    };
}

impl Problem {
    pub async fn by_uuid(
        database: &Database,
        uuid: uuid::Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(select_problems!(problems, "WHERE problems.uuid = $1"))
            .bind(uuid)
            .fetch_optional(database.write())
            .await
    }

    /// Everything known about a chunk, in any dimension.
    pub async fn of_chunk(
        database: &Database,
        server_uuid: uuid::Uuid,
        world: &str,
        chunk: ChunkPos,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(select_problems!(
            problems,
            "WHERE problems.server_uuid = $1 AND COALESCE(problems.world, $2) = $2
                AND problems.x = $3 AND problems.z = $4
            ORDER BY problems.last_seen DESC LIMIT 100"
        ))
        .bind(server_uuid)
        .bind(world)
        .bind(chunk.x)
        .bind(chunk.z)
        .fetch_all(database.write())
        .await
    }

    /// Open problems that were never inspected and whose place is known.
    pub async fn uninspected(
        database: &Database,
        server_uuid: uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(select_problems!(
            problems,
            "WHERE problems.server_uuid = $1 AND problems.state = 'open'
                AND problems.inspected IS NULL AND problems.world IS NOT NULL
                AND problems.dimension IS NOT NULL
            ORDER BY problems.last_seen DESC LIMIT $2"
        ))
        .bind(server_uuid)
        .bind(limit)
        .fetch_all(database.write())
        .await
    }

    pub async fn list(
        database: &Database,
        filter: &Filter,
        page: i64,
        per_page: i64,
    ) -> Result<(i64, Vec<Self>), sqlx::Error> {
        let total = sqlx::query_scalar(filtered!("COUNT(*)", ""))
            .bind(filter.server_uuid)
            .bind(&filter.world)
            .bind(&filter.dimension)
            .bind(filter.family)
            .bind(&filter.verdict)
            .bind(filter.state)
            .bind(filter.signature_uuid)
            .bind(filter.chunk.map(|(x, _)| x))
            .bind(filter.chunk.map(|(_, z)| z))
            .bind(filter.region.map(|(x, _)| x))
            .bind(filter.region.map(|(_, z)| z))
            .bind(&filter.search)
            .fetch_one(database.write())
            .await?;
        let problems = sqlx::query_as(select_problems!(
            filtered,
            "ORDER BY problems.last_seen DESC, problems.uuid LIMIT $13 OFFSET $14"
        ))
        .bind(filter.server_uuid)
        .bind(&filter.world)
        .bind(&filter.dimension)
        .bind(filter.family)
        .bind(&filter.verdict)
        .bind(filter.state)
        .bind(filter.signature_uuid)
        .bind(filter.chunk.map(|(x, _)| x))
        .bind(filter.chunk.map(|(_, z)| z))
        .bind(filter.region.map(|(x, _)| x))
        .bind(filter.region.map(|(_, z)| z))
        .bind(&filter.search)
        .bind(per_page)
        .bind((page - 1) * per_page)
        .fetch_all(database.write())
        .await?;

        Ok((total, problems))
    }

    /// Changes several problems at once, and returns how many there were.
    pub async fn set_state(
        database: &Database,
        uuids: &[uuid::Uuid],
        state: ProblemState,
    ) -> Result<u64, sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_problems
            SET state = $2, resolved = CASE WHEN $2 = 'resolved' THEN $3 END
            WHERE uuid = ANY($1)",
        )
        .bind(uuids)
        .bind(state)
        .bind(now())
        .execute(database.write())
        .await
        .map(|result| result.rows_affected())
    }

    /// Remembers the result of an inspection for every problem of the chunk.
    pub async fn set_verdict(
        database: &Database,
        server_uuid: uuid::Uuid,
        world: &str,
        dimension: Dimension,
        chunk: ChunkPos,
        verdict: Option<Verdict>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_problems
            SET verdict = COALESCE($6, verdict), inspected = $7
            WHERE server_uuid = $1 AND world = $2 AND dimension = $3 AND x = $4 AND z = $5",
        )
        .bind(server_uuid)
        .bind(world)
        .bind(dimension)
        .bind(chunk.x)
        .bind(chunk.z)
        .bind(verdict)
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(())
    }

    pub fn chunk(&self) -> Option<ChunkPos> {
        ChunkPos::new(self.x, self.z)
    }

    pub fn into_api(self, is_detailed: bool) -> Value {
        let mut value = json!({
            "uuid": self.uuid,
            "server": { "uuid": self.server_uuid, "name": self.server_name },
            "world": self.world,
            "dimension": self.dimension,
            "x": self.x,
            "z": self.z,
            "region": self.chunk().map(|chunk| chunk.region().file_name()),
            "signature": {
                "uuid": self.signature_uuid,
                "family": self.family,
                "title": self.title,
                "suspects": self.suspects,
                "chunks": self.signature_chunks,
            },
            "count": self.count,
            "first_seen": self.first_seen.and_utc(),
            "last_seen": self.last_seen.and_utc(),
            "is_approximate": self.is_approximate,
            "state": self.state,
            "verdict": self.verdict,
            "inspected": self.inspected.map(|date| date.and_utc()),
        });
        if is_detailed {
            value["sample"] = json!(self.sample);
            value["daily"] = json!(self.daily);
        }

        value
    }
}

/// Removes old resolved problems, and errors that no problem refers to anymore.
pub async fn clean_up(database: &Database, keep_resolved_days: u32) -> Result<(), sqlx::Error> {
    let before = now() - chrono::Duration::days(keep_resolved_days.into());
    sqlx::query(
        "DELETE FROM chunk_manager_problems
        WHERE state = 'resolved' AND resolved < $1 AND last_seen < $1",
    )
    .bind(before)
    .execute(database.write())
    .await?;
    sqlx::query(
        "DELETE FROM chunk_manager_signatures AS signatures WHERE NOT EXISTS (
            SELECT 1 FROM chunk_manager_problems WHERE signature_uuid = signatures.uuid
        )",
    )
    .execute(database.write())
    .await?;

    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum ScanStatus {
    Running,
    Done,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ScanFinding {
    pub file: String,
    /// Missing when the whole file is affected.
    pub chunk: Option<ChunkPos>,
    pub message: String,
    pub is_provisional: bool,
}

#[derive(Clone, sqlx::FromRow)]
pub struct Scan {
    pub uuid: uuid::Uuid,
    pub server_uuid: uuid::Uuid,
    pub world: String,
    pub dimension: Dimension,
    pub is_thorough: bool,
    pub status: ScanStatus,
    pub error: Option<String>,
    pub files_done: i32,
    pub files_total: i32,
    pub chunks: i64,
    pub faults: i32,
    pub findings: Json<Vec<ScanFinding>>,
    pub cancel_requested: bool,
    pub created_by_name: String,
    pub created: NaiveDateTime,
    pub ended: Option<NaiveDateTime>,
}

#[derive(Clone, Copy, Default)]
pub struct ScanProgress {
    pub files_done: i32,
    pub files_total: i32,
    pub chunks: i64,
    pub faults: i32,
}

impl Scan {
    pub async fn by_uuid(
        database: &Database,
        uuid: uuid::Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as("SELECT * FROM chunk_manager_scans WHERE uuid = $1")
            .bind(uuid)
            .fetch_optional(database.write())
            .await
    }

    pub async fn latest(
        database: &Database,
        server_uuid: uuid::Uuid,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(
            "SELECT * FROM chunk_manager_scans WHERE server_uuid = $1
            ORDER BY created DESC LIMIT 10",
        )
        .bind(server_uuid)
        .fetch_all(database.write())
        .await
    }

    /// Returns nothing when a scan of this server is already running.
    pub async fn create(
        database: &Database,
        server_uuid: uuid::Uuid,
        world: &str,
        dimension: Dimension,
        is_thorough: bool,
        created_by: (uuid::Uuid, &str),
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(
            "INSERT INTO chunk_manager_scans
                (server_uuid, world, dimension, is_thorough, status, created_by, created_by_name,
                    heartbeat, created)
            VALUES ($1, $2, $3, $4, 'running', $5, $6, $7, $7)
            ON CONFLICT (server_uuid) WHERE status = 'running' DO NOTHING
            RETURNING *",
        )
        .bind(server_uuid)
        .bind(world)
        .bind(dimension)
        .bind(is_thorough)
        .bind(created_by.0)
        .bind(created_by.1)
        .bind(now())
        .fetch_optional(database.write())
        .await
    }

    /// Records that the scan is alive, and returns whether it should go on.
    pub async fn beat(
        &self,
        database: &Database,
        progress: ScanProgress,
    ) -> Result<bool, sqlx::Error> {
        let is_cancelled: Option<bool> = sqlx::query_scalar(
            "UPDATE chunk_manager_scans
            SET files_done = $2, files_total = $3, chunks = $4, faults = $5, heartbeat = $6
            WHERE uuid = $1 AND status = 'running'
            RETURNING cancel_requested",
        )
        .bind(self.uuid)
        .bind(progress.files_done)
        .bind(progress.files_total)
        .bind(progress.chunks)
        .bind(progress.faults)
        .bind(now())
        .fetch_optional(database.write())
        .await?;

        Ok(is_cancelled == Some(false))
    }

    pub async fn finish(
        &self,
        database: &Database,
        status: ScanStatus,
        error: Option<&str>,
        findings: &[ScanFinding],
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_scans
            SET status = $2, error = $3, findings = $4, ended = $5
            WHERE uuid = $1 AND status = 'running'",
        )
        .bind(self.uuid)
        .bind(status)
        .bind(error)
        .bind(Json(&findings[..findings.len().min(MAX_FINDINGS)]))
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(())
    }

    pub async fn cancel(database: &Database, uuid: uuid::Uuid) -> Result<bool, sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_scans SET cancel_requested = true
            WHERE uuid = $1 AND status = 'running'",
        )
        .bind(uuid)
        .execute(database.write())
        .await
        .map(|result| result.rows_affected() == 1)
    }

    /// Ends scans that nothing works on anymore, for example after a restart of the panel.
    pub async fn fail_lost(
        database: &Database,
        silent_since: NaiveDateTime,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE chunk_manager_scans
            SET status = 'failed', error = 'The panel stopped during this scan.', ended = $2
            WHERE status = 'running' AND heartbeat < $1",
        )
        .bind(silent_since)
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(())
    }

    pub fn into_api(self) -> Value {
        json!({
            "uuid": self.uuid,
            "world": self.world,
            "dimension": self.dimension,
            "is_thorough": self.is_thorough,
            "status": self.status,
            "error": self.error,
            "files_done": self.files_done,
            "files_total": self.files_total,
            "chunks": self.chunks,
            "faults": self.faults,
            "findings": self.findings,
            "cancel_requested": self.cancel_requested,
            "created_by": self.created_by_name,
            "created": self.created.and_utc(),
            "ended": self.ended.map(|date| date.and_utc()),
        })
    }
}
