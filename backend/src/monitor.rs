//! Follows the logs of servers and turns errors about chunks into problems.

use crate::{
    anvil::coords::ChunkPos,
    inspect,
    logs::{
        classify::{Family, Finding, Place, classify, classify_report},
        entry::{Entry, Level, Splitter},
        trace::Signature,
    },
    node::Files,
    repair::operation::Operation,
    settings,
    store::{self, Cursor, Hit, MAX_PROBLEMS, MAX_SAMPLE, Problem, ServerRow, now},
    worlds,
};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use flate2::read::MultiGzDecoder;
use futures_util::FutureExt;
use regex::Regex;
use sha2::{Digest, Sha256};
use shared::{
    models::{ByUuid, server::Server},
    response::extract_readable_message,
};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read},
    panic::AssertUnwindSafe,
    sync::{Arc, LazyLock},
};

const TICK: std::time::Duration = std::time::Duration::from_secs(5);
const ROUND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// How long a scan may stay silent before it counts as lost.
const LOST_AFTER: Duration = Duration::minutes(2);

const LATEST: &str = "logs/latest.log";
const HEAD: u64 = 256;
const WINDOW: u64 = 1024 * 1024;
/// Read per round, so that one very busy log does not hold up the other servers.
const MAX_WINDOWS: usize = 8;
const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;
const MAX_UNPACKED: u64 = 1024 * 1024 * 1024;
const MAX_LINE: u64 = 1024 * 1024;
const ARCHIVES_PER_ROUND: usize = 10;
const REPORTS_PER_ROUND: usize = 50;
/// Age of the reports that are read when monitoring starts. Older ones need an import.
const FIRST_REPORTS: Duration = Duration::days(1);
const MAX_REPORT: u64 = 2 * 1024 * 1024;
/// Longest time between an error in the log and its report.
const SAME_EVENT: Duration = Duration::minutes(2);
const INSPECTIONS_PER_ROUND: i64 = 10;
/// Text kept of the errors in one log. A packed log can hold far more of it than its size tells.
const MAX_TEXT: usize = 16 * 1024 * 1024;
/// Different times kept of the errors in one log. More of them are counted at the last one.
const MAX_TIMES: usize = 100_000;

macro_rules! pattern {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("the pattern is valid"));
    };
}

pattern!(ARCHIVE, r"^(\d{4}-\d{2}-\d{2})-\d+\.log\.gz$");
pattern!(MINECRAFT, r"Starting minecraft server version (\S+)");
pattern!(LOADER, r"with ((?:Fabric|Quilt) Loader [\w.+\-]+)");
pattern!(FORGE, r"--fml\.(neoForge|forge)Version, ([\w.\-]+)");
pattern!(BUKKIT, r"This server is running (\S+) version (\S+)");

/// The same error in the same chunks. Each time comes with how often it happened then, in seconds
/// after the first entry of the log.
struct Found {
    family: Family,
    place: Place,
    chunks: Vec<ChunkPos>,
    signature: Arc<Signature>,
    sample: Arc<str>,
    times: Vec<(i64, u64)>,
}

/// Collects findings from entries in the order they were written. However long a log is, only a
/// limited amount is kept of it.
#[derive(Default)]
struct Collector {
    found: Vec<Found>,
    /// Where to find what is known, by place, chunks, and signature.
    positions: HashMap<(Place, Vec<ChunkPos>, String), usize>,
    /// One example of each error.
    signatures: HashMap<String, (Arc<Signature>, Arc<str>)>,
    text: usize,
    times: usize,
    is_full: bool,
    last_time: Option<NaiveTime>,
    /// Seconds between the first entry and the last one so far.
    elapsed: i64,
    minecraft: Option<String>,
    software: Option<String>,
}

