use crate::{
    PACKAGE_NAME,
    anvil::coords::{ChunkPos, RegionPos},
    inspect,
    logs::classify::{Dimension, Family},
    node::Files,
    preview, regeneration,
    repair::{
        backup,
        operation::{NewOperation, Operation, OperationFile, OperationKind, OperationStatus, Step},
        plan,
        run::{self, Resolution},
        writer::Writer,
    },
    report, scan,
    settings::{self, ChunkManagerSettings},
    store::{Filter, Problem, ProblemState, Scan, ServerRow},
    worlds::{self, Folder},
};
use axum::{
    extract::{Path, Query, Request},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use shared::{
    GetState, Payload, State,
    models::{
        ByUuid,
        admin_activity::GetAdminActivityLogger,
        server::Server,
        user::{GetPermissionManager, GetUser},
    },
    response::{ApiResponse, ApiResponseResult, extract_readable_message},
};
use std::collections::HashMap;
use utoipa_axum::router::OpenApiRouter;

const MAX_EXTRA_WORLDS: usize = 20;
const MAX_USER_CACHE: u64 = 8 * 1024 * 1024;
/// Confirmed changes and wrong passwords per superuser and window.
const MAX_CONFIRMATIONS: u64 = 10;
const CONFIRMATION_WINDOW: u64 = 60;

pub fn router() -> OpenApiRouter<State> {
    OpenApiRouter::new()
        .route("/settings", get(get_settings).put(update_settings))
        .route("/servers", get(list_servers))
        .route("/servers/{server}", get(show_server).put(update_server))
        .route("/servers/{server}/import", post(import_logs))
        .route("/servers/{server}/chunk", get(inspect_chunk))
        .route("/servers/{server}/scans", post(start_scan))
        .route("/servers/{server}/preview", post(preview_deletion))
        .route("/servers/{server}/deletions", post(delete_chunks))
        .route("/operations", get(list_operations))
        .route("/operations/{operation}", get(show_operation))
        .route(
            "/operations/{operation}/restore-preview",
            post(preview_restore),
        )
        .route("/operations/{operation}/restores", post(restore_chunks))
        .route(
            "/operations/{operation}/regeneration",
            get(show_regeneration),
        )
        .route("/operations/{operation}/resolve", post(resolve_operation))
        .route("/operations/{operation}/delete-backup", post(delete_backup))
        .route("/scans/{scan}", get(show_scan).delete(cancel_scan))
        .route("/problems", get(list_problems).patch(update_problems))
        .route("/problems/{problem}", get(show_problem))
        .route("/problems/{problem}/report", get(write_report))
        .route_layer(axum::middleware::from_fn(require_superuser))
}

/// Guards every route. API keys can be marked as unrestricted, so being signed in is checked as
/// well.
async fn require_superuser(
    permissions: GetPermissionManager,
    request: Request,
    next: Next,
) -> Response {
    if !permissions.is_unrestricted_admin() || !permissions.scope().is_session() {
        return ApiResponse::error("only superusers signed in to the panel can manage chunks")
            .with_status(StatusCode::FORBIDDEN)
            .into_response();
    }
    if let Err(response) = permissions.deny_while_impersonating() {
        return response.into_response();
    }

    next.run(request).await
}

fn invalid(message: impl Into<String>) -> ApiResponse {
    ApiResponse::error(message.into())
}

fn not_found(message: &'static str) -> ApiResponse {
    ApiResponse::error(message).with_status(StatusCode::NOT_FOUND)
}

async fn find_server(state: &State, uuid: uuid::Uuid) -> Result<Server, ApiResponse> {
    Server::by_uuid_optional(&state.database, uuid)
        .await?
        .ok_or_else(|| not_found("server not found"))
}

async fn find_problem(state: &State, uuid: uuid::Uuid) -> Result<Problem, ApiResponse> {
    Problem::by_uuid(&state.database, uuid)
        .await?
        .ok_or_else(|| not_found("problem not found"))
}

/// The folders of a dimension. Requests only name worlds, so they cannot lead anywhere else.
async fn find_folders(
    state: &State,
    files: &Files,
    server: &Server,
    world: &str,
    dimension: Dimension,
) -> Result<Vec<Folder>, ApiResponse> {
    let row = ServerRow::get(&state.database, server.uuid).await?;
    let worlds = worlds::discover(files, &row.extra_worlds).await?;
    let world = worlds
        .iter()
        .find(|candidate| candidate.name == world)
        .ok_or_else(|| not_found("This server has no such world."))?;

    Ok(world.folders(dimension).cloned().collect())
}

async fn get_settings(state: GetState) -> ApiResponseResult {
    ApiResponse::new_serialized(json!({ "settings": settings::load(&state).await? })).ok()
}

async fn update_settings(
    state: GetState,
    activity: GetAdminActivityLogger,
    Payload(settings): Payload<ChunkManagerSettings>,
) -> ApiResponseResult {
    settings.validate().map_err(invalid)?;

    let mut current = state.settings.get_mut().await?;
    *current.get_mut_extension_settings::<ChunkManagerSettings>(PACKAGE_NAME)? = settings;
    current.save().await?;
    activity
        .log("chunk-manager:settings.update", json!(settings))
        .await;

    ApiResponse::new_serialized(json!({ "settings": settings })).ok()
}

/// Servers that are monitored or have problems, for the filter and the overview.
async fn list_servers(state: GetState) -> ApiResponseResult {
    #[derive(serde::Serialize, sqlx::FromRow)]
    struct Overview {
        uuid: uuid::Uuid,
        name: String,
        worlds: Vec<String>,
        is_monitored: bool,
        open_problems: i64,
        last_error: Option<String>,
    }

    let servers: Vec<Overview> = sqlx::query_as(
        "SELECT servers.uuid, servers.name, COALESCE(known.monitoring, false) AS is_monitored,
            ARRAY(SELECT DISTINCT world FROM chunk_manager_problems
                WHERE server_uuid = servers.uuid AND world IS NOT NULL ORDER BY world) AS worlds,
            (SELECT COUNT(*) FROM chunk_manager_problems AS problems
                WHERE problems.server_uuid = servers.uuid AND problems.state = 'open')
                AS open_problems,
            known.last_error
        FROM servers
        LEFT JOIN chunk_manager_servers AS known ON known.server_uuid = servers.uuid
        WHERE known.monitoring OR EXISTS (
            SELECT 1 FROM chunk_manager_problems WHERE server_uuid = servers.uuid
        )
        ORDER BY servers.name, servers.uuid",
    )
    .fetch_all(state.database.write())
    .await?;

    ApiResponse::new_serialized(json!({ "servers": servers })).ok()
}

async fn describe_server(state: &State, server: &Server) -> ApiResponseResult {
    let row = ServerRow::get(&state.database, server.uuid).await?;
    let look = async {
        let files = Files::open(state, server).await?;
        let server_state = files.server_state().await?;
        let worlds = worlds::discover(&files, &row.extra_worlds).await?;
        Ok::<_, anyhow::Error>((server_state, worlds))
    };
    // Known problems and settings stay usable while the node is offline.
    let (server_state, worlds, problem) = match look.await {
        Ok((server_state, worlds)) => (Some(server_state), worlds, None),
        Err(error) => {
            let message = extract_readable_message(&error)
                .map(|(message, _)| message.to_string())
                .ok_or(error)?;
            (None, Vec::new(), Some(message))
        }
    };
    let scans: Vec<_> = Scan::latest(&state.database, server.uuid)
        .await?
        .into_iter()
        .map(Scan::into_api)
        .collect();

    ApiResponse::new_serialized(json!({
        "server": {
            "uuid": server.uuid,
            "name": server.name,
            "state": server_state,
            "problem": problem,
            "worlds": worlds,
            "extra_worlds": row.extra_worlds,
            "is_monitored": row.monitoring,
            "import": row.import_requested.then_some(json!({
                "remaining": row.cursor.import_remaining,
            })),
            "is_behind": row.cursor.is_behind,
            "last_check": row.last_run.map(|date| date.and_utc()),
            "last_error": row.last_error,
            "minecraft": row.cursor.minecraft,
            "software": row.cursor.software,
            "scans": scans,
        }
    }))
    .ok()
}

async fn show_server(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    describe_server(&state, &find_server(&state, uuid).await?).await
}

#[derive(Deserialize)]
struct UpdateServer {
    is_monitored: bool,
    extra_worlds: Vec<String>,
}

async fn update_server(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(changes): Payload<UpdateServer>,
) -> ApiResponseResult {
    let server = find_server(&state, uuid).await?;
    let known = ServerRow::get(&state.database, uuid).await?.extra_worlds.0;
    if changes.extra_worlds.len() > MAX_EXTRA_WORLDS {
        return Err(invalid(format!(
            "at most {MAX_EXTRA_WORLDS} worlds can be added"
        )));
    }

    let mut extra_worlds: Vec<String> = Vec::new();
    for name in &changes.extra_worlds {
        let name = worlds::clean_name(name)
            .ok_or_else(|| invalid(format!("\"{name}\" is not a folder of this server")))?;
        // Turning monitoring off has to work even if the node or an old world is gone.
        if !known.contains(&name) {
            let files = Files::open(&state, &server).await?;
            if !worlds::is_world(&files, &name).await? {
                return Err(invalid(format!(
                    "\"{name}\" is not a world, because it has no level.dat"
                )));
            }
        }
        if !extra_worlds.contains(&name) {
            extra_worlds.push(name);
        }
    }

    ServerRow::configure(&state.database, uuid, changes.is_monitored, &extra_worlds).await?;
    activity
        .log(
            "chunk-manager:server.update",
            json!({
                "server_uuid": uuid,
                "is_monitored": changes.is_monitored,
                "extra_worlds": extra_worlds,
            }),
        )
        .await;

    describe_server(&state, &server).await
}

async fn import_logs(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
) -> ApiResponseResult {
    let server = find_server(&state, uuid).await?;
    ServerRow::request_import(&state.database, uuid).await?;
    activity
        .log(
            "chunk-manager:server.import",
            json!({ "server_uuid": uuid }),
        )
        .await;

    describe_server(&state, &server).await
}

#[derive(Deserialize)]
struct ProblemQuery {
    #[serde(default = "first_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    server: Option<uuid::Uuid>,
    world: Option<String>,
    dimension: Option<String>,
    family: Option<Family>,
    verdict: Option<String>,
    state: Option<ProblemState>,
    signature: Option<uuid::Uuid>,
    /// Chunk coordinates, such as "-98, 412".
    chunk: Option<String>,
    /// A region file, such as "r.-4.12.mca".
    region: Option<String>,
    search: Option<String>,
}

fn first_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    25
}

