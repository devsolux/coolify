<script lang="ts">
  // coolify-rs's own (ADR 0016): the settings of a database host as a form, grouped as the server describes them
  // (`/ui/database-hosts/form`). It renders and collects; every rule is the server's, and its messages show at the
  // fields. Used by "Make Database Host" (every key) and the Settings page (the editable keys; the others read-only).
  import Reicon from './Reicon.svelte';
  import type { FormField, FormGroup, HostServer } from '../lib/databaseHosts.svelte';

  let {
    groups,
    fields,
    values = $bindable(),
    secrets = $bindable(),
    remove = $bindable([]),
    setSecrets = {},
    mode,
    available,
    errors = {},
    client = null,
    servers = [],
    locked = false,
    onchange,
  }: {
    groups: FormGroup[];
    fields: FormField[];
    /** Every value the form shows; a key left out shows its default. */
    values: Record<string, string>;
    /** Secrets typed in this form; never filled in from the server. */
    secrets: Record<string, string>;
    /** Secrets to remove (Settings). */
    remove?: string[];
    /** Which secrets the host has (Settings). */
    setSecrets?: Record<string, boolean>;
    mode: 'enroll' | 'settings';
    /** The components the agent can set up. */
    available: string[];
    errors?: Record<string, string[]>;
    /** coolify-rs's address as the server sees it. */
    client?: string | null;
    /** The team's servers, for "Allow Servers". */
    servers?: HostServer[];
    /** Every field read-only: the reader may not change them. */
    locked?: boolean;
    onchange?: () => void;
  } = $props();

  const byGroup = $derived(groups.map((g) => ({ group: g, fields: fields.filter((f) => f.group === g.id) })));
  const id = (key: string) => `dbh-${key.toLowerCase()}`;
  const value = (f: FormField) => values[f.key] ?? '';
  const fixed = (f: FormField) => mode === 'settings' && !f.editable;
  const readOnly = (f: FormField) => locked || fixed(f);
  const engineMissing = (f: FormField) => !!f.component && !available.includes(f.component);
  const pickable = $derived(servers.filter((s) => s.ip));

  function set(key: string, v: string) {
    values = { ...values, [key]: v };
    onchange?.();
  }

  function setSecret(key: string, v: string) {
    secrets = { ...secrets, [key]: v };
    if (v) remove = remove.filter((k) => k !== key);
    onchange?.();
  }

  function toggleRemove(key: string) {
    remove = remove.includes(key) ? remove.filter((k) => k !== key) : [...remove, key];
    if (remove.includes(key)) secrets = { ...secrets, [key]: '' };
    onchange?.();
  }

  function allow(key: string, ip: string) {
    const list = value(fields.find((f) => f.key === key)!).split(/\s+/).filter(Boolean);
    if (!list.includes(ip)) set(key, [...list, ip].join(' '));
  }

  /** The messages that belong to no field of the form: the server's general ones, and those of a setting the form does
   * not show, such as a refused placement. They show above the buttons, so no refusal goes unseen. */
  const general = $derived.by(() => {
    const shown = new Set(fields.map((f) => f.key));
    return Object.entries(errors)
      .filter(([k]) => !shown.has(k))
      .flatMap(([, v]) => v);
  });

  const describedBy = (f: FormField) =>
    [f.help && `${id(f.key)}-help`, errors[f.key]?.length && `${id(f.key)}-error`].filter(Boolean).join(' ') || undefined;
</script>

