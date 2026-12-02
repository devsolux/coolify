<script lang="ts">
  // Port of upstream livewire/project/database/backup/execution-history.blade.php
  // (Project/Database/Backup/ExecutionHistory, v4.7.9): the executions of every backup schedule of
  // one standalone database, sorted and paginated on the server.
  import { untrack } from 'svelte';
  import BackupS3Storage from './BackupS3Storage.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import Empty from './Empty.svelte';
  import Modal from './Modal.svelte';
  import PageSizeSelect from './PageSizeSelect.svelte';
  import Pager from './Pager.svelte';
  import Reicon from './Reicon.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import SortHeader from './SortHeader.svelte';
  import StatusBadge from './StatusBadge.svelte';
  import { ApiError } from '../lib/api';
  import { backupsUi, type HistoryExecution } from '../lib/databaseApi';
  import { diffForHumans, duration, parseTimestamp } from '../lib/format';
  import { downloadBackup, formatBytes } from '../lib/volumeBackupsApi';

  let { databaseUuid }: { databaseUuid: string } = $props();

  let executions = $state<HistoryExecution[]>([]);
  let total = $state(0);
  let page = $state(1);
  let perPage = $state(10);
  let timezone = $state<string | null>(null);
  let s3Downloads = $state(false);
  let canDelete = $state(false);
  let canManage = $state(false);
  let loaded = $state(false);
  // `$sortBy`: a column and a direction, the newest first by default.
  let sortBy = $state('started_desc');
  let sorting = $state(false);
  let selected = $state<HistoryExecution | null>(null);
  let deleting = $state<HistoryExecution | null>(null);
  let cleaning = $state(false);
  let copied = $state(false);

  async function load() {
    const r = await backupsUi.history(databaseUuid, page, perPage, sortBy);
    executions = r.executions;
    total = r.total;
    page = r.page;
    timezone = r.server_timezone;
    s3Downloads = r.s3_downloads;
    canDelete = r.can_delete;
    canManage = r.can_manage;
    loaded = true;
    if (selected) selected = executions.find((e) => e.uuid === selected?.uuid) ?? selected;
  }

  /** Loads the list again, for example after the page queued a backup. */
  export function reload() {
    load().catch(() => {});
  }

  $effect(() => {
    void page;
    void perPage;
    untrack(() => load());
    // `wire:poll.5000ms` on the first page.
    const poll = setInterval(() => page === 1 && load().catch(() => {}), 5000);
    return () => clearInterval(poll);
  });

  /** `sortExecutions()`: sorts on the server and goes back to the first page. */
  async function sortExecutions(value: string) {
    sortBy = value;
    page = 1;
    sorting = true;
    try {
      await load();
    } finally {
      sorting = false;
    }
  }

  /** `formatDateInServerTimezone`: `Y-m-d H:i:s T`. */
  function serverDate(ts: string | null | undefined): string {
    const d = parseTimestamp(ts);
    if (!d) return '';
    try {
      const parts = new Intl.DateTimeFormat('en-CA', {
        timeZone: timezone || 'UTC',
        hour12: false,
        year: 'numeric',
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
        second: '2-digit',
        timeZoneName: 'short',
      }).formatToParts(d);
      const part = (t: string) => parts.find((p) => p.type === t)?.value ?? '';
      const hour = part('hour') === '24' ? '00' : part('hour');
      return `${part('year')}-${part('month')}-${part('day')} ${hour}:${part('minute')}:${part('second')} ${part('timeZoneName')}`;
    } catch {
      return d.toISOString();
    }
  }
  const headline = (s: string) => s.replace(/[_-]+/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());
  const statusType = (s: string): 'success' | 'error' | 'warning' | 'neutral' => (s === 'success' ? 'success' : s === 'failed' ? 'error' : s === 'running' ? 'warning' : 'neutral');

  /** `x-copy-button`: copies the backup path. */
  function copyPath(path: string) {
    navigator.clipboard?.writeText(path).catch(() => {});
    copied = true;
    setTimeout(() => (copied = false), 1000);
  }

  async function cleanupFailed() {
    await backupsUi.historyCleanupFailed(databaseUuid);
    await load();
  }

  async function cleanupDeleted() {
    await backupsUi.historyCleanupDeleted(databaseUuid);
    await load();
  }

  /** `deleteExecution()`: the modal stays open with the error of a wrong password. */
  async function deleteExecution(e: HistoryExecution, password: string, selectedActions: string[]) {
    try {
      const r = await backupsUi.historyDelete(databaseUuid, e.uuid, password, selectedActions);
      if (r.deleted && selected?.uuid === e.uuid) selected = null;
      await load();
    } catch (err) {
      if (err instanceof ApiError && err.message === 'The provided password is incorrect.') return err.message;
      throw err;
    }
  }
