# PLAN: Chunk Manager for Calagopus

A panel extension that lets superusers find, inspect and safely repair individual Minecraft
chunks.

All three releases are implemented. The [status log](#15-status-log) shows what was checked, and
[§14](#14-open-points) what was not.

Contents

1. [Name](#1-name)
2. [Decisions](#2-decisions)
3. [Safety rules](#3-safety-rules)
4. [Architecture](#4-architecture)
5. [Version support](#5-version-support)
6. [Worlds and dimensions](#6-worlds-and-dimensions)
7. [Error detection](#7-error-detection)
8. [Inspection and verdicts](#8-inspection-and-verdicts)
9. [Release 1: read-only](#9-release-1-read-only)
10. [Release 2: deletion, backup and restore](#10-release-2-deletion-backup-and-restore)
11. [Release 3: regeneration and Server Experiments](#11-release-3-regeneration-and-server-experiments)
12. [Test plan](#12-test-plan)
13. [Risks and limits](#13-risks-and-limits)
14. [Open points](#14-open-points)
15. [Status log](#15-status-log)

---

## 1. Name

| Name | Package id | For | Against |
|---|---|---|---|
| **Chunk Manager** (chosen) | `dev.hungernet.chunkmanager` | Matches the repository and the plain naming of Server Experiments and Audit Manager; covers inspection, repair and restore | Generic |
| Chunk Repair | `dev.hungernet.chunkrepair` | Says why you open it | Oversells release 1, which repairs nothing |
| World Repair | `dev.hungernet.worldrepair` | Leaves room for more than chunks | Suggests that it can fix a whole world |

The id is part of the settings key, route URLs and storage paths, so it must not change after the
first release. Tables are prefixed `chunk_manager_`.

## 2. Decisions

| Topic | Decision |
|---|---|
| Minecraft versions and mods | No version or mod list is built in. Behaviour follows what is found on disk and in the logs. |
| Dimensions | Overworld, Nether and End only. Other dimensions are neither listed nor changed. |
| Where it runs | Entirely in the panel extension, through the existing Wings API. No helper process and no Wings changes. |
| Access | Superusers signed in with a session, for every page and route, including the read-only ones. |
| Start lock during repairs | Temporary suspension. |
| Backups | Two copies: on the server volume and in the panel's private storage. |
| Order | Read-only first, then deletion with backup and restore, then guided regeneration. |

## 3. Safety rules

These hold in every release. A change that breaks one of them is a bug.

1. Nothing is ever deleted, repaired or regenerated automatically, or as a side effect.
2. A region file is never deleted. Only the entries of the selected chunks change.
3. World files only change while the server is confirmed offline and locked against starting.
4. Nothing changes before both backups exist and their SHA-256 has been verified.
5. Every change starts from a preview, needs typed confirmation, and stops if any file differs from
   the preview.
6. Every other chunk in an edited file must be proven byte-identical before the file is swapped in.
7. An error in a log is never treated as proof of corruption, or as proof that the chunk was saved.
8. Anything not understood is reported as "unsupported". It is never called corrupt or changed.
9. The extension never starts a server, and never sends it a command.

Reading and changing are kept apart in the code: only `repair/writer.rs` contains calls that write,
rename, delete or suspend, and it can only write to and delete from `.chunk-manager/<operation>`.
World files are only ever renamed. Nothing contains a call that changes power or uses the console.

## 4. Architecture

```
Panel frontend                Panel backend (extension)                       Node
──────────────                ─────────────────────────                       ────
Problems page  ──────────►  routes.rs ── superuser session only
Server tab                    ├ inspect.rs   verdicts and evidence
Inspect / scan / preview      ├ logs/        patterns, attribution, grouping
                              ├ anvil/       region header, payload, NBT      Wings API
                              ├ worlds.rs    world and layout discovery       ├ files/list, stat
                              ├ monitor.rs, scan.rs              ──────────►  ├ files/fingerprints
                              ├ node.rs      all Wings calls                  │
                              └ PostgreSQL   problems, scans                  └ download/file (Range)
```

`anvil/` and `logs/` are pure code without panel types, so they can be tested without a panel.

**Reading region files.** `files/contents` decompresses anything it recognizes as compressed, which
is wrong for raw data. All binary reads use `/download/file` with a signed, single-use
`file-download` token, as the panel's own downloads do. It returns raw bytes and supports `Range`,
so listing 1,024 chunks costs one 8 KiB read, and inspecting one chunk costs 8 KiB plus that chunk.
Logs are read the same way, by their position in bytes.

**Following Server Experiments.** Same crate layout, `/api/admin/extensions/<id>` nesting,
middleware gate, runtime `sqlx` queries, `heartbeat` column for lost jobs, settings card, and
release workflow with `migrations/` included.

**Two differences from Server Experiments:**

- *Gate.* `is_unrestricted_admin()` also accepts API keys marked as unrestricted. This extension
  requires `is_unrestricted_admin()` and `scope().is_session()`, and refuses impersonated sessions
  for every route.
- *Reauthentication.* Release 2 also calls `require_reauthentication` before a repair or restore.
  The panel frontend already shows the prompt for it.

**Background tasks** run on the primary panel instance only, and are not restarted after a panic.
Each round is wrapped in `catch_unwind`, and one server's failure never stops the others.

## 5. Version support

Support is based on the format found, never on a version number. The "Seen in" column comes from
searching the text of twelve official server jars (1.12.2, 1.13.2, 1.14.4, 1.15.2, 1.16.5, 1.17.1,
1.18.2, 1.20.1, 1.20.6, 1.21.11, 26.1 and 26.4.1).

### 5.1 Storage

| Feature | Seen in | Handling |
|---|---|---|
| Region header, 1,024 entries, 4 KiB sectors | All Anvil versions | One parser |
| `poi/` | 1.14.4 and later, not 1.13.2 | Used if the folder exists |
| `entities/` as separate files | 1.17 and later ¹ | Used if the folder exists; otherwise entities are part of the chunk |
| External `c.<x>.<z>.mcc` for very large chunks | 1.15.2 and later, not 1.14.4 | Flag `0x80` on the compression byte |
| Gzip (1), Zlib (2) | All ¹ | Decoded |
| Uncompressed (3), LZ4 (4) | LZ4 in 1.20.6 and later, not 1.20.1 | Decoded; LZ4 uses Java's block stream framing |
| Custom (127) | 26.4.1 | "Unsupported": not judged, not changed |
| McRegion `.mcr`, before Minecraft 1.2 ¹ | – | Out of scope |
| Other formats from forks, such as `.linear` ¹ | – | Detected by file name, "unsupported" |

### 5.2 Chunk data

| Field | Variants accepted |
|---|---|
| Root | Fields at the root, or inside `Level` |
| Status | `status`, `Status`, `Level.Status`; absent in old versions, where `TerrainPopulated` is used ¹ |
| Position | `xPos`/`zPos` at the root or in `Level`; `Position` in entity files ¹ |
| Block entities | `block_entities`, `TileEntities` |
| Time played nearby | `InhabitedTime` |

A missing field is shown as "not recorded". It is not an error.

¹ From general knowledge of the format, not confirmed by the jar search. Each one gets a fixture
before release 1. Minecraft 1.7.10 could not be downloaded here and has not been checked.

## 6. Worlds and dimensions

A world is the folder named by `level-name` in `server.properties`, plus any other folder with a
`level.dat` that a superuser adds. Paths are resolved inside the server volume only.

| Dimension | Layouts, all relative to the world folder unless noted |
|---|---|
| Overworld | `./` · `dimensions/minecraft/overworld/` |
| Nether | `DIM-1/` · `dimensions/minecraft/the_nether/` · Paper: `<world>_nether/DIM-1/` beside the world |
| End | `DIM1/` · `dimensions/minecraft/the_end/` · Paper: `<world>_the_end/DIM1/` beside the world |

Newer Minecraft versions move the old folders to `dimensions/minecraft/…` during an upgrade, and
current Paper merges its separate world folders. If more than one layout holds region files for the
same dimension, all are shown with their last change, and release 2 refuses to repair until a
superuser has picked the active one.

Coordinates are signed. The region is `x >> 5, z >> 5` and the slot `(x & 31) + (z & 31) * 32`, so
chunk -98, 412 is slot 926 of `r.-4.12.mca`. Block coordinates are accepted and converted. Values
beyond the world border (±1,875,000 chunks) are refused. File paths are always built from parsed
numbers and a discovered folder, never from text sent by the browser.

## 7. Error detection

### 7.1 Sources

| Source | How |
|---|---|
| `logs/latest.log` | Read from a stored position, every minute for monitored servers |
| Rotated `logs/*.log.gz` | Read once after rotation, and on request for history |
| `crash-reports/*.txt` | New files |
| `debug/chunk-*.txt` | New files. Recent versions write one per chunk read or write error, with level, dimension, position and trace |

Monitoring is off until a superuser enables it for a server. The position consists of the offset in
bytes, the size, and a hash of the first bytes, so rotation and truncation are noticed and no line is
counted twice. Each round reads up to 8 MiB, and says so if it falls behind.

### 7.2 Patterns

| Family | Examples | What it proves |
|---|---|---|
| Load | `Couldn't load chunk` (up to 1.20.6), `Failed to load chunk` (1.21.11 and later) | The chunk did not become ready. **Not** that its file is bad: generation errors can end in this message too |
| Read | `Failed to read chunk`, truncated header or stream, invalid stream version | Reading the stored data failed |
| Content | `missing level data`, `wrong location; relocating`, `Recoverable errors when loading section` | Data was read, but is incomplete or misplaced |
| Save | `Failed to save chunk` | The latest state may not be on disk |
| Generation | `Exception generating new chunk`, `Feature placement`, C2ME `Error upgrading chunk` | Generation code failed, often from a mod or datapack |
| Paper and Moonrise | `Chunk system error at chunk (`, `Failed to … chunk data for task`, `Corrupt regionfile header detected`, `could not be recovered in regionfile` | As worded. The last two mean the server already rewrote the region file itself |
| Unknown | Any error whose text or trace names a chunk and coordinates | Only that something mentioned the chunk |

Patterns match the message, not the surrounding log layout, which differs between server types. The
"Unknown" family is what makes this work with mods nobody has listed. Its hits are kept separate and
never influence a verdict on their own.

### 7.3 Attribution

- **Dimension.** Taken from the message, the logger name (C2ME uses `Chunk System of <dimension>`),
  the matching debug report, or the region path. Vanilla's load message does not name it. In that
  case the problem is stored as "dimension unknown", and inspection shows the chunk in all three.
- **Stack traces** are grouped by a signature: exception types plus the top frames, without line
  numbers, addresses and coordinates. One mod bug in 300 chunks becomes one group.
- **Likely mod.** Frames outside `net.minecraft`, `java`, `com.mojang` and the loader are listed by
  package, together with mixin names. This is a hint and is labelled as one.
- **Time.** Log lines often have no date, so it comes from the file. Times are marked approximate
  when the file does not settle them.

## 8. Inspection and verdicts

An inspection reads the header entry, payload, external file and NBT for `region`, `entities` and
`poi`, then adds the known errors.

| Verdict | Evidence required | Advice |
|---|---|---|
| **Not on disk** | Empty header entry | Nothing to delete. The game generates it on the next visit |
| **Generation failed** | Not on disk or unfinished status, plus a generation error | Deleting will probably not help. Look at the trace |
| **Likely mod-related** | Data reads correctly, and the same signature affects several chunks or has mod frames | Report to the mod. Deleting is discouraged |
| **Suspected corruption** | A structural fault from the list below, seen in two separate reads | Restore from a backup first, delete second |
| **Looks healthy** | Everything decodes and the position matches | Warn clearly against deleting |
| **Unsupported** | Custom compression or unknown format | No action offered |

Structural faults: entry pointing into the header or past the end of the file, zero sectors,
overlapping entries, length outside its sectors, failed decompression, invalid NBT, wrong position,
missing external file.

**While the server is running** a file can change between two reads. The result is then marked
provisional, and a fault only counts if the file's modification time and the bytes are unchanged on
the second read.

**Value warnings** are shown next to every verdict: time players spent there, number of block
entities, and last save. If the data cannot be decoded, it says that these are unknown, not zero.

## 9. Release 1: read-only

### 9.1 Scope

- Monitor logs for chosen servers, import older logs on request
- List, search and filter problem chunks; mark them as ignored or resolved
- Inspect any chunk by chunk or block coordinates
- Scan the region files of a dimension for structural faults
- Preview a deletion for selected chunks, with no way to run it
- Copy an issue report for a mod author

### 9.2 Tables

`chunk_manager_servers`: one row per monitored server.

| Column | Type | Notes |
|---|---|---|
| `server_uuid` | uuid, primary key | Deleted with the server |
| `monitoring` | boolean | Default false |
| `import_requested` | boolean | Older logs still have to be read |
| `extra_worlds` | jsonb | World folders that a superuser added |
| `cursor` | jsonb | How far the logs were read |
| `last_run`, `last_error` | timestamp, text | Shown in the interface |

`chunk_manager_signatures`: `uuid`, `hash` (unique), `family`, `suspects` (jsonb).

`chunk_manager_samples`: `server_uuid`, `signature_uuid`, `title`, `sample` (first trace, up to
32 KiB), `is_foreign`. Each server has its own, because an issue report only leaves out the names of
that server's players. A foreign one is from before that and may belong to another server, so a report
leaves it out. The next error replaces it.

`chunk_manager_problems`: one row per chunk and signature.

| Column | Type | Notes |
|---|---|---|
| `uuid` | uuid, primary key | |
| `server_uuid` | uuid | Deleted with the server |
| `world`, `dimension` | text, nullable | Null means unknown |
| `x`, `z` | integer | Chunk coordinates |
| `signature_uuid` | uuid | |
| `count`, `first_seen`, `last_seen` | bigint, timestamps | |
| `daily` | jsonb | Counts for the last 30 days |
| `state` | text | `open`, `ignored`, `resolved`; a new error reopens `resolved` |
| `verdict`, `inspected` | text, timestamp | Last inspection |

Unique on server, world, dimension, x, z and signature, with nulls treated as equal. Indexes on
`(server_uuid, state, last_seen)` and `(x, z)`.

`chunk_manager_scans`: `uuid`, `server_uuid`, `world`, `dimension`, `status`, `files_done`,
`files_total`, `findings` (jsonb), `created_by`, `heartbeat`, `created`, `ended`. At most one
running scan per server.

### 9.3 Routes

Under `/api/admin/extensions/dev.hungernet.chunkmanager`:

| Method and path | Purpose |
|---|---|
| `GET`, `PUT /settings` | Settings card |
| `GET /servers` | Servers that are monitored or have problems |
| `GET /servers/{server}` | Worlds, dimensions, layouts, monitoring state |
| `PUT /servers/{server}` | Enable monitoring, add worlds |
| `POST /servers/{server}/import` | Read older logs |
| `GET /problems` | Filters: server, world, dimension, family, verdict, state, coordinates, text |
| `PATCH /problems` | Change the state of several problems |
| `GET /problems/{problem}` | Details |
| `GET /problems/{problem}/report` | Issue report as Markdown |
| `GET /servers/{server}/chunk` | Inspect: world, dimension, x, z |
| `POST /servers/{server}/scans`, `GET`, `DELETE /scans/{scan}` | Start, follow, cancel |
| `POST /servers/{server}/preview` | Dry run for up to 100 chunks |

Changes to settings, monitoring and problem states go to the admin activity log. The issue report
leaves out IP addresses, player names and server paths, and is shown before it is copied.

### 9.4 Pages

- **Problems** (admin, Infrastructure): a table with chunk, server, dimension, error group, verdict,
  count and last seen. Several rows can be selected for a preview.
- **Chunk view**: verdict with its evidence, one panel each for `region`, `entities` and `poi`,
  value warnings, related errors with traces.
- **Chunks** tab on the admin server page: the same table for one server, coordinate entry, scans and
  monitoring.
- **Preview**: exact files, slots, sizes and warnings. In release 1 it ends with a note that
  deletion is not available yet.

It uses the panel's own containers, tables, badges and FontAwesome icons, like Server Experiments.

### 9.5 Settings

| Setting | Default |
|---|---|
| Log check interval | 60 seconds |
| Keep resolved problems | 90 days |
| Parallel reads per scan | 4 |
| Largest chunk to decode | 64 MiB decompressed |

The last one protects the panel's memory from a corrupt or hostile file.

### 9.6 Done when

- Every fixture in [§12](#12-test-plan) passes, and the extension builds with the panel.
- On a real server, volume fingerprints are the same before and after using every feature offline.
- An API key, a role-based administrator and an impersonated session are refused on every route.
- A scan of a large world does not slow the panel or the server noticeably. Measured, not assumed.

## 10. Release 2: deletion, backup and restore

### 10.1 What deletion does

The chunk's header entry is cleared and its external file moved to the backup. The old data stays in
unused sectors, as it does when Minecraft clears a chunk. `region`, `entities` and `poi` are selected
together by default, because leaving one behind can duplicate entities or keep stale points of
interest.

This edit was tried on a synthetic region file: 17 bytes changed, all in the header, and all other
chunks stayed identical. Minecraft 26.4.1's own region code then read the neighbours and wrote a new
chunk into the cleared slot. Other versions and real worlds are still to be tested.

### 10.2 Order of a repair

| Step | Action | If it fails |
|---|---|---|
| Confirm | Typed sentence, password, compare hashes with the preview | Stop, nothing changed |
| `locking` | Confirm offline, suspend, sync, confirm offline again, compare hashes again | Restore the previous suspension state |
| `backing_up` | For each file: copy to the volume and to panel storage, check both; write the edited file to `.chunk-manager`, check it; prove rule 6 | As above |
| `swapping` | Check lock and hashes again, then one rename request per file: original aside, new file into place | Put back every file, by what is on the node |
| `verifying` | Compare every hash with the expected one | As above |
| `unlocking` | Return to the previous suspension state, resolve the known problems of the chunks | Ask for a decision |

- The panel's own reauthentication does not exist in 1.2.11, so the password is part of the request
  and is checked here, at most ten times a minute.
- Region files are changed before external files are moved away, and the other way around for a
  restore. An entry never points to a missing file.
- Every step is written to the database before it runs. If the panel stops midway, the server
  **stays suspended** until a superuser chooses to undo or to keep the files as they are. There is no
  "resume": undoing and starting over is simpler to get right.
- Undoing goes by the hashes on the node, not by the journal, so it works from any point and can be
  repeated. It refuses to touch anything if a file is neither the old nor the new version.
- One active operation per server, enforced by a partial unique index.
- Wings skips a rename without an error if the destination exists, so the returned count and the
  resulting hashes are both checked.
- `files/write` is not atomic, so it only ever writes temporary files.
- Suspending a running server makes Wings stop it, and kill it after 30 seconds. That is why step 2
  checks first, and aborts instead of suspending when the server is not offline.
- Changes are refused when the world is in a mount or behind a link, when free space is short, or when
  a chunk is stored in an unsupported way.

### 10.3 Backups and restore

- Volume copy: `/.chunk-manager/<operation>/`. Panel copy:
  `privatedata/extensions/dev.hungernet.chunkmanager/<operation>/`.
- Backups are kept until a superuser deletes them. Cleanup is offered, never automatic.
- **Restoring a chunk** adds its old data to the current file and leaves all newer chunks alone. If
  the chunk has been regenerated since, both versions are compared and it needs a second
  confirmation. The current version is backed up first.
- **Restoring everything** puts the whole files back, as long as their hashes still match those from
  right after the deletion, so newer changes cannot be lost. Otherwise it goes chunk by chunk.
- A restore uses the same steps, lock and journal as a repair.
- After an interruption, **keeping the files** ends the change as `kept`. Its backup can still be
  restored. If a region file is missing because of the interruption, all of it is put back.

### 10.4 Additional table

`chunk_manager_operations`: kind, status, step, chunks, who, previous suspension state, heartbeat, and
for each file its edit and its hashes before and after. The files are one JSON column instead of the
planned second table, because they are only ever read and written together. History survives the
deletion of a server, with its name stored.

## 11. Release 3: regeneration and Server Experiments

**Regeneration** is guided, and the extension only reads. After a deletion, "Generate again" lists what
the superuser does: start the server, visit the chunk, and wait for the next save. For the main world
it offers a teleport command to copy, which works from Minecraft 1.13 on. Every 10 seconds it reads
the chunks again and says for each whether it is not saved yet, not finished, generated, restored
from the backup, or damaged, and whether errors about it appeared after the deletion. This works for
every version, because it goes by what is stored.

The page explains that the result depends on the seed, Minecraft version, mods, data packs and
generator settings. If any of these changed, terrain can differ and leave visible seams. If a mod
causes the error, it will probably return.

**No `/forceload`.** The first plan was that the extension sends `/forceload add` for the chunks. The
code of 1.16.5, 1.20.1 and 26.4.1 rules that out: it marks the chunk first and then generates it on
the main thread. The chunks in question are the ones whose generation may fail. If that crashes the
server after the mark was saved, the server generates the chunk again on every start and crashes
again. After a visit, that can only happen when the same player joins again, and the chunk can be
restored before that.

**Server Experiments** gives the safest test: copy the server, repair the chunk there, start it, and
only then repair the original. If that extension is installed, the chunk page and the deletion preview
link to the same chunk on every copy, or to a new copy with the server filled in. On a copy, they say
so and link back to the original. This needs no change in Server Experiments. The interface asks its
list of experiments with the rights of the superuser, and shows nothing if the answer is missing or
unexpected.

**Recurrence check**: errors about a chunk after its deletion are shown on the operation, separately
for errors that were known before and new ones.

| Method and path | Purpose |
|---|---|
| `GET /operations/{operation}/regeneration` | State of each deleted chunk, and errors since then |

## 12. Test plan

| Level | What |
|---|---|
| Region format | Generated files for every compression, external files, negative regions, and each structural fault |
| Damaged input | Random bytes and truncation at every position: no panic, no unbounded memory |
| Edits (release 2) | Random selections: only the chosen header entries differ |
| Against Minecraft | Files read and written by the region code of official jars, one per format generation |
| Log patterns | Real messages per family and version, rotation, truncation, unknown mods, false positives |
| Layouts | Old, new, Paper's separate folders, two at once |
| Wings (release 2) | A fake node that fails before and after each step, then resume and rollback |
| Access | Each kind of caller against each route |
| End to end | A copy of a real server made with Server Experiments. Never the live world first |

## 13. Risks and limits

- **A small race remains** between the offline check and the lock. The second check closes most of it.
  Closing it completely needs a change in Wings.
- **Administrators can unsuspend a server** during a repair. Every step checks the lock and state
  again, but cannot prevent it.
- **Minecraft may repair on its own.** Recent vanilla versions can replace an unreadable chunk with a
  new one, and Paper can rebuild a region header. The damage may be gone from disk before anyone
  looks, so monitoring matters more than scanning.
- **Logs are not complete.** Mods can swallow errors, and rotated logs get deleted.
- **Verdicts are judgements.** The evidence is always shown with them.
- **Panel updates** can change internal APIs. `panel_version` starts at `>=1.2.11`, as in Server
  Experiments.

## 14. Open points

| Point | Needed for | Plan |
|---|---|---|
| 1.7.10 and older | First stable release | The format is supported by design, but no file from such a version was available. Fixture or real world needed |
| Real modded server | First stable release | Try release 1 on a copy of a real server, see [§12](#12-test-plan) |
| Chunk from an existing server backup | Later | Taking one chunk from a normal panel backup would beat regenerating it |

**Release workflow.** Every push to `main` publishes a release while `version.yaml` has `run: true`,
which it has since 1.0-alpha.1.

## 15. Status log

| Date | Step | Result |
|---|---|---|
| 2026-12-22 | Panel, Wings, extension docs, both reference extensions and Minecraft's region code read | This plan |
| 2026-12-22 | Header-only deletion on a synthetic region file, checked with the region code of 26.4.1 | Pass |
| 2026-12-22 | Message and format search in twelve server jars | [§5](#5-version-support), [§7.2](#72-patterns); 1.7.10 not available |
| 2026-12-22 | Name chosen: Chunk Manager | [§1](#1-name) |
| 2026-12-22 | Release 1 built with panel 1.2.11 | Compiles without warnings; the panel's own check accepts the package. An extension can add its own crates |
| 2026-12-22 | Unit tests | 48 pass, including damaged input |
| 2026-12-22 | Files written by the region code of Minecraft 26.4.1: Gzip, Zlib, uncompressed, LZ4, external, rewritten and deleted chunks | 2,419 chunks in both counts, no false alarm |
| 2026-12-22 | Every feature on panel and Wings 1.2.11 with a generated server, stopped and running. Reads use `/download/file` with `Range` | Pass. Volume fingerprints unchanged on the stopped server |
| 2026-12-22 | Log following: unfinished traces, rotation, replaced, missing and empty logs, older logs read twice | Nothing lost or counted twice |
| 2026-12-22 | 15 routes as nobody, administrator with every permission, API key, and impersonating session | All refused |
| 2026-12-22 | Load of a thorough scan, 30,721 small chunks in 31 files, debug builds on one machine | Panel answers in 6 ms (median) as when idle, 95th percentile 7 to 16 ms; 0.8 cores for the panel and 1.0 for Wings with 4 reads at a time, 0.4 and 0.6 with 1 |
| 2026-12-22 | Release 2 built: deletion, backup, restore | 57 unit tests pass |
| 2026-12-22 | Deleted 64 of 2,419 chunks, 4 of them external, then Minecraft 26.4.1's region code read the rest, generated 5 new ones, and read everything again after a partial and a full restore | Every chunk as expected |
| 2026-12-22 | Every request of a deletion failed once, before and after it took effect; the node gone for good from every step of the swap on; the panel killed at every step | World always as before or finished. Server locked whenever a decision was needed, and undoing restored every file |
| 2026-12-22 | Damaged and missing copies, region file missing, server suspended before, running server, links, full disk, four deletions at once, foreign change before an undo | As designed |
| 2026-12-22 | 22 routes as the same five callers | All refused |
| 2026-12-22 | The same failures for every request of a restore | Same result |
| 2026-12-22 | Panel killed during a swap and restarted, without help | Noticed after 2 minutes, server still locked, undo restored every file |
| 2026-12-22 | Second copy in a bucket (moto): restored from it alone, deleted, and bucket gone during a deletion | Pass; without the bucket nothing is changed |
| 2026-12-22 | `/forceload` read in 1.16.5, 1.20.1 and 26.4.1 | Marks before it generates, so it is not used, see [§11](#11-release-3-regeneration-and-server-experiments) |
| 2026-12-22 | Release 3 built: guided regeneration, links to Server Experiments | 59 unit tests pass |
| 2026-12-22 | Chunks missing, unfinished, generated, damaged and restored after a deletion, with a known and a new error in the log. The chunks were written by a script, not by a running server | Told apart, also after a restore was reversed; reading changed no file |
| 2026-12-22 | Next to Server Experiments in a browser: no copy, one copy, on a copy, and answers that are missing or unexpected. The experiments were rows in the database | Links lead to the same chunk; without an answer nothing is shown |
| 2026-12-22 | 23 routes as the same five callers | All refused |
| 2026-12-23 | A 100 MiB log with 1.8 million errors, packed into 595 KiB | Memory of the panel does not grow, before that by about 1 GiB |
| 2026-12-23 | Update of a panel with a shared error of two servers and a kept interruption, then every failure of 2026-12-22 on panel and Wings 1.2.11 | 61 unit tests pass. Reports name no player, the kept change can be restored, also with its region file missing |
| 2026-12-23 | Chunk read 8 seconds after a restart of the node | Pass, before that it failed for a minute |
| 2026-12-23 | Compiled with the development version of panel 1.3.0 | No errors |
| Open | A copy of a real modded server, files from 1.7.10 and older, a node over a real network | Needed before the first stable release |
