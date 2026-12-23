//! Everything the extension asks of Wings, the service that runs on each node.
//!
//! Nothing in here can write, rename, or delete a file, or change the state of a server. The calls
//! that can are all in `repair/writer.rs`.

use axum::http::{Method, StatusCode, header};
use chrono::{DateTime, Utc};
use serde::Serialize;
use shared::{
    jwt::BasePayload,
    models::{node::Node, server::Server},
    response::DisplayError,
};
use std::{collections::HashMap, sync::Arc, time::Duration};
use wings_api::{
    Algorithm, ServerState,
    client::{ApiHttpError, WingsClient},
};

const PAGE_SIZE: u64 = 500;
/// Files per request for hashes, which has to fit into a URL.
const MAX_HASHES: usize = 20;
const READ_PART: u64 = 32 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// The clocks of the panel and its nodes can differ a little.
const CLOCK_SKEW: i64 = 60;

pub fn display_error(message: impl Into<String>, status: StatusCode) -> anyhow::Error {
    DisplayError::new(message.into()).with_status(status).into()
}

/// Turns a failed call into a message that can be shown without exposing internals.
pub fn node_error(action: &str, error: ApiHttpError) -> anyhow::Error {
    tracing::warn!("a node could not {action}: {error:?}");

    display_error(
        match error {
            // Something in front of the node answered instead of it, not in a way worth quoting.
            ApiHttpError::Http(status, _) if status.as_u16() > 500 => {
                format!("The node could not {action} because it cannot be reached.")
            }
            ApiHttpError::Http(_, error) => {
                format!("The node could not {action}: {}.", error.error)
            }
            _ => format!("The node could not {action} because the connection to it failed."),
        },
        StatusCode::BAD_GATEWAY,
    )
}

/// A part of a file, together with what is known about the whole file.
pub struct Part {
    pub bytes: Vec<u8>,
    pub size: u64,
    pub modified: Option<DateTime<Utc>>,
}

pub struct FileInfo {
    pub name: String,
    pub is_file: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified: DateTime<Utc>,
}

impl From<wings_api::DirectoryEntry> for FileInfo {
    fn from(entry: wings_api::DirectoryEntry) -> Self {
        Self {
            name: entry.name.into(),
            is_file: entry.file,
            is_symlink: entry.symlink,
            size: entry.size,
            modified: entry.modified.to_utc(),
        }
    }
}

/// Read access to the files of one server.
#[derive(Clone)]
pub struct Files {
    state: shared::State,
    node: Arc<Node>,
    client: Arc<WingsClient>,
    server_uuid: uuid::Uuid,
}

impl Files {
    pub async fn open(state: &shared::State, server: &Server) -> Result<Self, anyhow::Error> {
        let node = server.node.fetch_cached(&state.database).await?;
        let client = node.api_client(&state.database).await?;

        Ok(Self {
            state: state.clone(),
            node: Arc::new(node),
            client: Arc::new(client),
            server_uuid: server.uuid,
        })
    }

    pub fn client(&self) -> &WingsClient {
        &self.client
    }

    pub fn server_uuid(&self) -> uuid::Uuid {
        self.server_uuid
    }

    pub async fn server_state(&self) -> Result<ServerState, anyhow::Error> {
        self.server().await.map(|server| server.state)
    }

    /// What the node knows about the server, including its locks, mounts, and disk usage.
    pub async fn server(&self) -> Result<wings_api::Server, anyhow::Error> {
        self.client
            .get_servers_server(self.server_uuid)
            .await
            .map_err(|error| node_error("report the state of the server", error))
    }

    /// Lists a folder. A folder that does not exist is empty.
    pub async fn list(&self, directory: &str) -> Result<Vec<FileInfo>, anyhow::Error> {
        let mut entries = Vec::new();

        for page in 1.. {
            let response = self
                .client
                .get_servers_server_files_list(
                    self.server_uuid,
                    &wings_api::servers_server_files_list::get::Query {
                        directory: Some(directory.into()),
                        per_page: Some(PAGE_SIZE),
                        page: Some(page),
                        ..Default::default()
                    },
                )
                .await;
            let response = match response {
                Ok(response) => response,
                Err(ApiHttpError::Http(StatusCode::NOT_FOUND, _)) => break,
                Err(error) => return Err(node_error("list the server's files", error)),
            };
            let is_last = response.entries.len() < PAGE_SIZE as usize;
            entries.extend(response.entries.into_iter().map(FileInfo::from));

            if is_last || entries.len() as u64 >= response.total {
                break;
            }
        }

        Ok(entries)
    }

