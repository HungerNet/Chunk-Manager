# Chunk Manager for Calagopus

This extension lets superusers find out what is wrong with a Minecraft chunk before anyone deletes it. It collects errors about chunks from server logs, looks at what is really stored for them, and says whether the data is damaged or whether the error comes from somewhere else, such as a mod.

This release only reads. It cannot delete, repair, or regenerate chunks, and it never writes to a server or changes its power state.

## What it does

- Watches the logs, crash reports, and chunk reports of the servers you choose, and groups errors by their cause. Older logs are only read when you ask for it.
- Inspects a chunk by its chunk or block coordinates: its terrain, entities, and points of interest, how far it was generated, what is in it, and how long players spent there.
- Explains its result and lists the evidence. An error in a log is never enough to call a chunk damaged.
- Scans a dimension for damage. A quick scan checks the index of each region file, and a thorough one unpacks every chunk.
- Shows exactly which files and entries deleting chunks would touch, with fingerprints and warnings about what would be lost.
- Writes an issue report for the author of a mod, without IP addresses, paths, and names of known players.

## Results

| Result | Meaning |
|---|---|
| Suspected corruption | Stored data cannot be read or belongs to another chunk |
| Generation failed | Generation stops with an error. Deleting the chunk would most likely fail again |
| Likely a mod | The stored data is fine, and the error points to a mod, plugin, or datapack |
| Not on disk | Nothing is stored, so there is nothing to delete |
| Healthy | Nothing is wrong with the stored data |
| Not supported | The data is stored in a way that only a certain mod can read |

## Compatibility

It goes by the format of the files instead of the version of the game, so it is meant for every version of Minecraft that uses region files (`.mca`, since 1.2.1), with any mod loader or server software. Files written by Minecraft 26.4.1 were checked; files from 1.7.10 and older were not. Worlds that a mod stores in another format, such as `.linear`, are recognized but not judged. Only the Overworld, Nether, and End are covered.

## Limits

- **Logs do not tell everything.** Mods can hide errors, and many messages do not name the dimension. Such problems are listed with an unknown dimension instead of a guess.
- **Running servers.** The newest changes of a running server may only be in its memory. Damage is checked twice before it is reported, because a file can be in the middle of being saved.
- **Self-repair.** Minecraft and Paper can replace damaged chunks by themselves, so damage may be gone from the disk before anyone looks.
- **Results are judgements.** Read the evidence, and look for a backup before you delete anything by other means.

## Access

Every route requires a superuser who is signed in to the panel. API keys, administrators with a role, and sessions that impersonate another user are refused, even for reading.

## Settings

The extension's card on the admin extensions page has the time between log checks, how long resolved problems are kept, how many files a scan reads at a time, and the largest chunk to unpack.

## Package and install

The repository root is the extension archive root. Package `Metadata.toml`, `LICENSE`, `backend/`, `frontend/`, and `migrations/` into a `.c7s.zip` archive with those paths at the archive root, then install it through the Calagopus extension manager. The target panel must satisfy the version requirement in `Metadata.toml` and support extension management.

On pushes to `main`, the GitHub Actions release workflow reads `version.yaml`. With `run: true` it increments the version, builds the archive with the matching backend crate version, commits the new `version.yaml`, and attaches the `.c7s.zip` package to the GitHub release. With `run: false` it does nothing.