fn parse_pair(text: &str) -> Option<(i32, i32)> {
    let mut numbers = text
        .split(|character: char| character == ',' || character.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(str::parse);
    let pair = (numbers.next()?.ok()?, numbers.next()?.ok()?);

    numbers.next().is_none().then_some(pair)
}

async fn list_problems(state: GetState, Query(query): Query<ProblemQuery>) -> ApiResponseResult {
    // Every page multiplies into an offset, which must not overflow.
    let page = query.page.clamp(1, 1_000_000);
    let per_page = query.per_page.clamp(1, 100);
    let given = |text: Option<String>| {
        text.map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    };

    let filter = Filter {
        server_uuid: query.server,
        world: given(query.world),
        dimension: given(query.dimension),
        family: query.family,
        verdict: given(query.verdict),
        state: query.state,
        signature_uuid: query.signature,
        chunk: given(query.chunk)
            .map(|text| {
                parse_pair(&text).ok_or_else(|| invalid("write chunk coordinates as \"x, z\""))
            })
            .transpose()?,
        region: given(query.region)
            .map(|text| {
                RegionPos::parse(&text)
                    .map(|region| (region.x, region.z))
                    .or_else(|| parse_pair(&text))
                    .ok_or_else(|| invalid("write a region file as \"r.x.z.mca\""))
            })
            .transpose()?,
        search: given(query.search),
    };
    let (total, problems) = Problem::list(&state.database, &filter, page, per_page).await?;
    let problems: Vec<_> = problems
        .into_iter()
        .map(|problem| problem.into_api(false))
        .collect();

    ApiResponse::new_serialized(json!({
        "problems": {
            "total": total,
            "per_page": per_page,
            "page": page,
            "data": problems,
        }
    }))
    .ok()
}

#[derive(Deserialize)]
struct UpdateProblems {
    problems: Vec<uuid::Uuid>,
    state: ProblemState,
}

async fn update_problems(
    state: GetState,
    activity: GetAdminActivityLogger,
    Payload(changes): Payload<UpdateProblems>,
) -> ApiResponseResult {
    if changes.problems.is_empty() || changes.problems.len() > 100 {
        return Err(invalid("choose between 1 and 100 problems"));
    }

    let changed = Problem::set_state(&state.database, &changes.problems, changes.state).await?;
    activity
        .log(
            "chunk-manager:problem.update",
            json!({ "problems": changes.problems, "state": changes.state }),
        )
        .await;

    ApiResponse::new_serialized(json!({ "changed": changed })).ok()
}

async fn show_problem(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let problem = find_problem(&state, uuid).await?;

    ApiResponse::new_serialized(json!({ "problem": problem.into_api(true) })).ok()
}

async fn write_report(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let problem = find_problem(&state, uuid).await?;
    let server = find_server(&state, problem.server_uuid).await?;
    let row = ServerRow::get(&state.database, server.uuid).await?;
    // Without the list of players their names would stay in the report, so this may not fail.
    let players = Files::open(&state, &server)
        .await?
        .read_small("usercache.json", MAX_USER_CACHE)
        .await?
        .map(|cache| report::player_names(&cache))
        .unwrap_or_default();

    ApiResponse::new_serialized(json!({
        "report": report::write(&problem, &row.cursor, &players),
    }))
    .ok()
}

#[derive(Deserialize)]
struct ChunkQuery {
    world: String,
    dimension: Dimension,
    x: i32,
    z: i32,
}

async fn inspect_chunk(
    state: GetState,
    Path(uuid): Path<uuid::Uuid>,
    Query(query): Query<ChunkQuery>,
) -> ApiResponseResult {
    let chunk = ChunkPos::new(query.x, query.z)
        .ok_or_else(|| invalid("Minecraft worlds do not reach that far"))?;
    let server = find_server(&state, uuid).await?;
    let files = Files::open(&state, &server).await?;
    let folders = find_folders(&state, &files, &server, &query.world, query.dimension).await?;
    let limit = settings::load(&state).await?.max_chunk_bytes();
    let problems: Vec<_> = Problem::of_chunk(&state.database, uuid, &query.world, chunk)
        .await?
        .into_iter()
        .filter(|problem| {
            problem
                .dimension
                .is_none_or(|dimension| dimension == query.dimension)
        })
        .collect();

    let mut reports = Vec::new();
    for folder in &folders {
        let report = inspect::inspect_folder(&files, folder, chunk, &problems, limit).await?;
        if folder.is_active && !report.parts.iter().any(|part| part.is_provisional) {
            Problem::set_verdict(
                &state.database,
                uuid,
                &query.world,
                query.dimension,
                chunk,
                Some(report.assessment.verdict),
            )
            .await?;
        }
        reports.push(report);
    }
    let problems: Vec<_> = problems
        .into_iter()
        .map(|problem| problem.into_api(true))
        .collect();

    ApiResponse::new_serialized(json!({
        "chunk": {
            "server": { "uuid": server.uuid, "name": server.name },
            "state": files.server_state().await?,
            "world": query.world,
            "dimension": query.dimension,
            "x": chunk.x,
            "z": chunk.z,
            "region": chunk.region().file_name(),
            "folders": reports,
            "problems": problems,
        }
    }))
    .ok()
}

#[derive(Deserialize)]
struct StartScan {
    world: String,
    dimension: Dimension,
    is_thorough: bool,
}

async fn start_scan(
    state: GetState,
    user: GetUser,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(options): Payload<StartScan>,
) -> ApiResponseResult {
    let server = find_server(&state, uuid).await?;
    let files = Files::open(&state, &server).await?;
    if find_folders(&state, &files, &server, &options.world, options.dimension)
        .await?
        .is_empty()
    {
        return Err(not_found("This dimension has no region files."));
    }

    let scan = Scan::create(
        &state.database,
        uuid,
        &options.world,
        options.dimension,
        options.is_thorough,
        (user.uuid, &user.username),
    )
    .await?
    .ok_or_else(|| {
        invalid("A scan of this server is already running.").with_status(StatusCode::CONFLICT)
    })?;
    scan::start(state.0.clone(), scan.clone());
    activity
        .log(
            "chunk-manager:scan.create",
            json!({
                "server_uuid": uuid,
                "scan_uuid": scan.uuid,
                "world": options.world,
                "dimension": options.dimension,
                "is_thorough": options.is_thorough,
            }),
        )
        .await;

    ApiResponse::new_serialized(json!({ "scan": scan.into_api() })).ok()
}

async fn show_scan(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let scan = Scan::by_uuid(&state.database, uuid)
        .await?
        .ok_or_else(|| not_found("scan not found"))?;

    ApiResponse::new_serialized(json!({ "scan": scan.into_api() })).ok()
}

async fn cancel_scan(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
) -> ApiResponseResult {
    if !Scan::cancel(&state.database, uuid).await? {
        return Err(not_found("This scan is not running."));
    }
    activity
        .log("chunk-manager:scan.cancel", json!({ "scan_uuid": uuid }))
        .await;

    ApiResponse::new_serialized(json!({})).ok()
}

#[derive(Deserialize)]
struct PreviewDeletion {
    world: String,
    dimension: Dimension,
    chunks: Vec<ChunkPos>,
}

fn clean_chunks(chunks: &[ChunkPos]) -> Result<Vec<ChunkPos>, ApiResponse> {
    let mut chunks = chunks
        .iter()
        .map(|chunk| ChunkPos::new(chunk.x, chunk.z))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| invalid("Minecraft worlds do not reach that far"))?;
    chunks.sort_unstable();
    chunks.dedup();
    if chunks.is_empty() || chunks.len() > preview::MAX_CHUNKS {
        return Err(invalid(format!(
            "choose between 1 and {} chunks",
            preview::MAX_CHUNKS
        )));
    }

    Ok(chunks)
}

