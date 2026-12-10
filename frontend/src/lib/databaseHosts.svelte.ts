// Database host endpoints of the web UI (crates/coolify-api/src/ui_database_hosts.rs, ADR 0016). coolify-rs's
// own: Coolify has no database hosts, so nothing here is a port. While the feature is off every endpoint
// answers 404 and the UI adds nothing.
import { ApiError, csrf, request, sessionLost } from './api';
import { parseTimestamp } from './format';

export type JobState = 'queued' | 'waiting' | 'running' | 'succeeded' | 'failed';
export type Level = 'step' | 'ok' | 'info' | 'warn' | 'error';

/** Why a server cannot become a database host. */
export interface Reason {
  code: string;
  message: string;
}

export interface HostServer {
  uuid: string;
  name: string | null;
  ip: string | null;
}

/** A database host as the list shows it. */
export interface Host {
  uuid: string;
  state: string;
  engines: unknown;
  created_at: string;
  updated_at: string;
  server: HostServer;
  /** What the list shows of the host's last overview; only in the list. */
  summary?: HostSummary;
}

/** The list's summary of a host's last overview, which coolify-rs reads every minute. `observed_at` is RFC 3339;
 * the other times are Unix seconds. */
export interface HostSummary {
  /** When the overview was last read successfully; `null` while no read has worked. */
  observed_at: string | null;
  /** `null` before any read; `false` when the last read failed, so the figures are older; `true` when it worked. */
  live: boolean | null;
  /** A reading that worked but is old: the host is in a state the poller does not read, or the poller stopped. */
  stale?: boolean;
  engines: { engine: string; version: string | null; health: string | null; instances?: number | null }[];
  /** Open problems of the health checks. */
  problems: number | null;
  backups: { on: boolean; last: number | null } | null;
  next_window: number | null;
}

/** A backup in S3 that a recovery can start from (`recover_runs`). */
export interface RecoverRun {
  run: string;
  status: string | null;
  /** When the backup started (from its run), RFC 3339. */
  started: string | null;
  /** When it was complete: the manifest's time. */
  completed: string | null;
  /** The id of the server that made it. */
  server: string | null;
  /** It holds the files part (keys, certificates, settings) that a recovery needs. */
  files: boolean;
  latest: boolean;
}

/** What the Recover page sends: the S3 settings, and the S3 secret and the backup key apart. */
export interface RecoverInput {
  values: Record<string, string>;
  secrets: Record<string, string>;
}

/** Where a database host runs (ADR 0021): on a server of its own, or beside coolify-rs on the server it runs on. The
 * server decides it, never a form. */
export type Placement = 'dedicated' | 'shared';

export interface EligibleServer extends HostServer {
  placement: Placement;
  eligible: boolean;
  reasons: Reason[];
}

/** A task on a server: the same id on the server and in coolify-rs. */
export interface Job {
  id: string;
  action: string;
  summary: unknown;
  state: JobState;
  exit_code: number | null;
  progress: { done: number; total: number } | null;
  created_at: string;
  started_at: string | null;
  finished_at: string | null;
  /** What the host's task reported when it ended: a restore's safety copies, an export's file. */
  result?: unknown;
  /** Who started it: a name ("A removed user" once the user is gone), or `null` when no user did, as coolify-rs's
   * own checks. Only in the Activity list. */
  by?: string | null;
}

export interface Line {
  seq: number;
  ts: string;
  level: Level;
  component: string;
  msg: string;
}

export interface ServerStatus {
  host: Omit<Host, 'server'> | null;
  placement: Placement;
  eligible: boolean;
  reasons: Reason[];
  admin: boolean;
}

export interface JobsPage {
  jobs: Job[];
  total: number;
  page: number;
  per_page: number;
  /** The kinds of task the server has run, for the filter. */
  actions: string[];
}

/** The Activity list's filter: `active` is queued, waiting or running. */
export interface JobsFilter {
  state: '' | 'active' | 'succeeded' | 'failed';
  action: string;
}

export interface JobLog {
  job: Job;
  lines: Line[];
  /** The last line's number; ask again with `after` set to it. */
  next: number;
}

/** How a setting appears in the forms (crates/coolify-dbhost/src/form.rs). */
export interface FormGroup {
  id: string;
  title: string;
  description: string;
}

export interface FormField {
  key: string;
  group: string;
  label: string;
  help: string;
  control: 'text' | 'toggle' | 'number' | 'addresses' | 'choice' | 'secret';
  options?: string[];
  default: string;
  /** The settings page may change it after setup. */
  editable: boolean;
  /** The setup component a toggle turns on. */
  component?: string;
  /** Addresses that may reach a database engine: the team's servers are offered. */
  offers_servers: boolean;
}

export interface Facts {
  ram_mb: number;
  cpus: number;
  disk_gb: number;
}

/** The capacity plan (crates/coolify-dbhost/src/capacity.rs), in MB and GB. */
export interface Plan {
  ram: number;
  cpus: number;
  disk: number;
  system: number;
  mysql: number;
  pool: number;
  postgresql: number;
  shared_buffers: number;
  cache: number;
  left: number;
  redis_limit: number;
  redis_count: number;
  disk_data: number;
  disk_backups: number;
  disk_system: number;
  disk_free: number;
  backup_server_days: number;
  mysql_enabled: boolean;
  postgres_enabled: boolean;
  /** A shared host's part of the server (ADR 0021): the server's whole memory, and the share `ram` is. Absent on a
   * dedicated host, whose plan is the whole server. */
  share?: { server_ram: number; percent: number };
}

