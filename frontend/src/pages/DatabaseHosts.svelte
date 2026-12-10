<script lang="ts">
  // coolify-rs's own (ADR 0016): the team's database hosts. Coolify has no such page, so it follows the app's
  // list pages (Servers) and the Apple guidelines. Owners and admins add a host, or recover a lost one onto a new
  // server. While the feature is off the path goes home.
  import Empty from '../components/Empty.svelte';
  import Reicon from '../components/Reicon.svelte';
  import Callout from '../components/Callout.svelte';
  import DatabaseHostState from '../components/DatabaseHostState.svelte';
  import { ApiError } from '../lib/api';
  import { diffForHumans } from '../lib/format';
  import { link, router } from '../lib/router.svelte';
  import {
    databaseHostsUi,
    engineTitle,
    hostNav,
    shortTime,
    shortVersion,
    type Host,
    type HostSummary,
  } from '../lib/databaseHosts.svelte';

  let hosts = $state<Host[] | null>(null);
  let admin = $state(false);
  let problem = $state<string | null>(null);

  $effect(() => {
    if (hostNav.loaded && !hostNav.enabled) router.go('/', true);
  });

  async function load() {
    problem = null;
    try {
      const r = await databaseHostsUi.list();
      hosts = r.hosts;
      admin = r.admin;
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) router.go('/', true);
      else problem = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    load();
    // coolify-rs reads each host every minute; the list follows without a reload. A failed refresh keeps the list.
    const timer = setInterval(async () => {
      if (document.hidden || problem) return;
      try {
        const r = await databaseHostsUi.list();
        hosts = r.hosts;
        admin = r.admin;
      } catch {
        /* the next minute tries again */
      }
    }, 60_000);
    return () => clearInterval(timer);
  });

  const iso = (unix: number) => new Date(unix * 1000).toISOString();

  /** The engines and their versions: "MySQL 8.4.7", "PostgreSQL 18.1", "3 Redis". */
  function engines(s: HostSummary | undefined): string {
    const list = (s?.engines ?? []).map((e) =>
      e.engine === 'redis'
        ? `${e.instances ?? 0} Redis`
        : [engineTitle(e.engine), shortVersion(e.version)].filter(Boolean).join(' '),
    );
    return list.length ? list.join(', ') : 'None yet';
  }

  /** How the host reads beside its state, in words with an icon: never by color alone. Nothing before the first
   * read; a failed read claims nothing about health; an old reading says how old it is. */
  function health(s: HostSummary | undefined): { text: string; warn: boolean } | null {
    if (!s || s.live == null) return null;
    const age = s.observed_at ? diffForHumans(s.observed_at) : '';
    if (!s.live) return { text: age ? `Not reachable · as of ${age}` : 'Not reachable', warn: true };
    const asOf = s.stale && age ? ` · as of ${age}` : '';
    if (s.problems == null) return asOf ? { text: `As of ${age}`, warn: false } : null;
    if (s.problems === 0) return { text: `No open problems${asOf}`, warn: false };
    return { text: `${s.problems} open ${s.problems === 1 ? 'problem' : 'problems'}${asOf}`, warn: true };
  }

  /** The last backup; backups off and no backup yet are the risky states, so they warn. */
  function lastBackup(s: HostSummary | undefined): { text: string; compact: string; warn: boolean } {
    if (!s?.backups) return { text: '—', compact: '', warn: false };
    if (!s.backups.on) return { text: 'Backups off', compact: 'Backups off', warn: true };
    if (!s.backups.last) return { text: 'Never', compact: 'No backup yet', warn: true };
    const ago = diffForHumans(iso(s.backups.last));
    return { text: ago, compact: `Last backup ${ago}`, warn: false };
  }

  function nextWindow(s: HostSummary | undefined): string {
    return s?.next_window ? shortTime(new Date(s.next_window * 1000)) : '—';
  }

  /** One column on phones, the state beside the name from `sm`, all five columns from `xl`, where they fit. */
  const columns = 'grid-cols-1 sm:grid-cols-[minmax(0,1fr)_11rem] xl:grid-cols-[minmax(0,1.2fr)_minmax(0,1fr)_12rem_8.5rem_9rem]';
  const warnTone = 'text-warning-700 dark:text-warning-400';
  const glyph = 'resource-glyph flex size-8 shrink-0 items-center justify-center rounded-lg border border-neutral-200 bg-neutral-50 text-neutral-500';
</script>