/// A deletion as it would happen right now.
struct Deletion {
    files: Files,
    folder: Folder,
    preview: preview::Preview,
    changes: Vec<OperationFile>,
    blockers: Vec<String>,
}

async fn plan_deletion(
    state: &State,
    server: &Server,
    options: &PreviewDeletion,
) -> Result<Deletion, ApiResponse> {
    let chunks = clean_chunks(&options.chunks)?;
    let files = Files::open(state, server).await?;
    let folder = find_folders(state, &files, server, &options.world, options.dimension)
        .await?
        .into_iter()
        .find(|folder| folder.is_active)
        .ok_or_else(|| not_found("This dimension has no region files."))?;
    let limit = settings::load(state).await?.max_chunk_bytes();
    let preview = preview::build(
        state,
        &files,
        server.uuid,
        &options.world,
        &folder,
        chunks,
        limit,
    )
    .await?;
    let changes = plan::deletion(&preview);
    let mut blockers = preview.blockers.clone();
    if changes.is_empty() {
        blockers.push("Nothing is stored for these chunks, so there is nothing to delete.".into());
    }
    blockers.extend(plan::blockers(state, &files, server, &folder.path, &changes).await?);

    Ok(Deletion {
        files,
        folder,
        preview,
        changes,
        blockers,
    })
}