impl Collector {
    /// Seconds from one time of day to a later one. Threads can write slightly out of order.
    fn between(from: NaiveTime, to: NaiveTime) -> i64 {
        const DAY: i64 = 24 * 60 * 60;
        let seconds = (to - from).num_seconds().rem_euclid(DAY);
        if seconds > DAY - 60 { 0 } else { seconds }
    }

    fn add(&mut self, entry: &Entry) {
        if let Some(time) = entry.time {
            if let Some(last) = self.last_time {
                self.elapsed += Self::between(last, time);
            }
            self.last_time = Some(time);
        }

        if let Some(finding) = classify(entry) {
            self.keep(finding, &entry.text);
        } else if entry.level == Level::Other {
            self.read_versions(entry.message());
        }
    }

    fn keep(&mut self, finding: Finding, text: &str) {
        let Finding {
            family,
            place,
            chunks,
            signature,
        } = finding;
        let key = (place, chunks, signature.hash.clone());
        if let Some(&position) = self.positions.get(&key) {
            let times = &mut self.found[position].times;
            match times.last_mut() {
                Some((time, count)) if *time == self.elapsed || self.times >= MAX_TIMES => {
                    *time = self.elapsed;
                    *count += 1;
                }
                _ => {
                    times.push((self.elapsed, 1));
                    self.times += 1;
                }
            }
            return;
        }

        let known = self.signatures.get(&signature.hash).cloned();
        let sample = &text[..text.floor_char_boundary(MAX_SAMPLE)];
        let mut needed = match &key.0 {
            Place::World(name) => name.len(),
            _ => 0,
        };
        if known.is_none() {
            needed += sample.len() + signature.suspects.iter().map(String::len).sum::<usize>();
        }
        if self.found.len() >= MAX_PROBLEMS || self.text + needed > MAX_TEXT {
            self.is_full = true;
            return;
        }
        self.text += needed;
        self.times += 1;

        let (signature, sample) = known.unwrap_or_else(|| {
            let new = (Arc::new(signature), Arc::from(sample));
            self.signatures.insert(key.2.clone(), new.clone());
            new
        });
        self.positions.insert(key.clone(), self.found.len());
        self.found.push(Found {
            family,
            place: key.0,
            chunks: key.1,
            signature,
            sample,
            times: vec![(self.elapsed, 1)],
        });
    }

    fn read_versions(&mut self, message: &str) {
        if let Some(captures) = MINECRAFT.captures(message) {
            self.minecraft = Some(captures[1].to_string());
        } else if let Some(captures) = LOADER.captures(message) {
            self.software = Some(captures[1].to_string());
        } else if let Some(captures) = FORGE.captures(message) {
            let name = if &captures[1] == "forge" {
                "Forge"
            } else {
                "NeoForge"
            };
            self.software = Some(format!("{name} {}", &captures[2]));
        } else if let Some(captures) = BUKKIT.captures(message) {
            self.software = Some(format!("{} {}", &captures[1], &captures[2]));
        }
    }

    /// Converts findings to hits. `end` is when the last entry was written.
    ///
    /// Log lines have no date and no time zone, so times are counted back from there.
    fn into_hits(self, end: NaiveDateTime, worlds: &[String], is_approximate: bool) -> Vec<Hit> {
        if self.is_full {
            tracing::warn!("a log has more different errors about chunks than are kept");
        }
        let mut hits = Vec::new();
        for found in self.found {
            let times = found
                .times
                .iter()
                .map(|&(elapsed, count)| (end - Duration::seconds(self.elapsed - elapsed), count))
                .collect();
            hits.extend(to_hits(found, times, worlds, is_approximate));
        }

        hits
    }
}

fn to_hits(
    found: Found,
    times: Vec<(NaiveDateTime, u64)>,
    worlds: &[String],
    is_approximate: bool,
) -> Vec<Hit> {
    let Some((world, dimension)) = worlds::resolve(&found.place, worlds) else {
        return Vec::new();
    };

    found
        .chunks
        .iter()
        .map(|&chunk| Hit {
            world: world.clone(),
            dimension,
            chunk,
            family: found.family,
            signature: found.signature.clone(),
            sample: found.sample.clone(),
            times: times.clone(),
            is_approximate,
        })
        .collect()
}

