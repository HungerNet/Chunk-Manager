use serde::{Deserialize, Serialize};
use shared::extensions::settings::{
    ExtensionSettings, SettingsDeserializeExt,
    SettingsDeserializer as ExtensionSettingsValueDeserializer, SettingsSerializeExt,
    SettingsSerializer,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct ChunkManagerSettings {
    /// Seconds between two looks at the logs of a monitored server.
    pub check_interval: u32,
    /// Days until resolved problems are removed.
    pub keep_resolved_days: u32,
    /// Region files that a scan reads at the same time.
    pub parallel_reads: u32,
    /// Largest decompressed chunk in MiB, so that a damaged one cannot fill the panel's memory.
    pub max_chunk_size: u32,
}

impl Default for ChunkManagerSettings {
    fn default() -> Self {
        Self {
            check_interval: 60,
            keep_resolved_days: 90,
            parallel_reads: 4,
            max_chunk_size: 64,
        }
    }
}

impl ChunkManagerSettings {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(15..=3600).contains(&self.check_interval) {
            return Err("the check interval must be between 15 and 3600 seconds");
        }
        if !(1..=3650).contains(&self.keep_resolved_days) {
            return Err("resolved problems must be kept for 1 to 3650 days");
        }
        if !(1..=16).contains(&self.parallel_reads) {
            return Err("a scan must read between 1 and 16 files at the same time");
        }
        if !(8..=256).contains(&self.max_chunk_size) {
            return Err("the largest chunk size must be between 8 and 256 MiB");
        }

        Ok(())
    }

    pub fn max_chunk_bytes(&self) -> usize {
        self.max_chunk_size as usize * 1024 * 1024
    }
}

pub async fn load(state: &shared::State) -> Result<ChunkManagerSettings, anyhow::Error> {
    let settings = state.settings.get().await?;

    Ok(*settings.get_extension_settings::<ChunkManagerSettings>(crate::PACKAGE_NAME)?)
}

#[async_trait::async_trait]
impl SettingsSerializeExt for ChunkManagerSettings {
    async fn serialize(
        &self,
        serializer: SettingsSerializer,
    ) -> Result<SettingsSerializer, anyhow::Error> {
        Ok(serializer.write_serde_setting("config", self)?)
    }
}

#[derive(Default)]
pub struct ChunkManagerSettingsDeserializer;

#[async_trait::async_trait]
impl SettingsDeserializeExt for ChunkManagerSettingsDeserializer {
    async fn deserialize_boxed(
        &self,
        deserializer: ExtensionSettingsValueDeserializer<'_>,
    ) -> Result<ExtensionSettings, anyhow::Error> {
        // The panel skips an extension whose settings fail to load, so fall back to the defaults.
        let settings = deserializer
            .read_raw_setting("config")
            .and_then(|raw| {
                serde_json::from_str::<ChunkManagerSettings>(raw)
                    .inspect_err(|error| {
                        tracing::error!("stored Chunk Manager settings are unreadable: {error}")
                    })
                    .ok()
            })
            .filter(|settings| settings.validate().is_ok())
            .unwrap_or_default();

        Ok(Box::new(settings))
    }
}