async fn preview_deletion(
    state: GetState,
    Path(uuid): Path<uuid::Uuid>,
    Payload(options): Payload<PreviewDeletion>,
) -> ApiResponseResult {
    let server = find_server(&state, uuid).await?;
    let Deletion {
        files,
        folder,
        preview,
        blockers,
        ..
    } = plan_deletion(&state, &server, &options).await?;

    ApiResponse::new_serialized(json!({
        "preview": {
            "server": { "uuid": server.uuid, "name": server.name },
            "state": files.server_state().await?,
            "world": options.world,
            "dimension": options.dimension,
            "folder": folder.path,
            "confirmation": confirmation("delete", preview.chunks.len()),
            "chunks": preview.chunks,
            "files": preview.files,
            "absent": preview.absent,
            "blockers": blockers,
        }
    }))
    .ok()
}

/// What has to be typed to confirm a change.
fn confirmation(action: &str, chunks: usize) -> String {
    let noun = if chunks == 1 { "chunk" } else { "chunks" };

    format!("{action} {chunks} {noun}")
}

/// Proof that the superuser means it: a typed sentence, and the password of the account.
#[derive(Deserialize)]
struct Confirmation {
    confirmation: String,
    #[serde(default)]
    password: String,
}

impl Confirmation {
    async fn check(
        &self,
        state: &State,
        user: &GetUser,
        expected: &str,
    ) -> Result<(), ApiResponse> {
        if !self.confirmation.trim().eq_ignore_ascii_case(expected) {
            return Err(invalid(format!("Type \"{expected}\" to confirm.")));
        }

        // Without this a stolen session could be used to guess the password.
        state
            .cache
            .ratelimit(
                "chunk-manager/confirm",
                MAX_CONFIRMATIONS,
                CONFIRMATION_WINDOW,
                user.uuid.to_string(),
            )
            .await?;
        // Accounts that only sign in through another service have no password, and pass.
        if !user
            .validate_password(&state.database, &self.password)
            .await?
        {
            return Err(invalid("The password is wrong.").with_status(StatusCode::FORBIDDEN));
        }

        Ok(())
    }
}

