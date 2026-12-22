//! Finds worlds and the folders of their dimensions, by looking at what is there instead of at the
//! Minecraft version.

use crate::{
    logs::classify::{Dimension, Place},
    node::Files,
};
use chrono::{DateTime, Utc};
use futures_util::future::try_join_all;
use serde::Serialize;

const MAX_PROPERTIES: u64 = 256 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct Folder {
    pub dimension: Dimension,
    /// Relative to the server's files, without a slash at either end.
    pub path: String,
    /// Last change of any of its region files. Only known when it had to be compared.
    pub modified: Option<DateTime<Utc>>,
    /// Whether this is the folder in use, if a dimension has several.
    pub is_active: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct World {
    pub name: String,
    pub is_main: bool,
    pub folders: Vec<Folder>,
}

impl World {
    pub fn folders(&self, dimension: Dimension) -> impl Iterator<Item = &Folder> {
        self.folders
            .iter()
            .filter(move |folder| folder.dimension == dimension)
    }
}

/// Every place where some version of a server keeps the chunks of a dimension.
fn candidates(world: &str) -> Vec<(Dimension, String)> {
    vec![
        (Dimension::Overworld, world.to_string()),
        (
            Dimension::Overworld,
            format!("{world}/dimensions/minecraft/overworld"),
        ),
        (Dimension::Nether, format!("{world}/DIM-1")),
        (
            Dimension::Nether,
            format!("{world}/dimensions/minecraft/the_nether"),
        ),
        // Bukkit and its forks used to keep every dimension in a world folder of its own.
        (Dimension::Nether, format!("{world}_nether/DIM-1")),
        (Dimension::End, format!("{world}/DIM1")),
        (
            Dimension::End,
            format!("{world}/dimensions/minecraft/the_end"),
        ),
        (Dimension::End, format!("{world}_the_end/DIM1")),
    ]
}

/// Cleans up the name of a world folder, or refuses it if it could lead anywhere else.
pub fn clean_name(name: &str) -> Option<String> {
    let name = name.trim().trim_start_matches("./").trim_end_matches('/');
    let is_safe = !name.is_empty()
        && name.len() <= 200
        && !name.contains(['\\', '\0', '\n', '\r'])
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");

    is_safe.then(|| name.to_string())
}

fn level_name(properties: &str) -> Option<String> {
    properties
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("level-name"))
        .filter_map(|rest| rest.trim_start().strip_prefix(['=', ':']))
        // Properties files escape spaces and a few other characters.
        .find_map(|value| clean_name(&value.replace('\\', "")))
}

pub async fn main_world(files: &Files) -> Result<String, anyhow::Error> {
    let properties = files
        .read_small("server.properties", MAX_PROPERTIES)
        .await?
        .unwrap_or_default();

    Ok(level_name(&String::from_utf8_lossy(&properties)).unwrap_or_else(|| "world".into()))
}

pub async fn is_world(files: &Files, name: &str) -> Result<bool, anyhow::Error> {
    Ok(!files.stat(&[format!("{name}/level.dat")]).await?.is_empty())
}

pub async fn discover(files: &Files, extra: &[String]) -> Result<Vec<World>, anyhow::Error> {
    let main = main_world(files).await?;
    let mut names = vec![main];
    for name in extra.iter().filter_map(|name| clean_name(name)) {
        if !names.contains(&name) {
            names.push(name);
        }
    }

    try_join_all(
        names
            .into_iter()
            .enumerate()
            .map(|(index, name)| async move {
                Ok(World {
                    folders: find_folders(files, &name).await?,
                    is_main: index == 0,
                    name,
                })
            }),
    )
    .await
}