export interface Capacity {
  plan: Plan | null;
  text?: string;
  warning?: string | null;
  error?: string;
}

/** What "Make Database Host" starts from on a checked server. */
export interface Setup {
  placement: Placement;
  facts: Facts;
  available: string[];
  /** coolify-rs's address as the server sees it. */
  client: string | null;
  profile: { id: string; name: string } | null;
  values: Record<string, string>;
}

/** A change of settings: secrets travel apart, and an empty secret means "keep". */
export interface SettingsChange {
  values: Record<string, string>;
  remove?: string[];
  secrets?: Record<string, string>;
}

export interface CheckResult {
  ok: true;
  changed: string[];
  modules: { module: string; title: string; description: string; available: boolean }[];
  /** Which backups the settings turn on. */
  backups: { local: boolean; s3: boolean };
  resolved: Record<string, string>;
  capacity: Capacity;
}

/** A read, or the last one with its age when the host cannot be reached. */
export interface Observed<T> {
  data: T;
  observed_at: string;
  live: boolean;
  error: string | null;
  host: Omit<Host, 'server'>;
  admin: boolean;
}

export interface SettingsData {
  enrolled: boolean;
  /** A secret is only `{ set }`. */
  values: Record<string, string | { set: boolean } | null>;
  resolved: Record<string, string>;
  problems: { key: string | null; message: string }[];
  facts: Facts;
  capacity: Capacity;
  available: string[];
}

export interface GuardState {
  family: number;
  active: boolean;
}

export interface FirewallRule {
  port: number;
  proto: string;
  source: string;
}

export interface FirewallData {
  installed: boolean;
  guard: GuardState[];
  engines: { engine: string; enabled: boolean; port: number | null; sources: string[] }[];
  rules: FirewallRule[];
  published: { container: string; port: number; proto: string; local: boolean; sources: string[] }[];
  trusted_interfaces: string[];
}

export interface OverviewData {
  enrolled: boolean;
  facts: Facts;
  memory: { total_mb: number | null; available_mb: number | null };
  disk: { size_gb: number | null; used_gb: number | null; available_gb: number | null };
  load: number[];
  uptime_seconds: number | null;
  capacity: Capacity;
  guard: GuardState[];
  reboot_required: boolean;
  lockout_rollback: { job: string; what: string; at: string } | null;
  available: string[];
  backups: BackupStatus;
  /** Restarts that wait for the maintenance window; "Apply Now" runs the module with `apply_now`. */
  restarts?: WaitingRestart[];
  monitoring?: MonitoringStatus;
  engines?: EngineStatus[];
  /** `null` when systemd did not answer; missing from an older agent. */
  timers?: TimerStatus[] | null;
  /** `null` when Docker could not list them. */
  containers?: ContainerStatus[] | null;
}

/** An engine on the Overview: MySQL and PostgreSQL with their health, version and connections; Redis counted. */
export interface EngineStatus {
  engine: string;
  /** Docker's health of the container: healthy, unhealthy, starting, none, stopped or missing. */
  health?: string;
  version?: string | null;
  connections?: number | null;
  max_connections?: number | null;
  instances?: number;
  healthy?: number;
}

/** A timer of the host; times are Unix seconds, 0 for never or not scheduled. */
export interface TimerStatus {
  unit: string;
  enabled: boolean;
  active: boolean;
  next: number;
  last: number;
  /** How its service ended last, as systemd says it: success, exit-code, … */
  result: string;
}

/** A container of the host, as Docker lists it. */
export interface ContainerStatus {
  name: string;
  /** running, exited, restarting, … */
  state: string;
  /** Docker's own line, such as "Up 2 hours (healthy)". */
  status: string;
  image: string;
  /** The health check's verdict while it runs: healthy, unhealthy or starting; `null` without one. */
  health?: string | null;
}

export interface WaitingRestart {
  module: string;
  title: string;
  /** For Redis: every project whose Redis waits. Apply Now restarts all of them, so they are one entry. */
  projects?: string[];
}

/** The health checks and the maintenance window; times are Unix seconds, 0 for never or not scheduled. */
export interface MonitoringStatus {
  installed: boolean;
  /** A webhook is set. */
  alerts: boolean;
  schedule: string;
  restart_policy: 'auto' | 'always' | 'never' | string;
  next_window: number;
  last_window: number;
  next_check: number;
  open: number;
}

/** One open problem of the health checks. */
export interface HealthProblem {
  key: string;
  title: string;
  severity: 'critical' | 'warning' | string;
  /** How many checks in a row found it. */
  count: number;
  /** When the last alert about it went out; null while none did. */
  alerted: string | null;
}

export interface WatchdogData {
  open: HealthProblem[];
  last_run: string | null;
  /** The maintenance window runs now: the container checks wait for it. */
  maintenance: boolean;
}

/** Where backups go and how they stand; times are Unix seconds, 0 for never. */
export interface BackupStatus {
  local: boolean;
  s3: boolean;
  last?: number;
  last_verified?: number;
  /** The server has a backup key. */
  key?: boolean;
  /** A copy of the key outside the server is confirmed. */
  key_saved?: boolean;
  /** When backups run, a systemd calendar expression (`BACKUP_ONCALENDAR`). */
  schedule?: string;
  /** When the backup and the check run next, as systemd computed it; Unix seconds, 0 when not scheduled. */
  next?: number;
  next_check?: number;
}

/** Why the backup key needs a copy off the server, the same words wherever it is asked for. */
export const KEY_NOTICE =
  'Every backup is encrypted with a key that exists only on this server. Without a copy elsewhere, a lost server means backups that cannot be opened.';