/// Uses reports to fill in the dimension of errors in the log, which often lack it.
///
/// Minecraft writes both for the same event, so a report that fits is not counted by itself.
fn merge_reports(hits: &mut Vec<Hit>, reports: Vec<Hit>) {
    for report in reports {
        let mut is_known = false;
        let mut split = Vec::new();
        for hit in hits.iter_mut() {
            if hit.chunk != report.chunk || hit.signature.hash != report.signature.hash {
                continue;
            }
            // The time zone of older logs is unknown, so their times cannot be compared.
            let is_same_event = |(time, _): &(NaiveDateTime, u64)| {
                hit.is_approximate
                    || report
                        .times
                        .iter()
                        .any(|(other, _)| (*time - *other).abs() <= SAME_EVENT)
            };
            let (same, others): (Vec<_>, Vec<_>) =
                hit.times.iter().partition(|time| is_same_event(time));
            if same.is_empty() {
                continue;
            }
            if hit.dimension.is_none() && report.dimension.is_some() {
                // The same error at other times may have been in another dimension.
                if !others.is_empty() {
                    split.push(Hit {
                        times: others,
                        ..hit.clone()
                    });
                }
                hit.times = same;
                hit.world = report.world.clone();
                hit.dimension = report.dimension;
            }
            is_known |= report.dimension.is_none() || hit.dimension == report.dimension;
        }
        hits.extend(split);
        if !is_known {
            hits.push(report);
        }
    }
}

