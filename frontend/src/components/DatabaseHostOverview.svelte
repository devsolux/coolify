<script lang="ts">
  // coolify-rs's own (ADR 0016): the Overview of a database host. What needs attention comes first (a rollback of
  // the lockout guard, problems the health checks found, a restart that waits for the maintenance window, health
  // checks that are not set up, a server restart, backups off, a backup key without a copy, figures that are not
  // live), then the recovery timeline, the server's figures, its engines, the health checks, the schedule of its
  // timers, the capacity plan, the port guard and its containers.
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
    containerStateView,
    databaseHostsUi,
    dockerStateView,
    engineTitle,
    localDateTime,
    shortVersion,
    timerTitle,
    sentence,
    uptime,
    type BackupsData,
    type Job,
    type Observed,
    type OverviewData,
    type EngineStatus,
    type PitrData,
    type TimerStatus,
    type WaitingRestart,
    type WatchdogData,
    type Placement,
  } from '../lib/databaseHosts.svelte';

  import type { Snippet } from 'svelte';

  let {
    uuid,
    placement,
    header,
    onhost,
  }: {
    uuid: string;
    /** Where the host runs (ADR 0021): a shared host is limited to what is its own, and its pages say so. */
    placement: Placement;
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

  /** An engine's health in words: Redis counts its healthy instances. */
  function engineHealth(e: EngineStatus) {
    if (e.engine !== 'redis') return containerStateView(e.health ?? 'missing');
    const all = e.instances ?? 0;
    const ok = e.healthy ?? 0;
    if (all === 0) return { ...containerStateView('off'), label: 'None yet' };
    if (ok === all) return { ...containerStateView('healthy'), label: all === 1 ? 'Healthy' : `All ${all} healthy` };
    return { ...containerStateView('unhealthy'), label: `${all - ok} of ${all} not healthy` };
  }

  const connectionsText = (e: EngineStatus) =>
    e.connections != null && e.max_connections != null
      ? `${e.connections} of ${e.max_connections}`
      : e.connections != null
        ? String(e.connections)
        : '—';

  /** A timer's state: on and waiting, on but stopped (it will not fire), or off. Never by color alone. */
  const timerView = (t: TimerStatus) =>
    t.enabled && t.active
      ? { label: 'On', icon: 'check-circle', tone: 'text-emerald-600 dark:text-emerald-400' }
      : t.enabled
        ? { label: 'Stopped', icon: 'alert-triangle', tone: 'text-warning-700 dark:text-warning-400' }
        : { label: 'Off', icon: 'stop', tone: 'text-neutral-500 dark:text-fg-dim' };

  /** How the last run ended, when it did not succeed: systemd's result in words. */
  const failedRun = (t: TimerStatus) =>
    t.last && t.result && t.result !== 'success'
      ? ({ 'exit-code': 'failed', timeout: 'timed out', signal: 'was stopped', 'core-dump': 'crashed' } as Record<string, string>)[
          t.result
        ] ?? `ended with ${t.result}`
      : '';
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
          Coolify could not reach the server{sentence(read.error)} These figures are from
          {diffForHumans(read.observed_at)} ({localDateTime(read.observed_at)}).
        </Callout>
      {/if}
      {#if d.lockout_rollback}
        <Callout type="danger" title="A change was undone">
          Coolify could not connect after the {d.lockout_rollback.what} change, so the server put the old settings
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

    {#if d.engines}
      <SettingsSection title="Engines" description="The database servers on this host, with their health and connections.">
        {#if d.engines.length === 0}
          <p class="text-[13px] text-neutral-600 dark:text-fg-dim">
            No engine is on yet.
            {#if read.admin}<a href="{base}/settings" use:link class="underline">Turn one on in Settings</a>.{:else}An owner or admin turns one on in Settings.{/if}
          </p>
        {:else}
          <ul class="flex flex-col divide-y divide-neutral-200 rounded-xl border border-neutral-200 dark:divide-white/[0.07] dark:border-white/[0.08]" aria-label="Engines">
            {#each d.engines as e (e.engine)}
              {@const h = engineHealth(e)}
              <li class="grid grid-cols-1 gap-x-4 gap-y-1 px-4 py-3 text-[13px] sm:grid-cols-[minmax(0,1fr)_10rem_10rem] sm:items-center">
                <div class="min-w-0">
                  <p class="font-semibold text-black dark:text-fg">{engineTitle(e.engine)}</p>
                  <p class="truncate text-[12px] text-neutral-600 dark:text-fg-dim" title={e.version ?? undefined}>
                    {#if e.engine === 'redis'}
                      {#if e.instances}
                        {e.instances} {e.instances === 1 ? 'instance' : 'instances'}, one per project
                      {:else}
                        One instance for each project that asks for one
                      {/if}
                    {:else if e.version}
                      Version {shortVersion(e.version)}
                    {:else if e.health === 'healthy'}
                      The version could not be read
                    {:else}
                      Version unknown while it is not healthy
                    {/if}
                  </p>
                </div>
                <p class="flex items-center gap-1.5 text-neutral-700 dark:text-fg">
                  <Reicon name={h.icon} class="size-3.5 shrink-0 {h.tone}" />
                  <span><span class="sr-only">Health: </span>{h.label}</span>
                </p>
                {#if e.engine !== 'redis'}
                  <p class="text-neutral-700 tabular-nums dark:text-fg">
                    <span class="text-[12px] text-neutral-600 dark:text-fg-dim">Connections</span>
                    <span class="block">{connectionsText(e)}</span>
                  </p>
                {:else}
                  <span class="hidden sm:block"></span>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </SettingsSection>
    {/if}

    <div id="dbh-health" tabindex="-1" class="scroll-mt-28 outline-none">
      <SettingsSection
        title="Health Checks"
        description={placement === 'shared'
          ? 'Every 5 minutes the server checks its engines, memory, disk, backups, certificates and port guard, and alerts when something is wrong.'
          : 'Every 5 minutes the server checks its engines, memory, disk, backups, certificates and firewall, and alerts when something is wrong.'}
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
              Coolify could not reach the server{sentence(health.error)} This is the reading from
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

    {#if d.timers !== undefined}
      <SettingsSection title="Schedule" description="The timers on the server that run backups, checks and the maintenance window.">
        {#if d.timers === null || d.timers.length === 0}
          <p class="flex items-center gap-1.5 text-[13px] text-neutral-700 dark:text-fg">
            <Reicon name="alert-triangle" class="size-3.5 shrink-0 text-warning-700 dark:text-warning-400" />
            systemd did not answer, so the timers could not be read.
          </p>
        {:else}
        <div class="overflow-x-auto rounded-xl border border-neutral-200 dark:border-white/[0.08]">
          <table class="w-full min-w-[560px] text-left text-[12px]">
            <thead class="border-b border-neutral-200 bg-neutral-50 dark:border-white/[0.08] dark:bg-white/[0.05]">
              <tr>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Timer</th>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">State</th>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Next Run</th>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Last Run</th>
              </tr>
            </thead>
            <tbody>
              {#each d.timers as t (t.unit)}
                {@const v = timerView(t)}
                {@const failed = failedRun(t)}
                <tr class="border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]">
                  <th scope="row" class="px-4! py-2.5! text-[13px] font-medium text-black! dark:text-fg!">{timerTitle(t.unit)}</th>
                  <td class="px-4! py-2.5!">
                    <span class="flex items-center gap-1.5 text-neutral-700 dark:text-fg"><Reicon name={v.icon} class="size-3.5 shrink-0 {v.tone}" />{v.label}</span>
                  </td>
                  <td class="px-4! py-2.5! text-neutral-700 tabular-nums dark:text-fg">{when(t.next) || 'Not scheduled'}</td>
                  <td class="px-4! py-2.5! text-neutral-700 dark:text-fg">
                    {ago(t.last)}
                    {#if t.last}<span class="block text-[11px] tabular-nums text-neutral-600 dark:text-fg-dim">{when(t.last)}</span>{/if}
                    {#if failed}
                      <span class="mt-0.5 flex items-center gap-1 text-warning-700 dark:text-warning-400">
                        <Reicon name="alert-triangle" class="size-3 shrink-0" />
                        It {failed}
                      </span>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        {/if}
      </SettingsSection>
    {/if}

    <SettingsSection
      title="Capacity Plan"
      description={placement === 'shared'
        ? "How the databases' share of this server's memory, and its disk, are divided with the current settings."
        : 'How the memory and disk of this server are shared out with the current settings.'}
    >
      <DatabaseHostCapacity capacity={d.capacity} />
    </SettingsSection>

    <SettingsSection
      title="Port Guard"
      description={placement === 'shared'
        ? "The database host's published ports stay closed unless a rule opens them."
        : "Docker's published ports stay closed unless a rule opens them."}
    >
      {#snippet actions()}
        <a href="{base}/firewall" use:link class="button">Show Firewall</a>
      {/snippet}
      {#if d.guard.length === 0}
        <p class="text-[13px] text-neutral-600 dark:text-fg-dim">
          {placement === 'shared' ? 'The port guard is not set up on this server yet.' : 'The firewall is not set up on this server yet.'}
        </p>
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

    {#if d.containers !== undefined}
      <SettingsSection title="Containers" description="The database host's containers on this server, as Docker lists them.">
        {#if d.containers === null}
          <p class="flex items-center gap-1.5 text-[13px] text-warning-700 dark:text-warning-400">
            <Reicon name="alert-triangle" class="size-3.5 shrink-0" />
            Docker did not answer, so the containers could not be listed.
          </p>
        {:else if d.containers.length === 0}
          <p class="text-[13px] text-neutral-600 dark:text-fg-dim">No containers yet.</p>
        {:else}
          <ul class="flex flex-col divide-y divide-neutral-200 rounded-xl border border-neutral-200 dark:divide-white/[0.07] dark:border-white/[0.08]" aria-label="Containers">
            {#each d.containers as c (c.name)}
              {@const v = dockerStateView(c)}
              <li class="grid grid-cols-1 gap-x-4 gap-y-1 px-4 py-2.5 text-[12px] sm:grid-cols-[minmax(0,1fr)_12rem_minmax(0,1fr)] sm:items-center">
                <span class="min-w-0 truncate font-mono text-[12px] text-black dark:text-fg" title={c.name}>{c.name}</span>
                <span class="flex min-w-0 items-start gap-1.5 text-neutral-700 dark:text-fg">
                  <Reicon name={v.icon} class="mt-px size-3.5 shrink-0 {v.tone}" />
                  <span class="min-w-0">
                    <span class="sr-only">State: </span>{v.label}
                    <!-- Docker's own line: the exit code, the uptime. -->
                    <span class="block truncate text-[11px] text-neutral-600 dark:text-fg-dim">{c.status}</span>
                  </span>
                </span>
                <span class="min-w-0 truncate font-mono text-[11px] text-neutral-600 dark:text-fg-dim" title={c.image}>
                  <span class="sr-only">Image: </span>{c.image}
                </span>
              </li>
            {/each}
          </ul>
        {/if}
      </SettingsSection>
    {/if}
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