/** A backup in one repository. `safety` is the copy taken before a delete, a restore or an import. */
export interface BackupRun {
  run: string;
  status: 'complete' | 'partial' | 'safety' | string;
}

export interface BackupRepository {
  /** `server` (on this server) or `s3`. */
  repository: string;
  /** `ready`, `missing`, or why it cannot be read. */
  state: string;
  /** Newest first. */
  runs: BackupRun[];
}

export interface BackupsData {
  repositories: BackupRepository[];
  status: BackupStatus;
}

/** One part of a backup: a database, a Redis, or the configuration. */
export interface BackupItem {
  item: string;
  kind: string;
  size: number;
  added: number;
  name?: string;
}

export interface BackupDetail {
  run: string;
  status: string;
  host: string;
  completed: number;
  items: BackupItem[];
  errors: string[];
  repository: string;
}

/** What a restore can take from a backup, as the server lists it: `source` is the backup's part that holds it (a
 *  MySQL database is in the full dump); `everything` comes last with the size of all of them. */
export interface Restorable {
  item: string;
  source: string;
  size?: number;
}

/** A restorable period, in UTC as `YYYY-MM-DD HH:MM:SS`. */
export interface PitrWindow {
  repo: string;
  from: string;
  to: string;
}

export interface PitrData {
  postgresql: { repos?: PitrWindow[] };
  mysql: Partial<PitrWindow>;
}

/** A project's database on one engine. */
export interface DatabaseRow {
  project: string;
  engine: string;
  /** The database, or the container of a Redis. */
  name: string;
  prefix: string;
  user: string;
  databases: number;
  /** Bytes of data; null while the engine cannot be read. */
  bytes: number | null;
  state: string;
  /** A Redis's own memory limit; null for a shared server. */
  memory_mb: number | null;
  /** A Redis that is a cache: its keys give way and it keeps nothing on disk. */
  cache?: boolean;
  /** The public port, when other servers may connect. */
  port: number | null;
  sources: string[];
}

/** Any database on the server, with the project it belongs to. */
export interface AnyDatabase {
  engine: string;
  database: string;
  project: string;
  kind: 'project' | 'tenant' | 'copy' | 'none' | string;
  bytes: number;
}

export interface DatabasesData {
  rows: DatabaseRow[];
  engines: { engine: string; enabled: boolean; state: string }[];
  /** The engines a new project can use: on in Settings, and set up by this agent. */
  available: string[];
  /** The engines this agent can set up at all. */
  supported?: string[];
  /** The memory limit a new Redis gets unless the project names one. */
  redis_memory_mb?: number;
  /** The connections PostgreSQL takes in all; a role's limit stays below it. */
  postgres_connections?: number;
  /** The name clients outside the server connect to; empty while it is not set. */
  public_host?: string;
  /** The PostgreSQL extensions a project may have. */
  extensions?: string[];
  all?: AnyDatabase[];
}

/** The connection details of a project's database. They hold the password. */
export interface Connection {
  project: string;
  engine: string;
  database: string;
  user: string;
  prefix?: string;
  memory_mb?: number;
  cache?: boolean;
  port?: number | null;
  sources?: string[];
  env: string;
  values: { key: string; value: string }[];
  ca: string;
}

/** A new project as the form sends it. */
export interface ProjectInput {
  name: string;
  engines: string[];
  prefix: string;
  /** PostgreSQL: extensions from {@link DatabasesData.extensions}. */
  extensions: string[];
  /** PostgreSQL: the role's connection limit; null for the server's. */
  connections: number | null;
  /** Redis: the memory limit; null for the host's default. */
  memory_mb: number | null;
  /** Redis: a cache instead of a durable store. */
  cache: boolean;
}

/** The names a new project would get. */
export interface ProjectCheck {
  name: string;
  engines: string[];
  mysql?: { database: string; username: string; prefix: string };
  postgresql?: { database: string; username: string; extensions: string[]; connections: number | null };
  redis?: { name: string; memory_mb: number; cache: boolean };
  /** Room for the new Redis beside the others; absent while the host cannot say. */
  redis_room?: { fits: boolean; more: number } | null;
}

/** A restore as the agent reads it: the part, the backup or the point in time, and the database it writes. */
export interface RestoreSpec {
  /** `managed-mysql/shop`, `managed-postgresql`, `redis/shop`, `everything`, … */
  item: string;
  /** A backup's name; none for the newest. */
  run?: string;
  /** Where that backup is kept: `server` or `s3`. */
  from?: string;
  /** A new database beside the original. */
  as?: string;
  /** A point in time, UTC as `YYYY-MM-DD HH:MM:SS`, or `latest` for a whole PostgreSQL server. */
  until?: string;
  /** A whole MySQL server: the projects' accounts get their passwords from the backup. */
  with_accounts?: boolean;
}

/** What a restore will do, as the server words it. */
export interface RestoreReview {
  spec: RestoreSpec;
  /** What to type to confirm: the database or project, or a phrase for a whole server. */
  confirmation: string;
  review: { changes: string; safety: string; duration: string; undo: string; confirm: string };
}

/** A safety copy a restore or an import took: restoring it puts the earlier state back. */
export interface Undo {
  item: string;
  run: string;
  from: string;
}

/** The file an export wrote on the server. */
export interface ExportFile {
  file: string;
  engine: string;
  database: string;
  size: number;
  sha256: string;
}