{#snippet newHost()}
  <div class="flex flex-wrap items-center gap-2">
    <a href="/database-hosts/recover" use:link class="button w-fit shrink-0 whitespace-nowrap">Recover Database Host</a>
    <a href="/database-hosts/new" use:link class="button w-fit shrink-0 whitespace-nowrap button-highlighted">
      <Reicon name="plus" class="size-3.5" />
      New Database Host
    </a>
  </div>
{/snippet}

<div class="application-settings-form w-full">
  <div class="mb-5 flex flex-col gap-3 md:flex-row md:items-center md:justify-between">
    <div class="min-w-0">
      <h1 class="min-w-0 text-[24px]! leading-7! font-semibold! tracking-tight!">Database Hosts</h1>
      <p class="mt-1 text-[13px] text-neutral-500 dark:text-fg-dim">Servers whose databases Coolify sets up, backs up and watches.</p>
    </div>
    {#if admin && hosts?.length}
      {@render newHost()}
    {/if}
  </div>

  {#if problem}
    <div role="alert" class="flex flex-col gap-3">
      <Callout type="danger" title="The database hosts could not be loaded">{problem}</Callout>
      <button type="button" class="button w-fit" onclick={load}>Try Again</button>
    </div>
  {:else if !hosts}
    <p role="status" class="flex items-center gap-2 text-[13px] text-neutral-500 dark:text-fg-dim">
      <svg class="loading-indicator size-4 shrink-0 motion-safe:animate-spin" viewBox="0 0 24 24" fill="none" aria-hidden="true">
        <circle class="opacity-20" cx="12" cy="12" r="9" stroke="currentColor" stroke-width="2" />
        <path class="opacity-80" d="M21 12a9 9 0 0 0-9-9" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
      </svg>
      Loading database hosts…
    </p>
  {:else if hosts.length === 0}
    <Empty
      title="No database hosts yet"
      description={admin
        ? 'A database host is an Ubuntu 24.04 server that Coolify reaches as root over SSH and keeps for databases only: no proxy, no applications. The server Coolify runs on can be one too, beside Coolify and its applications.'
        : 'A database host is a server whose databases Coolify sets up, backs up and watches. Team owners and admins can add one.'}
      iconName="database"
      size="lg"
      contents={admin ? newHost : undefined}
    />
  {:else}
    <div class="overflow-hidden rounded-xl border border-neutral-200 bg-white shadow-sm dark:border-white/[0.08] dark:bg-white/[0.05]">
      <div
        class="grid gap-x-4 border-b border-neutral-200 bg-neutral-50 px-4 py-2.5 text-[11px] font-medium text-neutral-500 {columns} dark:border-white/[0.08] dark:bg-white/[0.05] dark:text-fg-dim"
        aria-hidden="true"
      >
        <div>Server</div>
        <div class="hidden xl:block">Engines</div>
        <div class="hidden sm:block">State</div>
        <div class="hidden xl:block">Last Backup</div>
        <div class="hidden xl:block">Next Maintenance</div>
      </div>
      <ul aria-label="Database hosts">
        {#each hosts as h (h.uuid)}
          {@const s = h.summary}
          {@const hl = health(s)}
          {@const b = lastBackup(s)}
          <li class="border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]">
            <a
              href="/server/{h.server.uuid}/database-host"
              use:link
              class="grid min-h-14 items-center gap-x-4 gap-y-1.5 px-4 py-2.5 text-[12px] transition-colors hover:bg-neutral-50 hover:no-underline focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-coollabs {columns} dark:hover:bg-white/[0.025]"
            >
              <div class="flex min-w-0 items-center gap-3">
                <div class={glyph}><Reicon name="database" class="size-4" /></div>
                <div class="min-w-0">
                  <p class="truncate text-[13px] font-semibold text-black dark:text-fg" title={h.server.name ?? h.server.uuid}>{h.server.name ?? h.server.uuid}</p>
                  <p class="truncate text-[12px] text-neutral-600 dark:text-fg-dim" title={h.server.ip ?? undefined}>{h.server.ip ?? ''}</p>
                  <!-- At compact widths the other columns read as lines under the name. -->
                  <p class="truncate text-[12px] text-neutral-600 xl:hidden dark:text-fg-dim">{engines(s)}</p>
                  {#if b.compact}
                    <p class="flex min-w-0 items-center gap-1 text-[12px] text-neutral-600 xl:hidden dark:text-fg-dim">
                      {#if b.warn}<Reicon name="alert-triangle" class="size-3 shrink-0 {warnTone}" />{/if}
                      <span class="min-w-0 truncate">{b.compact}</span>
                    </p>
                  {/if}
                </div>
              </div>
              <div class="hidden min-w-0 pr-3 xl:block">
                <span class="sr-only">Engines: </span>
                <span class="line-clamp-2 tabular-nums text-neutral-700 dark:text-fg">{engines(s)}</span>
              </div>
              <!-- On phones under the name, lined up with its text; from `sm` a column of its own. -->
              <div class="min-w-0 pl-11 sm:pl-0">
                <span class="sr-only">State: </span>
                <DatabaseHostState host={h.state} />
                {#if hl}
                  <p class="mt-0.5 flex items-center gap-1 text-[12px] {hl.warn ? 'text-neutral-700 dark:text-fg' : 'text-neutral-600 dark:text-fg-dim'}">
                    {#if hl.warn}<Reicon name="alert-triangle" class="size-3 shrink-0 {warnTone}" />{/if}
                    {hl.text}
                  </p>
                {/if}
              </div>
              <div class="hidden xl:block">
                <span class="sr-only">Last backup: </span>
                <span class="flex items-center gap-1 tabular-nums text-neutral-700 dark:text-fg">
                  {#if b.warn}<Reicon name="alert-triangle" class="size-3 shrink-0 {warnTone}" />{/if}
                  {b.text}
                </span>
              </div>
              <div class="hidden xl:block">
                <span class="sr-only">Next maintenance window: </span>
                <span class="tabular-nums text-neutral-700 dark:text-fg">{nextWindow(s)}</span>
              </div>
            </a>
          </li>
        {/each}
      </ul>
    </div>
  {/if}
</div>
