<script lang="ts">
  // coolify-rs's own (ADR 0016): the team's database hosts. Coolify has no such page, so it follows the app's
  // list pages (Servers) and the Apple guidelines. Owners and admins add a host, or recover a lost one onto a new
  // server. While the feature is off the path goes home.
  import Empty from '../components/Empty.svelte';
  import Reicon from '../components/Reicon.svelte';
  import Callout from '../components/Callout.svelte';
  import DatabaseHostState from '../components/DatabaseHostState.svelte';
  import { ApiError } from '../lib/api';
  import { monthDayYear } from '../lib/format';
  import { link, router } from '../lib/router.svelte';
  import { databaseHostsUi, hostNav, type Host } from '../lib/databaseHosts.svelte';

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
  });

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
      <p class="mt-1 text-[13px] text-neutral-500 dark:text-fg-dim">Dedicated servers that coolify-rs keeps for databases only.</p>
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
        ? 'A database host is a dedicated Ubuntu 24.04 server that coolify-rs reaches as root over SSH. It runs databases and nothing else: no proxy, no applications.'
        : 'A database host is a dedicated server that coolify-rs keeps for databases only. Team owners and admins can add one.'}
      iconName="database"
      size="lg"
      contents={admin ? newHost : undefined}
    />
  {:else}
    <div class="overflow-x-auto rounded-xl border border-neutral-200 bg-white shadow-sm dark:border-white/[0.08] dark:bg-white/[0.05]">
      <div
        class="grid grid-cols-[minmax(0,1fr)_auto] gap-x-4 border-b border-neutral-200 bg-neutral-50 px-4 py-2.5 text-[11px] font-medium text-neutral-500 md:min-w-[560px] md:grid-cols-[minmax(0,1fr)_8rem_9.5rem] md:gap-x-0 dark:border-white/[0.08] dark:bg-white/[0.05] dark:text-fg-faint"
        aria-hidden="true"
      >
        <div>Server</div>
        <div class="hidden md:block">Added</div>
        <div>State</div>
      </div>
      {#each hosts as h (h.uuid)}
        <a
          href="/server/{h.server.uuid}/database-host"
          use:link
          class="grid min-h-14 grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 border-b border-neutral-200 px-4 py-2.5 text-[12px] transition-colors last:border-b-0 hover:bg-neutral-50 hover:no-underline md:min-w-[560px] md:grid-cols-[minmax(0,1fr)_8rem_9.5rem] md:gap-x-0 dark:border-white/[0.07] dark:hover:bg-white/[0.025]"
        >
          <div class="flex min-w-0 items-center gap-3">
            <div class={glyph}><Reicon name="database" class="size-4" /></div>
            <div class="min-w-0">
              <p class="truncate text-[13px] font-semibold text-black dark:text-fg" title={h.server.name ?? h.server.uuid}>{h.server.name ?? h.server.uuid}</p>
              <p class="truncate text-[11px] text-neutral-500 dark:text-fg-faint" title={h.server.ip ?? undefined}>{h.server.ip ?? ''}</p>
            </div>
          </div>
          <div class="hidden text-[12px] text-neutral-600 md:block dark:text-fg-dim">{monthDayYear(h.created_at)}</div>
          <div><DatabaseHostState host={h.state} /></div>
        </a>
      {/each}
    </div>
  {/if}
</div>