/** The safety copies in a task's result. */
export function undoOf(job: Job | null): Undo[] {
  const r = (job?.result ?? null) as { undo?: unknown } | null;
  return Array.isArray(r?.undo)
    ? r.undo.filter((u): u is Undo => !!u && typeof u.item === 'string' && typeof u.run === 'string' && typeof u.from === 'string')
    : [];
}

/** The file of a finished export. */
export function exportOf(job: Job | null): ExportFile | null {
  const r = (job?.result ?? null) as Partial<ExportFile> | null;
  return job?.action === 'database_export' && r && typeof r.file === 'string' ? (r as ExportFile) : null;
}

/** The Restore page of a host, with a spec to start from. */
export function restoreHref(uuid: string, spec: Partial<RestoreSpec> = {}): string {
  const q = new URLSearchParams();
  for (const [k, v] of Object.entries(spec)) if (v !== undefined && v !== '' && v !== false) q.set(k, String(v));
  const query = q.toString();
  return `/server/${encodeURIComponent(uuid)}/database-host/restore${query ? `?${query}` : ''}`;
}

/** Where the browser downloads the host's CA certificate from. Every member may. */
export function caHref(uuid: string): string {
  return `/ui/database-hosts/${encodeURIComponent(uuid)}/ca.pem`;
}

/** Where the browser downloads a task's whole log from. */
export function jobLogHref(uuid: string, id: string): string {
  return `/ui/database-hosts/${encodeURIComponent(uuid)}/jobs/${encodeURIComponent(id)}/log`;
}

/** Downloads `href` as `filename`. A refusal or an unreachable server throws its message as an `ApiError`, so the
 * page shows it instead of the browser saving an error page. */
