use shared::{
    State,
    extensions::{
        ConstructedExtension, Extension, ExtensionRouteBuilder, distr::MetadataToml,
        settings::ExtensionSettingsDeserializer,
    },
};
use std::sync::Arc;

mod anvil;
mod inspect;
mod logs;
mod monitor;
mod node;
mod preview;
mod regeneration;
mod repair;
mod report;
mod routes;
mod scan;
mod settings;
mod store;
mod verdict;
mod worlds;

const PACKAGE_NAME: &str = "dev.hungernet.chunkmanager";

#[derive(Default)]
pub struct ExtensionStruct;

#[async_trait::async_trait]
impl Extension for ExtensionStruct {
    async fn initialize_router(
        &mut self,
        _state: State,
        builder: ExtensionRouteBuilder,
    ) -> ExtensionRouteBuilder {
        builder.add_admin_api_router(|router| {
            router.nest(&format!("/extensions/{PACKAGE_NAME}"), routes::router())
        })
    }

    async fn initialize_background_tasks(
        &mut self,
        _state: State,
        builder: shared::extensions::background_tasks::BackgroundTaskBuilder,
    ) -> shared::extensions::background_tasks::BackgroundTaskBuilder {
        builder
            .add_task("chunk_manager_monitor", |state| async move {
                monitor::run(state).await
            })
            .await;
        builder
            .add_task("chunk_manager_clean_up", |state| async move {
                monitor::clean_up(state).await
            })
            .await;

        builder
    }

    async fn settings_deserializer(&self, _state: State) -> ExtensionSettingsDeserializer {
        Arc::new(settings::ChunkManagerSettingsDeserializer)
    }
}

pub fn list() -> Vec<ConstructedExtension> {
    vec![ConstructedExtension {
        metadata_toml: MetadataToml {
            package_name: PACKAGE_NAME.into(),
            name: "Chunk Manager".into(),
            panel_version: semver::VersionReq::parse(">=1.2.11")
                .expect("the panel version requirement is valid"),
            license_text: None,
        },
        package_name: PACKAGE_NAME,
        description: "Finds, inspects, deletes, and restores Minecraft chunks.",
        authors: &["HungerNet"],
        version: semver::Version::parse(env!("CARGO_PKG_VERSION"))
            .expect("the package version is valid"),
        extension: Arc::new(ExtensionStruct),
    }]
}
