<script lang="ts">
  // coolify-rs's own (ADR 0016): the Overview of a database host. What needs attention comes first (a rollback of
  // the lockout guard, problems the health checks found, a restart that waits for the maintenance window, health
  // checks that are not set up, a server restart, backups off, a backup key without a copy, figures that are not
  // live), then the recovery timeline, the server's figures, the health checks, the capacity plan and the port guard.
  // Every figure is the agent's; when the server cannot be reached the page shows the last reading and says how old
  // it is. Apply Now, Set Up Health Checks and Send Test Alert start tasks; their sheet follows them.
  import Callout from './Callout.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import Reicon from './Reicon.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import DatabaseHostCapacity from './DatabaseHostCapacity.svelte';
  import DatabaseHostTaskSheet from './DatabaseHostTaskSheet.svelte';
  import DatabaseHostTimeline from './DatabaseHostTimeline.svelte';
  import { ApiError } from '../lib/api';
  import { focusAfterUpdate } from '../lib/focus';
  import { diffForHumans } from '../lib/format';
  import { link } from '../lib/router.svelte';
  import {
    KEY_NOTICE,
    databaseHostsUi,
    localDateTime,
    sentence,
    uptime,
    type BackupsData,
    type Job,
    type Observed,
    type OverviewData,
    type PitrData,
    type WaitingRestart,
    type WatchdogData,
  } from '../lib/databaseHosts.svelte';

  import type { Snippet } from 'svelte';

  let {
    uuid,
    header,
    onhost,
  }: {
    uuid: string;
    /** The host's own section, shown after what needs attention. */
    header?: Snippet;
    /** The host's state as this read found it. */
    onhost?: (host: Observed<OverviewData>['host']) => void;
  } = $props();

  let read = $state<Observed<OverviewData> | null>(null);
  let problem = $state<string | null>(null);
  let loading = $state(false);

  async function load() {
    loading = true;
    try {
      read = await databaseHostsUi.overview(uuid);
      problem = null;
      onhost?.(read.host);
    } catch (e) {
      problem = e instanceof ApiError || e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  // The timeline is read apart, after the figures and again on each Refresh: restic is slower than the figures, which
  // show first.
  let recovery = $state<{
    backups: BackupsData | null;
    pitr: PitrData | null;
    live: boolean;
    observedAt: string | null;
  } | null>(null);
  let recoveryProblem = $state<string | null>(null);

  async function loadRecovery() {
    recoveryProblem = null;
    try {
      const [b, p] = await Promise.all([databaseHostsUi.backups(uuid), databaseHostsUi.pitr(uuid).catch(() => null)]);
      recovery = { backups: b.data, pitr: p?.data ?? null, live: !!b.live, observedAt: b.observed_at ?? null };
    } catch (e) {
      recoveryProblem = e instanceof Error ? e.message : String(e);
    }
  }

  // The health checks are a read of their own: a host without them still shows its figures.
  let health = $state<Observed<WatchdogData> | null>(null);
  let healthProblem = $state<string | null>(null);

  let healthLoading = $state(false);

  async function loadHealth() {
    healthLoading = true;
    try {
      health = await databaseHostsUi.watchdog(uuid);
      healthProblem = null;
    } catch (e) {
      healthProblem = e instanceof Error ? e.message : String(e);
    } finally {
      healthLoading = false;
    }
  }

  function refresh() {
    load();
    loadHealth();
  }

  $effect(() => {
    void uuid;
    refresh();
  });

  // Tasks started here. A task that cannot start says why beside the button that started it: in the notices for
  // Apply Now and Set Up Health Checks, in Health Checks for Send Test Alert. The button gets the focus back.
  let job = $state<Job | null>(null);
  let done = $state('');
  let sheetTitle = $state('');
  let opener: HTMLElement | null = null;
  let applying = $state<WaitingRestart | null>(null);
  let actionProblem = $state<{ at: 'notices' | 'health'; title: string; message: string } | null>(null);
  let starting = $state(false);

  async function startTask(
    from: HTMLElement | null,
    task: { title: string; failed: string; done: string; at: 'notices' | 'health' },
    run: () => Promise<{ job: Job }>,
  ) {
    if (starting || job) return;
    opener = from;
    starting = true;
    actionProblem = null;
    try {
      job = (await run()).job;
      done = task.done;
      sheetTitle = task.title;
    } catch (err) {
      actionProblem = { at: task.at, title: task.failed, message: err instanceof Error ? err.message : String(err) };
      focusAfterUpdate(opener);
    } finally {
      starting = false;
    }
  }

  function askApply(r: WaitingRestart, e: MouseEvent) {
    opener = e.currentTarget as HTMLElement;
    applying = r;
  }

  /** The dialog closes; a refusal shows in the notices, as for the other tasks. */
  async function apply() {
    const r = applying;
    if (!r) return;
    await startTask(
      opener,
      {
        title: `Apply now: ${r.title}`,
        failed: `${r.title} could not be restarted`,
        done: `${r.title} restarted with the changed settings.`,
        at: 'notices',
      },
      () => databaseHostsUi.runModule(uuid, r.module, true),
    );
  }

  function closeSheet() {
    job = null;
    // The button that started the task may be gone with what it fixed: the next Apply Now, else the notices.
    focusAfterUpdate(opener, () => document.querySelector<HTMLElement>('[data-apply-now]:not(:disabled)') ?? document.getElementById('dbh-notices'));
    opener = null;
  }

  $effect(() => {
    if (d && (d.backups.local || d.backups.s3)) loadRecovery();
  });

  const d = $derived(read?.data ?? null);
  const restarts = $derived(d?.restarts ?? []);
  const monitoring = $derived(d?.monitoring ?? null);
  const open = $derived(health?.data.open ?? []);
  const critical = $derived(open.some((p) => p.severity === 'critical'));
  const when = (unix: number) => (unix ? localDateTime(new Date(unix * 1000).toISOString()) : '');
  const ago = (unix: number) => (unix ? diffForHumans(new Date(unix * 1000).toISOString()) : 'Never');
  const policyText = (p: string) =>
    p === 'always'
      ? 'Every window restarts every engine.'
      : p === 'never'
        ? 'The window never restarts an engine: waiting restarts need Apply Now.'
        : 'The window restarts an engine only when a restart waits for it.';
  /** When a waiting restart happens on its own, as the restart policy and the window's guards allow. */
  const restartWhen = $derived.by(() => {
    const it = restarts.length > 1 ? 'them' : 'it';
    const now = read?.admin ? `only Apply Now applies ${it}` : `only an owner or admin can apply ${it}, with Apply Now`;
    if (monitoring?.restart_policy === 'never')
      return `The maintenance window does not restart engines on this server (MAINTENANCE_RESTART=never), so ${now}.`;
    if (monitoring?.installed && monitoring.next_window)
      return `The maintenance window on ${when(monitoring.next_window)} restarts ${it}, unless it finds no recent backup or another problem.`;
    return `There is no maintenance window on this server yet, so ${now}.`;
  });
  const base = $derived(`/server/${encodeURIComponent(uuid)}/database-host`);
  const percent = (part: number | null, whole: number | null) =>
    part != null && whole ? Math.round((part / whole) * 100) : null;
  const memoryUsed = $derived(
    d && d.memory.total_mb != null && d.memory.available_mb != null ? d.memory.total_mb - d.memory.available_mb : null,
  );
  const figures = $derived(
    d
      ? [
          {
            label: 'Memory in Use',
            value: memoryUsed != null ? `${memoryUsed} MB` : '—',
            detail: d.memory.total_mb != null ? `of ${d.memory.total_mb} MB (${percent(memoryUsed, d.memory.total_mb) ?? 0}%)` : '',
          },
          {
            label: 'Disk in Use',
            value: d.disk.used_gb != null ? `${d.disk.used_gb} GB` : '—',
            detail: d.disk.size_gb != null ? `of ${d.disk.size_gb} GB (${percent(d.disk.used_gb, d.disk.size_gb) ?? 0}%)` : '',
          },
          {
            label: 'Load',
            value: d.load.length ? d.load[0].toFixed(2) : '—',
            detail: d.load.length === 3 ? `${d.load[1].toFixed(2)} and ${d.load[2].toFixed(2)} over 5 and 15 minutes` : '',
          },
          { label: 'Up For', value: uptime(d.uptime_seconds) || '—', detail: `${d.facts.cpus} vCPU` },
        ]
      : [],
  );
</script>

<div class="flex flex-col gap-6">
  {#if problem && !read}
    <div role="alert" class="flex flex-col gap-3">
      <Callout type="danger" title="The server could not be read">{problem}</Callout>
      <button type="button" class="button w-fit" onclick={load}>Try Again</button>
    </div>
    {@render header?.()}
  {:else if !read}
    <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the server…</p>
    {@render header?.()}
  {:else if d}
    <div id="dbh-notices" tabindex="-1" class="flex flex-col gap-3 outline-none" aria-live="polite">
      {#if !read.live}
        <Callout type="warning" title="Not live">
          coolify-rs could not reach the server{sentence(read.error)} These figures are from
          {diffForHumans(read.observed_at)} ({localDateTime(read.observed_at)}).
        </Callout>
      {/if}
      {#if d.lockout_rollback}
        <Callout type="danger" title="A change was undone">
          coolify-rs could not connect after the {d.lockout_rollback.what} change, so the server put the old settings
          back ({localDateTime(d.lockout_rollback.at)}). Check the addresses in Settings, then run the change again.
          <a href="{base}/activity" use:link class="underline">Show Activity</a>
        </Callout>
      {/if}
      {#if open.length}
        <Callout type={critical ? 'danger' : 'warning'} title={open.length === 1 ? '1 problem found' : `${open.length} problems found`}>
          The health checks found:
          <ul class="my-1 list-disc pl-5">
            {#each open.slice(0, 3) as p (p.key)}<li class="[overflow-wrap:anywhere]">{p.title}</li>{/each}
          </ul>
          {#if open.length > 3}<span>And {open.length - 3} more.</span>{/if}
          <a href="#dbh-health" class="underline">Show Health Checks</a>
        </Callout>
      {/if}
      {#if restarts.length}
        <Callout type="info" title={restarts.length === 1 ? 'A restart is waiting' : 'Restarts are waiting'}>
          <p>
            Changed settings or a new patch release take effect after a restart. {restartWhen}
            {#if read.admin}Apply Now restarts at once; connections drop for a moment.{/if}
          </p>
          <ul class="mt-2 flex flex-col gap-2">
            {#each restarts as r (r.module)}
              <li class="flex flex-wrap items-center gap-3">
                <span class="font-medium [overflow-wrap:anywhere]">{r.title}</span>
                {#if read.admin}
                  <button
                    type="button"
                    class="button"
                    data-apply-now
                    disabled={!read.live || !!job || starting}
                    onclick={(e) => askApply(r, e)}
                  >
                    Apply Now<span class="sr-only">: restart {r.title}</span>
                  </button>
                {/if}
              </li>
            {/each}
          </ul>
        </Callout>
      {/if}
      {#if monitoring && !monitoring.installed}
        <Callout type="warning" title="Health checks are off">
          <p>
            Nothing watches this server: no alerts go out, and there is no maintenance window for certificates, patch
            releases and cleanup.
          </p>
          {#if read.admin}
            <div class="mt-2">
              <button
                type="button"
                class="button"
                disabled={!read.live || !!job || starting}
                onclick={(e) =>
                  startTask(
                    e.currentTarget,
                    {
                      title: 'Set up health checks',
                      failed: 'The health checks could not be set up',
                      done: 'The health checks and the maintenance window are set up.',
                      at: 'notices',
                    },
                    () => databaseHostsUi.runModule(uuid, 'monitoring'),
                  )}
              >
                Set Up Health Checks
              </button>
            </div>
          {/if}
        </Callout>
      {/if}
      {#if actionProblem?.at === 'notices'}
        <div role="alert"><Callout type="danger" title={actionProblem.title}>{actionProblem.message}</Callout></div>
      {/if}
      {#if d.reboot_required}
        <Callout type="info" title="Restart needed">The server installed updates that take effect after a restart.</Callout>
      {/if}
      {#if !d.backups.local && !d.backups.s3}
        <Callout type="warning" title="No backups">
          Backups are off, on this server and in S3.
          {#if read.admin}<a href="{base}/settings" use:link class="underline">Turn them on in Settings</a>{/if}
        </Callout>
      {:else if d.backups.key && !d.backups.key_saved}
        <Callout type="warning" title="Backup key not saved">
          {KEY_NOTICE}
          <a href="{base}/backups#dbh-backup-key" use:link class="underline">Review</a>
        </Callout>
      {/if}
    </div>

    {@render header?.()}

    {#if d.backups.local || d.backups.s3}
      <SettingsSection title="Recovery" description="How far back each engine can be restored.">
        {#snippet actions()}
          <a href="{base}/backups" use:link class="button">Show Backups</a>
        {/snippet}
        {#if recoveryProblem}
          <div role="alert" class="flex flex-col gap-3">
            <Callout type="danger" title="The backups could not be read">{recoveryProblem}</Callout>
            <button type="button" class="button w-fit" onclick={loadRecovery}>Try Again</button>
          </div>
        {:else if recovery}
          <DatabaseHostTimeline
            backups={recovery.backups}
            pitr={recovery.pitr}
            live={recovery.live}
            observedAt={recovery.observedAt}
            on
            compact
          />
        {:else}
          <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the backups…</p>
        {/if}
        <p class="mt-3 text-[12px] text-neutral-600 dark:text-fg-dim">
          Last backup {d.backups.last ? diffForHumans(new Date(d.backups.last * 1000).toISOString()) : 'never'}; last check
          {d.backups.last_verified ? diffForHumans(new Date(d.backups.last_verified * 1000).toISOString()) : 'never'}.
        </p>
      </SettingsSection>
    {/if}

    <SettingsSection title="Server" description="The server's own figures, as it reported them.">
      {#snippet actions()}
        <button type="button" class="button" disabled={loading || healthLoading} onclick={refresh}>
          <Reicon name="refresh" class="size-3.5 {loading || healthLoading ? 'motion-safe:animate-spin' : ''}" />
          {loading || healthLoading ? 'Reading…' : 'Refresh'}
        </button>
      {/snippet}
      <dl class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
        {#each figures as f (f.label)}
          <div class="rounded-xl border border-neutral-200 bg-white px-4 py-3 dark:border-white/[0.08] dark:bg-white/[0.03]">
            <dt class="text-[12px] text-neutral-600 dark:text-fg-dim">{f.label}</dt>
            <dd class="mt-1">
              <span class="block text-[20px] font-semibold tabular-nums text-black dark:text-fg">{f.value}</span>
              {#if f.detail}<span class="block text-[12px] tabular-nums text-neutral-600 dark:text-fg-dim">{f.detail}</span>{/if}
            </dd>
          </div>
        {/each}
      </dl>
      {#if read.live}
        <p class="mt-3 text-[12px] text-neutral-600 dark:text-fg-dim" title={localDateTime(read.observed_at)}>Read {diffForHumans(read.observed_at)}.</p>
      {/if}
    </SettingsSection>

    <div id="dbh-health" tabindex="-1" class="scroll-mt-28 outline-none">
      <SettingsSection
        title="Health Checks"
        description="Every 5 minutes the server checks its engines, memory, disk, backups, certificates and firewall, and alerts when something is wrong."
      >
        {#snippet actions()}
          {#if read?.admin && monitoring?.alerts}
            <button
              type="button"
              class="button"
              disabled={!read?.live || !!job || starting}
              onclick={(e) =>
                startTask(
                  e.currentTarget,
                  {
                    title: 'Send test alert',
                    failed: 'The test alert could not be sent',
                    done: 'The test message was sent. Check that it arrived where the webhook points.',
                    at: 'health',
                  },
                  () => databaseHostsUi.alertTest(uuid),
                )}
            >
              Send Test Alert
            </button>
          {/if}
        {/snippet}
        {#if actionProblem?.at === 'health'}
          <div role="alert" class="mb-3"><Callout type="danger" title={actionProblem.title}>{actionProblem.message}</Callout></div>
        {/if}
        {#if healthProblem && !health}
          <div role="alert" class="flex flex-col gap-3">
            <Callout type="danger" title="The health checks could not be read">{healthProblem}</Callout>
            <button type="button" class="button w-fit" onclick={loadHealth}>Try Again</button>
          </div>
        {:else if !health}
          <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the health checks…</p>
        {:else if monitoring && !monitoring.installed}
          <p class="text-[13px] text-neutral-600 dark:text-fg-dim">Not set up on this server.</p>
        {:else}
          {#if health.data.maintenance}
            <p class="mb-3 text-[13px] text-neutral-700 dark:text-fg-dim">
              The maintenance window is running: the checks of the containers wait until it ends.
            </p>
          {/if}
          {#if open.length === 0}
            <p class="flex items-center gap-2 text-[13px] text-black dark:text-fg">
              <Reicon name="check-circle" class="size-4 shrink-0 text-emerald-600 dark:text-emerald-400" />
              All checks passed.
            </p>
          {:else}
            <ul class="flex flex-col divide-y divide-neutral-200 dark:divide-white/[0.07]">
              {#each open as p (p.key)}
                <li class="flex items-start gap-3 py-2.5 first:pt-0 last:pb-0">
                  <Reicon
                    name="alert-circle"
                    class="mt-0.5 size-4 shrink-0 {p.severity === 'critical' ? 'text-red-600 dark:text-red-400' : 'text-amber-600 dark:text-amber-400'}"
                  />
                  <span class="flex min-w-0 flex-col">
                    <span class="text-[13px] font-medium text-black [overflow-wrap:anywhere] dark:text-fg">{p.title}</span>
                    <span class="text-[12px] text-neutral-600 dark:text-fg-dim">
                      {p.severity === 'critical' ? 'Critical' : 'Warning'} · found by {p.count === 1 ? 'the last check' : `the last ${p.count} checks`} ·
                      {#if !p.alerted}
                        not reported yet
                      {:else if monitoring?.alerts}
                        <span title={localDateTime(p.alerted)}>alert sent {diffForHumans(p.alerted)}</span>
                      {:else}
                        <span title={localDateTime(p.alerted)}>written to the journal {diffForHumans(p.alerted)}</span>
                      {/if}
                    </span>
                  </span>
                </li>
              {/each}
            </ul>
          {/if}
          <p class="mt-3 text-[12px] text-neutral-600 dark:text-fg-dim">
            {health.data.last_run ? `Checked ${diffForHumans(health.data.last_run)}.` : 'Not checked yet.'}
            {#if monitoring}
              {monitoring.alerts
                ? 'Alerts go to the webhook in Settings; an open problem is repeated every few hours until it is solved.'
                : 'No webhook is set: alerts are only written to the server\'s journal.'}
              {#if !monitoring.alerts && read.admin}<a href="{base}/settings" use:link class="underline">Set one in Settings</a>{/if}
            {/if}
          </p>
          {#if !health.live}
            <p class="mt-1 text-[12px] text-neutral-600 dark:text-fg-dim">
              coolify-rs could not reach the server{sentence(health.error)} This is the reading from
              {diffForHumans(health.observed_at)}.
            </p>
          {:else if healthProblem}
            <p role="alert" class="mt-1 text-[12px] text-neutral-600 dark:text-fg-dim">
              The health checks could not be read again: {healthProblem} This is the reading from
              {diffForHumans(health.observed_at)}.
            </p>
          {/if}
        {/if}
        {#if monitoring?.installed}
          <dl class="mt-4 grid grid-cols-1 gap-3 border-t border-neutral-200 pt-4 text-[13px] sm:grid-cols-2 dark:border-white/[0.08]">
            <div>
              <dt class="text-[12px] text-neutral-600 dark:text-fg-dim">Next Maintenance Window</dt>
              <dd class="mt-0.5 text-black dark:text-fg">{when(monitoring.next_window) || 'Not scheduled'}</dd>
            </div>
            <div>
              <dt class="text-[12px] text-neutral-600 dark:text-fg-dim">Last Maintenance Window</dt>
              <dd class="mt-0.5 text-black dark:text-fg" title={when(monitoring.last_window) || undefined}>{ago(monitoring.last_window)}</dd>
            </div>
            <div class="sm:col-span-2">
              <dt class="text-[12px] text-neutral-600 dark:text-fg-dim">Restarts</dt>
              <dd class="mt-0.5 text-black dark:text-fg">{policyText(monitoring.restart_policy)}</dd>
            </div>
          </dl>
        {/if}
      </SettingsSection>
    </div>

    <SettingsSection title="Capacity Plan" description="How the memory and disk of this server are shared out with the current settings.">
      <DatabaseHostCapacity capacity={d.capacity} />
    </SettingsSection>

    <SettingsSection title="Port Guard" description="Docker's published ports stay closed unless a rule opens them.">
      {#snippet actions()}
        <a href="{base}/firewall" use:link class="button">Show Firewall</a>
      {/snippet}
      {#if d.guard.length === 0}
        <p class="text-[13px] text-neutral-600 dark:text-fg-dim">The firewall is not set up on this server yet.</p>
      {:else}
        <ul class="flex flex-col gap-2">
          {#each d.guard as g (g.family)}
            <li class="flex items-center gap-2 text-[13px]">
              <Reicon
                name={g.active ? 'check-circle' : 'alert-circle'}
                class="size-4 shrink-0 {g.active ? 'text-emerald-600 dark:text-emerald-400' : 'text-red-600 dark:text-red-400'}"
              />
              <span class="text-black dark:text-fg">IPv{g.family}</span>
              <span class="text-neutral-600 dark:text-fg-dim">{g.active ? 'Active' : 'Missing or out of date: run Server Hardening again in Settings.'}</span>
            </li>
          {/each}
        </ul>
      {/if}
    </SettingsSection>
  {/if}
</div>

{#if applying}
  <ConfirmModal
    title="Restart {applying.title} now?"
    actions={[
      `Runs ${applying.title} with the saved settings and restarts ${(applying.projects?.length ?? 0) > 1 ? 'each of them' : 'it'} at once instead of in the maintenance window.`,
      'Connections drop while it restarts; applications reconnect when it is healthy again.',
    ]}
    warningMessage="The restart does not wait for a fresh backup or for long transactions, as the maintenance window does."
    confirmWithText={false}
    step2ButtonText="Apply Now"
    onconfirm={apply}
    onclose={() => {
      applying = null;
      if (!job) focusAfterUpdate(opener);
    }}
  />
{/if}

{#if job}
  <DatabaseHostTaskSheet
    server={uuid}
    {job}
    {done}
    title={sheetTitle}
    onclose={closeSheet}
    onended={(j) => {
      if (j.state === 'succeeded') refresh();
    }}
  />
{/if}