export async function downloadFile(href: string, filename: string): Promise<void> {
  const res = await fetch(href, { credentials: 'same-origin' });
  if (res.status === 401) sessionLost(href);
  if (!res.ok) {
    const text = await res.text();
    let message = `Request failed (${res.status})`;
    try {
      const d = JSON.parse(text) as { message?: string };
      if (d.message) message = d.message;
    } catch {
      /* not JSON: the status says it */
    }
    throw new ApiError(res.status, message);
  }
  const url = URL.createObjectURL(await res.blob());
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** A server version as a short label: "18.1 (Debian 18.1-1)" reads "18.1". */
export function shortVersion(version: string | null | undefined): string {
  return (version ?? '').trim().split(/\s+/)[0] ?? '';
}

/** A timer's unit as the Overview names it. */
export function timerTitle(unit: string): string {
  return (
    (
      {
        'coolify-dbhost-backup': 'Backups',
        'coolify-dbhost-backup-verify': 'Backup Check',
        'coolify-dbhost-watchdog': 'Health Checks',
        'coolify-dbhost-maintenance': 'Maintenance Window',
      } as Record<string, string>
    )[unit] ?? unit
  );
}

/** Where the browser downloads an export from. */
export function exportHref(uuid: string, file: string): string {
  return `/ui/database-hosts/${encodeURIComponent(uuid)}/exports/${encodeURIComponent(file)}`;
}

/** What each PostgreSQL extension is for; the list itself comes from the host. */
export const EXTENSION_PURPOSE: Record<string, string> = {
  btree_gin: 'B-tree behaviour in GIN indexes',
  btree_gist: 'B-tree behaviour in GiST indexes',
  citext: 'Case-insensitive text',
  fuzzystrmatch: 'Similar-sounding words',
  hstore: 'Key–value pairs in a column',
  pg_stat_statements: 'Query statistics',
  pg_trgm: 'Similarity search with trigrams',
  pgcrypto: 'Hashing and encryption functions',
  unaccent: 'Search without accents',
  'uuid-ossp': 'UUID generation',
  vector: 'Vector similarity search (pgvector)',
};
const server = (uuid: string) => `/ui/database-hosts/${encodeURIComponent(uuid)}`;
const database = (uuid: string, project: string, engine: string) =>
  `${server(uuid)}/databases/${encodeURIComponent(project)}/${encodeURIComponent(engine)}`;

export const databaseHostsUi = {
  nav: () => request<{ enabled: boolean; admin: boolean; servers: string[] }>('GET', '/ui/database-hosts/nav'),
  list: () => request<{ hosts: Host[]; admin: boolean }>('GET', '/ui/database-hosts'),
  eligible: () => request<{ servers: EligibleServer[] }>('GET', '/ui/database-hosts/eligible-servers'),
  preflight: (uuid: string) => request<{ job: Job }>('POST', '/ui/database-hosts/preflight', { server: uuid }),
  status: (uuid: string) => request<ServerStatus>('GET', `${server(uuid)}/status`),
  jobs: (uuid: string, page: number, filter: JobsFilter = { state: '', action: '' }) => {
    const q = new URLSearchParams({ page: String(page) });
    if (filter.state) q.set('state', filter.state);
    if (filter.action) q.set('action', filter.action);
    return request<JobsPage>('GET', `${server(uuid)}/jobs?${q}`);
  },
  job: (uuid: string, id: string, after: number) =>
    request<JobLog>('GET', `${server(uuid)}/jobs/${encodeURIComponent(id)}?after=${after}`),
  /** The settings form of the server's host, or of a dedicated host without a server. */
  form: (uuid?: string) =>
    request<{ placement: Placement; groups: FormGroup[]; fields: FormField[] }>(
      'GET',
      uuid ? `/ui/database-hosts/form?server=${encodeURIComponent(uuid)}` : '/ui/database-hosts/form',
    ),
  setup: (uuid: string) => request<Setup>('GET', `/ui/database-hosts/setup?server=${encodeURIComponent(uuid)}`),
  check: (uuid: string, change: SettingsChange) =>
    request<CheckResult>('POST', '/ui/database-hosts/check', { server: uuid, ...change }),
  enroll: (uuid: string, change: SettingsChange, password: string) =>
    request<{ job: Job }>('POST', '/ui/database-hosts', { server: uuid, ...change, password }),
  recoverRuns: (uuid: string, input: RecoverInput) =>
    request<{ runs: RecoverRun[] }>('POST', '/ui/database-hosts/recover/runs', { server: uuid, ...input }),
  recover: (uuid: string, input: RecoverInput, run: string, password: string) =>
    request<{ job: Job }>('POST', '/ui/database-hosts/recover', { server: uuid, ...input, run, password }),
  agentUpdate: (uuid: string) => request<{ job: Job }>('POST', `${server(uuid)}/agent/update`),
  remove: (uuid: string, input: { password: string; confirm: string; stop_timers: boolean; remove_agent: boolean }) =>
    request<{ job: Job }>('DELETE', server(uuid), input),
  forget: (uuid: string, input: { password: string; confirm: string }) =>
    request<{ forgotten: boolean }>('DELETE', server(uuid), { ...input, forget: true }),
  overview: (uuid: string) => request<Observed<OverviewData>>('GET', `${server(uuid)}/overview`),
  settings: (uuid: string) => request<Observed<SettingsData>>('GET', `${server(uuid)}/settings`),
  firewall: (uuid: string) => request<Observed<FirewallData>>('GET', `${server(uuid)}/firewall`),
  settingsCheck: (uuid: string, change: SettingsChange) =>
    request<CheckResult>('POST', `${server(uuid)}/settings/check`, change),
  settingsSave: (uuid: string, change: SettingsChange) =>
    request<{ job: Job }>('PATCH', `${server(uuid)}/settings`, change),
  runModule: (uuid: string, module: string, applyNow = false) =>
    request<{ job: Job }>('POST', `${server(uuid)}/modules/${encodeURIComponent(module)}`, applyNow ? { apply_now: true } : undefined),
  watchdog: (uuid: string) => request<Observed<WatchdogData>>('GET', `${server(uuid)}/watchdog`),
  alertTest: (uuid: string) => request<{ job: Job }>('POST', `${server(uuid)}/alerts/test`),
  firewallServers: (uuid: string) => request<{ servers: HostServer[] }>('GET', `${server(uuid)}/firewall/servers`),
  firewallAllow: (uuid: string, port: string, sources: string[]) =>
    request<{ job: Job }>('POST', `${server(uuid)}/firewall/rules`, { port, sources }),
  firewallDeny: (uuid: string, port: string) =>
    request<{ job: Job }>('DELETE', `${server(uuid)}/firewall/rules`, { port }),
  databases: (uuid: string, all: boolean) =>
    request<Observed<DatabasesData>>('GET', `${server(uuid)}/databases${all ? '?all=1' : ''}`),
  connection: (uuid: string, project: string, engine: string) =>
    request<Connection>('GET', database(uuid, project, engine)),
  projectCheck: (uuid: string, input: ProjectInput) =>
    request<ProjectCheck>('POST', `${server(uuid)}/projects/check`, input),
  projectCreate: (uuid: string, input: ProjectInput) =>
    request<{ job: Job }>('POST', `${server(uuid)}/projects`, input),
  databaseTest: (uuid: string, project: string, engine: string) =>
    request<{ job: Job }>('POST', `${database(uuid, project, engine)}/test`),
  databasePassword: (uuid: string, project: string, engine: string, confirm: string) =>
    request<{ job: Job }>('POST', `${database(uuid, project, engine)}/password`, { confirm }),
  redisAllow: (uuid: string, project: string, sources: string[]) =>
    request<{ job: Job }>('POST', `${database(uuid, project, 'redis')}/allow`, { sources }),
  redisDeny: (uuid: string, project: string) => request<{ job: Job }>('POST', `${database(uuid, project, 'redis')}/deny`),
  redisMemory: (uuid: string, project: string, memoryMb: number) =>
    request<{ job: Job }>('PATCH', `${database(uuid, project, 'redis')}/memory`, { memory_mb: memoryMb }),
  databaseDelete: (uuid: string, project: string, engine: string, input: { confirm: string; password: string; drop: boolean }) =>
    request<{ job: Job }>('DELETE', database(uuid, project, engine), input),
  backups: (uuid: string) => request<Observed<BackupsData>>('GET', `${server(uuid)}/backups`),
  pitr: (uuid: string) => request<Observed<PitrData>>('GET', `${server(uuid)}/backups/pitr`),
  backup: (uuid: string, run: string) =>
    request<{ backup: BackupDetail; restorable: Restorable[] }>('GET', `${server(uuid)}/backups/${encodeURIComponent(run)}`),
  backupRun: (uuid: string) => request<{ job: Job }>('POST', `${server(uuid)}/backups/run`),
  backupVerify: (uuid: string, run?: string) =>
    request<{ job: Job }>('POST', `${server(uuid)}/backups/verify`, run ? { run } : {}),
  backupSync: (uuid: string) => request<{ job: Job }>('POST', `${server(uuid)}/backups/sync`),
  backupFreeSpace: (uuid: string) => request<{ job: Job }>('POST', `${server(uuid)}/backups/free-space`),
  keySaved: (uuid: string) => request<{ job: Job }>('POST', `${server(uuid)}/backups/key-saved`),
  restoreCheck: (uuid: string, spec: RestoreSpec) => request<RestoreReview>('POST', `${server(uuid)}/restores/check`, spec),
  restoreStart: (uuid: string, spec: RestoreSpec, confirm: string, password: string) =>
    request<{ job: Job }>('POST', `${server(uuid)}/restores`, { ...spec, confirm, password }),
  databaseExport: (uuid: string, project: string, engine: string, databaseName: string) =>
    request<{ job: Job }>('POST', `${database(uuid, project, engine)}/export`, { database: databaseName }),
  databaseImport: (uuid: string, project: string, engine: string, input: { database: string; upload: string; confirm: string }) =>
    request<{ job: Job }>('POST', `${database(uuid, project, engine)}/import`, input),
  /** One Dropzone chunk of an import's dump; the last one answers with the name of the file on the server. */
  importChunk: async (uuid: string, form: FormData, signal?: AbortSignal): Promise<{ upload?: string; filename?: string; size?: number }> => {
    const res = await fetch(`${server(uuid)}/imports/uploads`, {
      method: 'POST',
      body: form,
      signal,
      credentials: 'same-origin',
      headers: { Accept: 'application/json', 'X-CSRF-Token': csrf() },
    });
    const body = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(body?.errors?.file?.[0] ?? body?.message ?? 'The upload failed.');
    return body;
  },
};

/** Where a backup is kept, as the page names it. */
export function repositoryTitle(repository: string): string {
  return ({ server: 'On this server', s3: 'In S3' } as Record<string, string>)[repository] ?? repository;
}

/** The time in a backup's name, `20261201T020000Z` or with `-safety` after it. */
export function runTime(run: string): Date | null {
  const m = /^(\d{4})(\d{2})(\d{2})T(\d{2})(\d{2})(\d{2})Z/.exec(run);
  if (!m) return null;
  const d = new Date(Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6]));
  return Number.isNaN(d.getTime()) ? null : d;
}

