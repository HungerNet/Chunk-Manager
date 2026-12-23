//! Carries out operations, and undoes them when something goes wrong.
//!
//! The journal is written before each step. If the panel stops midway, the server stays locked,
//! and the files on the node show what was already done.

use super::{
    backup,
    operation::{Edit, Operation, OperationFile, OperationStatus, Step},
    plan::{MAX_FILE, is_offline, read_backup, sha256},
    writer::{Area, Writer, set_suspended},
};
use crate::{
    anvil::edit,
    node::{Files, display_error},
};
use axum::http::StatusCode;
use chrono::Utc;
use futures_util::FutureExt;
use shared::{
    models::{ByUuid, server::Server},
    response::extract_readable_message,
};
use std::{collections::BTreeMap, panic::AssertUnwindSafe, time::Duration};
use tokio::sync::Semaphore;

const BEAT: Duration = Duration::from_secs(10);
const ATTEMPTS: u32 = 3;
const PAUSE: Duration = Duration::from_secs(5);

/// Taken while a file is held in memory, so that repairs of several servers do not add up.
static MEMORY: Semaphore = Semaphore::const_new(1);

/// What a superuser wants to do with an interrupted operation.
#[derive(Clone, Copy, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Puts every file back and unlocks the server.
    Undo,
    /// Leaves the files as they are now and unlocks the server.
    Keep,
}

type Outcome = (OperationStatus, Option<String>);

struct Job {
    state: shared::State,
    server: Server,
    operation: Operation,
    writer: Writer,
}

fn message(error: &anyhow::Error) -> String {
    extract_readable_message(error).map_or_else(
        || "Something went wrong inside the panel. Its log has the details.".into(),
        |(message, _)| message.to_string(),
    )
}

fn changed(path: &str) -> anyhow::Error {
    display_error(
        format!("{path} is not what it was in the preview."),
        StatusCode::CONFLICT,
    )
}

/// Runs an operation in the background until it has a final state.
pub fn start(state: shared::State, operation: Operation, resolution: Option<Resolution>) {
    tokio::spawn(async move {
        let uuid = operation.uuid;
        let work = AssertUnwindSafe(work(&state, operation, resolution)).catch_unwind();
        tokio::pin!(work);

        let mut beat = tokio::time::interval(BEAT);
        let result = loop {
            tokio::select! {
                result = &mut work => break result,
                _ = beat.tick() => {
                    if let Err(error) = Operation::beat(&state.database, uuid).await {
                        tracing::warn!(operation = %uuid, "failed to reach the journal: {error:?}");
                    }
                }
            }
        };
        let (status, error) = result.unwrap_or_else(|_| {
            tracing::error!(operation = %uuid, "an operation panicked");
            let error = "Something went wrong inside the panel. Its log has the details.";
            (OperationStatus::Interrupted, Some(error.into()))
        });

        // If this fails, the missing heartbeat marks the operation as interrupted later.
        if let Err(error) = Operation::finish(&state.database, uuid, status, error.as_deref()).await
        {
            tracing::error!(operation = %uuid, "failed to store a result: {error:?}");
        }
    });
}

async fn work(
    state: &shared::State,
    operation: Operation,
    resolution: Option<Resolution>,
) -> Outcome {
    let uuid = operation.uuid;
    let opened = async {
        let server_uuid = operation.server_uuid.ok_or_else(|| {
            display_error("The server does not exist anymore.", StatusCode::NOT_FOUND)
        })?;
        let server = Server::by_uuid(&state.database, server_uuid).await?;
        let files = Files::open(state, &server).await?;
        Ok::<_, anyhow::Error>((server, files))
    };
    let mut job = match opened.await {
        Ok((server, files)) => Job {
            state: state.clone(),
            server,
            writer: Writer::new(files, uuid),
            operation,
        },
        Err(error) => {
            tracing::warn!(operation = %uuid, "failed to open the server: {error:?}");
            let status = match resolution {
                None => OperationStatus::Failed,
                Some(_) => OperationStatus::Interrupted,
            };
            return (status, Some(message(&error)));
        }
    };

    match resolution {
        None => job.run().await,
        Some(resolution) => match job.resolve(resolution).await {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::warn!(operation = %uuid, "failed to resolve: {error:?}");
                (OperationStatus::Interrupted, Some(message(&error)))
            }
        },
    }
}

