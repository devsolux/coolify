<script module lang="ts">
  // The card classes of a choice among a few options (a server, a backup): a radio drawn as a card. The dark theme
  // pins card borders (`!important`), so the chosen card and the keyboard focus are drawn on overlays of their own.
  export const choiceCard =
    'group relative flex cursor-pointer items-center gap-3 rounded-xl border border-neutral-200 bg-white px-4 py-3 shadow-sm transition-colors hover:border-neutral-300 dark:border-white/[0.08] dark:bg-white/[0.05] dark:hover:border-white/[0.14]';
  export const choiceChosen =
    'pointer-events-none absolute -inset-px rounded-xl border-2 border-coollabs opacity-0 transition-opacity group-has-[:checked]:opacity-100 motion-reduce:transition-none dark:border-brand-light';
  export const choiceFocus =
    'pointer-events-none absolute -inset-[3px] hidden rounded-[14px] border-2 border-coollabs group-has-[:focus-visible]:block dark:border-brand-light';
  export const choiceRadio =
    'peer absolute inset-0 z-10 m-0 h-full w-full cursor-pointer appearance-none opacity-0';
  export const choiceDot =
    'pointer-events-none absolute inset-0 rounded-full border border-neutral-300 bg-white transition-colors peer-checked:border-[5px] peer-checked:border-coollabs dark:border-white/[0.18] dark:bg-white/[0.045] dark:peer-checked:border-brand-light';
  export const choiceGlyph =
    'flex size-8 shrink-0 items-center justify-center rounded-lg border border-neutral-200 bg-neutral-50 text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.04] dark:text-fg-dim';
</script>

<script lang="ts">
  // coolify-rs's own (ADR 0016): the servers a database host can be made on or recovered onto, as radio cards, and
  // below them the servers that cannot, each with why and where that is fixed. Used by New Database Host and Recover.
  import Empty from './Empty.svelte';
  import Reicon from './Reicon.svelte';
  import { link } from '../lib/router.svelte';
  import { reasonFix, type EligibleServer } from '../lib/databaseHosts.svelte';

  let {
    servers,
    selected = $bindable(''),
    emptyTitle,
    emptyDescription,
    unavailableTitle = 'Servers That Cannot Become a Database Host',
  }: {
    servers: EligibleServer[];
    selected?: string;
    emptyTitle: string;
    emptyDescription: string;
    /** The disclosure that lists the servers that cannot be chosen. */
    unavailableTitle?: string;
  } = $props();

  const eligible = $derived(servers.filter((s) => s.eligible));
  const unavailable = $derived(servers.filter((s) => !s.eligible));
  const label = (s: EligibleServer) => s.name ?? s.uuid;
</script>

{#if eligible.length === 0}
  <Empty title={emptyTitle} description={emptyDescription} iconName="servers">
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
      <label class={choiceCard}>
        <span class={choiceChosen} aria-hidden="true"></span>
        <span class={choiceFocus} aria-hidden="true"></span>
        <span class="relative flex size-[18px] shrink-0">
          <input type="radio" name="server" value={s.uuid} bind:group={selected} class={choiceRadio} />
          <span class={choiceDot}></span>
        </span>
        <span class={choiceGlyph}><Reicon name="servers" class="size-4" /></span>
        <span class="min-w-0">
          <span class="block truncate text-[13px] font-semibold text-black dark:text-fg" title={label(s)}>{label(s)}</span>
          {#if s.placement === 'shared'}
            <!-- Its address is Coolify's name for the machine it runs on (host.docker.internal), which says nothing. -->
            <span class="block truncate text-[11px] text-neutral-500 dark:text-fg-faint">The server Coolify runs on</span>
          {:else}
            <span class="block truncate text-[11px] text-neutral-500 dark:text-fg-faint" title={s.ip ?? undefined}>{s.ip ?? ''}</span>
          {/if}
        </span>
      </label>
    {/each}
  </fieldset>
{/if}

{#if unavailable.length}
  <details class="group rounded-xl border border-neutral-200 bg-white dark:border-white/[0.08] dark:bg-white/[0.03]">
    <summary class="flex cursor-pointer list-none items-center justify-between gap-3 rounded-xl px-4 py-3 text-[13px] font-medium text-neutral-700 outline-none focus-visible:ring-2 focus-visible:ring-coollabs dark:text-fg dark:focus-visible:ring-brand-light [&::-webkit-details-marker]:hidden">
      <span>{unavailableTitle} ({unavailable.length})</span>
      <Reicon name="chevron-down" class="size-3.5 text-neutral-400 transition-transform group-open:rotate-180 motion-reduce:transition-none dark:text-fg-faint" />
    </summary>
    <ul class="border-t border-neutral-200 dark:border-white/[0.07]">
      {#each unavailable as s (s.uuid)}
        <li class="flex gap-3 border-b border-neutral-200 px-4 py-3 last:border-b-0 dark:border-white/[0.07]">
          <span class={choiceGlyph}><Reicon name="servers" class="size-4" /></span>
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
