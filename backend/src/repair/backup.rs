//! The second copy of each backup, in the panel's own storage.
//!
//! The panel never serves files from `privatedata`. A bucket can still be public by its own
//! settings, which is why the names of the files cannot be guessed.

use crate::{PACKAGE_NAME, node::display_error};
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use axum::http::StatusCode;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use shared::settings::StorageDriver;
use std::path::Path;
use tokio::io::{AsyncRead, AsyncReadExt};

fn path(operation: uuid::Uuid, index: usize) -> String {
    format!("privatedata/extensions/{PACKAGE_NAME}/{operation}/{index}.bin")
}

pub async fn store(
    state: &shared::State,
    operation: uuid::Uuid,
    index: usize,
    content: &[u8],
) -> Result<(), anyhow::Error> {
    state
        .storage
        .store(path(operation, index), content, "application/octet-stream")
        .await
        .map_err(|error| {
            tracing::warn!(operation = %operation, "failed to store a backup: {error:?}");
            display_error(
                "The panel could not store its copy of the backup.",
                StatusCode::INTERNAL_SERVER_ERROR,
            )
        })?;

    Ok(())
}

/// Opens a copy. The panel can only store files, so this asks its storage directly.
async fn open(
    state: &shared::State,
    operation: uuid::Uuid,
    index: usize,
) -> Result<Box<dyn AsyncRead + Send + Unpin>, anyhow::Error> {
    let path = path(operation, index);
    let driver = state.settings.get().await?.storage_driver.clone();

    match driver {
        StorageDriver::Filesystem { path: base } => Ok(Box::new(
            tokio::fs::File::open(Path::new(base.as_str()).join(path)).await?,
        )),
        StorageDriver::S3 {
            access_key,
            secret_key,
            bucket,
            region,
            endpoint,
            path_style,
            ..
        } => {
            let config = aws_sdk_s3::Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .credentials_provider(Credentials::new(
                    plain(&access_key)?,
                    plain(&secret_key)?,
                    None,
                    None,
                    "chunk-manager",
                ))
                .region(Region::new(region.to_string()))
                .endpoint_url(endpoint)
                .force_path_style(path_style)
                .build();
            let object = aws_sdk_s3::Client::from_conf(config)
                .get_object()
                .bucket(bucket)
                .key(path)
                .send()
                .await?;
            Ok(Box::new(object.body.into_async_read()))
        }
    }
}

/// The text of a key. Panel 1.2 has it as a string and panel 1.3 in a type of its own, and both
/// serialize to the same.
fn plain(key: &impl Serialize) -> Result<String, anyhow::Error> {
    match serde_json::to_value(key)? {
        Value::String(key) => Ok(key),
        _ => anyhow::bail!("the panel's storage has a key of an unknown kind"),
    }
}

pub async fn read(
    state: &shared::State,
    operation: uuid::Uuid,
    index: usize,
    limit: u64,
) -> Result<Vec<u8>, anyhow::Error> {
    let mut content = Vec::new();
    open(state, operation, index)
        .await?
        .take(limit)
        .read_to_end(&mut content)
        .await?;

    Ok(content)
}

/// SHA-256 of a copy, without holding all of it in memory.
pub async fn hash(
    state: &shared::State,
    operation: uuid::Uuid,
    index: usize,
) -> Result<String, anyhow::Error> {
    let mut copy = open(state, operation, index).await?;
    let mut digest = Sha256::new();
    let mut part = vec![0; 256 * 1024];
    loop {
        match copy.read(&mut part).await? {
            0 => return Ok(hex::encode(digest.finalize())),
            length => digest.update(&part[..length]),
        }
    }
}

pub async fn delete(
    state: &shared::State,
    operation: uuid::Uuid,
    files: usize,
) -> Result<(), anyhow::Error> {
    for index in 0..files {
        state.storage.remove(Some(path(operation, index))).await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_keys_of_every_panel() {
        assert_eq!(plain(&"key").unwrap(), "key");
        assert!(plain(&true).is_err());
    }
}