impl Job {
    async fn save(&self) -> Result<(), anyhow::Error> {
        self.operation.save(&self.state.database).await
    }

    async fn enter(&mut self, step: Step) -> Result<(), anyhow::Error> {
        self.operation.step = step;
        self.operation.files_done = 0;
        self.save().await
    }

    fn paths(&self) -> Vec<String> {
        self.operation
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect()
    }

    async fn run(&mut self) -> Outcome {
        let uuid = self.operation.uuid;

        if let Err(error) = self.prepare().await {
            tracing::warn!(operation = %uuid, "stopped before any change: {error:?}");
            let reason = message(&error);
            return match self.persist(false).await {
                Ok(()) => (
                    OperationStatus::Failed,
                    Some(format!("{reason} Nothing was changed.")),
                ),
                Err(error) => {
                    tracing::error!(operation = %uuid, "failed to unlock: {error:?}");
                    (
                        OperationStatus::Interrupted,
                        Some(format!(
                            "{reason} Nothing was changed, but the server could not be unlocked."
                        )),
                    )
                }
            };
        }

        if let Err(error) = self.apply().await {
            tracing::warn!(operation = %uuid, "failed while changing files: {error:?}");
            let reason = message(&error);
            return match self.persist(true).await {
                Ok(()) => (
                    OperationStatus::Failed,
                    Some(format!("{reason} Every file was put back.")),
                ),
                Err(error) => {
                    tracing::error!(operation = %uuid, "failed to undo: {error:?}");
                    (
                        OperationStatus::Interrupted,
                        Some(format!(
                            "{reason} Putting the files back failed as well: {}",
                            message(&error)
                        )),
                    )
                }
            };
        }

        let unlocked = async {
            self.enter(Step::Unlocking).await?;
            self.persist(false).await
        };
        if let Err(error) = unlocked.await {
            tracing::error!(operation = %uuid, "failed to unlock: {error:?}");
            return (
                OperationStatus::Interrupted,
                Some("The files are finished, but the server could not be unlocked.".into()),
            );
        }
        self.resolve_problems().await;

        (OperationStatus::Done, None)
    }

    async fn resolve_problems(&self) {
        if self.operation.kind == super::operation::OperationKind::Delete
            && let Err(error) = self.operation.resolve_problems(&self.state.database).await
        {
            tracing::warn!(operation = %self.operation.uuid, "problems stay open: {error:?}");
        }
    }

    /// Makes sure that the server is off, and that nothing can start it.
    async fn lock(&mut self) -> Result<(), anyhow::Error> {
        if !is_offline(&self.writer.files.server().await?) {
            return Err(display_error(
                "The server is not offline.",
                StatusCode::CONFLICT,
            ));
        }
        if self.operation.was_suspended.is_none() {
            // Written down first, so that a later unlock knows what to return to.
            self.operation.was_suspended = Some(self.server.suspended);
            self.save().await?;
        }
        set_suspended(&self.state, self.server.uuid, true).await?;

        self.writer.ensure_locked().await
    }

    /// Returns the server to how it was. It is never started.
    async fn unlock(&self) -> Result<(), anyhow::Error> {
        if self.operation.was_suspended == Some(false) {
            set_suspended(&self.state, self.server.uuid, false).await?;
        }

        Ok(())
    }

    /// Unlocks the server, after undoing everything if asked to. Both can be repeated, so a short
    /// hiccup of the node does not leave the server locked.
    async fn persist(&self, is_undone: bool) -> Result<(), anyhow::Error> {
        let mut attempt = 1;
        loop {
            let result = async {
                if is_undone {
                    self.undo().await?;
                }
                self.unlock().await
            };
            match result.await {
                Err(error) if attempt < ATTEMPTS => {
                    tracing::warn!(operation = %self.operation.uuid, "trying again: {error:?}");
                    attempt += 1;
                    tokio::time::sleep(PAUSE).await;
                }
                result => return result,
            }
        }
    }

