//! The only calls that change something on a node.
//!
//! World files are never written or deleted. They are only renamed, from and to a folder that
//! belongs to one operation, and Wings does not rename onto a file that exists.

use super::plan::is_offline;
use crate::node::{Files, display_error, node_error};
use axum::http::{Method, StatusCode};
use shared::models::{
    ByUuid, UpdatableModel,
    server::{Server, UpdateServerOptions},
};
use std::time::Duration;
use wings_api::{
    servers_server_files_copy::post as copy, servers_server_files_delete::post as delete,
    servers_server_files_rename::put as rename,
};

const FOLDER: &str = ".chunk-manager";
/// For moving a whole region file over a slow connection.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Folders of an operation. Each keeps the paths of the world inside of it.
#[derive(Clone, Copy, Debug)]
pub enum Area {
    /// Copies made before anything changes.
    Backup,
    /// Changed files that wait to be swapped in.
    New,
    /// The original files, after they were swapped out.
    Replaced,
    /// Files that were swapped out again when an operation was undone at the given time.
    Undone(i64),
    /// Copies of backups that wait to be swapped in, when the original files are gone.
    Again(i64),
}

pub struct Writer {
    pub files: Files,
    operation: uuid::Uuid,
}

impl Writer {
    pub fn new(files: Files, operation: uuid::Uuid) -> Self {
        Self { files, operation }
    }

    pub fn path(&self, area: Area, path: &str) -> String {
        let area = match area {
            Area::Backup => "backup".to_string(),
            Area::New => "new".to_string(),
            Area::Replaced => "replaced".to_string(),
            Area::Undone(time) => format!("undone-{time}"),
            Area::Again(time) => format!("again-{time}"),
        };

        format!("{FOLDER}/{}/{area}/{path}", self.operation)
    }

    /// Fails unless the server is off and its node refuses to start it.
    pub async fn ensure_locked(&self) -> Result<(), anyhow::Error> {
        let server = self.files.server().await?;
        if !is_offline(&server) || !server.is_suspended {
            return Err(display_error(
                "The server did not stay offline and locked.",
                StatusCode::CONFLICT,
            ));
        }

        Ok(())
    }

    /// Creates the folder that a file will be put into.
    async fn create_parent(&self, path: &str) -> Result<(), anyhow::Error> {
        let Some((parent, _)) = path.rsplit_once('/') else {
            return Ok(());
        };

        self.files
            .client()
            .post_servers_server_files_create_directory(
                self.files.server_uuid(),
                &wings_api::servers_server_files_create_directory::post::RequestBody {
                    root: "/".into(),
                    name: parent.into(),
                },
            )
            .await
            .map(|_| ())
            .map_err(|error| node_error("create a folder for the backup", error))
    }

    /// Copies a file on the node, from the world or from one of the folders.
    pub async fn copy(&self, from: &str, area: Area, path: &str) -> Result<(), anyhow::Error> {
        let to = self.path(area, path);
        self.create_parent(&to).await?;
        self.files
            .client()
            .post_servers_server_files_copy(
                self.files.server_uuid(),
                &copy::RequestBody {
                    path: format!("/{from}").into(),
                    name: Some(format!("/{to}").into()),
                    overwrite: false,
                    foreground: true,
                },
            )
            .await
            .map(|_| ())
            .map_err(|error| node_error("copy a region file", error))
    }

    /// Uploads a new file into one of the folders.
    pub async fn upload(
        &self,
        area: Area,
        path: &str,
        content: Vec<u8>,
    ) -> Result<(), anyhow::Error> {
        let to = self.path(area, path);
        let failed = |detail: String| {
            tracing::warn!(server = %self.files.server_uuid(), "failed to write {to}: {detail}");
            display_error(
                "The node could not store a file. Its disk may be full.",
                StatusCode::BAD_GATEWAY,
            )
        };

        self.create_parent(&to).await?;
        let response = self
            .files
            .client()
            .request_raw(
                Method::POST,
                format!("/api/servers/{}/files/write", self.files.server_uuid()),
            )
            .query(&[("file", format!("/{to}"))])
            .timeout(TRANSFER_TIMEOUT)
            .body(content)
            .send()
            .await
            .map_err(|error| failed(error.to_string()))?;
        if !response.status().is_success() {
            return Err(failed(format!("unexpected answer {}", response.status())));
        }

        Ok(())
    }

    /// Renames files in the given order, in one request. Fails unless every one was renamed.
    async fn rename(&self, files: Vec<(String, String)>) -> Result<(), anyhow::Error> {
        let expected = files.len() as u64;
        let answer = self
            .files
            .client()
            .put_servers_server_files_rename(
                self.files.server_uuid(),
                &rename::RequestBody {
                    root: "/".into(),
                    files: files
                        .into_iter()
                        .map(|(from, to)| rename::RequestBodyFiles {
                            from: from.into(),
                            to: to.into(),
                        })
                        .collect(),
                },
            )
            .await
            .map_err(|error| node_error("rename a region file", error))?;
        // Wings leaves out files that it cannot rename, without an error.
        if answer.renamed != expected {
            return Err(display_error(
                format!(
                    "The node only renamed {} of {expected} files.",
                    answer.renamed
                ),
                StatusCode::BAD_GATEWAY,
            ));
        }

        Ok(())
    }

    /// Moves a world file aside and puts another one into its place. Either can be left out.
    pub async fn swap(
        &self,
        path: &str,
        aside: Option<Area>,
        replacement: Option<Area>,
    ) -> Result<(), anyhow::Error> {
        let mut files = Vec::new();
        if let Some(area) = aside {
            let to = self.path(area, path);
            self.create_parent(&to).await?;
            files.push((path.to_string(), to));
        }
        if let Some(area) = replacement {
            files.push((self.path(area, path), path.to_string()));
        }

        self.rename(files).await
    }

    /// Deletes the folder of this operation, with the copies in it. Never touches a world.
    pub async fn delete_folder(&self) -> Result<(), anyhow::Error> {
        self.files
            .client()
            .post_servers_server_files_delete(
                self.files.server_uuid(),
                &delete::RequestBody {
                    root: format!("/{FOLDER}").into(),
                    files: vec![self.operation.to_string().into()],
                },
            )
            .await
            .map(|_| ())
            .map_err(|error| node_error("delete the backup", error))
    }
}

/// Suspends or unsuspends a server and waits until its node enforces it.
///
/// Wings stops a running server when it is suspended, so callers check that it is off first.
pub async fn set_suspended(
    state: &shared::State,
    server_uuid: uuid::Uuid,
    suspended: bool,
) -> Result<(), anyhow::Error> {
    let mut server = Server::by_uuid(&state.database, server_uuid).await?;
    server
        .update(
            state,
            UpdateServerOptions {
                suspended: Some(suspended),
                ..Default::default()
            },
        )
        .await?;

    Server::by_uuid(&state.database, server_uuid)
        .await?
        .sync(state)
        .await
        .map_err(|error| {
            tracing::warn!(server = %server_uuid, "failed to change the lock: {error:?}");
            let action = if suspended { "lock" } else { "unlock" };
            display_error(
                format!("The node could not {action} the server."),
                StatusCode::BAD_GATEWAY,
            )
        })
}
