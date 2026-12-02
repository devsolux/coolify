<script lang="ts">
  // coolify-rs's own (ADR 0016): the server's Database Host tab. Coolify has none, so it follows the Apple
  // guidelines with the app's server page components. `/server/{uuid}/database-host` says whether the server
  // is a database host or could become one; `/activity` lists its tasks, each with its log. While the feature
  // is off the path goes home like any unknown server page.
  import { tick } from 'svelte';
  import Modal from '../components/Modal.svelte';
  import Callout from '../components/Callout.svelte';
  import Reicon from '../components/Reicon.svelte';
  import ServerFrame from '../components/ServerFrame.svelte';
  import SettingsSection from '../components/SettingsSection.svelte';
  import DatabaseHostState from '../components/DatabaseHostState.svelte';
  import DatabaseHostTask from '../components/DatabaseHostTask.svelte';
  import { ApiError } from '../lib/api';
  import { diffForHumans, duration, monthDayYear } from '../lib/format';
  import { link, router } from '../lib/router.svelte';
  import {
    databaseHostsUi,
    hostNav,
    isFinal,
    localDateTime,
    reasonFix,
    taskName,
    type Job,
    type JobsPage,
    type ServerStatus,
  } from '../lib/databaseHosts.svelte';

  let { uuid, sub }: { uuid: string; sub?: string } = $props();

  const activity = $derived(sub === 'activity');

  let status = $state<ServerStatus | null>(null);
  let list = $state<JobsPage | null>(null);
  let page = $state(1);
  let problem = $state<string | null>(null);
  let loaded = $state(false);
  let open = $state<Job | null>(null);
  let opener: HTMLElement | null = null;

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

  async function loadJobs(n: number) {
    try {
      list = await databaseHostsUi.jobs(uuid, n);
      page = list.page;
      problem = null;
    } catch (e) {
      failed(e);
    }
  }

  // The list refreshes while a task on the page has not ended.
  const running = $derived(list?.jobs.some((j) => !isFinal(j.state)) ?? false);
  $effect(() => {
    if (!loaded || !activity || !running) return;
    const n = page;
    const timer = setInterval(() => loadJobs(n), 3000);
    return () => clearInterval(timer);
  });

  const pages = $derived(list ? Math.max(1, Math.ceil(list.total / list.per_page)) : 1);

  function show(job: Job, e: MouseEvent) {
    opener = e.currentTarget as HTMLElement;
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
  sub={activity ? 'activity' : 'overview'}
  title={activity ? 'Database Host Activity' : 'Database Host'}
  onloaded={() => {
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

      {#if !activity && status}
        <SettingsSection title="Database Host" description="A dedicated server that coolify-rs keeps for databases only: no proxy, no applications.">
          {#snippet actions()}
            {#if !status?.host && status?.eligible && status.admin}
              <a href="/database-hosts/new?server={encodeURIComponent(uuid)}" use:link class="button button-highlighted">Make Database Host</a>
            {/if}
          {/snippet}
          {#if status.host}
            <dl class="grid grid-cols-[8rem_minmax(0,1fr)] gap-y-2 text-[13px]">
              <dt class="text-neutral-500 dark:text-fg-dim">State</dt>
              <dd><DatabaseHostState host={status.host.state} /></dd>
              <dt class="text-neutral-500 dark:text-fg-dim">Added</dt>
              <dd class="text-neutral-700 dark:text-fg">{monthDayYear(status.host.created_at)}</dd>
            </dl>
          {:else if status.eligible}
            <div class="flex items-start gap-3">
              <div class="flex size-9 shrink-0 items-center justify-center rounded-lg bg-neutral-100 text-neutral-500 dark:bg-white/[0.06] dark:text-fg-dim">
                <Reicon name="database" class="size-4" />
              </div>
              <div>
                <p class="text-sm font-medium text-neutral-950 dark:text-fg">This server can become a database host</p>
                <p class="mt-1 text-xs leading-5 text-neutral-500 dark:text-fg-dim">
                  {status.admin
                    ? 'coolify-rs installs its agent on the server and checks it first. The check changes nothing else.'
                    : 'Team owners and admins can make it one.'}
                </p>
              </div>
            </div>
          {:else}
            <p class="text-[13px] font-medium text-neutral-800 dark:text-fg">This server cannot become a database host:</p>
            <ul class="mt-2 flex flex-col gap-1.5">
              {#each status.reasons as r (r.code)}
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
      {/if}

      {#if activity && list}
        <SettingsSection title="Activity" description="What coolify-rs did on this server in the last 14 days, newest first.">
          {#if list.jobs.length === 0}
            <p class="text-[13px] text-neutral-500 dark:text-fg-dim">No tasks yet.</p>
          {:else}
            <div class="overflow-x-auto rounded-xl border border-neutral-200 dark:border-white/[0.08]">
              <div
                class="grid min-w-[520px] grid-cols-[minmax(0,1fr)_8rem_9rem_6rem] border-b border-neutral-200 bg-neutral-50 px-4 py-2.5 text-[11px] font-medium text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.05] dark:text-fg-faint"
                aria-hidden="true"
              >
                <div>Task</div>
                <div>State</div>
                <div>Started</div>
                <div>Duration</div>
              </div>
              <ul aria-label="Tasks">
                {#each list.jobs as j (j.id)}
                  <li class="border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]">
                    <button
                      type="button"
                      onclick={(e) => show(j, e)}
                      class="grid min-h-12 w-full min-w-[520px] grid-cols-[minmax(0,1fr)_8rem_9rem_6rem] items-center px-4 py-2 text-left text-[12px] transition-colors hover:bg-neutral-50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-coollabs dark:hover:bg-white/[0.025]"
                    >
                      <span class="truncate text-[13px] font-medium text-black dark:text-fg">
                        {taskName(j.action)}<span class="sr-only">, show its log.</span>
                      </span>
                      <span><span class="sr-only">State:</span> <DatabaseHostState job={j.state} /></span>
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
                <span>Page {page} of {pages}</span>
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

    {#if open}
      <Modal title={taskName(open.action)} subtitle={localDateTime(open.created_at)} onclose={close} focusFirstField={false} isLarge>
        <DatabaseHostTask server={uuid} id={open.id} named={false} />
      </Modal>
    {/if}
  {/snippet}
</ServerFrame>