    /// Everything before the first change to the world.
    async fn prepare(&mut self) -> Result<(), anyhow::Error> {
        let source = match self.operation.source_uuid {
            None => None,
            Some(uuid) => Some(
                Operation::by_uuid(&self.state.database, uuid)
                    .await?
                    .filter(Operation::has_backup)
                    .ok_or_else(|| {
                        display_error("The backup does not exist anymore.", StatusCode::NOT_FOUND)
                    })?,
            ),
        };

        self.lock().await?;
        self.ensure_unchanged().await?;
        self.enter(Step::BackingUp).await?;
        for index in 0..self.operation.files.len() {
            self.prepare_file(index, source.as_ref()).await?;
            self.operation.files_done = index as i32 + 1;
            self.save().await?;
        }

        Ok(())
    }

    /// Compares every file with the preview.
    async fn ensure_unchanged(&self) -> Result<(), anyhow::Error> {
        let hashes = self.writer.files.hashes(&self.paths()).await?;
        for file in self.operation.files.iter() {
            if hashes.get(&file.path) != Some(&file.before) {
                return Err(changed(&file.path));
            }
        }

        Ok(())
    }

    /// Makes both backups of a file, and puts its new version next to the world.
    async fn prepare_file(
        &mut self,
        index: usize,
        source: Option<&Operation>,
    ) -> Result<(), anyhow::Error> {
        let _permit = MEMORY.acquire().await?;
        let file = self.operation.files[index].clone();
        let files = &self.writer.files;
        let mut current = Vec::new();

        if let Some(before) = &file.before {
            current = files.read_all(&file.path, MAX_FILE).await?;
            if sha256(&current) != *before {
                return Err(changed(&file.path));
            }
            self.writer
                .copy(&file.path, Area::Backup, &file.path)
                .await?;
            self.expect(Area::Backup, &file.path, before).await?;

            let uuid = self.operation.uuid;
            backup::store(&self.state, uuid, index, &current).await?;
            let stored = backup::hash(&self.state, uuid, index).await;
            if stored.as_ref().ok() != Some(before) {
                tracing::warn!(operation = %uuid, "a stored backup differs: {:?}", stored.err());
                return Err(display_error(
                    "The panel could not store a correct backup.",
                    StatusCode::INTERNAL_SERVER_ERROR,
                ));
            }
        }

        let new = self.edit(&file, current, source).await?;
        let after = new.as_deref().map(sha256);
        if let (Some(new), Some(after)) = (new, &after) {
            self.writer.upload(Area::New, &file.path, new).await?;
            self.expect(Area::New, &file.path, after).await?;
        }

        let file = &mut self.operation.files[index];
        file.after = after;
        file.is_prepared = true;

        Ok(())
    }

    async fn expect(&self, area: Area, path: &str, hash: &str) -> Result<(), anyhow::Error> {
        let stored = self.writer.path(area, path);
        let hashes = self
            .writer
            .files
            .hashes(std::slice::from_ref(&stored))
            .await?;
        if hashes.get(&stored).cloned().flatten().as_deref() != Some(hash) {
            return Err(display_error(
                format!("The node did not store {path} correctly."),
                StatusCode::BAD_GATEWAY,
            ));
        }

        Ok(())
    }

    /// The new content of a file, or nothing if it should be gone.
    async fn edit(
        &self,
        file: &OperationFile,
        current: Vec<u8>,
        source: Option<&Operation>,
    ) -> Result<Option<Vec<u8>>, anyhow::Error> {
        let backup = || async {
            let source = source.ok_or_else(|| anyhow::anyhow!("a restore needs a source"))?;
            let index = source
                .files
                .iter()
                .position(|known| known.path == file.path && known.before.is_some());
            match index {
                Some(index) => read_backup(&self.state, &self.writer.files, source, index)
                    .await
                    .map(Some),
                None => Ok::<_, anyhow::Error>(None),
            }
        };

        let (old, slots) = match &file.edit {
            Edit::MoveAway => return Ok(None),
            Edit::RestoreFile => {
                drop(current);
                return backup().await;
            }
            Edit::ClearEntries { slots } => (None, slots),
            Edit::RestoreEntries { slots } => (backup().await?, slots),
        };
        let slots = slots.clone();
        let path = file.path.clone();

        tokio::task::spawn_blocking(move || {
            let mut changes = BTreeMap::new();
            for slot in slots {
                let chunk = match &old {
                    Some(old) => edit::extract(old, slot)?,
                    None => None,
                };
                changes.insert(slot, chunk);
            }
            drop(old);
            edit::replace(&current, &changes)
        })
        .await?
        .map(Some)
        .map_err(|reason| {
            display_error(
                format!("{path} cannot be changed safely: {reason}."),
                StatusCode::CONFLICT,
            )
        })
    }

