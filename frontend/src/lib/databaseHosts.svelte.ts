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

const server = (uuid: string) => `/ui/database-hosts/${encodeURIComponent(uuid)}`;

export const databaseHostsUi = {
  nav: () => request<{ enabled: boolean; admin: boolean }>('GET', '/ui/database-hosts/nav'),
  list: () => request<{ hosts: Host[]; admin: boolean }>('GET', '/ui/database-hosts'),
  eligible: () => request<{ servers: EligibleServer[] }>('GET', '/ui/database-hosts/eligible-servers'),
  preflight: (uuid: string) => request<{ job: Job }>('POST', '/ui/database-hosts/preflight', { server: uuid }),
  status: (uuid: string) => request<ServerStatus>('GET', `${server(uuid)}/status`),
  jobs: (uuid: string, page: number) => request<JobsPage>('GET', `${server(uuid)}/jobs?page=${page}`),
  job: (uuid: string, id: string, after: number) =>
    request<JobLog>('GET', `${server(uuid)}/jobs/${encodeURIComponent(id)}?after=${after}`),
};

/** A time in the reader's own time zone, as the task logs show their times. */
export function localDateTime(ts: string | null | undefined): string {
  return parseTimestamp(ts)?.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'medium' }) ?? '';
}

export const isFinal = (state: JobState) => state === 'succeeded' || state === 'failed';

/** A task's name, from its action. */
export function taskName(action: string): string {
  const names: Record<string, string> = { preflight: 'Check server' };
  return names[action] ?? action.replace(/_/g, ' ').replace(/^./, (c) => c.toUpperCase());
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

  #pending: Promise<void> | null = null;

  load(): Promise<void> {
    this.#pending = (async () => {
      try {
        const n = await databaseHostsUi.nav();
        this.enabled = n.enabled;
        this.admin = n.admin;
      } catch {
        // Switched off (404), or signed out: nothing to add.
        this.enabled = false;
        this.admin = false;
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
