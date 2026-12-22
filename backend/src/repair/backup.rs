//! The second copy of each backup, in the panel's own storage.
//!
//! The panel never serves files from `privatedata`. A bucket can still be public by its own
//! settings, which is why the names of the files cannot be guessed.

use crate::{PACKAGE_NAME, node::display_error};
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use axum::http::StatusCode;
use shared::settings::StorageDriver;
use std::path::Path;
use tokio::io::AsyncReadExt;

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

/// Reads a copy back. The panel can only store files, so this asks its storage directly.
pub async fn read(
    state: &shared::State,
    operation: uuid::Uuid,
    index: usize,
    limit: u64,
) -> Result<Vec<u8>, anyhow::Error> {
    let path = path(operation, index);
    let driver = state.settings.get().await?.storage_driver.clone();

    match driver {
        StorageDriver::Filesystem { path: base } => {
            let file = tokio::fs::File::open(Path::new(base.as_str()).join(path)).await?;
            let mut content = Vec::new();
            file.take(limit).read_to_end(&mut content).await?;
            Ok(content)
        }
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
                    access_key,
                    secret_key,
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
            let mut content = Vec::new();
            object
                .body
                .into_async_read()
                .take(limit)
                .read_to_end(&mut content)
                .await?;
            Ok(content)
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