    /// Looks up files and folders by their path, leaving out those that do not exist.
    pub async fn stat(&self, paths: &[String]) -> Result<Vec<FileInfo>, anyhow::Error> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }

        self.client
            .post_servers_server_files_stat(
                self.server_uuid,
                &wings_api::servers_server_files_stat::post::RequestBody {
                    root: "/".into(),
                    files: paths.iter().map(|path| path.as_str().into()).collect(),
                },
            )
            .await
            .map(|response| response.entries.into_iter().map(FileInfo::from).collect())
            .map_err(|error| node_error("check which files exist", error))
    }

    /// SHA-256 of each file, by path.
    pub async fn fingerprints(
        &self,
        paths: &[String],
    ) -> Result<HashMap<String, String>, anyhow::Error> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }

        self.client
            .get_servers_server_files_fingerprints(
                self.server_uuid,
                &wings_api::servers_server_files_fingerprints::get::Query {
                    algorithm: Some(Algorithm::Sha256),
                    files: Some(paths.iter().map(|path| path.as_str().into()).collect()),
                    ..Default::default()
                },
            )
            .await
            .map(|response| {
                response
                    .fingerprints
                    .into_iter()
                    .map(|(path, fingerprint)| (path.into(), fingerprint.into()))
                    .collect()
            })
            .map_err(|error| node_error("calculate the fingerprints of files", error))
    }

    pub async fn stat_one(&self, path: &str) -> Result<Option<FileInfo>, anyhow::Error> {
        Ok(self.stat(&[path.to_string()]).await?.into_iter().next())
    }

    /// SHA-256 of each file, or nothing for those that do not exist.
    ///
    /// The node leaves out files that it failed to read, so a missing hash alone proves nothing.
    pub async fn hashes(
        &self,
        paths: &[String],
    ) -> Result<HashMap<String, Option<String>>, anyhow::Error> {
        let mut found = HashMap::new();
        for part in paths.chunks(MAX_HASHES) {
            found.extend(self.fingerprints(part).await?);
        }

        let mut hashes = HashMap::new();
        for path in paths {
            let hash = found.remove(path);
            if hash.is_none() && self.stat_one(path).await?.is_some() {
                return Err(display_error(
                    format!("The node could not read {path}."),
                    StatusCode::BAD_GATEWAY,
                ));
            }
            hashes.insert(path.clone(), hash);
        }

        Ok(hashes)
    }

    /// Reads a whole file of any size up to `limit` in parts.
    pub async fn read_all(&self, path: &str, limit: u64) -> Result<Vec<u8>, anyhow::Error> {
        let gone = || {
            display_error(
                format!("{path} changed while it was read."),
                StatusCode::CONFLICT,
            )
        };

        let mut bytes = Vec::new();
        loop {
            let start = bytes.len() as u64;
            let part = self.read(path, start, READ_PART).await?.ok_or_else(gone)?;
            if part.size > limit {
                return Err(display_error(
                    format!("{path} is too large to be changed."),
                    StatusCode::PAYLOAD_TOO_LARGE,
                ));
            }
            bytes.reserve_exact(part.size.saturating_sub(start) as usize);
            bytes.extend(&part.bytes);
            if bytes.len() as u64 >= part.size {
                return Ok(bytes);
            }
            if part.bytes.is_empty() {
                return Err(gone());
            }
        }
    }

    /// Reads up to `length` raw bytes from `start`. Returns nothing if the file does not exist.
    ///
    /// Wings decompresses files when their contents are requested, so this uses a download.
    pub async fn read(
        &self,
        path: &str,
        start: u64,
        length: u64,
    ) -> Result<Option<Part>, anyhow::Error> {
        #[derive(Serialize)]
        struct DownloadJwt<'a> {
            #[serde(flatten)]
            base: BasePayload,
            file_path: String,
            ignored_files: &'a [&'a str],
            server_uuid: uuid::Uuid,
            unique_id: uuid::Uuid,
            file_name: Option<&'a str>,
        }

        if length == 0 {
            return Err(anyhow::anyhow!("a read needs a length"));
        }

        let failed = |detail: String| {
            tracing::warn!(server = %self.server_uuid, "failed to read {path}: {detail}");
            display_error(
                format!("The node could not read {path}."),
                StatusCode::BAD_GATEWAY,
            )
        };
        let request = async |issued_at| {
            let token = self
                .node
                .create_jwt(
                    &self.state.database,
                    &self.state.jwt,
                    &DownloadJwt {
                        base: BasePayload {
                            scope: "file-download".into(),
                            issuer: "panel".into(),
                            subject: None,
                            audience: Vec::new(),
                            expiration_time: Some(Utc::now().timestamp() + 300),
                            not_before: None,
                            issued_at: Some(issued_at),
                            jwt_id: uuid::Uuid::new_v4().to_string().into(),
                        },
                        file_path: format!("/{}", path.trim_start_matches('/')),
                        ignored_files: &[],
                        server_uuid: self.server_uuid,
                        unique_id: uuid::Uuid::new_v4(),
                        file_name: None,
                    },
                )
                .await?;

            self.client
                .request_raw(Method::GET, format!("/download/file?token={token}"))
                .header(
                    header::RANGE,
                    format!("bytes={start}-{}", start.saturating_add(length - 1)),
                )
                .timeout(REQUEST_TIMEOUT)
                .send()
                .await
                // The URL holds the token, which does not belong into a log.
                .map_err(|error| failed(error.without_url().to_string()))
        };
        let mut response = request(Utc::now().timestamp() - CLOCK_SKEW).await?;
        // Wings refuses tokens from before its own start, which this one is in its first minute.
        if response.status() == StatusCode::UNAUTHORIZED {
            response = request(Utc::now().timestamp()).await?;
        }

        let headers = response.headers();
        let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
        let total = text(header::CONTENT_RANGE)
            .and_then(|range| range.rsplit('/').next())
            .and_then(|total| total.parse().ok());
        let modified = text(header::LAST_MODIFIED)
            .and_then(|modified| DateTime::parse_from_rfc2822(modified).ok())
            .map(|modified| modified.to_utc());

        match (response.status(), total) {
            (StatusCode::NOT_FOUND, _) => Ok(None),
            // The file ends before `start`.
            (StatusCode::RANGE_NOT_SATISFIABLE, total) => Ok(Some(Part {
                bytes: Vec::new(),
                size: total.unwrap_or(0),
                modified,
            })),
            (StatusCode::PARTIAL_CONTENT, Some(size)) => {
                let expected = length.min(size.saturating_sub(start));
                let mut bytes = Vec::with_capacity(expected as usize);
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|error| failed(error.without_url().to_string()))?
                {
                    if (bytes.len() + chunk.len()) as u64 > expected {
                        return Err(failed("it sent more than was asked for".into()));
                    }
                    bytes.extend_from_slice(&chunk);
                }
                // A file that got shorter in the meantime must not look like a damaged one.
                if bytes.len() as u64 != expected {
                    return Err(failed(format!(
                        "it sent {} of {expected} bytes",
                        bytes.len()
                    )));
                }

                Ok(Some(Part {
                    bytes,
                    size,
                    modified,
                }))
            }
            (status, _) => Err(failed(format!("unexpected answer {status}"))),
        }
    }

    /// Reads a whole file, or returns nothing if it does not exist or is larger than `limit`.
    pub async fn read_small(
        &self,
        path: &str,
        limit: u64,
    ) -> Result<Option<Vec<u8>>, anyhow::Error> {
        Ok(self
            .read(path, 0, limit)
            .await?
            .filter(|part| part.size <= limit)
            .map(|part| part.bytes))
    }
}