/** A time the agent writes in UTC as `YYYY-MM-DD HH:MM:SS`. */
export function utcTime(text: string | null | undefined): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2}):(\d{2})$/.exec(text ?? '');
  if (!m) return null;
  const d = new Date(Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6]));
  return Number.isNaN(d.getTime()) ? null : d;
}

/** A moment as the timeline and the backups table write it, in the reader's time zone: "Dec 1, 2:00 AM". */
export function shortTime(d: Date | null): string {
  return d ? d.toLocaleString('en-US', { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }) : '';
}

/** How a backup's state reads: a word, an icon, and the icon's color. */
export function backupStateView(status: string): { label: string; icon: string; tone: string } {
  switch (status) {
    case 'complete':
      return { label: 'Complete', icon: 'check-circle', tone: 'text-emerald-600 dark:text-emerald-400' };
    case 'partial':
      return { label: 'Partial', icon: 'alert-triangle', tone: 'text-warning-700 dark:text-warning-400' };
    case 'safety':
      return { label: 'Safety copy', icon: 'shield-star', tone: 'text-coollabs dark:text-brand-light' };
    default:
      return { label: status, icon: 'info-circle', tone: 'text-neutral-500 dark:text-fg-dim' };
  }
}

/** A part of a backup as the page names it. */
export function partTitle(item: string): string {
  if (item === 'files') return 'Keys, certificates and configuration';
  if (item === 'managed-mysql/full') return 'MySQL: every database';
  if (item === 'managed-mysql/accounts') return 'MySQL: accounts';
  if (item === 'managed-postgresql/globals') return 'PostgreSQL: roles';
  const [kind, ...rest] = item.split('/');
  const name = rest.join('/');
  if (kind === 'managed-mysql') return `MySQL: ${name}`;
  if (kind === 'managed-postgresql') return `PostgreSQL: ${name}`;
  if (kind === 'redis') return `Redis: ${name}`;
  return item;
}

/** What a restore's item restores, as the page names it. */
export function restoreTitle(item: string): string {
  if (item === 'everything') return 'Everything';
  if (item === 'managed-mysql' || item === 'managed-mysql/full') return 'Every MySQL database';
  if (item === 'managed-postgresql') return 'The whole PostgreSQL server';
  return partTitle(item);
}

/** An engine's name. Anything else a host answers is never shown as it is. */
export function engineTitle(engine: string): string {
  return ({ mysql: 'MySQL', postgresql: 'PostgreSQL', redis: 'Redis' } as Record<string, string>)[engine] ?? 'Unknown Engine';
}

/** Bytes as "512 KB", "1.4 GB"; a dash while the engine cannot be read. */
export function sizeText(bytes: number | null | undefined): string {
  if (bytes == null) return '—';
  const units = ['bytes', 'KB', 'MB', 'GB', 'TB'];
  let n = bytes;
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i += 1;
  }
  return i === 0 ? `${n} bytes` : `${n < 10 ? n.toFixed(1) : Math.round(n)} ${units[i]}`;
}

/** Seconds as "3 days", "5 hours" or "12 minutes". */
export function uptime(seconds: number | null | undefined): string {
  if (seconds == null) return '';
  const units: [number, string][] = [
    [86400, 'day'],
    [3600, 'hour'],
    [60, 'minute'],
  ];
  for (const [size, name] of units) {
    const n = Math.floor(seconds / size);
    if (n >= 1) return `${n} ${name}${n === 1 ? '' : 's'}`;
  }
  return 'less than a minute';
}

