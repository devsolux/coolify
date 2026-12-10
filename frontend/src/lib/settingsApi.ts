// Page endpoints of the instance settings (crates/coolify-api/src/ui_settings.rs).
import { request } from './api';
import type { EmailProvider, SmtpPreset, SmtpServerOption } from './smtpServers';

export type Values = Record<string, any>;

export interface ActionResult {
  redirect?: string;
  message?: string;
  error?: string;
  errors?: Record<string, string[]>;
  settings?: Values;
  dns_error?: string | null;
  conflicts?: DomainConflict[];
  instance_timezone?: string;
  auto_update_frequency?: string;
  file_download_storage?: string;
  can_send_test?: boolean;
  upgrade?: UpgradeState;
  overrides?: Values;
}

/** The transactional email page (crates/coolify-api/src/ui_settings/email.rs). */
export interface EmailSettingsResult extends ActionResult {
  test_email?: string;
  /** `is_transactional_emails_enabled()`. */
  transactional_enabled?: boolean;
  /** `activeEmailProvider()`: the provider that sends email now. */
  active_provider?: EmailProvider;
  /** `$settings->smtpServerName()`. */
  smtp_server_name?: string;
  /** `smtpServerOptions()`. */
  smtp_server_options?: SmtpServerOption[];
  smtp_presets?: SmtpPreset[];
  /** The selected provider is not complete yet, so nothing was saved. */
  pending?: boolean;
  /** The fields `addSmtpServer` starts a new server with. */
  new_server?: Values;
}

export interface DomainConflict {
  domain: string;
  resource_name: string;
  resource_link: string;
  resource_type: string;
  service_name?: string;
}

export interface UpgradeState {
  available: boolean;
  latest_version: string;
  current_version: string;
  /** `update_channel === 'custom'`: the full button upgrades to the image tag. */
  custom?: boolean;
  /** `$updateChannel`: stable or custom (ADR 0020). */
  update_channel?: string;
  /** The installation has no release source, so nothing is checked or offered. */
  updates_off?: boolean;
  /** `COOLIFY_RS_PULL=false`: a local image, never upgraded on a schedule. */
  local_image?: boolean;
}

export interface BackupPayload extends ActionResult {
  server_uuid: string | null;
  functional: boolean;
  is_backup_before_update_enabled: boolean;
  database: { name: string; description: string | null; uuid: string; postgres_user: string; status: string } | null;
  backup: { uuid: string; form: Values; storages: { id: number; name: string; is_usable: boolean }[] } | null;
}

const post = <T = ActionResult>(page: string, action: string, values: Values = {}) =>
  request<T>('POST', `/ui/settings/${page}`, { action, values });

export const settingsUi = {
  general: () => request<ActionResult & { timezones: string[] }>('GET', '/ui/settings/general'),
  generalAction: (action: string, values: Values) => post('general', action, values),
  advanced: () =>
    request<ActionResult & { storage_options: { value: string; label: string }[]; mcp_url: string }>('GET', '/ui/settings/advanced'),
  advancedAction: (action: string, values: Values) => post('advanced', action, values),
  updates: () => request<ActionResult & { autoupdate: unknown; upgrade: UpgradeState }>('GET', '/ui/settings/updates'),
  updatesAction: (action: string, values: Values = {}) => post('updates', action, values),
  upgradeState: () => request<UpgradeState>('GET', '/ui/settings/upgrade'),
  upgrade: () => request<ActionResult>('POST', '/ui/settings/upgrade', {}),
  // Not through `request`: the restart ends the session, and the progress view must stay on screen
  // instead of going to the login page. It counts the 401 as the instance having restarted.
  upgradeStatus: async (): Promise<{ status: string; step?: number; message?: string }> => {
    const res = await fetch('/ui/settings/upgrade/status', {
      headers: { Accept: 'application/json' },
      credentials: 'same-origin',
      signal: AbortSignal.timeout(15000),
    });
    if (!res.ok) throw new Error(`status ${res.status}`);
    return res.json();
  },
  email: () => request<EmailSettingsResult>('GET', '/ui/settings/email'),
  emailAction: (action: string, values: Values) => post<EmailSettingsResult>('email', action, values),
  backup: () => request<BackupPayload>('GET', '/ui/settings/backup'),
  backupAction: (action: string, values: Values = {}) => post<BackupPayload>('backup', action, values),
  backupExecutions: (skip: number) => request<{ executions: Values[]; total: number }>('GET', `/ui/settings/backup/executions?skip=${skip}`),
};