</script>

{#if selected}
  {@const e = selected}
  <Modal title="Backup execution" isLarge focusFirstField={false} onclose={() => (selected = null)}>
    <div class="flex flex-col gap-5">
      <div class="grid gap-4 sm:grid-cols-2 lg:grid-cols-5">
        <div><p class="text-xs text-neutral-500 dark:text-fg-dim">Schedule</p><p class="mt-1 text-sm font-medium">{e.schedule}</p></div>
        <div><p class="text-xs text-neutral-500 dark:text-fg-dim">Status</p><p class="mt-1 text-sm font-medium">{headline(e.status)}</p></div>
        <div><p class="text-xs text-neutral-500 dark:text-fg-dim">Started</p><p class="mt-1 text-sm font-medium" title={diffForHumans(e.started_at)}>{serverDate(e.started_at)}</p></div>
        <div>
          <p class="text-xs text-neutral-500 dark:text-fg-dim">{e.status === 'running' ? 'Running for' : 'Ended'}</p>
          <p class="mt-1 text-sm font-medium">
            {#if e.status === 'running'}{duration(e.started_at, 'now')}{:else}{serverDate(e.finished_at)}<span class="block text-xs font-normal text-neutral-500 dark:text-fg-dim">Took {duration(e.started_at, e.finished_at)}</span>{/if}
          </p>
        </div>
        <div><p class="text-xs text-neutral-500 dark:text-fg-dim">Size</p><p class="mt-1 text-sm font-medium">{formatBytes(e.size)}</p></div>
      </div>
      {#if e.filename}
        <div>
          <p class="text-xs text-neutral-500 dark:text-fg-dim">Backup path</p>
          <div class="mt-1 flex items-center gap-2 rounded-md bg-neutral-100 p-3 dark:bg-black/20">
            <code class="min-w-0 flex-1 overflow-x-auto text-xs">{e.filename}</code>
            <button type="button" title="Copy backup path" aria-label="Copy backup path" class="icon-button group shrink-0" onclick={() => copyPath(e.filename ?? '')}>
              <span class="inline-flex transition-transform duration-150 ease-out group-active:scale-75">
                {#if copied}<Reicon name="check" class="size-3.5 text-success" />{:else}<Reicon name="copy" class="size-3.5" />{/if}
              </span>
            </button>
          </div>
        </div>
      {/if}
      {#if e.message}
        <div><p class="text-xs text-neutral-500 dark:text-fg-dim">Output</p><pre class="mt-1 max-h-80 overflow-auto rounded-md bg-neutral-100 p-3 font-mono text-xs whitespace-pre-wrap dark:bg-black/20">{e.message}</pre></div>
      {/if}
    </div>
  </Modal>
{/if}

<SettingsSection title="Executions" description="Review backup runs across every schedule of this database." flush>
  {#snippet actions()}
    {#if canDelete && executions.length}
      <button type="button" class="button" onclick={cleanupFailed}>Clean failed backups</button>
      <button type="button" class="button button-error" onclick={() => (cleaning = true)}>Clean deleted entries</button>
    {/if}
    {#if total > 10}
      <PageSizeSelect bind:pageSize={perPage} onchange={() => (page = 1)} />
    {/if}
  {/snippet}
  {#if loaded}
    {#if !executions.length}
      <Empty size="sm" title="No backup executions" description="Execution history appears here after a backup schedule runs." iconName="browser-terminal" />
    {:else}
      <div class="data-table relative w-full overflow-x-auto">
        <div class="flex min-w-[48rem] flex-col">
          <div class="data-table-header database-backup-table-grid">
            <SortHeader server loading={sorting} label="Schedule" asc="schedule_asc" desc="schedule_desc" current={sortBy} onsort={sortExecutions} />
            <SortHeader server loading={sorting} label="Status" asc="status_asc" desc="status_desc" current={sortBy} onsort={sortExecutions} />
            <span>S3</span>
            <SortHeader server loading={sorting} label="Time" asc="started_asc" desc="started_desc" first="desc" current={sortBy} onsort={sortExecutions} />
            <SortHeader server loading={sorting} label="Size" asc="size_asc" desc="size_desc" first="desc" current={sortBy} onsort={sortExecutions} />
            <span class="text-right">Actions</span>
          </div>
          {#each executions as e (e.id)}
            <div
              onclick={() => (selected = e)}
              onkeydown={(ev) => ev.key === 'Enter' && (selected = e)}
              role="button"
              tabindex="0"
              class="data-table-row database-backup-table-grid cursor-pointer text-left text-[13px] text-neutral-700 dark:text-fg-dim"
            >
              <span class="truncate font-medium text-neutral-950 dark:text-fg">{e.schedule}</span>
              <span><StatusBadge label={headline(e.status)} type={statusType(e.status)} /></span>
              <span class="min-w-0">
                <BackupS3Storage enabled={e.s3_names.length > 0} names={e.s3_names} tooltip={e.s3_tooltip} />
              </span>
              <span>
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <span
                  class="block text-[11px] text-neutral-500 dark:text-fg-faint"
                  tabindex="0"
                  title="Started: {serverDate(e.started_at)}{e.status !== 'running' ? `\nEnded: ${serverDate(e.finished_at)}` : ''}"
                >
                  {#if e.status === 'running'}
                    Running for {duration(e.started_at, 'now')}
                  {:else}
                    <span class="block text-[13px] text-black dark:text-fg">{serverDate(e.finished_at)}</span>
                    {diffForHumans(e.finished_at)} · {duration(e.started_at, e.finished_at)}
                  {/if}
                </span>
              </span>
              <span>{formatBytes(e.size)}</span>
              <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
              <span class="flex items-center justify-end gap-1" onclick={(ev) => ev.stopPropagation()} onkeydown={(ev) => ev.key === 'Enter' && ev.stopPropagation()}>
                {#if canManage && e.download_url}
                  {#if s3Downloads}
                    <button type="button" onclick={() => downloadBackup('database', e.id, true)} class="icon-button shrink-0" title="Download backup" aria-label="Download backup">
                      <Reicon name="upload" class="size-3.5 rotate-180" />
                    </button>
                  {:else}
                    <a href={e.download_url} target="_blank" rel="noopener" class="icon-button shrink-0" title="Download backup" aria-label="Download backup">
                      <Reicon name="upload" class="size-3.5 rotate-180" />
                    </a>
                  {/if}
                {/if}
                {#if canDelete}
                  <button
                    type="button"
                    class="icon-button shrink-0 text-red-500 hover:text-red-600 dark:text-red-400 dark:hover:text-red-300"
                    title="Delete backup"
                    aria-label="Delete backup"
                    onclick={() => (deleting = e)}
                  >
                    <Reicon name="trash" class="size-3.5" />
                  </button>
                {/if}
              </span>
            </div>
          {/each}
        </div>
        <!-- `x-table-pagination` without the page-size slot: the select is in the actions. -->
        <Pager {total} bind:page bind:pageSize={perPage} separator="–" sizeSelect={false} />
      </div>
    {/if}
  {/if}
</SettingsSection>

{#if cleaning}
  <ConfirmModal
    title="Cleanup Deleted Backup Entries?"
    actions={['Permanently delete execution records already removed from local storage.', 'Actual backup files are not changed.']}
    confirmationText="cleanup deleted backups"
    confirmationLabel="Type cleanup deleted backups to confirm."
    shortConfirmationLabel="Confirmation"
    confirmWithPassword
    onconfirm={async () => {
      await cleanupDeleted();
    }}
    onclose={() => (cleaning = false)}
  />
{/if}

{#if deleting}
  {@const e = deleting}
  <ConfirmModal
    title="Confirm Backup Deletion?"
    checkboxes={e.has_live_s3_copies ? [{ id: 'delete_backup_s3', label: 'Delete the selected backup permanently from every S3 storage' }] : []}
    actions={[e.local_storage_deleted || !e.filename ? 'This backup execution record will be deleted.' : 'This backup will be permanently deleted from local storage.']}
    confirmationText={e.filename || e.uuid}
    confirmationLabel="Enter the backup filename to confirm."
    shortConfirmationLabel="Backup Filename"
    confirmWithPassword
    onconfirm={(password, selectedActions) => deleteExecution(e, password, selectedActions)}
    onclose={() => (deleting = null)}
  />
{/if}
