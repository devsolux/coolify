<script lang="ts">
  // coolify-rs's own (ADR 0016): the server's Database Host tab. Coolify has none, so it follows the Apple
  // guidelines with the app's server page components. `/server/{uuid}/database-host` says whether the server
  // is a database host or could become one, and for a host shows its Overview; `/databases`, `/backups`, `/restore`,
  // `/settings` and `/firewall` are the host's; `/activity` lists its tasks, each with its log. While the feature is off the path goes home like
  // any unknown server page.
  import { tick } from 'svelte';
  import Modal from '../components/Modal.svelte';
  import Callout from '../components/Callout.svelte';
  import Listbox from '../components/Listbox.svelte';
  import Reicon from '../components/Reicon.svelte';
  import ServerFrame from '../components/ServerFrame.svelte';
  import SettingsSection from '../components/SettingsSection.svelte';
  import DatabaseHostState from '../components/DatabaseHostState.svelte';
  import DatabaseHostTask from '../components/DatabaseHostTask.svelte';
  import DatabaseHostTaskResult from '../components/DatabaseHostTaskResult.svelte';
  import DatabaseHostOverview from '../components/DatabaseHostOverview.svelte';
  import DatabaseHostSettings from '../components/DatabaseHostSettings.svelte';
  import DatabaseHostFirewall from '../components/DatabaseHostFirewall.svelte';
  import DatabaseHostDatabases from '../components/DatabaseHostDatabases.svelte';
  import DatabaseHostBackups from '../components/DatabaseHostBackups.svelte';
  import DatabaseHostRestore from '../components/DatabaseHostRestore.svelte';
  import DatabaseHostTaskSheet from '../components/DatabaseHostTaskSheet.svelte';
  import DatabaseHostRemove from '../components/DatabaseHostRemove.svelte';
  import { ApiError } from '../lib/api';
  import { focusAfterUpdate } from '../lib/focus';
  import { diffForHumans, duration, monthDayYear } from '../lib/format';
  import { link, router } from '../lib/router.svelte';
  import {
    databaseHostsUi,
    hostNav,
    isFinal,
    localDateTime,
    reasonFix,
    taskDetail,
    taskName,
    type Job,
    type JobsFilter,
    type JobsPage,
    type ServerStatus,
  } from '../lib/databaseHosts.svelte';

  let { uuid, sub }: { uuid: string; sub?: string } = $props();

  const OWN = ['activity', 'databases', 'backups', 'restore', 'settings', 'firewall'];
  const view = $derived(sub && OWN.includes(sub) ? sub : 'overview');
  const activity = $derived(view === 'activity');
  const titles: Record<string, string> = {
    overview: 'Database Host',
    databases: 'Database Host Databases',
    backups: 'Database Host Backups',
    restore: 'Database Host Restore',
    settings: 'Database Host Settings',
    firewall: 'Database Host Firewall',
    activity: 'Database Host Activity',
  };

  let status = $state<ServerStatus | null>(null);
  let list = $state<JobsPage | null>(null);
  let page = $state(1);
  let problem = $state<string | null>(null);
  let loaded = $state(false);
  let open = $state<Job | null>(null);
  /** The task the dialog follows; `open` is replaced by each answer, this stays. */
  let openId = $state('');
  let opener: HTMLElement | null = null;
  let serverName = $state('');
  let updateJob = $state<Job | null>(null);
  let updating = $state(false);
  let updateProblem = $state<string | null>(null);

  const RUNNING: Record<string, string> = {
    enrolling: 'Setting up',
    recovering: 'Recovering',
    updating: 'Updating the agent',
    removing: 'Removing',
  };

  /** Why the host's pages wait, by state. */
  function pausedWhy(state: string | null): string {
    switch (state) {
      case null:
        return 'This server is not a database host.';
      case 'enrolling':
        return 'The setup is running on the server.';
      case 'recovering':
        return 'A recovery onto this server is running.';
      case 'updating':
        return 'The agent is being updated; the databases keep running.';
      case 'removing':
        return 'Coolify is removing this database host; the databases keep running.';
      case 'agent_mismatch':
        return 'The agent on this server is outdated. Update it on the Overview.';
      default:
        return 'The setup or recovery did not finish.';
    }
  }

  /** The states in which the host's pages work: anything else is said on the Overview. */
  const usable = (state: string) => state === 'ready' || state === 'degraded';

  let updateOpener: HTMLElement | null = null;

  async function updateAgent(e: MouseEvent) {
    if (updating) return;
    updateOpener = e.currentTarget as HTMLElement;
    updating = true;
    updateProblem = null;
    try {
      updateJob = (await databaseHostsUi.agentUpdate(uuid)).job;
      await loadStatus();
    } catch (e) {
      updateProblem = e instanceof Error ? e.message : String(e);
    } finally {
      updating = false;
    }
  }

  function closeUpdate() {
    updateJob = null;
    // The button is drawn again after the task, or gone once the agent is current: focus goes to the new button, or
    // else to the first heading on screen.
    const heading = () =>
      document.getElementById('update-agent') ??
      [...document.querySelectorAll<HTMLElement>('main h1, main h2, main h3')].find((h) => h.getClientRects().length > 0);
    focusAfterUpdate(updateOpener?.isConnected ? updateOpener : null, heading);
  }

  $effect(() => {
    if (hostNav.loaded && !hostNav.enabled) router.go('/', true);
  });

  function failed(e: unknown) {
    if (e instanceof ApiError && e.status === 404) router.go('/', true);
    else problem = e instanceof Error ? e.message : String(e);
  }

  async function loadStatus() {
    try {
      status = await databaseHostsUi.status(uuid);
      problem = null;
    } catch (e) {
      failed(e);
    }
  }

  // The tasks shown: every one, or those of one state or kind. Only the newest read counts, so a filter changed
  // while a read is under way never shows the older answer.
  let filter = $state<JobsFilter>({ state: '', action: '' });
  const filtered = $derived(filter.state !== '' || filter.action !== '');
  /** The filter the list on the page was read with: what it says follows the answer, not a choice still loading. */
  let shown = $state<JobsFilter>({ state: '', action: '' });
  const shownFiltered = $derived(shown.state !== '' || shown.action !== '');
  let jobsSeq = 0;
  /** Reads under way: the refresh waits for them, so it never overtakes a page or filter just chosen. */
  let jobsLoading = 0;
  async function loadJobs(n: number) {
    const mine = ++jobsSeq;
    const asked = { ...filter };
    jobsLoading++;
    try {
      const r = await databaseHostsUi.jobs(uuid, n, asked);
      if (mine !== jobsSeq) return;
      list = r;
      shown = asked;
      page = r.page;
      problem = null;
    } catch (e) {
      if (mine === jobsSeq) failed(e);
    } finally {
      jobsLoading--;
    }
  }

  const stateOptions: { value: JobsFilter['state']; label: string }[] = [
    { value: '', label: 'All States' },
    { value: 'active', label: 'In Progress' },
    { value: 'succeeded', label: 'Succeeded' },
    { value: 'failed', label: 'Failed' },
  ];
  const actionOptions = $derived([
    { value: '', label: 'All Tasks' },
    ...(list?.actions ?? []).map((a) => ({ value: a, label: taskName(a) })),
  ]);

  function refilter() {
    loadJobs(1);
  }

  /** A filter that closes, or the Clear Filters button that goes away, leaves focus on a filter's button, never
   * on the page itself. */
  async function refocus(id: string) {
    await tick();
    if (!document.activeElement || document.activeElement === document.body) document.getElementById(`${id}-trigger`)?.focus();
  }

  async function clearFilters() {
    filter = { state: '', action: '' };
    // The filters stay on screen while the list reloads (the task kinds keep them), so focus goes there at once.
    await tick();
    document.getElementById('activity-state-trigger')?.focus();
    await loadJobs(1);
  }

  /** What the Activity list holds, for assistive technology: one region that stays, so each change is spoken. */
  const jobsAnnouncement = $derived(
    !list
      ? ''
      : list.jobs.length === 0
        ? shownFiltered
          ? 'No tasks match these filters.'
          : 'No tasks yet.'
        : `${list.total} ${list.total === 1 ? 'task' : 'tasks'}${shownFiltered ? (list.total === 1 ? ' matches these filters' : ' match these filters') : ''}.`,
  );

  // While a task changes the host (setup, recovery, an update of the agent, a removal), its state is read again until
  // the task has ended, also after its sheet was closed.
  const changing = $derived(!!status?.host && status.host.state in RUNNING);
  $effect(() => {
    if (!loaded || activity || !changing) return;
    const timer = setInterval(loadStatus, 5000);
    return () => clearInterval(timer);
  });

  // The list refreshes while a task on the page has not ended.
  const running = $derived(list?.jobs.some((j) => !isFinal(j.state)) ?? false);
  $effect(() => {
    if (!loaded || !activity || !running) return;
    const timer = setInterval(() => {
      if (jobsLoading === 0) loadJobs(page);
    }, 3000);
    return () => clearInterval(timer);
  });

  const pages = $derived(list ? Math.max(1, Math.ceil(list.total / list.per_page)) : 1);

  function show(job: Job, e: MouseEvent) {
    opener = e.currentTarget as HTMLElement;
    openId = job.id;
    open = job;
  }

  // Paging to the first or last page disables the button that was pressed: focus moves to the other one.
  async function turn(n: number, e: MouseEvent) {
    const pressed = e.currentTarget as HTMLButtonElement;
    await loadJobs(n);
    await tick();
    if (pressed.disabled) pressed.parentElement?.querySelector<HTMLButtonElement>('button:not(:disabled)')?.focus();
  }

  function retry() {
    problem = null;
    if (activity) loadJobs(page);
    else loadStatus();
  }

  function close() {
    open = null;
    opener?.focus();
    opener = null;
  }