    /// Swaps the prepared files in, and checks the result.
    async fn apply(&mut self) -> Result<(), anyhow::Error> {
        self.enter(Step::Swapping).await?;
        self.writer.ensure_locked().await?;
        self.ensure_unchanged().await?;

        for index in 0..self.operation.files.len() {
            // Also stops here if the operation was taken away in the meantime.
            self.save().await?;
            let file = &self.operation.files[index];
            self.writer
                .swap(
                    &file.path,
                    file.before.is_some().then_some(Area::Replaced),
                    file.after.is_some().then_some(Area::New),
                )
                .await?;
            self.operation.files_done = index as i32 + 1;
        }

        self.enter(Step::Verifying).await?;
        self.writer.ensure_locked().await?;
        let hashes = self.writer.files.hashes(&self.paths()).await?;
        for file in self.operation.files.iter() {
            if hashes.get(&file.path) != Some(&file.after) {
                return Err(display_error(
                    format!("{} is not correct after the change.", file.path),
                    StatusCode::BAD_GATEWAY,
                ));
            }
        }

        Ok(())
    }

    /// Puts every file back. It goes by what is on the node instead of by the journal, so it also
    /// works after an interruption at any point, and can be repeated.
    async fn undo(&self) -> Result<(), anyhow::Error> {
        self.writer.ensure_locked().await?;
        let paths = self.paths();
        let hashes = self.writer.files.hashes(&paths).await?;
        // Decided for all files first, so that nothing is touched if one of them is unexpected.
        for file in self.operation.files.iter() {
            let current = hashes.get(&file.path).cloned().flatten();
            if current.is_some() && current != file.before && current != file.after {
                return Err(display_error(
                    format!("{} was changed by something else.", file.path),
                    StatusCode::CONFLICT,
                ));
            }
        }

        let time = Utc::now().timestamp_millis();
        for (index, file) in self.operation.files.iter().enumerate().rev() {
            let current = hashes.get(&file.path).cloned().flatten();
            if current == file.before {
                continue;
            }
            self.save().await?;
            let source = match &file.before {
                None => None,
                Some(before) => Some(self.original(index, file, before, time).await?),
            };
            self.writer
                .swap(
                    &file.path,
                    current.is_some().then_some(Area::Undone(time)),
                    source,
                )
                .await?;
        }

        self.ensure_unchanged().await
    }

    /// Finds the original of a file, or a copy of it that can take its place.
    async fn original(
        &self,
        index: usize,
        file: &OperationFile,
        before: &str,
        time: i64,
    ) -> Result<Area, anyhow::Error> {
        if self
            .expect(Area::Replaced, &file.path, before)
            .await
            .is_ok()
        {
            return Ok(Area::Replaced);
        }

        let _permit = MEMORY.acquire().await?;
        let again = Area::Again(time);
        let content = read_backup(&self.state, &self.writer.files, &self.operation, index).await?;
        self.writer.upload(again, &file.path, content).await?;
        self.expect(again, &file.path, before).await?;

        Ok(again)
    }

    async fn resolve(&mut self, resolution: Resolution) -> Result<Outcome, anyhow::Error> {
        let step = self.operation.step;

        match resolution {
            Resolution::Keep => {
                self.unlock().await?;
                if step == Step::Unlocking {
                    self.resolve_problems().await;
                    return Ok((OperationStatus::Done, None));
                }
                let status = if step >= Step::Swapping {
                    OperationStatus::Kept
                } else {
                    OperationStatus::Failed
                };
                Ok((
                    status,
                    Some("The files were left as they were after the interruption.".into()),
                ))
            }
            Resolution::Undo => {
                // Nothing was changed before that step, so the server may even run again.
                if step >= Step::Swapping {
                    self.lock().await?;
                    self.undo().await?;
                }
                self.unlock().await?;
                Ok((OperationStatus::RolledBack, None))
            }
        }
    }
}