/** A reason that follows "…could not reach the server": `: reason.`, or just `.` when there is none. */
export function sentence(reason: string | null | undefined): string {
  if (!reason) return '.';
  return /[.!?]$/.test(reason) ? `: ${reason}` : `: ${reason}.`;
}

/** A time in the reader's own time zone, as the task logs show their times. */
export function localDateTime(ts: string | null | undefined): string {
  // English month names, as every other date of the UI ("Dec 3, 2026"), in the reader's time zone.
  return parseTimestamp(ts)?.toLocaleString('en-US', { dateStyle: 'medium', timeStyle: 'short' }) ?? '';
}

/** A component's title, as the agent names it. */
export function componentTitle(module: string): string {
  const titles: Record<string, string> = {
    preflight: 'Server Check',
    harden: 'Server Hardening',
    mysql: 'MySQL',
    postgresql: 'PostgreSQL',
    redis: 'Redis',
    backups: 'Backups',
    monitoring: 'Monitoring',
  };
  return titles[module] ?? module;
}

export const isFinal = (state: JobState) => state === 'succeeded' || state === 'failed';

/** A task's name, from its action. */
export function taskName(action: string): string {
  const names: Record<string, string> = {
    preflight: 'Check server',
    enroll: 'Set up database host',
    recover: 'Recover database host',
    agent_update: 'Update agent',
    remove: 'Remove database host',
    settings_set: 'Change settings',
    module: 'Run setup again',
    firewall_allow: 'Open port',
    firewall_deny: 'Close port',
    database_create: 'Create project',
    database_test: 'Test project account',
    database_rotate: 'New project password',
    database_allow: 'Open Redis to other servers',
    database_deny: 'Close Redis to other servers',
    database_resize: 'Change Redis memory limit',
    database_delete: 'Delete project',
    backup_run: 'Back up',
    backup_verify: 'Check and test-restore backups',
    backup_sync: 'Copy backups to S3',
    backup_free_space: 'Free up backup space',
    backup_unpause: 'Let go of frozen Redis',
    key_saved: 'Confirm backup key saved',
    alert_test: 'Send test alert',
    maintenance_run: 'Run maintenance window',
    restore: 'Restore',
    database_export: 'Export database',
    database_import: 'Import database',
  };
  return names[action] ?? action.replace(/_/g, ' ').replace(/^./, (c) => c.toUpperCase());
}

/** What a task changed, from the summary coolify-rs recorded: the settings, the component or the port. */
export function taskDetail(job: Job): string {
  const s = (job.summary ?? {}) as Record<string, unknown>;
  const list = (v: unknown) => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);
  switch (job.action) {
    case 'settings_set':
      return [...Object.keys((s.values ?? {}) as Record<string, unknown>), ...list(s.remove), ...list(s.secrets)].join(', ');
    case 'module':
      return typeof s.module === 'string' ? `${componentTitle(s.module)}${s.apply_now === true ? ', applied now' : ''}` : '';
    case 'firewall_allow':
      return s.port != null ? `${s.port} for ${list(s.sources).join(', ')}` : '';
    case 'firewall_deny':
      return s.port != null ? String(s.port) : '';
    case 'database_create':
      return typeof s.name === 'string' ? `${s.name} on ${list(s.engines).map(engineTitle).join(', ')}` : '';
    case 'database_test':
    case 'database_rotate':
      return typeof s.project === 'string' && typeof s.engine === 'string' ? `${s.project} on ${engineTitle(s.engine)}` : '';
    case 'database_allow':
      return typeof s.project === 'string' ? `${s.project} for ${list(s.sources).join(', ')}` : '';
    case 'database_deny':
      return typeof s.project === 'string' ? s.project : '';
    case 'database_delete':
      return typeof s.project === 'string' && typeof s.engine === 'string'
        ? `${s.project} on ${engineTitle(s.engine)}${s.engine === 'mysql' && s.drop ? ', with its databases' : ''}`
        : '';
    case 'backup_verify':
      return typeof s.run === 'string' ? shortTime(runTime(s.run)) : '';
    case 'recover':
      return typeof s.run === 'string' ? `from ${shortTime(runTime(s.run)) || s.run}` : 'from the newest backup';
    case 'remove':
      return s.remove_agent === true
        ? 'with the timers and the agent'
        : s.stop_timers === true
          ? 'with the timers'
          : 'the timers and the agent stay';
    case 'restore': {
      if (typeof s.item !== 'string') return '';
      const what = restoreTitle(s.item);
      const into = typeof s.as === 'string' ? ` as ${s.as}` : '';
      const when =
        s.until === 'latest'
          ? ', to the newest state'
          : typeof s.until === 'string'
            ? `, to ${s.until} UTC`
            : typeof s.run === 'string'
              ? `, from ${shortTime(runTime(s.run)) || s.run}`
              : '';
      return `${what}${into}${when}`;
    }
    case 'database_export':
    case 'database_import':
      return typeof s.database === 'string' && typeof s.engine === 'string' ? `${s.database} on ${engineTitle(s.engine)}` : '';
    case 'database_resize':
      return typeof s.project === 'string' && typeof s.memory_mb === 'number'
        ? `${s.project}: ${typeof s.from === 'number' ? `${s.from} MB → ` : ''}${s.memory_mb} MB`
        : '';
    default:
      return '';
  }
}