</script>

<ServerFrame
  {uuid}
  active="database-host"
  sub={view}
  title={titles[view]}
  onloaded={(facts) => {
    serverName = facts.name;
    loaded = true;
    if (activity) loadJobs(1);
    else loadStatus();
  }}
>
  {#snippet children()}
    <div class="application-settings-form flex w-full flex-col gap-6">
      {#if problem}
        <div role="alert" class="flex flex-col gap-3">
          <Callout type="danger" title="This page could not be loaded">{problem}</Callout>
          <button type="button" class="button w-fit" onclick={retry}>Try Again</button>
        </div>
      {:else if loaded && (activity ? !list : !status)}
        <p role="status" class="flex items-center gap-2 text-[13px] text-neutral-500 dark:text-fg-dim">
          <svg class="loading-indicator size-4 shrink-0 motion-safe:animate-spin" viewBox="0 0 24 24" fill="none" aria-hidden="true">
            <circle class="opacity-20" cx="12" cy="12" r="9" stroke="currentColor" stroke-width="2" />
            <path class="opacity-80" d="M21 12a9 9 0 0 0-9-9" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
          </svg>
          Loading…
        </p>
      {/if}

      {#if (view === 'databases' || view === 'backups' || view === 'restore' || view === 'settings' || view === 'firewall') && status}
        {#if !status.host || !usable(status.host.state)}
          <Callout
            type={status.host?.state === 'agent_mismatch' || status.host?.state === 'error' ? 'warning' : 'info'}
            title={!status.host || status.host.state === 'enrolling' ? 'Not set up yet' : 'Not available now'}
          >
            {pausedWhy(status.host?.state ?? null)}
            <a href="/server/{encodeURIComponent(uuid)}/database-host" use:link class="underline">Go to Overview</a>
          </Callout>
        {:else if view === 'databases'}
          <DatabaseHostDatabases {uuid} />
        {:else if view === 'backups'}
          <DatabaseHostBackups {uuid} />
        {:else if view === 'restore'}
          <!-- A new spec in the address (Restore Safety Copy, a part's Restore) starts the steps again. -->
          {#key router.search}
            <DatabaseHostRestore {uuid} />
          {/key}
        {:else if view === 'settings'}
          <DatabaseHostSettings {uuid} server={serverName} placement={status.placement} onchanged={loadStatus} />
        {:else}
          <DatabaseHostFirewall {uuid} placement={status.placement} />
        {/if}
      {/if}

      {#if view === 'overview' && status}
        {#if status.host && usable(status.host.state)}
          <!-- What needs attention (not live, a rollback) comes before the state the host was in. -->
          <DatabaseHostOverview {uuid} placement={status.placement} onhost={(h) => status?.host && (status.host = { ...status.host, ...h })}>
            {#snippet header()}
              {#if status}{@render hostSection(status)}{/if}
            {/snippet}
          </DatabaseHostOverview>
        {:else}
          {@render hostSection(status)}
          {#if status.admin && serverName && status.host && (status.host.state === 'error' || status.host.state === 'agent_mismatch')}
            <DatabaseHostRemove {uuid} server={serverName} placement={status.placement} hostState={status.host.state} onchanged={loadStatus} />
          {/if}
        {/if}
      {/if}

      {#if activity && list}
        <SettingsSection title="Activity" description="What Coolify did on this server in the last 14 days, newest first.">
          {#if list.actions.length > 0 || list.jobs.length > 0 || filtered}
            <div class="mb-3 flex flex-wrap items-end gap-3" role="group" aria-label="Filter tasks">
              <!-- An option chosen (even the one already chosen) or Escape closes the list: focus goes back to its
                   button. -->
              <div
                class="w-44"
                role="presentation"
                onclick={() => refocus('activity-state')}
                onkeydown={(e) => ['Escape', 'Enter', ' '].includes(e.key) && refocus('activity-state')}
              >
                <Listbox id="activity-state" label="State" options={stateOptions} bind:value={filter.state} onchange={refilter} />
              </div>
              <div
                class="w-56"
                role="presentation"
                onclick={() => refocus('activity-task')}
                onkeydown={(e) => ['Escape', 'Enter', ' '].includes(e.key) && refocus('activity-task')}
              >
                <Listbox id="activity-task" label="Task" options={actionOptions} bind:value={filter.action} onchange={refilter} />
              </div>
              {#if filtered}
                <button type="button" class="button" onclick={clearFilters}>Clear Filters</button>
              {/if}
            </div>
          {/if}
          <p class="sr-only" role="status">{jobsAnnouncement}</p>
          {#if list.jobs.length === 0}
            <p class="text-[13px] text-neutral-600 dark:text-fg-dim" aria-hidden="true">
              {shownFiltered ? 'No tasks match these filters.' : 'No tasks yet.'}
            </p>
          {:else}
            <div class="relative overflow-x-auto rounded-xl border border-neutral-200 dark:border-white/[0.08]">
              <div
                class="grid min-w-[660px] grid-cols-[minmax(0,1fr)_8rem_9rem_8rem_6rem] border-b border-neutral-200 bg-neutral-50 px-4 py-2.5 text-[11px] font-medium text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.05] dark:text-fg-dim"
                aria-hidden="true"
              >
                <div>Task</div>
                <div>State</div>
                <div>Started By</div>
                <div>Started</div>
                <div>Duration</div>
              </div>
              <ul aria-label="Tasks">
                {#each list.jobs as j (j.id)}
                  {@const detail = taskDetail(j)}
                  <li class="border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]">
                    <button
                      type="button"
                      onclick={(e) => show(j, e)}
                      class="grid min-h-12 w-full min-w-[660px] grid-cols-[minmax(0,1fr)_8rem_9rem_8rem_6rem] items-center px-4 py-2 text-left text-[12px] transition-colors hover:bg-neutral-50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-coollabs dark:hover:bg-white/[0.025]"
                    >
                      <span class="min-w-0">
                        <span class="block truncate text-[13px] font-medium text-black dark:text-fg">
                          {taskName(j.action)}<span class="sr-only">{detail ? `: ${detail}` : ''}, show its log.</span>
                        </span>
                        {#if detail}
                          <span class="block truncate font-mono text-[11px] text-neutral-600 dark:text-fg-dim" title={detail} aria-hidden="true">{detail}</span>
                        {/if}
                      </span>
                      <span><span class="sr-only">State:</span> <DatabaseHostState job={j.state} /></span>
                      <span class="min-w-0 truncate pr-3 text-neutral-600 dark:text-fg-dim" title={j.by ?? 'Coolify'}>
                        <span class="sr-only">Started by</span>
                        {j.by ?? 'Coolify'}
                      </span>
                      {#if j.started_at}
                        <span class="text-neutral-600 dark:text-fg-dim" title={localDateTime(j.started_at)}>
                          <span class="sr-only">Started</span>
                          {diffForHumans(j.started_at)}
                        </span>
                        <span class="text-neutral-600 tabular-nums dark:text-fg-dim">
                          <span class="sr-only">Took</span>
                          {duration(j.started_at, j.finished_at ?? 'now') ?? ''}
                        </span>
                      {:else}
                        <span class="text-neutral-500 dark:text-fg-faint" title={localDateTime(j.created_at)}>Not started</span>
                        <span></span>
                      {/if}
                    </button>
                  </li>
                {/each}
              </ul>
            </div>
            {#if pages > 1}
              <nav class="mt-3 flex items-center justify-between gap-3 text-[12px] text-neutral-600 dark:text-fg-dim" aria-label="Task pages">
                <span aria-live="polite">Page {page} of {pages}</span>
                <span class="flex gap-2">
                  <button type="button" class="button" disabled={page <= 1} onclick={(e) => turn(page - 1, e)}>Previous</button>
                  <button type="button" class="button" disabled={page >= pages} onclick={(e) => turn(page + 1, e)}>Next</button>
                </span>
              </nav>
            {/if}
          {/if}
        </SettingsSection>
      {/if}
    </div>

    {#if updateJob}
      <DatabaseHostTaskSheet
        server={uuid}
        job={updateJob}
        done="The agent this version of Coolify ships is installed, and every component ran with it."
        onclose={closeUpdate}
        onended={() => loadStatus()}
      />
    {/if}

    {#if open}
      <Modal title={taskName(open.action)} subtitle={localDateTime(open.created_at)} onclose={close} focusFirstField={false} isLarge>
        <div class="flex flex-col gap-4">
          <DatabaseHostTask server={uuid} id={openId} named={false} onupdate={(j) => (open = j)} />
          {#if isFinal(open.state)}
            <DatabaseHostTaskResult server={uuid} job={open} onnavigate={close} />
          {/if}
        </div>
      </Modal>
    {/if}
  {/snippet}
</ServerFrame>

{#snippet hostSection(st: ServerStatus)}
  <SettingsSection
    title="Database Host"
    description={st.placement === 'shared'
      ? 'Databases that Coolify looks after on the server it runs on, beside its proxy and applications.'
      : 'A dedicated server that Coolify keeps for databases only: no proxy, no applications.'}
  >
    {#snippet actions()}
      {#if !st.host && st.eligible && st.admin}
        <a href="/database-hosts/recover?server={encodeURIComponent(uuid)}" use:link class="button">Recover Here</a>
        <a href="/database-hosts/new?server={encodeURIComponent(uuid)}" use:link class="button button-highlighted">Make Database Host</a>
      {/if}
    {/snippet}
          {#if st.host}
            <dl class="grid grid-cols-[8rem_minmax(0,1fr)] gap-y-2 text-[13px]">
              <dt class="text-neutral-600 dark:text-fg-dim">State</dt>
              <dd><DatabaseHostState host={st.host.state} /></dd>
              <dt class="text-neutral-600 dark:text-fg-dim">Added</dt>
              <dd class="text-neutral-700 dark:text-fg">{monthDayYear(st.host.created_at)}</dd>
            </dl>
            {#if st.host.state === 'enrolling' || st.host.state === 'recovering' || st.host.state === 'updating' || st.host.state === 'removing'}
              <div class="mt-4">
                <Callout type="info" title={RUNNING[st.host.state]}>
                  {pausedWhy(st.host.state)}
                  <a href="/server/{encodeURIComponent(uuid)}/database-host/activity" use:link class="underline">Show Activity</a>
                </Callout>
              </div>
            {:else if st.host.state === 'agent_mismatch'}
              <div class="mt-4 flex flex-col gap-3">
                <Callout type="warning" title="The agent is outdated">
                  The agent on this server is not the one this version of Coolify ships, so the host's pages wait for it. Update
                  Agent installs the new build and runs every component with it; the databases keep running.
                </Callout>
                {#if updateProblem}
                  <div role="alert"><Callout type="danger" title="The update could not start">{updateProblem}</Callout></div>
                {/if}
                {#if st.admin}
                  <button id="update-agent" type="button" class="button button-highlighted w-fit" disabled={updating || !!updateJob} onclick={updateAgent}>
                    {updating ? 'Starting…' : 'Update Agent'}
                  </button>
                {:else}
                  <p class="text-[12px] text-neutral-600 dark:text-fg-dim">Team owners and admins can update it.</p>
                {/if}
              </div>
            {:else if st.host.state === 'error'}
              <div class="mt-4 flex flex-col gap-3">
                <Callout type="danger" title="The setup or recovery did not finish">
                  The log in Activity says what went wrong. Fix it, then set the server up or recover onto it again.
                </Callout>
                {#if st.admin}
                  <div class="flex flex-wrap gap-2">
                    <a href="/database-hosts/new?server={encodeURIComponent(uuid)}" use:link class="button button-highlighted w-fit">Set Up From Scratch</a>
                    <a href="/database-hosts/recover?server={encodeURIComponent(uuid)}" use:link class="button w-fit">Recover From Backups</a>
                  </div>
                {/if}
              </div>
            {/if}
          {:else if st.eligible}
            <div class="flex items-start gap-3">
              <div class="flex size-9 shrink-0 items-center justify-center rounded-lg bg-neutral-100 text-neutral-500 dark:bg-white/[0.06] dark:text-fg-dim">
                <Reicon name="database" class="size-4" />
              </div>
              <div>
                <p class="text-sm font-medium text-neutral-950 dark:text-fg">This server can become a database host</p>
                <p class="mt-1 text-xs leading-5 text-neutral-500 dark:text-fg-dim">
                  {st.admin
                    ? `Coolify installs its agent on the server and checks it first. The check changes nothing else.${st.placement === 'shared' ? ' Coolify, its proxy and its applications stay on this server; the databases get a share of its memory.' : ''} Recover Here instead brings a lost database host back onto this server, from its backups.`
                    : 'Team owners and admins can make it one.'}
                </p>
              </div>
            </div>
          {:else}
            <p class="text-[13px] font-medium text-neutral-800 dark:text-fg">This server cannot become a database host:</p>
            <ul class="mt-2 flex flex-col gap-1.5">
              {#each st.reasons as r (r.code)}
                {@const fix = reasonFix(r.code, uuid)}
                <li class="flex items-start gap-1.5 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
                  <Reicon name="info-circle" class="mt-0.5 size-3.5 shrink-0 text-neutral-500 dark:text-fg-faint" />
                  <span>
                    {r.message}
                    {#if fix}
                      <a href={fix.href} use:link class="ml-1 whitespace-nowrap underline">{fix.label}</a>
                    {/if}
                  </span>
                </li>
              {/each}
            </ul>
          {/if}
        </SettingsSection>
{/snippet}
