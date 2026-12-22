//! Turns evidence into advice. An error in a log is never enough to call a chunk damaged.

use crate::{
    anvil::{chunk::ChunkData, region::Fault},
    logs::classify::Family,
};
use serde::{Deserialize, Serialize, Serializer};

/// Chunks with the same error from which on it is unlikely to be about a single chunk's data.
const WIDESPREAD: i64 = 3;
const TICKS_PER_MINUTE: i64 = 20 * 60;

/// Which files a chunk is spread over.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Storage {
    Region,
    Entities,
    Poi,
}

impl Storage {
    pub const ALL: [Self; 3] = [Self::Region, Self::Entities, Self::Poi];

    pub fn folder(self) -> &'static str {
        match self {
            Self::Region => "region",
            Self::Entities => "entities",
            Self::Poi => "poi",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Region => "terrain",
            Self::Entities => "entity",
            Self::Poi => "point of interest",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Content {
    /// Nothing is stored for this chunk.
    Absent,
    Healthy {
        data: ChunkData,
    },
    Faulty {
        #[serde(flatten, serialize_with = "with_message")]
        fault: Fault,
        data: Option<ChunkData>,
    },
    /// Stored in a way that this extension does not understand, so it cannot be judged.
    Unsupported {
        reason: String,
    },
}

/// Adds the text for the interface to a fault.
fn with_message<S: Serializer>(fault: &Fault, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct WithMessage<'a> {
        fault: &'a Fault,
        message: String,
    }

    WithMessage {
        fault,
        message: fault.sentence(),
    }
    .serialize(serializer)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Verdict {
    NotOnDisk,
    GenerationFailed,
    ModRelated,
    Corrupted,
    Healthy,
    Unsupported,
}

/// What is known from logs about errors of one kind that concern the chunk.
#[derive(Clone, Debug)]
pub struct KnownError {
    pub family: Family,
    pub has_suspects: bool,
    /// Chunks of the server with the same error, including this one.
    pub chunks: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Assessment {
    pub verdict: Verdict,
    pub summary: String,
    pub evidence: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn assess(contents: &[(Storage, Content)], errors: &[KnownError]) -> Assessment {
    let content = |storage| {
        contents
            .iter()
            .find(|(candidate, _)| *candidate == storage)
            .map(|(_, content)| content)
    };
    let region = content(Storage::Region).unwrap_or(&Content::Absent);
    let has_error =
        |families: &[Family]| errors.iter().any(|error| families.contains(&error.family));
    // Full disks fail for every chunk, and an unknown error may not be about the chunk at all.
    let widespread = errors
        .iter()
        .filter(|error| !matches!(error.family, Family::Save | Family::Scan | Family::Unknown))
        .map(|error| error.chunks)
        .max()
        .unwrap_or_default();
    let is_generation_error = has_error(&[Family::Generation]);
    let is_mod_error = errors.iter().any(|error| {
        error.has_suspects && matches!(error.family, Family::Load | Family::Generation)
    });

    let mut evidence = Vec::new();
    for (storage, content) in contents {
        match content {
            Content::Faulty { fault, .. } => {
                evidence.push(format!("Its {} data is damaged: {fault}.", storage.label()));
            }
            Content::Unsupported { reason } => {
                evidence.push(format!(
                    "Its {} data cannot be judged: {reason}.",
                    storage.label()
                ));
            }
            Content::Absent if *storage == Storage::Region => {
                evidence.push("No terrain is stored for it.".into());
            }
            Content::Healthy { data } if *storage == Storage::Region => {
                evidence.push("Its terrain data can be read completely.".into());
                if data.is_complete == Some(false) {
                    evidence.push(format!(
                        "Its generation stopped at the step \"{}\".",
                        data.status.as_deref().unwrap_or("unknown")
                    ));
                }
            }
            _ => {}
        }
    }
    if is_generation_error {
        evidence.push("The log has generation errors for it.".into());
    }
    if has_error(&[Family::Read, Family::Content]) {
        evidence.push("The log has errors about reading its stored data.".into());
    }
    if has_error(&[Family::Rewritten]) {
        evidence.push(
            "The server reported that it dropped or rewrote stored data by itself, so the damage \
            may already be gone from the disk."
                .into(),
        );
    }
    if has_error(&[Family::Save]) {
        evidence
            .push("The log has errors about saving it, so its latest state may be missing.".into());
    }
    if has_error(&[Family::Unknown]) {
        evidence.push(
            "The log has other errors that mention it. They do not say what is wrong.".into(),
        );
    }
    if widespread >= WIDESPREAD {
        evidence.push(format!("The same error affects {widespread} chunks."));
    }

    let is_faulty = contents
        .iter()
        .any(|(_, content)| matches!(content, Content::Faulty { .. }));
    let is_unsupported = contents
        .iter()
        .any(|(_, content)| matches!(content, Content::Unsupported { .. }));
    let is_unfinished = matches!(
        region,
        Content::Healthy { data } if data.is_complete == Some(false)
    );

    let (verdict, summary) = if is_faulty {
        (
            Verdict::Corrupted,
            "Stored data of this chunk is damaged. Look for it in a backup first, because deleting \
            it loses whatever was built there.",
        )
    } else if is_unsupported {
        (
            Verdict::Unsupported,
            "This chunk is stored in a way that Chunk Manager does not understand, so it says \
            nothing about its health.",
        )
    } else if is_generation_error && (is_unfinished || *region == Content::Absent) {
        (
            Verdict::GenerationFailed,
            "The server fails to generate this chunk. Deleting it will probably not help, because \
            the same code runs again. Look at the error.",
        )
    } else if *region == Content::Absent {
        (
            Verdict::NotOnDisk,
            "This chunk was never saved, or was already removed. There is nothing to delete, and \
            Minecraft generates it on the next visit.",
        )
    } else if is_generation_error || is_mod_error || widespread >= WIDESPREAD {
        (
            Verdict::ModRelated,
            "The stored data is fine, so the error most likely comes from a mod, plugin, or \
            datapack. Deleting the chunk would lose its content without fixing the cause.",
        )
    } else {
        (
            Verdict::Healthy,
            "Nothing is wrong with the stored data. Do not delete this chunk because of an error.",
        )
    };

    Assessment {
        verdict,
        summary: summary.into(),
        evidence,
        warnings: value_warnings(region, content(Storage::Entities)),
    }
}

/// What would be lost with the chunk.
fn value_warnings(region: &Content, entities: Option<&Content>) -> Vec<String> {
    let data = match region {
        Content::Absent => return Vec::new(),
        Content::Healthy { data }
        | Content::Faulty {
            data: Some(data), ..
        } => data,
        Content::Faulty { data: None, .. } | Content::Unsupported { .. } => {
            return vec!["Its content cannot be read, so it is unknown what would be lost.".into()];
        }
    };

    let mut warnings = Vec::new();
    if let Some(ticks) = data.inhabited_ticks
        && ticks >= TICKS_PER_MINUTE
    {
        let minutes = ticks / TICKS_PER_MINUTE;
        warnings.push(match minutes {
            1 => "Players spent about a minute near it.".to_string(),
            2..120 => format!("Players spent about {minutes} minutes near it."),
            _ => format!("Players spent about {} hours near it.", minutes / 60),
        });
    }
    if let Some(tally) = &data.block_entities
        && tally.total > 0
    {
        warnings.push(match tally.total {
            1 => "It has 1 block with content, such as a chest, sign, or machine.".to_string(),
            total => {
                format!("It has {total} blocks with content, such as chests, signs, or machines.")
            }
        });
    }
    let entities = data.entities.as_ref().or(match entities {
        Some(Content::Healthy { data }) => data.entities.as_ref(),
        _ => None,
    });
    if let Some(tally) = entities
        && tally.total > 0
    {
        warnings.push(match tally.total {
            1 => "It has 1 entity.".to_string(),
            total => format!("It has {total} entities."),
        });
    }

    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy(status: &str) -> Content {
        Content::Healthy {
            data: ChunkData {
                status: Some(status.into()),
                is_complete: Some(status == "full"),
                ..Default::default()
            },
        }
    }

    fn faulty() -> Content {
        Content::Faulty {
            fault: Fault::NoData,
            data: None,
        }
    }

    fn error(family: Family) -> KnownError {
        KnownError {
            family,
            has_suspects: false,
            chunks: 1,
        }
    }

    fn verdict(region: Content, errors: &[KnownError]) -> Verdict {
        assess(&[(Storage::Region, region)], errors).verdict
    }

    #[test]
    fn errors_alone_never_mean_corruption() {
        for family in [
            Family::Load,
            Family::Read,
            Family::Content,
            Family::Save,
            Family::Generation,
            Family::Rewritten,
            Family::Unknown,
            Family::Scan,
        ] {
            for content in [Content::Absent, healthy("full"), healthy("features")] {
                assert_ne!(
                    verdict(content, &[error(family)]),
                    Verdict::Corrupted,
                    "{family:?}"
                );
            }
        }
    }

    #[test]
    fn judges_by_what_is_stored() {
        assert_eq!(verdict(Content::Absent, &[]), Verdict::NotOnDisk);
        assert_eq!(
            verdict(Content::Absent, &[error(Family::Load)]),
            Verdict::NotOnDisk
        );
        assert_eq!(
            verdict(Content::Absent, &[error(Family::Generation)]),
            Verdict::GenerationFailed
        );
        assert_eq!(
            verdict(healthy("features"), &[error(Family::Generation)]),
            Verdict::GenerationFailed
        );
        assert_eq!(verdict(healthy("full"), &[]), Verdict::Healthy);
        assert_eq!(
            verdict(healthy("full"), &[error(Family::Generation)]),
            Verdict::ModRelated
        );
        assert_eq!(verdict(faulty(), &[]), Verdict::Corrupted);
        assert_eq!(
            verdict(
                Content::Unsupported {
                    reason: String::new()
                },
                &[error(Family::Read)]
            ),
            Verdict::Unsupported
        );
    }

    #[test]
    fn mod_hints_and_repeated_errors_point_away_from_the_chunk() {
        let with_suspects = KnownError {
            has_suspects: true,
            ..error(Family::Load)
        };
        let unknown = KnownError {
            has_suspects: true,
            chunks: 40,
            ..error(Family::Unknown)
        };
        let widespread = KnownError {
            chunks: 40,
            ..error(Family::Load)
        };
        let full_disk = KnownError {
            chunks: 40,
            ..error(Family::Save)
        };
        assert_eq!(
            verdict(healthy("full"), &[with_suspects]),
            Verdict::ModRelated
        );
        assert_eq!(verdict(healthy("full"), &[widespread]), Verdict::ModRelated);
        for unrelated in [full_disk, unknown] {
            assert_eq!(verdict(healthy("full"), &[unrelated]), Verdict::Healthy);
        }
    }

    #[test]
    fn damaged_entities_count_even_when_the_terrain_is_fine() {
        let contents = [
            (Storage::Region, healthy("full")),
            (Storage::Entities, faulty()),
        ];
        assert_eq!(assess(&contents, &[]).verdict, Verdict::Corrupted);
    }

    #[test]
    fn unknown_content_is_not_called_worthless() {
        assert_eq!(
            assess(&[(Storage::Region, faulty())], &[]).warnings.len(),
            1
        );
        assert!(
            assess(&[(Storage::Region, Content::Absent)], &[])
                .warnings
                .is_empty()
        );
    }
}
