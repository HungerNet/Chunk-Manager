import { axiosInstance } from '@/api/axios.ts';

const baseUrl = '/api/admin/extensions/dev.hungernet.chunkmanager';

/** Matches superusers only: they pass every check, and no role can hold a permission the panel does not know. */
export const SUPERUSER = 'chunk-manager.superuser';

export const chunksKey = ['admin', 'chunk-manager'] as const;

export type Dimension = 'overworld' | 'nether' | 'end';
export type Family = 'load' | 'read' | 'content' | 'save' | 'generation' | 'rewritten' | 'unknown' | 'scan';
export type Verdict = 'not_on_disk' | 'generation_failed' | 'mod_related' | 'corrupted' | 'healthy' | 'unsupported';
export type ProblemState = 'open' | 'ignored' | 'resolved';
export type ServerState = 'offline' | 'starting' | 'stopping' | 'running';

export interface ChunkPosition {
  x: number;
  z: number;
}

/** A dimension of a world on one server. */
export interface Place {
  server: string;
  world: string;
  dimension: Dimension;
}

export interface Problem extends ChunkPosition {
  uuid: string;
  server: { uuid: string; name: string };
  world: string | null;
  dimension: Dimension | null;
  region: string | null;
  signature: { uuid: string; family: Family; title: string; suspects: string[]; chunks: number };
  count: number;
  first_seen: string;
  last_seen: string;
  is_approximate: boolean;
  state: ProblemState;
  verdict: Verdict | null;
  inspected: string | null;
}

export interface ProblemDetails extends Problem {
  sample: string;
  daily: Record<string, number>;
}

export interface ProblemFilter {
  server?: string;
  world?: string;
  dimension?: string;
  family?: string;
  verdict?: string;
  state?: ProblemState;
  signature?: string;
  chunk?: string;
  region?: string;
}

export interface Folder {
  dimension: Dimension;
  path: string;
  modified: string | null;
  is_active: boolean;
}

export interface Scan {
  uuid: string;
  world: string;
  dimension: Dimension;
  is_thorough: boolean;
  status: 'running' | 'done' | 'cancelled' | 'failed';
  error: string | null;
  files_done: number;
  files_total: number;
  chunks: number;
  faults: number;
  findings: { file: string; chunk: ChunkPosition | null; message: string; is_provisional: boolean }[];
  cancel_requested: boolean;
  created_by: string;
  created: string;
  ended: string | null;
}

export interface ServerOverview {
  uuid: string;
  name: string;
  worlds: string[];
  is_monitored: boolean;
  open_problems: number;
  last_error: string | null;
}

export interface ServerDetails {
  uuid: string;
  name: string;
  state: ServerState | null;
  problem: string | null;
  worlds: { name: string; is_main: boolean; folders: Folder[] }[];
  extra_worlds: string[];
  is_monitored: boolean;
  import: { remaining: number } | null;
  is_behind: boolean;
  last_check: string | null;
  last_error: string | null;
  minecraft: string | null;
  software: string | null;
  scans: Scan[];
}

export interface Tally {
  total: number;
  ids: Record<string, number>;
}

export interface ChunkData {
  data_version: number | null;
  status: string | null;
  is_complete: boolean | null;
  inhabited_ticks: number | null;
  sections: number | null;
  block_entities: Tally | null;
  entities: Tally | null;
}

export type Content =
  | { state: 'absent' }
  | { state: 'healthy'; data: ChunkData }
  | { state: 'faulty'; fault: { type: string }; message: string; data: ChunkData | null }
  | { state: 'unsupported'; reason: string };

export interface StoredChunk {
  storage: 'region' | 'entities' | 'poi';
  file: string;
  file_exists: boolean;
  entry: { sector: number; sectors: number; timestamp: number } | null;
  saved: string | null;
  compression: string | null;
  stored_bytes: number | null;
  external_file: string | null;
  content: Content;
  is_provisional: boolean;
}

export interface Assessment {
  verdict: Verdict;
  summary: string;
  evidence: string[];
  warnings: string[];
}

export interface ChunkDetails extends ChunkPosition {
  server: { uuid: string; name: string };
  state: ServerState;
  world: string;
  dimension: Dimension;
  region: string;
  folders: { folder: Folder; parts: StoredChunk[]; assessment: Assessment }[];
  problems: ProblemDetails[];
}

export interface Preview {
  server: { uuid: string; name: string };
  state: ServerState;
  world: string;
  dimension: Dimension;
  folder: string;
  chunks: { chunk: ChunkPosition; verdict: Verdict; summary: string; warnings: string[] }[];
  files: {
    file: string;
    sha256: string | null;
    size: number;
    is_moved: boolean;
    entries: {
      chunk: ChunkPosition;
      slot: number;
      bytes: number | null;
      external_file: string | null;
      is_damaged: boolean;
    }[];
  }[];
  absent: number;
  blockers: string[];
  /** What has to be typed to confirm the deletion. */
  confirmation: string;
}

export interface Confirmation {
  confirmation: string;
  password: string;
}

export interface Operation {
  uuid: string;
  server: { uuid: string | null; name: string };
  kind: 'delete' | 'restore';
  source: string | null;
  world: string;
  dimension: Dimension;
  chunks: ChunkPosition[];
  files: { path: string; size: number }[];
  status: 'running' | 'done' | 'failed' | 'kept' | 'interrupted' | 'rolled_back';
  step: 'locking' | 'backing_up' | 'swapping' | 'verifying' | 'unlocking';
  files_done: number;
  error: string | null;
  created_by: string;
  created: string;
  ended: string | null;
  has_backup: boolean;
  is_restorable: boolean;
  /** Errors about the same chunks since the operation ended. */
  returned: number;
  /** Those that were already known before it. */
  returned_known: number;
}