/** How a task state reads: a word, an icon, and the icon's color. */
export function jobStateView(state: JobState): { label: string; icon: string; tone: string; spin?: boolean } {
  switch (state) {
    case 'queued':
      return { label: 'Queued', icon: 'time-back', tone: 'text-neutral-500 dark:text-fg-dim' };
    case 'waiting':
      return { label: 'Waiting', icon: 'time-back', tone: 'text-neutral-500 dark:text-fg-dim' };
    case 'running':
      return { label: 'Running', icon: 'refresh', tone: 'text-coollabs dark:text-brand-light', spin: true };
    case 'succeeded':
      return { label: 'Succeeded', icon: 'check-circle', tone: 'text-emerald-600 dark:text-emerald-400' };
    case 'failed':
      return { label: 'Failed', icon: 'alert-circle', tone: 'text-red-600 dark:text-red-400' };
  }
}

/** How a database container's state reads. */
export function containerStateView(state: string): { label: string; icon: string; tone: string } {
  const neutral = 'text-neutral-500 dark:text-fg-dim';
  const views: Record<string, { label: string; icon: string; tone: string }> = {
    healthy: { label: 'Healthy', icon: 'check-circle', tone: 'text-emerald-600 dark:text-emerald-400' },
    none: { label: 'Running', icon: 'check-circle', tone: 'text-emerald-600 dark:text-emerald-400' },
    starting: { label: 'Starting', icon: 'refresh', tone: neutral },
    unhealthy: { label: 'Unhealthy', icon: 'alert-triangle', tone: 'text-warning-700 dark:text-warning-400' },
    stopped: { label: 'Stopped', icon: 'stop', tone: 'text-red-600 dark:text-red-400' },
    missing: { label: 'Missing', icon: 'alert-circle', tone: 'text-red-600 dark:text-red-400' },
    off: { label: 'Off', icon: 'stop', tone: neutral },
  };
  return views[state] ?? { label: state, icon: 'info-circle', tone: neutral };
}

/** How a container reads on the Overview, from Docker's state and the health the agent read from it. */
export function dockerStateView(c: ContainerStatus): { label: string; icon: string; tone: string } {
  if (c.state === 'running') return containerStateView(c.health ?? 'none');
  const red = 'text-red-600 dark:text-red-400';
  const views: Record<string, { label: string; icon: string; tone: string }> = {
    restarting: { label: 'Restarting', icon: 'refresh', tone: 'text-warning-700 dark:text-warning-400' },
    exited: { label: 'Exited', icon: 'stop', tone: red },
    dead: { label: 'Dead', icon: 'alert-circle', tone: red },
    created: { label: 'Created', icon: 'info-circle', tone: 'text-neutral-500 dark:text-fg-dim' },
    paused: { label: 'Paused', icon: 'stop', tone: 'text-neutral-500 dark:text-fg-dim' },
  };
  return views[c.state] ?? { label: c.state, icon: 'info-circle', tone: 'text-neutral-500 dark:text-fg-dim' };
}

/** How a host state reads. */
export function hostStateView(state: string): { label: string; icon: string; tone: string } {
  const neutral = 'text-neutral-500 dark:text-fg-dim';
  const views: Record<string, { label: string; icon: string; tone: string }> = {
    enrolling: { label: 'Enrolling', icon: 'refresh', tone: neutral },
    recovering: { label: 'Recovering', icon: 'refresh', tone: neutral },
    ready: { label: 'Ready', icon: 'check-circle', tone: 'text-emerald-600 dark:text-emerald-400' },
    degraded: { label: 'Degraded', icon: 'alert-triangle', tone: 'text-warning-700 dark:text-warning-400' },
    agent_mismatch: { label: 'Agent outdated', icon: 'alert-triangle', tone: 'text-warning-700 dark:text-warning-400' },
    updating: { label: 'Updating', icon: 'refresh', tone: neutral },
    removing: { label: 'Removing', icon: 'trash', tone: neutral },
    error: { label: 'Error', icon: 'alert-circle', tone: 'text-red-600 dark:text-red-400' },
  };
  return views[state] ?? { label: state, icon: 'info-circle', tone: neutral };
}

/** Whether the feature is on, for the menus; per user and team, like the plugin menus. */
class HostNav {
  enabled = $state(false);
  admin = $state(false);
  loaded = $state(false);
  /** The team's database hosts, by server uuid. */
  servers = $state<string[]>([]);

  #pending: Promise<void> | null = null;

  load(): Promise<void> {
    this.#pending = (async () => {
      try {
        const n = await databaseHostsUi.nav();
        this.enabled = n.enabled;
        this.admin = n.admin;
        this.servers = n.servers ?? [];
      } catch {
        // Switched off (404), or signed out: nothing to add.
        this.enabled = false;
        this.admin = false;
        this.servers = [];
      } finally {
        this.loaded = true;
      }
    })();
    return this.#pending;
  }

  /** Resolves once the current load finished (at once when nothing is loading). */
  ready(): Promise<void> {
    return this.#pending ?? Promise.resolve();
  }

  reset(): void {
    this.#pending = null;
    this.enabled = false;
    this.admin = false;
    this.loaded = false;
    this.servers = [];
  }
}

export const hostNav = new HostNav();

/** The server page where a reason is fixed, if there is one. */
export function reasonFix(code: string, server: string): { href: string; label: string } | null {
  const base = `/server/${encodeURIComponent(server)}`;
  switch (code) {
    case 'not_root':
    case 'unreachable':
    case 'host_key_not_pinned':
    case 'build_server':
    case 'swarm':
      return { href: base, label: 'Go to General' };
    case 'has_proxy':
      return { href: `${base}/proxy`, label: 'Go to Proxy' };
    case 'has_resources':
      return { href: `${base}/resources`, label: 'Go to Resources' };
    default:
      return null;
  }
}
