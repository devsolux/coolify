<script lang="ts">
  // coolify-rs's own (ADR 0016): making a server a database host. Coolify has no such page, so it follows the
  // Apple guidelines with the app's own components. Step 1 picks the server; step 2 installs or updates the
  // agent and checks the server, and shows the server's log as it runs. Owners and admins only.
  import { tick } from 'svelte';
  import Callout from '../components/Callout.svelte';
  import Empty from '../components/Empty.svelte';
  import Forbidden from '../components/Forbidden.svelte';
  import Reicon from '../components/Reicon.svelte';
  import DatabaseHostTask from '../components/DatabaseHostTask.svelte';
  import { ApiError } from '../lib/api';
  import { link, router } from '../lib/router.svelte';
  import { databaseHostsUi, hostNav, reasonFix, type EligibleServer, type Job, type JobState } from '../lib/databaseHosts.svelte';

  let { server: requested = '' }: { server?: string } = $props();

  let servers = $state<EligibleServer[] | null>(null);
  let forbidden = $state(false);
  let loadProblem = $state<string | null>(null);
  let selected = $state('');
  let starting = $state(false);
  let startProblem = $state<string | null>(null);
  let job = $state<Job | null>(null);
  let jobState = $state<JobState | null>(null);

  const eligible = $derived(servers?.filter((s) => s.eligible) ?? []);
  const unavailable = $derived(servers?.filter((s) => !s.eligible) ?? []);
  const chosen = $derived(servers?.find((s) => s.uuid === selected) ?? null);
  const label = (s: EligibleServer) => s.name ?? s.uuid;

  /** Moves focus to the step's heading (or a button) after the step changed, so it does not drop to the page. */
  async function focusOn(id: string) {
    await tick();
    document.getElementById(id)?.focus();
  }

  $effect(() => {
    if (hostNav.loaded && !hostNav.enabled) router.go('/', true);
  });

  async function load() {
    try {
      const r = await databaseHostsUi.eligible();
      servers = r.servers;
      loadProblem = null;
      const ok = r.servers.filter((s) => s.eligible);
      if (!ok.some((s) => s.uuid === selected)) {
        selected = ok.find((s) => s.uuid === requested)?.uuid ?? (ok.length === 1 ? ok[0].uuid : '');
      }
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) router.go('/', true);
      else if (e instanceof ApiError && e.status === 403) forbidden = true;
      else loadProblem = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    load();
  });

  async function start() {
    if (!selected || starting) return;
    starting = true;
    startProblem = null;
    let started = false;
    try {
      const r = await databaseHostsUi.preflight(selected);
      jobState = r.job.state;
      job = r.job;
      started = true;
    } catch (e) {
      startProblem = e instanceof Error ? e.message : String(e);
      // The server's facts changed since the list loaded: show why.
      if (e instanceof ApiError && e.status === 422) await load();
    } finally {
      starting = false;
    }
    // A new check moves to its heading; a check that did not start leaves focus on the button.
    focusOn(started ? 'check-title' : 'start-check');
  }

  async function back() {
    job = null;
    jobState = null;
    startProblem = null;
    await load();
    focusOn('choose-title');
  }

  const card =
    'group relative flex cursor-pointer items-center gap-3 rounded-xl border border-neutral-200 bg-white px-4 py-3 shadow-sm transition-colors hover:border-neutral-300 dark:border-white/[0.08] dark:bg-white/[0.05] dark:hover:border-white/[0.14]';
  // The dark theme pins card borders (`!important`), so the chosen card and the keyboard focus are drawn on
  // overlays of their own.
  const chosenMark =
    'pointer-events-none absolute -inset-px rounded-xl border-2 border-coollabs opacity-0 transition-opacity group-has-[:checked]:opacity-100 motion-reduce:transition-none dark:border-brand-light';
  const focusMark =
    'pointer-events-none absolute -inset-[3px] hidden rounded-[14px] border-2 border-coollabs group-has-[:focus-visible]:block dark:border-brand-light';
  const glyph = 'flex size-8 shrink-0 items-center justify-center rounded-lg border border-neutral-200 bg-neutral-50 text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.04] dark:text-fg-dim';
