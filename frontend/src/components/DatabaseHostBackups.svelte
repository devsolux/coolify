<script lang="ts">
  // coolify-rs's own (ADR 0016): the Backups page of a database host. The recovery timeline comes first, large: how far
  // back each engine can go. Then the backups themselves, newest first, each with where it is kept; selecting one
  // shows its parts and what failed. Owners and admins back up now, check and test-restore, copy to S3 and free up
  // space (after a confirmation: it removes backups), each a task; the backup key step lives here too. Every value is
  // the agent's.
  import Callout from './Callout.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import Dropdown from './Dropdown.svelte';
  import Empty from './Empty.svelte';
  import Reicon from './Reicon.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import DatabaseHostTimeline from './DatabaseHostTimeline.svelte';
  import DatabaseHostBackupKey from './DatabaseHostBackupKey.svelte';
  import DatabaseHostTaskSheet from './DatabaseHostTaskSheet.svelte';
  import { diffForHumans } from '../lib/format';
  import { focusAfterUpdate } from '../lib/focus';
  import { link } from '../lib/router.svelte';
  import {
    KEY_NOTICE,
    backupStateView,
    databaseHostsUi,
    localDateTime,
    partTitle,
    repositoryTitle,
    restoreHref,
    runTime,
    sentence,
    shortTime,
    sizeText,
    type BackupDetail,
    type Restorable,
    type BackupsData,
    type Job,
    type Observed,
    type PitrData,
  } from '../lib/databaseHosts.svelte';

  let { uuid }: { uuid: string } = $props();

  let read = $state<Observed<BackupsData> | null>(null);
  let pitr = $state<Observed<PitrData> | null>(null);
  let problem = $state<string | null>(null);
  let loading = $state(false);

  async function load() {
    loading = true;
    try {
      const [b, p] = await Promise.all([databaseHostsUi.backups(uuid), databaseHostsUi.pitr(uuid).catch(() => null)]);
      read = b;
      pitr = p;
      problem = null;
    } catch (e) {
      problem = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    void uuid;
    load();
  });

  const d = $derived(read?.data ?? null);
  const status = $derived(d?.status ?? null);
  const on = $derived(!!status && (status.local || status.s3));
  const admin = $derived(!!read?.admin);
  const live = $derived(!!read?.live);
  const can = $derived(admin && live);
  const settingsHref = $derived(`/server/${encodeURIComponent(uuid)}/database-host/settings`);

  /** One row per backup, with every repository that holds it. */
  const rows = $derived.by(() => {
    const byRun = new Map<string, { run: string; status: string; where: string[] }>();
    for (const r of d?.repositories ?? []) {
      for (const x of r.runs) {
        const row = byRun.get(x.run) ?? { run: x.run, status: x.status, where: [] };
        row.where.push(r.repository);
        byRun.set(x.run, row);
      }
    }
    return [...byRun.values()].sort((a, b) => (a.run < b.run ? 1 : -1));
  });
  /** The newest moment a restore to a point in time reaches, for "Restore to a Point in Time…". */
  const pitrTo = $derived(
    [...(pitr?.data.postgresql.repos ?? []).map((w) => w.to), pitr?.data.mysql.to ?? ''].filter(Boolean).sort().at(-1) ?? '',
  );
  const broken = $derived(d?.repositories.filter((r) => r.state !== 'ready' && r.state !== 'missing') ?? []);

  // One backup's parts, read when it is selected.
  let selected = $state<string | null>(null);
  let detail = $state<BackupDetail | null>(null);
  /** What a restore can take from it, as the server lists it. */
  let detailRestorable = $state<Restorable[]>([]);
  let detailProblem = $state<string | null>(null);

  async function select(run: string, again = false) {
    if (selected === run && !again) {
      selected = null;
      detail = null;
      return;
    }
    selected = run;
    detail = null;
    detailProblem = null;
    try {
      const r = await databaseHostsUi.backup(uuid, run);
      if (selected === run) {
        detail = r.backup;
        detailRestorable = r.restorable;
      }
    } catch (e) {
      if (selected === run) detailProblem = e instanceof Error ? e.message : String(e);
    }
  }

  // The task an action started.
  let opener: HTMLElement | null = null;
  /** The action that is starting, by its title: only its own button says so. */
  let starting = $state<string | null>(null);
  let job = $state<Job | null>(null);
  let jobDone = $state('');
  let actionProblem = $state<{ title: string; message: string } | null>(null);
  const busy = $derived(!!job || starting !== null);

  /** The "…" button: a menu item is gone once the menu closes, so focus goes back to the button that opened it. */
  const menuButton = () => document.getElementById('dbh-backup-menu');

  async function start(from: HTMLElement | null, title: string, done: string, call: () => Promise<{ job: Job }>) {
    opener = from;
    if (busy) return;
    starting = title;
    actionProblem = null;
    try {
      const r = await call();
      job = r.job;
      jobDone = done;
    } catch (err) {
      actionProblem = { title, message: err instanceof Error ? err.message : String(err) };
      focusAfterUpdate(opener);
    } finally {
      starting = null;
    }
  }

  const button = (e: Event) => (e.currentTarget as HTMLElement | null) ?? null;

  // Free Up Space removes backups, so it asks first.
  let freeing = $state(false);

  function closeSheet() {
    job = null;
    focusAfterUpdate(opener, () => document.querySelector<HTMLElement>('#dbh-backups h3'));
    opener = null;
  }

  const when = (ts: number | undefined) => (ts ? diffForHumans(new Date(ts * 1000).toISOString()) : 'Never');
  const at = (ts: number | undefined) => (ts ? localDateTime(new Date(ts * 1000).toISOString()) : '');
  const targets = $derived(
    status ? [status.local ? 'This server' : '', status.s3 ? 'S3' : ''].filter(Boolean).join(' and ') || 'Off' : '',
  );
