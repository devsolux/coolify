<script lang="ts">
  // coolify-rs's own (ADR 0016): the Overview of a database host. What needs attention comes first (a rollback of
  // the lockout guard, a restart, backups off, a backup key without a copy, figures that are not live), then the
  // recovery timeline, the server's figures, the backups, the capacity plan and the port guard. Every figure is the agent's; when the server cannot be reached the page shows the last
  // reading and says how old it is.
  import Callout from './Callout.svelte';
  import Reicon from './Reicon.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import DatabaseHostCapacity from './DatabaseHostCapacity.svelte';
  import DatabaseHostTimeline from './DatabaseHostTimeline.svelte';
  import { ApiError } from '../lib/api';
  import { diffForHumans } from '../lib/format';
  import { link } from '../lib/router.svelte';
  import {
    KEY_NOTICE,
    databaseHostsUi,
    localDateTime,
    sentence,
    uptime,
    type BackupsData,
    type Observed,
    type OverviewData,
    type PitrData,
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

  $effect(() => {
    void uuid;
    load();
  });

  $effect(() => {
    if (d && (d.backups.local || d.backups.s3)) loadRecovery();
  });

  const d = $derived(read?.data ?? null);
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
    <div class="flex flex-col gap-3" aria-live="polite">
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
        <button type="button" class="button" disabled={loading} onclick={load}>
          <Reicon name="refresh" class="size-3.5 {loading ? 'motion-safe:animate-spin' : ''}" />
          {loading ? 'Reading…' : 'Refresh'}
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
