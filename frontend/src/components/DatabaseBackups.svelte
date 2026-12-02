<script lang="ts">
  // Port of upstream livewire/project/database/backup/index.blade.php (Project/Database/Backup/Index),
  // scheduled-backups.blade.php (Project/Database/ScheduledBackups) and
  // create-scheduled-backup.blade.php (Project/Database/CreateScheduledBackup). v4.7.9: one page,
  // whose schedules open in a modal (`?schedule=`), with the execution history of every schedule.
  import { untrack } from 'svelte';
  import BackupS3Storage from './BackupS3Storage.svelte';
  import DatabaseBackupEdit from './DatabaseBackupEdit.svelte';
  import DatabaseBackupExecutionHistory from './DatabaseBackupExecutionHistory.svelte';
  import DatabaseImport from './DatabaseImport.svelte';
  import Empty from './Empty.svelte';
  import FormInput from './FormInput.svelte';
  import Modal from './Modal.svelte';
  import Reicon from './Reicon.svelte';
  import RowAction from './RowAction.svelte';
  import RowActions from './RowActions.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import StatusBadge from './StatusBadge.svelte';
  import { ApiError, type DatabaseRecord } from '../lib/api';
  import { backupsUi, type BackupEdit, type BackupSchedule } from '../lib/databaseApi';
  import { diffForHumans } from '../lib/format';
  import { router } from '../lib/router.svelte';
  import { notify } from '../lib/toast.svelte';
  import { scheduleStatus } from '../lib/volumeBackupsApi';

  let { record, base, canUpdate }: { record: DatabaseRecord; base: string; canUpdate: boolean } = $props();

  let schedules = $state<BackupSchedule[]>([]);
  let teamId = $state<number | null>(null);
  let canManage = $state(false);
  // The import form opens in a dialog on the backups page (v4.7.0).
  let importing = $state(false);
  let loaded = $state(false);
  let search = $state('');
  let adding = $state(false);
  let frequency = $state('');
  let error = $state<ApiError | null>(null);
  // `$selectedBackup` and `$scheduleModalOpen`.
  let selected = $state<BackupSchedule | null>(null);
  let selectedEdit = $state<BackupEdit | null>(null);
  let modalSection = $state<'general' | 'danger'>('general');
  let history = $state<ReturnType<typeof DatabaseBackupExecutionHistory> | null>(null);

  async function load() {
    const r = await backupsUi.index(record.uuid);
    if (r.unavailable) return router.go(base, true);
    schedules = r.schedules ?? [];
    teamId = r.team_id ?? null;
    canManage = r.can_manage ?? false;
    loaded = true;
  }

  /** `openSchedule()`. */
  async function openSchedule(uuid: string) {
    const schedule = schedules.find((s) => s.uuid === uuid);
    if (!schedule) return;
    modalSection = 'general';
    try {
      selectedEdit = await backupsUi.edit(record.uuid, uuid);
    } catch (e) {
      notify.failure(e instanceof ApiError ? e.message : String(e));
      return;
    }
    selected = schedule;
    const url = new URL(location.href);
    url.searchParams.set('schedule', uuid);
    replaceUrl(url);
  }

  /** `closeScheduleModal()`: a reload must not open the modal again. */
  function closeSchedule() {
    selected = null;
    selectedEdit = null;
    const url = new URL(location.href);
    url.searchParams.delete('schedule');
    replaceUrl(url);
    load().catch(() => {});
    history?.reload();
  }

  function replaceUrl(url: URL) {
    window.history.replaceState(window.history.state, '', url);
  }

  $effect(() => {
    untrack(async () => {
      await load();
      // `mount()`: `?schedule=` opens the schedule of this database.
      const wanted = new URLSearchParams(location.search).get('schedule');
      if (wanted && schedules.some((s) => s.uuid === wanted)) await openSchedule(wanted);
    });
    // `BackupCreated` reaches the page over the team channel upstream.
    const poll = setInterval(() => load().catch(() => {}), 10000);
    return () => clearInterval(poll);
  });

  const enabledCount = $derived(schedules.filter((s) => s.enabled).length);
  const totalExecutions = $derived(schedules.reduce((sum, s) => sum + Number(s.executions_count ?? 0), 0));
  const query = $derived(search.toLowerCase());
  const matches = (s: BackupSchedule) =>
    search === '' ||
    (record.name ?? '').toLowerCase().includes(query) ||
    s.frequency.toLowerCase().includes(query) ||
    s.s3_names.toLowerCase().includes(query);
  const matching = $derived(schedules.filter(matches));
  const running = $derived((record.status ?? '').startsWith('running'));

  const s3Of = (s: BackupSchedule) => (s.s3 ?? []).filter((x) => teamId === null || x.team_id === teamId);
  const s3Tooltip = (s: BackupSchedule) => {
    const list = s3Of(s);
    return s.save_s3 && list.length ? `S3 storage: ${list.map((x) => `${x.name} (${x.type === 's3' ? `bucket: ${x.bucket}` : x.type_label})`).join(', ')}` : null;
  };

  /** `backupNow()`. */
  async function backupNow(s: BackupSchedule) {
    await backupsUi.action(record.uuid, s.uuid, 'backupNow');
    await load();
    history?.reload();
  }

  /** `CreateScheduledBackup::submit`: the new schedule opens in the modal (`?schedule=`). */
  async function submit(e: SubmitEvent) {
    e.preventDefault();
    error = null;
    adding = false;
    try {
      const r = await backupsUi.create(record.uuid, frequency);
      frequency = '';
      if (r.backup_uuid) {
        await load();
        await openSchedule(r.backup_uuid);
      }
    } catch (err) {
      error = err instanceof ApiError ? err : new ApiError(0, String(err));
      adding = !!Object.keys(error.errors).length;
      if (!adding) notify.failure(error.message);
    }
  }