/// Joins hits of the same problem, so that each one is stored once.
fn group(hits: Vec<Hit>) -> Vec<Hit> {
    let mut grouped: Vec<Hit> = Vec::new();
    let mut positions = HashMap::new();
    for hit in hits {
        let key = (
            hit.world.clone(),
            hit.dimension,
            hit.chunk,
            hit.signature.hash.clone(),
        );
        match positions.get(&key) {
            Some(&position) => {
                let known: &mut Hit = &mut grouped[position];
                known.times.extend(hit.times);
                known.is_approximate |= hit.is_approximate;
            }
            None => {
                positions.insert(key, grouped.len());
                grouped.push(hit);
            }
        }
    }

    grouped
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Whether a log starts with what the cursor saw last time.
fn is_same_log(cursor: &Cursor, start: &[u8]) -> bool {
    start
        .get(..cursor.head_length as usize)
        .is_some_and(|head| hash(head) == cursor.head)
}

/// Reads what was added to `latest.log`.
async fn follow_latest(
    files: &Files,
    cursor: &mut Cursor,
    worlds: &[String],
    versions: &mut Collector,
) -> Result<Vec<Hit>, anyhow::Error> {
    let mut hits = Vec::new();
    let Some(head) = files.read(LATEST, 0, HEAD).await? else {
        return Ok(hits);
    };

    if cursor.head_length > 0 && (head.size < cursor.offset || !is_same_log(cursor, &head.bytes)) {
        hits.extend(finish_rotated(files, cursor, worlds).await?);
        cursor.offset = 0;
        cursor.size = 0;
        cursor.head_length = 0;
    }
    if (head.bytes.len() as u64) > cursor.head_length {
        cursor.head_length = head.bytes.len() as u64;
        cursor.head = hash(&head.bytes);
    }

    let mut splitter = Splitter::default();
    let mut collector = Collector::default();
    let mut position = cursor.offset;
    let mut size = head.size;
    let mut end = head.modified;
    for _ in 0..MAX_WINDOWS {
        if position >= size {
            break;
        }
        let Some(part) = files.read(LATEST, position, WINDOW).await? else {
            break;
        };
        size = part.size;
        end = part.modified;

        // The last line can still be in the middle of being written.
        let complete = match part.bytes.iter().rposition(|&byte| byte == b'\n') {
            Some(line_break) => line_break + 1,
            None if part.bytes.len() as u64 == WINDOW => part.bytes.len(),
            None => break,
        };
        position += complete as u64;
        (splitter, collector) = tokio::task::spawn_blocking(move || {
            for line in part.bytes[..complete].split_inclusive(|&byte| byte == b'\n') {
                if let Some(entry) = splitter.push(line) {
                    collector.add(&entry);
                }
            }
            (splitter, collector)
        })
        .await?;
    }

    // A stack trace may still be on its way, unless nothing was added since the last round.
    let is_idle = size == cursor.size;
    let pending = splitter.pending();
    if pending > 0 && is_idle {
        if let Some(entry) = splitter.finish() {
            collector.add(&entry);
        }
        cursor.offset = position;
    } else {
        cursor.offset = position - pending;
    }
    cursor.is_behind = position + WINDOW < size;
    cursor.size = size;

    let end = end.unwrap_or_else(Utc::now);
    let is_approximate = cursor.is_behind;
    versions.minecraft = collector.minecraft.take().or(versions.minecraft.take());
    versions.software = collector.software.take().or(versions.software.take());
    hits.extend(collector.into_hits(end.naive_utc(), worlds, is_approximate));

    Ok(hits)
}

/// Reads the rest of a log that was replaced since the last round.
async fn finish_rotated(
    files: &Files,
    cursor: &mut Cursor,
    worlds: &[String],
) -> Result<Vec<Hit>, anyhow::Error> {
    let mut archives = list_archives(files, cursor).await?;
    // The one that was just written is the newest.
    archives.reverse();
    for name in archives.into_iter().take(3) {
        if let Some(hits) = read_archive(files, &name, worlds, Some(cursor)).await? {
            cursor.archives.push(name);
            return Ok(hits);
        }
    }

    Ok(Vec::new())
}

/// Older logs that were not read yet, from the oldest to the newest.
async fn list_archives(files: &Files, cursor: &Cursor) -> Result<Vec<String>, anyhow::Error> {
    let mut archives: Vec<_> = files
        .list("logs")
        .await?
        .into_iter()
        .filter(|file| {
            file.is_file
                && file.size <= MAX_ARCHIVE
                && ARCHIVE.is_match(&file.name)
                && !cursor.archives.contains(&file.name)
        })
        .collect();
    archives.sort_by(|a, b| (a.modified, &a.name).cmp(&(b.modified, &b.name)));

    Ok(archives.into_iter().map(|file| file.name).collect())
}

/// Reads a compressed log. With a cursor, it only reads what comes after it, and returns nothing
/// if the cursor belongs to another log.
async fn read_archive(
    files: &Files,
    name: &str,
    worlds: &[String],
    cursor: Option<&Cursor>,
) -> Result<Option<Vec<Hit>>, anyhow::Error> {
    let Some(packed) = files
        .read_small(&format!("logs/{name}"), MAX_ARCHIVE)
        .await?
    else {
        return Ok(None);
    };
    let cursor = cursor.cloned();
    let collector =
        tokio::task::spawn_blocking(move || unpack_archive(&packed, cursor.as_ref())).await?;

    Ok(collector.map(|collector| {
        let end = ARCHIVE
            .captures(name)
            .and_then(|captures| NaiveDate::parse_from_str(&captures[1], "%Y-%m-%d").ok())
            .unwrap_or_default()
            .and_time(collector.last_time.unwrap_or_default());
        collector.into_hits(end, worlds, true)
    }))
}

/// A log that is damaged at some point is read up to there.
fn unpack_archive(packed: &[u8], cursor: Option<&Cursor>) -> Option<Collector> {
    let mut reader = BufReader::new(MultiGzDecoder::new(packed).take(MAX_UNPACKED));
    if let Some(cursor) = cursor {
        let mut head = vec![0; cursor.head_length as usize];
        reader.read_exact(&mut head).ok()?;
        if !is_same_log(cursor, &head) {
            return None;
        }
        let rest = cursor.offset.saturating_sub(cursor.head_length);
        if cursor.offset < cursor.head_length {
            reader = BufReader::new(MultiGzDecoder::new(packed).take(MAX_UNPACKED));
            std::io::copy(
                &mut reader.by_ref().take(cursor.offset),
                &mut std::io::sink(),
            )
            .ok()?;
        } else {
            std::io::copy(&mut reader.by_ref().take(rest), &mut std::io::sink()).ok()?;
        }
    }

    let mut splitter = Splitter::default();
    let mut collector = Collector::default();
    let mut line = Vec::new();
    while reader
        .by_ref()
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .is_ok_and(|length| length > 0)
    {
        if let Some(entry) = splitter.push(&line) {
            collector.add(&entry);
        }
        line.clear();
    }
    if let Some(entry) = splitter.finish() {
        collector.add(&entry);
    }

    Some(collector)
}

/// Reads crash reports and chunk reports that the cursor does not cover yet. Older ones are only
/// read for an import, which also gets to know how many of them are left.
async fn read_reports(
    files: &Files,
    cursor: &mut Cursor,
    worlds: &[String],
    is_import: bool,
) -> Result<(Vec<Hit>, usize), anyhow::Error> {
    let (from, until) = cursor
        .reports
        .unwrap_or_else(|| (now() - FIRST_REPORTS, now() - FIRST_REPORTS));
    let (mut new, mut old) = (Vec::new(), Vec::new());
    for (folder, prefix) in [("crash-reports", "crash-"), ("debug", "chunk-")] {
        for file in files.list(folder).await? {
            if !file.is_file
                || file.size > MAX_REPORT
                || !file.name.starts_with(prefix)
                || !file.name.ends_with(".txt")
            {
                continue;
            }
            let modified = file.modified.naive_utc();
            let report = (modified, format!("{folder}/{}", file.name));
            if modified > until {
                new.push(report);
            } else if modified <= from && is_import {
                old.push(report);
            }
        }
    }
    // Both start at the range that was read already, so that it grows without a gap.
    new.sort();
    old.sort();
    old.reverse();
    let remaining = old.len().saturating_sub(REPORTS_PER_ROUND);
    new.truncate(REPORTS_PER_ROUND);
    old.truncate(REPORTS_PER_ROUND);

    let from = match (is_import, remaining, old.last()) {
        (true, 0, _) => DateTime::UNIX_EPOCH.naive_utc(),
        (true, _, Some((oldest, _))) => *oldest - Duration::microseconds(1),
        _ => from,
    };
    let until = new.last().map_or(until, |(newest, _)| *newest);
    cursor.reports = Some((from, until));

    let mut hits = Vec::new();
    for (modified, path) in new.into_iter().chain(old) {
        if let Some(bytes) = files.read_small(&path, MAX_REPORT).await? {
            let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
            if let Some(finding) = classify_report(&text) {
                let mut collector = Collector::default();
                collector.keep(finding, &text);
                hits.extend(collector.into_hits(modified, worlds, false));
            }
        }
    }

    Ok((hits, remaining))
}

/// One look at a server. Returns the new cursor and whether an import is complete.
async fn check(
    state: &shared::State,
    row: &ServerRow,
) -> Result<Option<(Cursor, bool)>, anyhow::Error> {
    let Some(server) = Server::by_uuid_optional(&state.database, row.server_uuid).await? else {
        return Ok(None);
    };
    let files = Files::open(state, &server).await?;
    let mut worlds = vec![worlds::main_world(&files).await?];
    worlds.extend(row.extra_worlds.iter().cloned());
    let mut cursor = row.cursor.0.clone();
    let mut versions = Collector::default();

    let mut hits = follow_latest(&files, &mut cursor, &worlds, &mut versions).await?;
    let (reports, reports_remaining) =
        read_reports(&files, &mut cursor, &worlds, row.import_requested).await?;

    let mut is_import_done = true;
    if row.import_requested {
        let archives = list_archives(&files, &cursor).await?;
        let archives_remaining = archives.len().saturating_sub(ARCHIVES_PER_ROUND);
        cursor.import_remaining = archives_remaining + reports_remaining;
        is_import_done = cursor.import_remaining == 0;
        // From the newest on, like the reports, which often belong to errors in these logs.
        for name in archives.into_iter().rev().take(ARCHIVES_PER_ROUND) {
            hits.extend(
                read_archive(&files, &name, &worlds, None)
                    .await?
                    .unwrap_or_default(),
            );
            cursor.archives.push(name);
        }
    }
    merge_reports(&mut hits, reports);

    cursor.minecraft = versions.minecraft.or(cursor.minecraft);
    cursor.software = versions.software.or(cursor.software);
    store::record(&state.database, server.uuid, &group(hits)).await?;

    Ok(Some((cursor, is_import_done)))
}

/// Looks at new problems by itself, so that the list shows more than the error.
async fn inspect_new(state: &shared::State, server_uuid: uuid::Uuid) -> Result<(), anyhow::Error> {
    let problems =
        Problem::uninspected(&state.database, server_uuid, INSPECTIONS_PER_ROUND).await?;
    if problems.is_empty() {
        return Ok(());
    }
    let Some(server) = Server::by_uuid_optional(&state.database, server_uuid).await? else {
        return Ok(());
    };
    let files = Files::open(state, &server).await?;
    let row = ServerRow::get(&state.database, server_uuid).await?;
    let worlds = worlds::discover(&files, &row.extra_worlds).await?;
    let limit = settings::load(state).await?.max_chunk_bytes();

    for problem in problems {
        let (Some(name), Some(dimension), Some(chunk)) =
            (&problem.world, problem.dimension, problem.chunk())
        else {
            continue;
        };
        let folder = worlds
            .iter()
            .find(|world| &world.name == name)
            .and_then(|world| {
                world
                    .folders(dimension)
                    .find(|folder| folder.is_active)
                    .cloned()
            });
        let verdict = match folder {
            Some(folder) => {
                let related = Problem::of_chunk(&state.database, server_uuid, name, chunk).await?;
                let report =
                    inspect::inspect_folder(&files, &folder, chunk, &related, limit).await?;
                Some(report.assessment.verdict)
            }
            None => None,
        };
        Problem::set_verdict(
            &state.database,
            server_uuid,
            name,
            dimension,
            chunk,
            verdict,
        )
        .await?;
    }

    Ok(())
}

async fn check_and_store(state: &shared::State, row: &ServerRow) -> Result<(), anyhow::Error> {
    let result = tokio::time::timeout(
        ROUND_TIMEOUT,
        AssertUnwindSafe(check(state, row)).catch_unwind(),
    )
    .await;
    let result = match result {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(anyhow::anyhow!("the log check panicked")),
        Err(_) => Err(anyhow::anyhow!("the log check took too long")),
    };

    match result {
        Ok(Some((cursor, is_import_done))) => {
            row.finish_round(&state.database, Ok((&cursor, is_import_done)))
                .await?;
        }
        Ok(None) => return Ok(()),
        Err(error) => {
            tracing::warn!(server = %row.server_uuid, "failed to check the logs of a server: {error:?}");
            let message = extract_readable_message(&error).map_or_else(
                || "Something went wrong inside the panel. Its log has the details.".to_string(),
                |(message, _)| message.to_string(),
            );
            row.finish_round(&state.database, Err(&message)).await?;
            return Ok(());
        }
    }

    let inspection = AssertUnwindSafe(inspect_new(state, row.server_uuid)).catch_unwind();
    match tokio::time::timeout(ROUND_TIMEOUT, inspection).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(error))) => {
            tracing::warn!(server = %row.server_uuid, "failed to inspect new problems: {error:?}");
        }
        Ok(Err(_)) | Err(_) => {
            tracing::warn!(server = %row.server_uuid, "inspecting new problems was aborted");
        }
    }

    Ok(())
}