</script>

{#if forbidden}
  <Forbidden />
{:else}
  <div class="application-settings-form mx-auto flex w-full max-w-3xl flex-col gap-6">
    <div>
      <a href="/database-hosts" use:link class="inline-flex items-center gap-1 text-[12px] text-neutral-500 hover:text-black dark:text-fg-dim dark:hover:text-fg">
        <Reicon name="arrow-right" class="size-3 rotate-180" />
        Database Hosts
      </a>
      <h1 class="mt-2 min-w-0 text-[24px]! leading-7! font-semibold! tracking-tight!">New Database Host</h1>
      <p class="mt-1 text-[13px] text-neutral-500 dark:text-fg-dim">Step {job ? 2 : 1} of 2</p>
    </div>

    {#if loadProblem}
      <div role="alert" class="flex flex-col gap-3">
        <Callout type="danger" title="The servers could not be loaded">{loadProblem}</Callout>
        <button type="button" class="button w-fit" onclick={load}>Try Again</button>
      </div>
    {:else if !servers}
      <p role="status" class="flex items-center gap-2 text-[13px] text-neutral-500 dark:text-fg-dim">
        <svg class="loading-indicator size-4 shrink-0 motion-safe:animate-spin" viewBox="0 0 24 24" fill="none" aria-hidden="true">
          <circle class="opacity-20" cx="12" cy="12" r="9" stroke="currentColor" stroke-width="2" />
          <path class="opacity-80" d="M21 12a9 9 0 0 0-9-9" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
        </svg>
        Loading servers…
      </p>
    {:else if !job}
      <section aria-labelledby="choose-title" class="flex flex-col gap-4">
        <div>
          <h2 id="choose-title" tabindex="-1" class="text-[15px]! font-semibold! text-black outline-none dark:text-fg">Choose a Server</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            coolify-rs installs its agent, coolify-dbhost, on the server and checks that the server suits a database
            host. The check reads the server and changes nothing else.
          </p>
        </div>

        {#if eligible.length === 0}
          <Empty
            title="No server can become a database host"
            description="Add a dedicated Ubuntu 24.04 server that coolify-rs reaches as root, with a pinned host key and nothing deployed on it."
            iconName="servers"
          >
            {#snippet contents()}
              <a href="/servers/new" use:link class="button w-fit button-highlighted">
                <Reicon name="plus" class="size-3.5" />
                New Server
              </a>
            {/snippet}
          </Empty>
        {:else}
          <fieldset class="flex min-w-0 flex-col gap-2">
            <legend class="sr-only">Server</legend>
            {#each eligible as s (s.uuid)}
              <label class={card}>
                <span class={chosenMark} aria-hidden="true"></span>
                <span class={focusMark} aria-hidden="true"></span>
                <span class="relative flex size-[18px] shrink-0">
                  <input
                    type="radio"
                    name="server"
                    value={s.uuid}
                    bind:group={selected}
                    class="peer absolute inset-0 z-10 m-0 h-full w-full cursor-pointer appearance-none opacity-0"
                  />
                  <span
                    class="pointer-events-none absolute inset-0 rounded-full border border-neutral-300 bg-white transition-colors peer-checked:border-[5px] peer-checked:border-coollabs dark:border-white/[0.18] dark:bg-white/[0.045] dark:peer-checked:border-brand-light"
                  ></span>
                </span>
                <span class={glyph}><Reicon name="servers" class="size-4" /></span>
                <span class="min-w-0">
                  <span class="block truncate text-[13px] font-semibold text-black dark:text-fg" title={label(s)}>{label(s)}</span>
                  <span class="block truncate text-[11px] text-neutral-500 dark:text-fg-faint" title={s.ip ?? undefined}>{s.ip ?? ''}</span>
                </span>
              </label>
            {/each}
          </fieldset>
        {/if}

        {#if unavailable.length}
          <details class="group rounded-xl border border-neutral-200 bg-white dark:border-white/[0.08] dark:bg-white/[0.03]">
            <summary class="flex cursor-pointer list-none items-center justify-between gap-3 rounded-xl px-4 py-3 text-[13px] font-medium text-neutral-700 outline-none focus-visible:ring-2 focus-visible:ring-coollabs dark:text-fg dark:focus-visible:ring-brand-light [&::-webkit-details-marker]:hidden">
              <span>Servers That Cannot Become a Database Host ({unavailable.length})</span>
              <Reicon name="chevron-down" class="size-3.5 text-neutral-400 transition-transform group-open:rotate-180 motion-reduce:transition-none dark:text-fg-faint" />
            </summary>
            <ul class="border-t border-neutral-200 dark:border-white/[0.07]">
              {#each unavailable as s (s.uuid)}
                <li class="flex gap-3 border-b border-neutral-200 px-4 py-3 last:border-b-0 dark:border-white/[0.07]">
                  <span class={glyph}><Reicon name="servers" class="size-4" /></span>
                  <div class="min-w-0">
                    <p class="truncate text-[13px] font-semibold text-black dark:text-fg" title={label(s)}>{label(s)}</p>
                    <ul class="mt-1 flex flex-col gap-1">
                      {#each s.reasons as r (r.code)}
                        {@const fix = reasonFix(r.code, s.uuid)}
                        <li class="flex items-start gap-1.5 text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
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
                  </div>
                </li>
              {/each}
            </ul>
          </details>
        {/if}

        {#if startProblem}
          <div role="alert"><Callout type="danger" title="The check could not start">{startProblem}</Callout></div>
        {/if}

        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <a href="/database-hosts" use:link class="button">Cancel</a>
          <button id="start-check" type="button" class="button button-highlighted" disabled={!selected || starting} onclick={start}>
            {starting ? 'Starting…' : 'Check Server'}
          </button>
        </div>
      </section>
    {:else if job && chosen}
      <section aria-labelledby="check-title" class="flex flex-col gap-4">
        <div>
          <h2 id="check-title" tabindex="-1" class="truncate text-[15px]! font-semibold! text-black outline-none dark:text-fg" title={label(chosen)}>Check {label(chosen)}</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            The check runs on the server and keeps running if you leave this page. Its log stays in the server's
            Activity.
          </p>
        </div>

        <div class="rounded-xl border border-neutral-200 bg-white p-4 shadow-sm dark:border-white/[0.08] dark:bg-white/[0.05]">
          <DatabaseHostTask server={chosen.uuid} id={job.id} onupdate={(j) => (jobState = j.state)} />
        </div>

        {#if jobState === 'succeeded'}
          <Callout type="success" title="The server passed the check">
            coolify-dbhost is installed on {label(chosen)}, and the server suits a database host. Nothing else on the
            server changed.
          </Callout>
        {:else if jobState === 'failed'}
          <Callout type="danger" title="The check failed">
            The log above says what went wrong. Fix it, then check again.
          </Callout>
        {/if}
        {#if startProblem}
          <div role="alert"><Callout type="danger" title="The check could not start">{startProblem}</Callout></div>
        {/if}

        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <a href="/server/{chosen.uuid}/database-host/activity" use:link class="button">Show Activity</a>
          {#if jobState === 'failed'}
            <button type="button" class="button" onclick={back}>Choose Another Server</button>
            <button id="start-check" type="button" class="button button-highlighted" disabled={starting} onclick={start}>Check Again</button>
          {:else if jobState === 'succeeded'}
            <a href="/server/{chosen.uuid}/database-host" use:link class="button button-highlighted">Done</a>
          {/if}
        </div>
      </section>
    {/if}
  </div>
{/if}