/// Files and their hashes as they were shown in a preview.
type ShownFiles = HashMap<String, Option<String>>;

fn ensure_as_shown(shown: &ShownFiles, changes: &[OperationFile]) -> Result<(), ApiResponse> {
    let is_same = shown.len() == changes.len()
        && changes
            .iter()
            .all(|file| shown.get(&file.path) == Some(&file.before));
    if !is_same {
        return Err(
            invalid("The files changed since the preview. Look at a new preview first.")
                .with_status(StatusCode::CONFLICT),
        );
    }

    Ok(())
}

fn ensure_unblocked(blockers: &[String]) -> Result<(), ApiResponse> {
    match blockers.first() {
        Some(blocker) => Err(invalid(blocker.clone()).with_status(StatusCode::CONFLICT)),
        None => Ok(()),
    }
}

async fn begin(
    state: &State,
    activity: &GetAdminActivityLogger,
    event: &str,
    new: NewOperation<'_>,
) -> ApiResponseResult {
    let operation = Operation::create(&state.database, new)
        .await?
        .ok_or_else(|| {
            invalid("Another change to this server is not finished.")
                .with_status(StatusCode::CONFLICT)
        })?;
    // Logged before it runs, so that no change to a world can go unnoticed.
    activity
        .log(
            event.to_string(),
            json!({
                "server_uuid": operation.server_uuid,
                "operation_uuid": operation.uuid,
                "source_uuid": operation.source_uuid,
                "world": operation.world,
                "dimension": operation.dimension,
                "chunks": operation.chunks,
                "files": operation.files.iter().map(|file| &file.path).collect::<Vec<_>>(),
            }),
        )
        .await;
    run::start(state.clone(), operation.clone(), None);

    ApiResponse::new_serialized(json!({ "operation": operation.into_api() })).ok()
}