/// Checks every server that is due. The panel calls this again as soon as it returns.
pub async fn run(state: shared::State) -> Result<(), anyhow::Error> {
    tokio::time::sleep(TICK).await;

    let settings = settings::load(&state).await?;
    let due = ServerRow::due(
        &state.database,
        now() - Duration::seconds(settings.check_interval.into()),
    )
    .await?;
    for row in due {
        // A node that does not answer must not keep the other servers from being checked.
        if let Err(error) = check_and_store(&state, &row).await {
            tracing::error!(server = %row.server_uuid, "failed to store a log check: {error:?}");
        }
    }

    Ok(())
}

pub async fn clean_up(state: shared::State) -> Result<(), anyhow::Error> {
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;

    store::Scan::fail_lost(&state.database, now() - LOST_AFTER).await?;
    Operation::interrupt_lost(&state.database, now() - LOST_AFTER).await?;
    let settings = settings::load(&state).await?;
    store::clean_up(&state.database, settings.keep_resolved_days).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{anvil::compression::fixtures::gzip, logs::classify::Dimension};

    const LOG: &str = "[23:59:50] [main/INFO]: Starting minecraft server version 1.21.1\n\
        [23:59:58] [Server thread/ERROR]: Failed to load chunk 1,2\n\
        java.lang.Error: x\n\tat a.b.C.d(C.java:1)\n\
        [00:00:08] [Server thread/ERROR]: Failed to load chunk 1,2\n\
        java.lang.Error: x\n\tat a.b.C.d(C.java:1)\n\
        [00:00:18] [Server thread/INFO]: Done\n";

    fn worlds() -> Vec<String> {
        vec!["world".into()]
    }

    fn end() -> NaiveDateTime {
        "2026-12-22T05:00:18".parse().unwrap()
    }

    #[test]
    fn counts_times_back_over_midnight() {
        let collector = unpack_archive(&gzip(LOG.as_bytes()), None).unwrap();
        assert_eq!(collector.minecraft.as_deref(), Some("1.21.1"));

        let hits = group(collector.into_hits(end(), &worlds(), false));
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].times,
            [
                ("2026-12-22T04:59:58".parse().unwrap(), 1),
                ("2026-12-22T05:00:08".parse().unwrap(), 1)
            ]
        );
        assert_eq!(hits[0].world.as_deref(), Some("world"));
        assert_eq!(hits[0].dimension, None);
    }

    #[test]
    fn continues_a_rotated_log_where_it_stopped() {
        let start = LOG.find("[00:00:08]").unwrap();
        for head_length in [20, 200] {
            let cursor = Cursor {
                offset: start as u64,
                head: hash(&LOG.as_bytes()[..head_length]),
                head_length: head_length as u64,
                ..Default::default()
            };
            let packed = gzip(LOG.as_bytes());
            let collector = unpack_archive(&packed, Some(&cursor)).unwrap();
            assert_eq!(collector.found.len(), 1, "head of {head_length}");

            let other = gzip(LOG.replace("23:59:50", "23:59:51").as_bytes());
            assert!(unpack_archive(&other, Some(&cursor)).is_none());
        }
    }

    #[test]
    fn reads_a_damaged_archive_up_to_the_damage() {
        let packed = gzip(LOG.repeat(50).as_bytes());
        let collector = unpack_archive(&packed[..packed.len() - 12], None).unwrap();
        assert!(!collector.found.is_empty());
    }

    #[test]
    fn a_report_names_the_dimension_without_counting_twice() {
        let trace = "java.util.zip.ZipException: bad\n\tat a.b.C.d(C.java:1)";
        let log = format!("[12:00:00] [Server thread/ERROR]: Failed to load chunk 1,2\n{trace}\n");
        let report = format!(
            "---- Chunk IO Error Report ----\n\nDescription: Chunk load failure\n\n{trace}\n\n\
            -- Chunk Info --\nDetails:\n\tLevel: world\n\tDimension: minecraft:the_nether\n\
            \tPosition: [1, 2]\n"
        );
        let from_log = |log: &str| {
            unpack_archive(&gzip(log.as_bytes()), None)
                .unwrap()
                .into_hits(end(), &worlds(), false)
        };
        let from_report = || {
            let mut collector = Collector::default();
            collector.keep(classify_report(&report).unwrap(), &report);
            collector.into_hits(end(), &worlds(), false)
        };

        let mut hits = from_log(&log);
        merge_reports(&mut hits, from_report());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].dimension, Some(Dimension::Nether));

        let mut hits = from_log(&log.replace("1,2", "3,4"));
        merge_reports(&mut hits, from_report());
        assert_eq!(hits.len(), 2);

        // An hour earlier, it can have been another dimension.
        let twice = format!("{}{log}", log.replace("[12:", "[11:"));
        let mut hits = from_log(&twice);
        merge_reports(&mut hits, from_report());
        let mut places: Vec<_> = hits
            .iter()
            .map(|hit| (hit.dimension, hit.times.len()))
            .collect();
        places.sort_by_key(|(dimension, _)| dimension.is_some());
        assert_eq!(places, [(None, 1), (Some(Dimension::Nether), 1)]);
    }

    #[test]
    fn keeps_little_of_a_flood() {
        let error = "[12:00:00] [Server thread/ERROR]: Failed to load chunk 1,2\n";
        let collector = unpack_archive(&gzip(error.repeat(50_000).as_bytes()), None).unwrap();
        assert_eq!(collector.found.len(), 1);
        assert_eq!(collector.found[0].times, [(0, 50_000)]);

        // One error every second.
        let mut log = String::new();
        let count = MAX_TIMES + 500;
        for second in 0..count {
            let (hour, minute) = (second / 3600 % 24, second / 60 % 60);
            log += &error.replace(
                "12:00:00",
                &format!("{hour:02}:{minute:02}:{:02}", second % 60),
            );
        }
        let collector = unpack_archive(&gzip(log.as_bytes()), None).unwrap();
        let times = &collector.found[0].times;
        assert_eq!(times.len(), MAX_TIMES);
        assert_eq!(
            times.iter().map(|(_, count)| count).sum::<u64>(),
            count as u64
        );
        assert_eq!(times.last().unwrap().0, count as i64 - 1);

        // A different chunk every time.
        let log: String = (0..MAX_PROBLEMS + 100)
            .map(|x| error.replace("1,2", &format!("{x},2")))
            .collect();
        let collector = unpack_archive(&gzip(log.as_bytes()), None).unwrap();
        assert_eq!(collector.found.len(), MAX_PROBLEMS);
        assert_eq!(collector.signatures.len(), 1);

        // A different error every time, each with a long trace.
        let log: String = (0..MAX_PROBLEMS as u32)
            .map(|index| {
                let name: String = (0..4)
                    .map(|place| char::from(b'a' + (index >> (4 * place) & 15) as u8))
                    .collect();
                let trace = format!("\tat a.b.{name}.d(C.java:1)\n").repeat(400);
                format!("{error}java.lang.Error: x\n{trace}")
            })
            .collect();
        let collector = unpack_archive(&gzip(log.as_bytes()), None).unwrap();
        assert!(collector.is_full);
        assert!(collector.found.len() > 100);
        let kept: usize = collector.found.iter().map(|found| found.sample.len()).sum();
        assert!(kept <= MAX_TEXT, "{kept}");
    }
}