async fn find_folders(files: &Files, world: &str) -> Result<Vec<Folder>, anyhow::Error> {
    let candidates = candidates(world);
    // Each is looked up by itself, because the answer does not say which path an entry belongs to.
    let found = try_join_all(candidates.iter().map(|(_, path)| {
        let path = [format!("{path}/region")];
        async move { files.stat(&path).await }
    }))
    .await?;
    let mut folders: Vec<Folder> = candidates
        .into_iter()
        .zip(found)
        .filter(|(_, found)| found.iter().any(|entry| !entry.is_file))
        .map(|((dimension, path), _)| Folder {
            dimension,
            path,
            modified: None,
            is_active: true,
        })
        .collect();

    for dimension in Dimension::ALL {
        if folders
            .iter()
            .filter(|folder| folder.dimension == dimension)
            .count()
            < 2
        {
            continue;
        }
        for folder in folders
            .iter_mut()
            .filter(|folder| folder.dimension == dimension)
        {
            folder.modified = files
                .list(&format!("{}/region", folder.path))
                .await?
                .iter()
                .filter(|file| file.is_file)
                .map(|file| file.modified)
                .max();
        }
        let newest = folders
            .iter()
            .filter(|folder| folder.dimension == dimension)
            .max_by_key(|folder| folder.modified)
            .map(|folder| folder.path.clone());
        for folder in folders
            .iter_mut()
            .filter(|folder| folder.dimension == dimension)
        {
            folder.is_active = Some(&folder.path) == newest.as_ref();
        }
    }

    Ok(folders)
}

/// The world and dimension that a log message is about, or nothing if it is out of scope.
///
/// `worlds` are the names of the server's worlds, starting with the main one.
pub fn resolve(place: &Place, worlds: &[String]) -> Option<(Option<String>, Option<Dimension>)> {
    let main = worlds.first().cloned();
    match place {
        Place::Custom => None,
        // Only Bukkit servers have several worlds, and those name them.
        Place::Known(dimension) => Some((main, Some(*dimension))),
        Place::World(name) => Some(
            worlds
                .iter()
                .find_map(|world| {
                    let folder = world.rsplit('/').next().unwrap_or(world);
                    let dimension = match name.strip_prefix(folder)? {
                        "" => Dimension::Overworld,
                        "_nether" => Dimension::Nether,
                        "_the_end" => Dimension::End,
                        _ => return None,
                    };
                    Some((Some(world.clone()), Some(dimension)))
                })
                .unwrap_or((None, None)),
        ),
        Place::Unknown if worlds.len() == 1 => Some((main, None)),
        Place::Unknown => Some((None, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_world_name() {
        assert_eq!(
            level_name("#comment\nlevel-seed=1\nlevel-name=my world\r\n").as_deref(),
            Some("my world")
        );
        assert_eq!(
            level_name("level-name = worlds/main/").as_deref(),
            Some("worlds/main")
        );
        assert_eq!(level_name("level-name=\nlevel-type=x"), None);
        assert_eq!(level_name("level-name=../other"), None);
    }

    #[test]
    fn refuses_names_that_leave_the_server() {
        for name in [
            "", "/", "..", "a/../b", "/etc", "a//b", "a/./b", "a\0b", "a\\b",
        ] {
            assert_eq!(clean_name(name), None, "{name:?}");
        }
        assert_eq!(clean_name("./world/").as_deref(), Some("world"));
    }

    #[test]
    fn matches_messages_to_worlds() {
        let worlds = ["world".to_string(), "lobby".to_string()];
        let world = |name: &str| Place::World(name.into());
        for (place, expected) in [
            (world("world"), (Some("world"), Some(Dimension::Overworld))),
            (
                world("lobby_nether"),
                (Some("lobby"), Some(Dimension::Nether)),
            ),
            (
                world("world_the_end"),
                (Some("world"), Some(Dimension::End)),
            ),
            (world("border"), (None, None)),
            (
                Place::Known(Dimension::End),
                (Some("world"), Some(Dimension::End)),
            ),
            (Place::Unknown, (None, None)),
        ] {
            let (name, dimension) = resolve(&place, &worlds).unwrap();
            assert_eq!((name.as_deref(), dimension), expected, "{place:?}");
        }
        assert_eq!(resolve(&Place::Custom, &worlds), None);
        assert_eq!(
            resolve(&Place::Unknown, &worlds[..1]),
            Some((Some("world".into()), None))
        );
    }
}