#[derive(Deserialize)]
struct DeleteChunks {
    #[serde(flatten)]
    target: PreviewDeletion,
    #[serde(flatten)]
    confirmation: Confirmation,
    files: ShownFiles,
}

async fn delete_chunks(
    state: GetState,
    user: GetUser,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(options): Payload<DeleteChunks>,
) -> ApiResponseResult {
    let chunks = clean_chunks(&options.target.chunks)?;
    options
        .confirmation
        .check(&state, &user, &confirmation("delete", chunks.len()))
        .await?;

    let server = find_server(&state, uuid).await?;
    let deletion = plan_deletion(&state, &server, &options.target).await?;
    ensure_unblocked(&deletion.blockers)?;
    ensure_as_shown(&options.files, &deletion.changes)?;

    begin(
        &state,
        &activity,
        "chunk-manager:chunk.delete",
        NewOperation {
            server_uuid: server.uuid,
            server_name: &server.name,
            kind: OperationKind::Delete,
            source_uuid: None,
            world: &options.target.world,
            dimension: options.target.dimension,
            folder: &deletion.folder.path,
            chunks: &chunks,
            files: &deletion.changes,
            created_by: (user.uuid, &user.username),
        },
    )
    .await
}

async fn find_operation(state: &State, uuid: uuid::Uuid) -> Result<Operation, ApiResponse> {
    Operation::by_uuid(&state.database, uuid)
        .await?
        .ok_or_else(|| not_found("operation not found"))
}

#[derive(Deserialize)]
struct OperationQuery {
    server: Option<uuid::Uuid>,
}

async fn list_operations(
    state: GetState,
    Query(query): Query<OperationQuery>,
) -> ApiResponseResult {
    let operations: Vec<_> = Operation::list(&state.database, query.server)
        .await?
        .into_iter()
        .map(Operation::into_api)
        .collect();

    ApiResponse::new_serialized(json!({ "operations": operations })).ok()
}

async fn show_operation(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let operation = find_operation(&state, uuid).await?;

    ApiResponse::new_serialized(json!({ "operation": operation.into_api() })).ok()
}