</script>

{#if selected && selectedEdit}
  {@const s = selected}
  <Modal title="Edit backup schedule" subtitle="{record.name} · {s.frequency} schedule" isLarge fixedHeight focusFirstField={false} onclose={closeSchedule}>
    <div class="modal-flat-sections flex min-w-0 flex-col gap-6">
      <nav aria-label="Backup sections" class="flex min-w-0 flex-wrap gap-1 border-b border-neutral-200 pb-2 dark:border-white/[0.08]">
        {#each [['general', 'General'], ['danger', 'Danger Zone']] as [key, label] (key)}
          <button
            type="button"
            onclick={() => (modalSection = key as 'general' | 'danger')}
            class="{modalSection === key
              ? 'bg-coollabs/10 text-coollabs ring-1 ring-coollabs/25 dark:bg-brand/15 dark:text-brand-light dark:ring-brand-light/25'
              : 'text-neutral-500 hover:bg-black/5 hover:text-neutral-900 dark:text-fg-dim dark:hover:bg-white/[0.06] dark:hover:text-fg'} inline-flex h-8 shrink-0 cursor-pointer items-center rounded-md px-3 text-[13px] font-medium transition-colors"
          >
            {label}
          </button>
        {/each}
      </nav>
      {#key modalSection}
        <DatabaseBackupEdit
          {record}
          backupUuid={s.uuid}
          section={modalSection}
          {base}
          edit={selectedEdit}
          {canUpdate}
          onchanged={(e) => (selectedEdit = e)}
          ondeleted={closeSchedule}
          onqueued={() => history?.reload()}
        />
      {/key}
    </div>
  </Modal>
{/if}

<div class="application-settings-form flex min-w-0 flex-col gap-6">
  <SettingsSection title="Database backups" description="Automate database backups and track the latest execution for each schedule.">
    {#snippet actions()}
      {#if canUpdate}
        <button type="button" class="button" onclick={() => (importing = true)}>Import backup</button>
        <button type="button" class="button button-highlighted" onclick={() => (adding = true)}>+ Add</button>
      {/if}
    {/snippet}
    <div class="grid gap-4 sm:grid-cols-3">
      <div>
        <p class="text-xs font-medium text-neutral-500 dark:text-fg-dim">Schedules</p>
        <p class="mt-1 text-xl font-semibold tabular-nums text-neutral-950 dark:text-fg">{schedules.length}</p>
      </div>
      <div>
        <p class="text-xs font-medium text-neutral-500 dark:text-fg-dim">Enabled</p>
        <p class="mt-1 text-xl font-semibold tabular-nums text-neutral-950 dark:text-fg">{enabledCount}</p>
      </div>
      <div>
        <p class="text-xs font-medium text-neutral-500 dark:text-fg-dim">Total executions</p>
        <p class="mt-1 text-xl font-semibold tabular-nums text-neutral-950 dark:text-fg">{totalExecutions}</p>
      </div>
    </div>
  </SettingsSection>

  {#if loaded}
    <div class="flex min-w-0 flex-col gap-6">
      {#if schedules.length}
        <div class="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
          <div class="relative max-w-sm">
            <Reicon name="search" class="pointer-events-none absolute top-1/2 left-2.5 z-10 size-3.5 -translate-y-1/2 text-neutral-400 dark:text-fg-faint" />
            <input type="search" bind:value={search} aria-label="Search backups" class="input h-8! w-full pl-8! text-[13px]!" placeholder="Search backups" />
          </div>
        </div>
      {/if}

      <SettingsSection title="Schedules" description="Backup schedules of this database." flush={schedules.length > 0}>
        {#if !schedules.length}
          <Empty size="sm" title="No scheduled backups" description="Create a schedule to start protecting this database." iconName="storages" />
        {:else if !matching.length}
          <Empty size="sm" title="No matching backup schedules" description="Try another database name, frequency, or storage name." />
        {:else}
          <div class="data-table w-full overflow-x-auto">
            <div class="flex min-w-[48rem] flex-col">
              <div class="data-table-header database-backup-table-grid">
                <span>Schedule</span>
                <span>Status</span>
                <span>S3</span>
                <span>Last run</span>
                <span>Executions</span>
                <span class="text-right">Actions</span>
              </div>
              {#each matching as s (s.uuid)}
                {@const st = scheduleStatus(s.latest_status, s.enabled)}
                <div
                  onclick={() => openSchedule(s.uuid)}
                  onkeydown={(e) => e.key === 'Enter' && openSchedule(s.uuid)}
                  role="button"
                  tabindex="0"
                  class="data-table-row database-backup-table-grid cursor-pointer text-left text-[13px] text-neutral-700 dark:text-fg-dim"
                >
                  <span class="flex min-w-0 items-center gap-2">
                    <span class="truncate font-medium text-neutral-950 dark:text-fg">{s.frequency}</span>
                    {#if !s.enabled && s.latest_status}
                      <StatusBadge label="Disabled" />
                    {/if}
                  </span>
                  <span class="flex items-center gap-2">
                    <StatusBadge label={st[0]} type={st[1]} />
                  </span>
                  <span class="min-w-0">
                    <BackupS3Storage enabled={s.save_s3} names={s3Of(s).map((x) => x.name)} tooltip={s3Tooltip(s)} />
                  </span>
                  <span>{s.latest_finished_at ? diffForHumans(s.latest_finished_at) : s.latest_status === 'running' ? 'Running now' : 'Never'}</span>
                  <span>{s.executions_count}</span>
                  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
                  <span class="flex justify-end" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.key === 'Enter' && e.stopPropagation()}>
                    <RowActions label="Backup schedule actions">
                      {#if canManage}
                        <RowAction disabled={!running} title={running ? undefined : 'The database must be running to start a backup.'} onclick={() => backupNow(s)}>Back up now</RowAction>
                      {/if}
                      <RowAction onclick={() => openSchedule(s.uuid)}>Edit</RowAction>
                    </RowActions>
                  </span>
                </div>
              {/each}
            </div>
          </div>
        {/if}
      </SettingsSection>
    </div>

    <DatabaseBackupExecutionHistory databaseUuid={record.uuid} bind:this={history} />
  {/if}
</div>

{#if importing}
  <!-- `<x-modal-input title="Import backup">` around livewire/project/database/import. -->
  <Modal title="Import backup" onclose={() => (importing = false)}>
    <DatabaseImport {record} {canUpdate} />
  </Modal>
{/if}

{#if adding}
  <Modal title="New Scheduled Backup" onclose={() => (adding = false)}>
    <form class="application-settings-form flex w-full flex-col gap-4" onsubmit={submit}>
      <FormInput
        placeholder="0 0 * * * or daily"
        id="frequency"
        helper="You can use every_minute, hourly, daily, weekly, monthly, yearly or a cron expression."
        label="Frequency"
        required
        bind:value={frequency}
        error={error?.field('frequency')}
      />
      <div class="flex justify-end border-t border-neutral-200 pt-4 dark:border-white/[0.08]">
        <button type="submit" class="button button-highlighted">Add schedule</button>
      </div>
    </form>
  </Modal>
{/if}