</script>

<div class="flex flex-col gap-6">
  {#if problem && !read}
    <div role="alert" class="flex flex-col gap-3">
      <Callout type="danger" title="The backups could not be read">{problem}</Callout>
      <button type="button" class="button w-fit" onclick={load}>Try Again</button>
    </div>
  {:else if !read || !d || !status}
    <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the backups…</p>
  {:else}
    <div class="flex flex-col gap-3" aria-live="polite">
      {#if problem}
        <div role="alert" class="flex flex-col gap-3">
          <Callout type="danger" title="The backups could not be refreshed">{problem} This is what coolify-rs read before.</Callout>
          <button type="button" class="button w-fit" onclick={load}>Try Again</button>
        </div>
      {/if}
      {#if !read.live}
        <Callout type="warning" title="Not live">
          coolify-rs could not reach the server{sentence(read.error)} This is the list from {diffForHumans(read.observed_at)}.
        </Callout>
      {/if}
      {#if !on}
        <Callout type="warning" title="No backups">
          Backups are off, on this server and in S3. Earlier backups stay where they are.
          {#if read.admin}<a href={settingsHref} use:link class="underline">Turn them on in Settings</a>{/if}
        </Callout>
      {/if}
      {#if on && status.key && !status.key_saved}
        <Callout type="warning" title="Backup key not saved">
          {KEY_NOTICE}
          <a href="#dbh-backup-key" class="underline">Review</a>
        </Callout>
      {/if}
      {#each broken as r (r.repository)}
        <Callout type="danger" title="{repositoryTitle(r.repository)}: the backups cannot be read">{r.state}</Callout>
      {/each}
      {#if actionProblem}
        <div role="alert"><Callout type="danger" title={actionProblem.title}>{actionProblem.message}</Callout></div>
      {/if}
    </div>

    <SettingsSection id="dbh-backups" title="Recovery" description="How far back each engine can be restored, from the oldest moment to the newest.">
      {#snippet actions()}
        <button type="button" class="button" disabled={loading} onclick={load}>
          <Reicon name="refresh" class="size-3.5 {loading ? 'motion-safe:animate-spin' : ''}" />
          {loading ? 'Reading…' : 'Refresh'}
        </button>
        {#if can && rows.length}
          <a class="button" href={restoreHref(uuid)} use:link>Restore…</a>
        {/if}
        {#if can && on}
          <button
            type="button"
            class="button"
            disabled={busy}
            onclick={(e) =>
              start(button(e), 'The check could not start', 'The repositories are consistent, and a test restore of one database worked.', () =>
                databaseHostsUi.backupVerify(uuid),
              )}
          >
            Check Backups
          </button>
          <button
            type="button"
            class="button button-highlighted"
            disabled={busy}
            onclick={(e) => start(button(e), 'The backup could not start', 'Everything on this server is backed up.', () => databaseHostsUi.backupRun(uuid))}
          >
            {starting === 'The backup could not start' ? 'Starting…' : 'Back Up Now'}
          </button>
        {/if}
        {#if can && (pitrTo || (on && status.local))}
          <Dropdown role="menu" panelClass="w-60!">
            {#snippet trigger({ open })}
              <button
                type="button"
                id="dbh-backup-menu"
                class="icon-button"
                aria-haspopup="menu"
                aria-expanded={open}
                aria-label="More backup actions"
                disabled={busy}
              >
                <Reicon name="dots-horizontal" class="size-4" />
              </button>
            {/snippet}
            {#snippet children({ close })}
              {#if pitrTo}
                <a
                  href={restoreHref(uuid, { until: pitrTo })}
                  use:link
                  role="menuitem"
                  class="listbox-option flex-col! items-start! whitespace-normal!"
                  onclick={close}
                >
                  <span class="block">Restore to a Point in Time…</span>
                  <span class="block text-[12px] leading-4 text-neutral-600 dark:text-fg-dim">Any second of the restorable period</span>
                </a>
              {/if}
              {#if on && status.local && status.s3}
                <button
                  type="button"
                  role="menuitem"
                  class="listbox-option flex-col! items-start! whitespace-normal!"
                  onclick={() => {
                    close();
                    start(menuButton(), 'The copy could not start', 'The backups of this server are in S3 too.', () => databaseHostsUi.backupSync(uuid));
                  }}
                >
                  <span class="block">Copy to S3 Now</span>
                  <span class="block text-[12px] leading-4 text-neutral-600 dark:text-fg-dim">Without waiting for the next backup</span>
                </button>
              {/if}
              {#if on && status.local}
                <button
                  type="button"
                  role="menuitem"
                  class="listbox-option flex-col! items-start! whitespace-normal!"
                  onclick={() => {
                    close();
                    opener = menuButton();
                    freeing = true;
                  }}
                >
                  <span class="block">Free Up Space…</span>
                  <span class="block text-[12px] leading-4 text-neutral-600 dark:text-fg-dim">Removes the oldest backups on this server</span>
                </button>
              {/if}
            {/snippet}
          </Dropdown>
        {/if}
      {/snippet}
      <DatabaseHostTimeline backups={d} pitr={pitr?.data ?? null} {live} observedAt={read.observed_at} {on} />
      <dl class="mt-4 grid grid-cols-1 gap-3 sm:grid-cols-3">
        <div class="rounded-xl border border-neutral-200 px-4 py-3 dark:border-white/[0.08]">
          <dt class="text-[12px] text-neutral-600 dark:text-fg-dim">Last Backup</dt>
          <dd class="mt-1 text-[15px] font-semibold text-black dark:text-fg" title={at(status.last) || undefined}>
            {when(status.last)}
          </dd>
        </div>
        <div class="rounded-xl border border-neutral-200 px-4 py-3 dark:border-white/[0.08]">
          <dt class="text-[12px] text-neutral-600 dark:text-fg-dim">Last Check</dt>
          <dd class="mt-1 text-[15px] font-semibold text-black dark:text-fg" title={at(status.last_verified) || undefined}>
            {when(status.last_verified)}
          </dd>
        </div>
        <div class="rounded-xl border border-neutral-200 px-4 py-3 dark:border-white/[0.08]">
          <dt class="text-[12px] text-neutral-600 dark:text-fg-dim">Backs Up To</dt>
          <dd class="mt-1 text-[15px] font-semibold text-black dark:text-fg">{targets}</dd>
        </div>
      </dl>
      {#if on}
        <p class="mt-3 text-[12px] text-neutral-600 dark:text-fg-dim">
          {#if status.next}
            Next backup {at(status.next)}{#if status.next_check}; next check {at(status.next_check)}{/if}.
          {:else if status.schedule}
            Backups run on the schedule <span class="font-mono">{status.schedule}</span>.
          {/if}
        </p>
      {/if}
    </SettingsSection>

    <SettingsSection title="Backups" description="Newest first. Select a backup to see its parts.">
      {#if rows.length === 0}
        <Empty
          size="sm"
          iconName="time-back"
          title="No backups yet"
          description={on
            ? can
              ? 'Back Up Now takes the first one; after that they run on schedule.'
              : 'The first one runs on schedule.'
            : 'Backups are off. Turn them on in Settings.'}
        />
      {:else}
        <div class="overflow-x-auto rounded-xl border border-neutral-200 dark:border-white/[0.08]">
          <table class="w-full text-left text-[12px]">
            <thead class="border-b border-neutral-200 bg-neutral-50 text-[12px] dark:border-white/[0.08] dark:bg-white/[0.05]">
              <tr>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Time</th>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">State</th>
                <th scope="col" class="hidden px-4! py-2.5! font-medium text-neutral-600! sm:table-cell dark:text-fg-dim!">Kept</th>
              </tr>
            </thead>
            <tbody>
              {#each rows as r (r.run)}
                {@const v = backupStateView(r.status)}
                {@const t = runTime(r.run)}
                <tr class="border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]">
                  <th scope="row" class="px-4! py-0! font-normal">
                    <button
                      type="button"
                      class="flex min-h-11 w-full items-center gap-2 text-left text-[13px] font-medium text-black focus-visible:outline-2 focus-visible:outline-coollabs dark:text-fg"
                      aria-expanded={selected === r.run}
                      aria-controls="dbh-backup-{r.run}"
                      onclick={() => select(r.run)}
                    >
                      <Reicon name="chevron-down" class="size-3.5 shrink-0 transition-transform {selected === r.run ? '' : '-rotate-90'}" />
                      <span class="flex min-w-0 flex-col">
                        <span title={t ? localDateTime(t.toISOString()) : r.run}>{shortTime(t) || r.run}</span>
                        <span class="text-[12px] font-normal text-neutral-600 sm:hidden dark:text-fg-dim">{r.where.map(repositoryTitle).join(', ')}</span>
                      </span>
                    </button>
                  </th>
                  <td class="px-4! py-2.5!">
                    <span class="inline-flex items-center gap-1.5">
                      <Reicon name={v.icon} class="size-3.5 shrink-0 {v.tone}" />
                      <span class="text-black dark:text-fg">{v.label}</span>
                    </span>
                  </td>
                  <td class="hidden px-4! py-2.5! text-neutral-700 sm:table-cell dark:text-fg-dim">{r.where.map(repositoryTitle).join(', ')}</td>
                </tr>
                {#if selected === r.run}
                  <tr id="dbh-backup-{r.run}" class="border-b border-neutral-200 bg-neutral-50/60 last:border-b-0 dark:border-white/[0.07] dark:bg-white/[0.02]">
                    <td colspan="3" class="px-4! py-3! font-normal! whitespace-normal!">
                      {#if detailProblem}
                        <div role="alert" class="flex flex-col items-start gap-2 text-[12px]">
                          <p class="text-red-700 dark:text-red-400">
                            Its parts could not be read: {detailProblem}
                            {#if !live}They are read from the server each time, and it cannot be reached now.{/if}
                          </p>
                          <button type="button" class="button" onclick={() => select(r.run, true)}>Try Again</button>
                        </div>
                      {:else if !detail}
                        <p role="status" class="text-[12px] text-neutral-600 dark:text-fg-dim">Reading its parts…</p>
                      {:else}
                        <ul class="flex flex-col gap-1.5" aria-label="Parts of this backup">
                          {#each detail.items as item (item.item)}
                            {@const direct = detailRestorable.some((x) => x.item === item.item)}
                            {@const inside = !direct && detailRestorable.some((x) => x.source === item.item)}
                            <li class="flex min-h-8 items-center justify-between gap-4 text-[12px]">
                              <span class="min-w-0 [overflow-wrap:anywhere] text-black dark:text-fg">{partTitle(item.item)}</span>
                              <span class="flex shrink-0 items-center gap-3">
                                <span class="tabular-nums text-neutral-600 dark:text-fg-dim">{sizeText(item.size)}</span>
                                {#if can && (direct || inside)}
                                  <!-- A full dump holds several databases: the Restore page lists them for this backup. -->
                                  <a
                                    class="button"
                                    href={restoreHref(uuid, direct ? { item: item.item, run: detail.run, from: detail.repository } : { run: detail.run, from: detail.repository })}
                                    use:link
                                    aria-label={direct ? `Restore ${partTitle(item.item)} from this backup` : `Restore… ${partTitle(item.item)}: choose what to restore from it`}
                                  >
                                    {direct ? 'Restore' : 'Restore…'}
                                  </a>
                                {/if}
                              </span>
                            </li>
                          {/each}
                        </ul>
                        {#if detail.errors.length}
                          <p class="mt-3 flex items-start gap-1.5 text-[12px] text-warning-800 dark:text-warning-300">
                            <Reicon name="alert-triangle" class="mt-0.5 size-3.5 shrink-0" />
                            Not backed up: {detail.errors.map(partTitle).join(', ')}
                          </p>
                        {/if}
                      {/if}
                    </td>
                  </tr>
                {/if}
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </SettingsSection>

    {#if on && status.key}
      <SettingsSection id="dbh-backup-key" title="Backup Key" description="The key that opens every backup of this server.">
        <DatabaseHostBackupKey
          {uuid}
          saved={!!status.key_saved}
          {admin}
          {live}
          onstarted={(j) => {
            opener = document.querySelector<HTMLElement>('#dbh-backup-key h3');
            job = j;
            jobDone = 'A copy of the backup key outside this server is confirmed.';
          }}
        />
      </SettingsSection>
    {/if}
  {/if}
</div>

{#if freeing}
  <ConfirmModal
    title="Free up space on this server?"
    actions={[
      'Removes the oldest backups on this server, safety copies first, until the minimum free share of the disk is reached.',
      status?.s3
        ? 'The newest backup on this server stays, and the backups in S3 are not touched.'
        : 'The newest three backups stay.',
      'What is removed can no longer be restored: the recovery timeline gets shorter.',
    ]}
    warningMessage="Removed backups cannot be brought back."
    confirmWithText={false}
    step2ButtonText="Free Up Space"
    onconfirm={async () => {
      await start(opener, 'Freeing up space could not start', 'Old backups on this server were removed until enough of the disk is free.', () =>
        databaseHostsUi.backupFreeSpace(uuid),
      );
    }}
    onclose={() => {
      freeing = false;
      if (!job) focusAfterUpdate(opener);
    }}
  />
{/if}

{#if job}
  <DatabaseHostTaskSheet server={uuid} {job} done={jobDone} onclose={closeSheet} onended={(j) => j.state === 'succeeded' && load()} />
{/if}