/// How far Minecraft is with generating deleted chunks again.
async fn show_regeneration(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let operation = find_operation(&state, uuid).await?;
    if operation.kind != OperationKind::Delete || operation.status != OperationStatus::Done {
        return Err(
            invalid("Only finished deletions can be followed.").with_status(StatusCode::CONFLICT)
        );
    }
    let server_uuid = operation
        .server_uuid
        .ok_or_else(|| not_found("The server does not exist anymore."))?;
    let server = find_server(&state, server_uuid).await?;
    let files = Files::open(&state, &server).await?;
    let row = ServerRow::get(&state.database, server.uuid).await?;
    let is_main_world = worlds::discover(&files, &row.extra_worlds)
        .await?
        .iter()
        .any(|world| world.is_main && world.name == operation.world);
    let limit = settings::load(&state).await?.max_chunk_bytes();
    let chunks = regeneration::follow(
        &state,
        &files,
        &operation,
        server.uuid,
        is_main_world,
        limit,
    )
    .await?;

    ApiResponse::new_serialized(json!({
        "regeneration": {
            "state": files.server_state().await?,
            "is_monitored": row.monitoring,
            "uuid_short": format!("{:08x}", server.uuid_short),
            "chunks": chunks,
        }
    }))
    .ok()
}

/// A restore as it would happen right now.
async fn plan_restore(
    state: &State,
    source: &Operation,
    chunks: &[ChunkPos],
) -> Result<(Server, plan::Restore), ApiResponse> {
    if source.status != OperationStatus::Done || !source.has_backup() {
        return Err(
            invalid("This operation has no backup that can be restored.")
                .with_status(StatusCode::CONFLICT),
        );
    }
    if chunks.iter().any(|chunk| !source.chunks.contains(chunk)) {
        return Err(invalid("The backup does not cover all of these chunks."));
    }

    let server_uuid = source
        .server_uuid
        .ok_or_else(|| not_found("The server does not exist anymore."))?;
    let server = find_server(state, server_uuid).await?;
    let files = Files::open(state, &server).await?;
    let limit = settings::load(state).await?.max_chunk_bytes();
    let mut restore = plan::restore(state, &files, source, chunks, limit).await?;
    if restore.files.is_empty() {
        restore
            .blockers
            .push("The chunks already are as they are in the backup.".into());
    }
    restore
        .blockers
        .extend(plan::blockers(state, &files, &server, &source.folder, &restore.files).await?);

    Ok((server, restore))
}

#[derive(Deserialize)]
struct PreviewRestore {
    chunks: Vec<ChunkPos>,
}

async fn preview_restore(
    state: GetState,
    Path(uuid): Path<uuid::Uuid>,
    Payload(options): Payload<PreviewRestore>,
) -> ApiResponseResult {
    let source = find_operation(&state, uuid).await?;
    let chunks = clean_chunks(&options.chunks)?;
    let (_, restore) = plan_restore(&state, &source, &chunks).await?;
    let files: Vec<_> = restore
        .files
        .iter()
        .map(|file| json!({ "file": file.path, "sha256": file.before }))
        .collect();

    ApiResponse::new_serialized(json!({
        "preview": {
            "is_exact": restore.is_exact,
            "confirmation": confirmation("restore", chunks.len()),
            "chunks": restore.chunks,
            "files": files,
            "blockers": restore.blockers,
        }
    }))
    .ok()
}

#[derive(Deserialize)]
struct RestoreChunks {
    chunks: Vec<ChunkPos>,
    #[serde(flatten)]
    confirmation: Confirmation,
    files: ShownFiles,
    /// Confirms separately that chunks made since then are replaced.
    #[serde(default)]
    replace_newer: bool,
}

async fn restore_chunks(
    state: GetState,
    user: GetUser,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(options): Payload<RestoreChunks>,
) -> ApiResponseResult {
    let chunks = clean_chunks(&options.chunks)?;
    options
        .confirmation
        .check(&state, &user, &confirmation("restore", chunks.len()))
        .await?;

    let source = find_operation(&state, uuid).await?;
    let (server, restore) = plan_restore(&state, &source, &chunks).await?;
    ensure_unblocked(&restore.blockers)?;
    ensure_as_shown(&options.files, &restore.files)?;
    if !options.replace_newer && restore.chunks.iter().any(|chunk| chunk.is_replaced) {
        return Err(
            invalid("Confirm that newer versions of these chunks are replaced.")
                .with_status(StatusCode::CONFLICT),
        );
    }

    begin(
        &state,
        &activity,
        "chunk-manager:chunk.restore",
        NewOperation {
            server_uuid: server.uuid,
            server_name: &server.name,
            kind: OperationKind::Restore,
            source_uuid: Some(source.uuid),
            world: &source.world,
            dimension: source.dimension,
            folder: &source.folder,
            chunks: &chunks,
            files: &restore.files,
            created_by: (user.uuid, &user.username),
        },
    )
    .await
}

