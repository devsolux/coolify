// Database host endpoints of the web UI (crates/coolify-api/src/ui_database_hosts.rs, ADR 0016). coolify-rs's
// own: Coolify has no database hosts, so nothing here is a port. While the feature is off every endpoint
// answers 404 and the UI adds nothing.
import { request } from './api';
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
}

export interface EligibleServer extends HostServer {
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
  eligible: boolean;
  reasons: Reason[];
  admin: boolean;
}

export interface JobsPage {
  jobs: Job[];
  total: number;
  page: number;
  per_page: number;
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
}

export interface Capacity {
  plan: Plan | null;
  text?: string;
  warning?: string | null;
  error?: string;
}

/** What "Make Database Host" starts from on a checked server. */
export interface Setup {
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
  backups: { local: boolean; s3: boolean };
}

const server = (uuid: string) => `/ui/database-hosts/${encodeURIComponent(uuid)}`;

export const databaseHostsUi = {
  nav: () => request<{ enabled: boolean; admin: boolean; servers: string[] }>('GET', '/ui/database-hosts/nav'),
  list: () => request<{ hosts: Host[]; admin: boolean }>('GET', '/ui/database-hosts'),
  eligible: () => request<{ servers: EligibleServer[] }>('GET', '/ui/database-hosts/eligible-servers'),
  preflight: (uuid: string) => request<{ job: Job }>('POST', '/ui/database-hosts/preflight', { server: uuid }),
  status: (uuid: string) => request<ServerStatus>('GET', `${server(uuid)}/status`),
  jobs: (uuid: string, page: number) => request<JobsPage>('GET', `${server(uuid)}/jobs?page=${page}`),
  job: (uuid: string, id: string, after: number) =>
    request<JobLog>('GET', `${server(uuid)}/jobs/${encodeURIComponent(id)}?after=${after}`),
  form: () => request<{ groups: FormGroup[]; fields: FormField[] }>('GET', '/ui/database-hosts/form'),
  setup: (uuid: string) => request<Setup>('GET', `/ui/database-hosts/setup?server=${encodeURIComponent(uuid)}`),
  check: (uuid: string, change: SettingsChange) =>
    request<CheckResult>('POST', '/ui/database-hosts/check', { server: uuid, ...change }),
  enroll: (uuid: string, change: SettingsChange, password: string) =>
    request<{ job: Job }>('POST', '/ui/database-hosts', { server: uuid, ...change, password }),
  overview: (uuid: string) => request<Observed<OverviewData>>('GET', `${server(uuid)}/overview`),
  settings: (uuid: string) => request<Observed<SettingsData>>('GET', `${server(uuid)}/settings`),
  firewall: (uuid: string) => request<Observed<FirewallData>>('GET', `${server(uuid)}/firewall`),
  settingsCheck: (uuid: string, change: SettingsChange) =>
    request<CheckResult>('POST', `${server(uuid)}/settings/check`, change),
  settingsSave: (uuid: string, change: SettingsChange) =>
    request<{ job: Job }>('PATCH', `${server(uuid)}/settings`, change),
  runModule: (uuid: string, module: string) =>
    request<{ job: Job }>('POST', `${server(uuid)}/modules/${encodeURIComponent(module)}`),
  firewallServers: (uuid: string) => request<{ servers: HostServer[] }>('GET', `${server(uuid)}/firewall/servers`),
  firewallAllow: (uuid: string, port: string, sources: string[]) =>
    request<{ job: Job }>('POST', `${server(uuid)}/firewall/rules`, { port, sources }),
  firewallDeny: (uuid: string, port: string) =>
    request<{ job: Job }>('DELETE', `${server(uuid)}/firewall/rules`, { port }),
};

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
    settings_set: 'Change settings',
    module: 'Run setup again',
    firewall_allow: 'Open port',
    firewall_deny: 'Close port',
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
      return typeof s.module === 'string' ? componentTitle(s.module) : '';
    case 'firewall_allow':
      return s.port != null ? `${s.port} for ${list(s.sources).join(', ')}` : '';
    case 'firewall_deny':
      return s.port != null ? String(s.port) : '';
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

/** How a host state reads. */
export function hostStateView(state: string): { label: string; icon: string; tone: string } {
  const neutral = 'text-neutral-500 dark:text-fg-dim';
  const views: Record<string, { label: string; icon: string; tone: string }> = {
    enrolling: { label: 'Enrolling', icon: 'refresh', tone: neutral },
    ready: { label: 'Ready', icon: 'check-circle', tone: 'text-emerald-600 dark:text-emerald-400' },
    degraded: { label: 'Degraded', icon: 'alert-triangle', tone: 'text-warning-700 dark:text-warning-400' },
    agent_mismatch: { label: 'Agent mismatch', icon: 'alert-triangle', tone: 'text-warning-700 dark:text-warning-400' },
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