{#snippet field(f: FormField)}
  {@const err = errors[f.key]?.[0]}
  <div class="flex min-w-0 flex-col gap-1.5">
    {#if f.control === 'toggle'}
      {@const on = (values[f.key] ?? f.default) === 'true'}
      {@const off = readOnly(f) || engineMissing(f)}
      <label class="group flex min-h-9 items-center justify-between gap-4 {off ? 'cursor-not-allowed' : 'cursor-pointer'}">
        <span class="text-sm font-medium text-black dark:text-fg">{f.label}</span>
        <span class="relative flex size-[18px] shrink-0">
          <input
            type="checkbox"
            id={id(f.key)}
            class="peer absolute inset-0 z-10 m-0 h-full w-full cursor-pointer appearance-none opacity-0 disabled:cursor-not-allowed"
            checked={on}
            disabled={off}
            aria-describedby={describedBy(f)}
            aria-invalid={err ? 'true' : undefined}
            onchange={(e) => set(f.key, e.currentTarget.checked ? 'true' : 'false')}
          />
          <span
            class="pointer-events-none absolute inset-0 rounded-[5px] border border-neutral-300 bg-white transition-colors group-hover:border-neutral-400 peer-checked:border-coollabs peer-checked:bg-coollabs peer-focus-visible:ring-2 peer-focus-visible:ring-coollabs/25 peer-focus-visible:ring-offset-2 peer-disabled:opacity-50 dark:border-white/[0.14] dark:bg-white/[0.045] dark:group-hover:border-white/[0.22] dark:peer-checked:border-brand dark:peer-checked:bg-brand dark:peer-focus-visible:ring-brand-light/30 dark:peer-focus-visible:ring-offset-base"
          ></span>
          <svg
            class="pointer-events-none absolute inset-0 m-auto size-3 text-white opacity-0 peer-checked:opacity-100"
            viewBox="0 0 12 12"
            fill="none"
            aria-hidden="true"
          >
            <path d="m2.25 6.15 2.35 2.3 5.15-5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
        </span>
      </label>
    {:else}
      <label for={id(f.key)} class="text-sm font-medium text-black dark:text-fg">{f.label}</label>
      {#if f.control === 'choice'}
        <select
          id={id(f.key)}
          class="select w-full"
          value={values[f.key] ?? f.default}
          disabled={readOnly(f)}
          aria-describedby={describedBy(f)}
          aria-invalid={err ? 'true' : undefined}
          onchange={(e) => set(f.key, e.currentTarget.value)}
        >
          {#each f.options ?? [] as o (o)}
            <option value={o}>{o}</option>
          {/each}
        </select>
      {:else if f.control === 'secret'}
        {@const isSet = setSecrets[f.key] && !remove.includes(f.key)}
        <div class="flex items-center gap-2">
          <input
            id={id(f.key)}
            type="password"
            class="input"
            autocomplete="new-password"
            value={secrets[f.key] ?? ''}
            disabled={readOnly(f)}
            aria-describedby={[`${id(f.key)}-state`, describedBy(f)].filter(Boolean).join(' ')}
            aria-invalid={err ? 'true' : undefined}
            oninput={(e) => setSecret(f.key, e.currentTarget.value)}
          />
          {#if mode === 'settings' && setSecrets[f.key] && !readOnly(f)}
            <button type="button" class="button shrink-0" onclick={() => toggleRemove(f.key)}>
              {remove.includes(f.key) ? 'Keep' : 'Remove'}<span class="sr-only">&nbsp;{f.label}</span>
            </button>
          {/if}
        </div>
        <p id="{id(f.key)}-state" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
          {#if isSet}
            Set. Leave this empty to keep it.
          {:else if remove.includes(f.key)}
            Removed when you save.
          {:else}
            Not set.
          {/if}
        </p>
      {:else}
        <input
          id={id(f.key)}
          type="text"
          class="input {f.control === 'number' ? 'tabular-nums' : ''}"
          inputmode={f.control === 'number' ? 'numeric' : undefined}
          spellcheck="false"
          autocomplete="off"
          value={value(f)}
          placeholder={f.default}
          readonly={readOnly(f)}
          aria-describedby={describedBy(f)}
          aria-invalid={err ? 'true' : undefined}
          oninput={(e) => set(f.key, e.currentTarget.value)}
        />
        {#if f.offers_servers && !readOnly(f) && pickable.length}
          <details class="group w-fit">
            <summary class="button w-fit cursor-pointer list-none [&::-webkit-details-marker]:hidden">
              <Reicon name="servers" class="size-3.5" />
              Allow Servers
            </summary>
            <ul class="mt-1 flex max-h-56 w-72 flex-col overflow-y-auto rounded-lg border border-neutral-200 bg-white p-1 shadow-md dark:border-white/[0.08] dark:bg-base">
              {#each pickable as s (s.uuid)}
                {@const added = value(f).split(/\s+/).includes(s.ip ?? '')}
                <li>
                  <button
                    type="button"
                    class="flex min-h-9 w-full items-center justify-between gap-3 rounded-md px-2.5 text-left text-[13px] hover:bg-neutral-100 aria-disabled:cursor-default aria-disabled:opacity-60 aria-disabled:hover:bg-transparent dark:hover:bg-white/[0.06]"
                    aria-disabled={added}
                    onclick={() => !added && allow(f.key, s.ip ?? '')}
                  >
                    <span class="min-w-0 truncate">{s.name ?? s.uuid}</span>
                    <span class="shrink-0 text-[12px] tabular-nums text-neutral-500 dark:text-fg-dim">{added ? 'Added' : s.ip}</span>
                  </button>
                </li>
              {/each}
            </ul>
          </details>
        {/if}
      {/if}
    {/if}
    {#if f.help || (f.key === 'SSH_ALLOWED_CIDRS' && client)}
      <p id="{id(f.key)}-help" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
        {f.help}
        {#if f.key === 'SSH_ALLOWED_CIDRS' && client}
          Coolify connects from <span class="font-mono">{client}</span>.
        {/if}
      </p>
    {/if}
    {#if engineMissing(f)}
      <p class="flex items-start gap-1.5 text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
        <Reicon name="info-circle" class="mt-0.5 size-3.5 shrink-0" />
        This version of coolify-dbhost cannot set it up yet.
      </p>
    {/if}
    {#if fixed(f) && !locked}
      <p class="flex items-start gap-1.5 text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
        <Reicon name="info-circle" class="mt-0.5 size-3.5 shrink-0" />
        Fixed after setup.
      </p>
    {/if}
    {#if err}
      <p id="{id(f.key)}-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
        <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />
        {err}
      </p>
    {/if}
  </div>
{/snippet}

<!-- In Settings a save bar sticks to the bottom of the screen: a focused field scrolls clear of it. -->
<div
  class="@container flex flex-col gap-4 {mode === 'settings'
    ? '[&_input]:scroll-mb-24 [&_select]:scroll-mb-24 [&_button]:scroll-mb-24 [&_summary]:scroll-mb-24'
    : ''}"
>
  {#each byGroup as { group, fields: list } (group.id)}
    {#if list.length}
      {#if group.id === 'advanced'}
        <details class="group rounded-xl border border-neutral-200 bg-white dark:border-white/[0.08] dark:bg-white/[0.03]" open={list.some((f) => errors[f.key])}>
          <summary class="flex cursor-pointer list-none items-center justify-between gap-3 rounded-xl px-4 py-3 outline-none focus-visible:ring-2 focus-visible:ring-coollabs dark:focus-visible:ring-brand-light [&::-webkit-details-marker]:hidden">
            <span>
              <span class="block text-[15px] font-semibold text-black dark:text-fg">{group.title}</span>
              <span class="block text-[12px] text-neutral-600 dark:text-fg-dim">{group.description}</span>
            </span>
            <Reicon name="chevron-down" class="size-3.5 shrink-0 text-neutral-500 transition-transform group-open:rotate-180 motion-reduce:transition-none dark:text-fg-dim" />
          </summary>
          <div class="grid gap-4 border-t border-neutral-200 p-4 @lg:grid-cols-2 dark:border-white/[0.07]">
            {#each list as f (f.key)}{@render field(f)}{/each}
          </div>
        </details>
      {:else}
        <fieldset
          class="rounded-xl border border-neutral-200 bg-white p-4 dark:border-white/[0.08] dark:bg-white/[0.03]"
          aria-labelledby="dbh-group-{group.id}"
          aria-describedby="dbh-group-{group.id}-about"
        >
          <div class="mb-4">
            <h3 id="dbh-group-{group.id}" class="text-[15px]! leading-6! font-semibold! text-black dark:text-fg">{group.title}</h3>
            <p id="dbh-group-{group.id}-about" class="text-[12px] text-neutral-600 dark:text-fg-dim">{group.description}</p>
          </div>
          <div class="grid gap-4 @lg:grid-cols-2">
            {#each list as f (f.key)}{@render field(f)}{/each}
          </div>
        </fieldset>
      {/if}
    {/if}
  {/each}
  {#if general.length}
    <p id="dbh-settings-problem" tabindex="-1" role="alert" class="flex items-start gap-1.5 text-[13px] leading-5 text-red-600 outline-none dark:text-red-400">
      <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />
      <span>{general.join(' ')}</span>
    </p>
  {/if}
</div>