#[derive(Deserialize)]
struct ResolveOperation {
    resolution: Resolution,
    #[serde(flatten)]
    confirmation: Confirmation,
}

async fn resolve_operation(
    state: GetState,
    user: GetUser,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(options): Payload<ResolveOperation>,
) -> ApiResponseResult {
    let expected = match options.resolution {
        Resolution::Undo => "undo",
        Resolution::Keep => "keep",
    };
    options.confirmation.check(&state, &user, expected).await?;

    let operation = find_operation(&state, uuid).await?;
    if operation.step == Step::Unlocking && options.resolution == Resolution::Undo {
        return Err(invalid(
            "The files are finished. Keep them, and restore the chunks afterwards if you want \
            them back.",
        )
        .with_status(StatusCode::CONFLICT));
    }
    if !Operation::take_over(&state.database, uuid).await? {
        return Err(invalid("This operation is not interrupted.").with_status(StatusCode::CONFLICT));
    }
    activity
        .log(
            "chunk-manager:operation.resolve",
            json!({
                "server_uuid": operation.server_uuid,
                "operation_uuid": uuid,
                "resolution": options.resolution,
            }),
        )
        .await;
    run::start(state.0.clone(), operation, Some(options.resolution));

    show_operation(state, Path(uuid)).await
}

async fn delete_backup(
    state: GetState,
    user: GetUser,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(options): Payload<Confirmation>,
) -> ApiResponseResult {
    options.check(&state, &user, "delete backup").await?;

    let operation = find_operation(&state, uuid).await?;
    if !Operation::mark_backup_deleted(&state.database, uuid).await? {
        return Err(invalid("This backup is still in use.").with_status(StatusCode::CONFLICT));
    }
    activity
        .log(
            "chunk-manager:operation.delete-backup",
            json!({ "server_uuid": operation.server_uuid, "operation_uuid": uuid }),
        )
        .await;
    let deleted = async {
        if let Some(server_uuid) = operation.server_uuid {
            let server = Server::by_uuid(&state.database, server_uuid).await?;
            let files = Files::open(&state, &server).await?;
            Writer::new(files, uuid).delete_folder().await?;
        }
        backup::delete(&state, uuid, operation.files.len()).await
    };
    if let Err(error) = deleted.await {
        // So that it can be tried again. What is left of the backup is checked before any use.
        Operation::unmark_backup_deleted(&state.database, uuid).await?;
        return Err(error.into());
    }

    show_operation(state, Path(uuid)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_files_with_the_preview() {
        let file = |path: &str, before: Option<&str>| OperationFile {
            path: path.into(),
            edit: crate::repair::operation::Edit::MoveAway,
            size: 1,
            before: before.map(Into::into),
            after: None,
            is_prepared: false,
        };
        let changes = [file("a", Some("1")), file("b", None)];
        let shown = |files: &[(&str, Option<&str>)]| -> ShownFiles {
            files
                .iter()
                .map(|(path, hash)| (path.to_string(), hash.map(Into::into)))
                .collect()
        };

        assert!(ensure_as_shown(&shown(&[("a", Some("1")), ("b", None)]), &changes).is_ok());
        for other in [
            shown(&[]),
            shown(&[("a", Some("1"))]),
            shown(&[("a", Some("2")), ("b", None)]),
            shown(&[("a", Some("1")), ("b", Some("1"))]),
            shown(&[("a", Some("1")), ("c", None)]),
            shown(&[("a", Some("1")), ("b", None), ("c", None)]),
        ] {
            assert!(ensure_as_shown(&other, &changes).is_err(), "{other:?}");
        }
    }

    #[test]
    fn reads_coordinates() {
        assert_eq!(parse_pair("-98, 412"), Some((-98, 412)));
        assert_eq!(parse_pair("-98 412"), Some((-98, 412)));
        for text in ["", "1", "1,2,3", "a,b", "99999999999,1"] {
            assert_eq!(parse_pair(text), None, "{text}");
        }
    }
}