export interface RestorePreview {
  is_exact: boolean;
  confirmation: string;
  chunks: { chunk: ChunkPosition; is_replaced: boolean; warnings: string[] }[];
  files: { file: string; sha256: string | null }[];
  blockers: string[];
}

export interface ChunkProgress {
  chunk: ChunkPosition;
  progress: 'missing' | 'unfinished' | 'generated' | 'restored' | 'damaged' | 'unsupported';
  saved: string | null;
  teleport: string | null;
  errors: { uuid: string; title: string; is_known: boolean }[];
}

export interface Regeneration {
  state: ServerState;
  is_monitored: boolean;
  uuid_short: string;
  chunks: ChunkProgress[];
}

export type Resolution = 'undo' | 'keep';

export interface Settings {
  check_interval: number;
  keep_resolved_days: number;
  parallel_reads: number;
  max_chunk_size: number;
}

export async function getProblems(
  page: number,
  perPage: number,
  search: string,
  filter: ProblemFilter,
): Promise<Pagination<Problem>> {
  const { data } = await axiosInstance.get(`${baseUrl}/problems`, {
    params: { page, per_page: perPage, search: search || undefined, ...filter },
  });
  const { per_page, ...pagination } = data.problems;

  return { ...pagination, perPage: per_page };
}

export async function getProblem(uuid: string): Promise<ProblemDetails> {
  return (await axiosInstance.get(`${baseUrl}/problems/${uuid}`)).data.problem;
}

export async function getReport(uuid: string): Promise<string> {
  return (await axiosInstance.get(`${baseUrl}/problems/${uuid}/report`)).data.report;
}

export async function updateProblems(problems: string[], state: ProblemState): Promise<void> {
  await axiosInstance.patch(`${baseUrl}/problems`, { problems, state });
}

export async function getServerOverviews(): Promise<ServerOverview[]> {
  return (await axiosInstance.get(`${baseUrl}/servers`)).data.servers;
}

export async function getServerDetails(uuid: string): Promise<ServerDetails> {
  return (await axiosInstance.get(`${baseUrl}/servers/${uuid}`)).data.server;
}

export async function updateServer(uuid: string, isMonitored: boolean, extraWorlds: string[]): Promise<void> {
  await axiosInstance.put(`${baseUrl}/servers/${uuid}`, { is_monitored: isMonitored, extra_worlds: extraWorlds });
}

export async function importLogs(uuid: string): Promise<void> {
  await axiosInstance.post(`${baseUrl}/servers/${uuid}/import`);
}

export async function getChunk({ server, world, dimension }: Place, { x, z }: ChunkPosition): Promise<ChunkDetails> {
  return (await axiosInstance.get(`${baseUrl}/servers/${server}/chunk`, { params: { world, dimension, x, z } })).data
    .chunk;
}

export async function startScan({ server, world, dimension }: Place, isThorough: boolean): Promise<void> {
  await axiosInstance.post(`${baseUrl}/servers/${server}/scans`, { world, dimension, is_thorough: isThorough });
}

export async function cancelScan(uuid: string): Promise<void> {
  await axiosInstance.delete(`${baseUrl}/scans/${uuid}`);
}

export async function getPreview({ server, world, dimension }: Place, chunks: ChunkPosition[]): Promise<Preview> {
  return (await axiosInstance.post(`${baseUrl}/servers/${server}/preview`, { world, dimension, chunks })).data.preview;
}

/** The hashes prove to the backend that the files are still those of the preview. */
const shown = (files: { file: string; sha256: string | null }[]) =>
  Object.fromEntries(files.map(({ file, sha256 }) => [file, sha256]));

export async function deleteChunks(
  { server, world, dimension }: Place,
  chunks: ChunkPosition[],
  preview: Preview,
  confirmation: Confirmation,
): Promise<void> {
  await axiosInstance.post(`${baseUrl}/servers/${server}/deletions`, {
    world,
    dimension,
    chunks,
    files: shown(preview.files),
    ...confirmation,
  });
}

export async function getOperations(server?: string): Promise<Operation[]> {
  return (await axiosInstance.get(`${baseUrl}/operations`, { params: { server } })).data.operations;
}

export async function getRegeneration(operation: string): Promise<Regeneration> {
  return (await axiosInstance.get(`${baseUrl}/operations/${operation}/regeneration`)).data.regeneration;
}

export async function getRestorePreview(operation: string, chunks: ChunkPosition[]): Promise<RestorePreview> {
  return (await axiosInstance.post(`${baseUrl}/operations/${operation}/restore-preview`, { chunks })).data.preview;
}

export async function restoreChunks(
  operation: string,
  chunks: ChunkPosition[],
  preview: RestorePreview,
  replaceNewer: boolean,
  confirmation: Confirmation,
): Promise<void> {
  await axiosInstance.post(`${baseUrl}/operations/${operation}/restores`, {
    chunks,
    files: shown(preview.files),
    replace_newer: replaceNewer,
    ...confirmation,
  });
}

export async function resolveOperation(
  operation: string,
  resolution: Resolution,
  confirmation: Confirmation,
): Promise<void> {
  await axiosInstance.post(`${baseUrl}/operations/${operation}/resolve`, { resolution, ...confirmation });
}

export async function deleteBackup(operation: string, confirmation: Confirmation): Promise<void> {
  await axiosInstance.post(`${baseUrl}/operations/${operation}/delete-backup`, confirmation);
}

export async function getSettings(): Promise<Settings> {
  return (await axiosInstance.get(`${baseUrl}/settings`)).data.settings;
}

export async function updateSettings(settings: Settings): Promise<Settings> {
  return (await axiosInstance.put(`${baseUrl}/settings`, settings)).data.settings;
}
