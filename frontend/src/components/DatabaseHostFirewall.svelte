<script lang="ts">
  // coolify-rs's own (ADR 0016): the Firewall of a database host. The port guard keeps Docker's published ports
  // closed unless a rule opens them; this page shows the guard, who may reach each database engine (set in
  // Settings), the rules added here, and every published port with who can reach it. Adding or closing a rule runs
  // as a task with its log.
  import { tick } from 'svelte';
  import Callout from './Callout.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import Modal from './Modal.svelte';
  import Reicon from './Reicon.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import DatabaseHostTaskSheet from './DatabaseHostTaskSheet.svelte';
  import { ApiError } from '../lib/api';
  import { diffForHumans } from '../lib/format';
  import { link } from '../lib/router.svelte';
  import { focusAfterUpdate } from '../lib/focus';
  import {
    databaseHostsUi,
    sentence,
    type FirewallData,
    type HostServer,
    type Job,
    type Observed,
    type Placement,
  } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    placement,
  }: {
    uuid: string;
    /** Where the host runs (ADR 0021): a shared host is limited to what is its own, and its pages say so. */
    placement: Placement;
  } = $props();
  const shared = $derived(placement === 'shared');

  let read = $state<Observed<FirewallData> | null>(null);
  let problem = $state<string | null>(null);
  let job = $state<Job | null>(null);
  let opener: HTMLElement | null = null;

  async function load() {
    try {
      read = await databaseHostsUi.firewall(uuid);
      problem = null;
    } catch (e) {
      problem = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    void uuid;
    load();
  });

  const d = $derived(read?.data ?? null);
  const can = $derived(!!read?.admin && !!read?.live);
  const settingsHref = $derived(`/server/${encodeURIComponent(uuid)}/database-host/settings`);
  const engineName: Record<string, string> = { mysql: 'MySQL', postgresql: 'PostgreSQL' };
  /** The rules by port: closing a port removes all of its rules. */
  const byPort = $derived.by(() => {
    const ports = new Map<string, { port: number; proto: string; sources: string[] }>();
    for (const r of d?.rules ?? []) {
      const key = `${r.port}/${r.proto}`;
      const p = ports.get(key) ?? { port: r.port, proto: r.proto, sources: [] };
      p.sources.push(r.source);
      ports.set(key, p);
    }
    return [...ports.values()];
  });

  // Add Rule.
  let adding = $state(false);
  let port = $state('');
  let sources = $state('');
  let ruleErrors = $state<Record<string, string[]>>({});
  let ruleProblem = $state<string | null>(null);
  let submitting = $state(false);
  let servers = $state<HostServer[]>([]);

  async function openAdd(e: MouseEvent) {
    opener = e.currentTarget as HTMLElement;
    port = '';
    sources = '';
    ruleErrors = {};
    ruleProblem = null;
    adding = true;
    servers = (await databaseHostsUi.firewallServers(uuid).catch(() => ({ servers: [] }))).servers.filter((s) => s.ip);
  }

  function closeAdd() {
    adding = false;
    opener?.focus();
  }

  const list = $derived(sources.split(/[\s,]+/).filter(Boolean));
  function allow(ip: string) {
    if (!list.includes(ip)) sources = [...list, ip].join(' ');
  }

  async function submitRule(e: SubmitEvent) {
    e.preventDefault();
    if (submitting) return;
    submitting = true;
    ruleErrors = {};
    ruleProblem = null;
    try {
      const r = await databaseHostsUi.firewallAllow(uuid, port.trim(), list);
      adding = false;
      job = r.job;
    } catch (err) {
      if (err instanceof ApiError && err.status === 422 && Object.keys(err.errors).length) {
        ruleErrors = err.errors;
        // The field says what is wrong: focus takes the reader there.
        await tick();
        document.querySelector<HTMLElement>('#add-rule [aria-invalid="true"]')?.focus();
      } else ruleProblem = err instanceof Error ? err.message : String(err);
    } finally {
      submitting = false;
    }
  }

  // Close Port.
  let closing = $state<{ port: number; proto: string; sources: string[] } | null>(null);

  function askClose(p: { port: number; proto: string; sources: string[] }, e: MouseEvent) {
    opener = e.currentTarget as HTMLElement;
    closing = p;
  }

  // A refusal is not a password error: the dialog closes, the message shows under Rules, and focus goes back.
  let closeProblem = $state<{ port: string; message: string } | null>(null);

  async function confirmClose(): Promise<void> {
    if (!closing) return;
    const port = `${closing.port}/${closing.proto}`;
    closeProblem = null;
    try {
      job = (await databaseHostsUi.firewallDeny(uuid, port)).job;
    } catch (err) {
      closing = null;
      closeProblem = { port, message: err instanceof Error ? err.message : String(err) };
      focusAfterUpdate(opener);
    }
  }

  function closeSheet() {
    job = null;
    focusAfterUpdate(opener, () => document.querySelector<HTMLElement>('#dbh-rules h3'));
    opener = null;
  }

  const fieldError = (key: string) => ruleErrors[key]?.[0];
</script>

<div class="flex flex-col gap-6">
  {#if problem}
    <div role="alert" class="flex flex-col gap-3">
      <Callout type="danger" title="The firewall could not be read">{problem}</Callout>
      <button type="button" class="button w-fit" onclick={load}>Try Again</button>
    </div>
  {:else if !read || !d}
    <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the server…</p>
  {:else}
    {#if !read.live}
      <Callout type="warning" title="Not live">
        Coolify could not reach the server{sentence(read.error)} This is what it read
        {diffForHumans(read.observed_at)}.
      </Callout>
    {/if}
    {#if !d.installed}
      <Callout type="info" title="No firewall yet">
        {shared ? 'Server Hardening sets up the port guard.' : 'Server Hardening sets up the firewall and the port guard.'}
      </Callout>
    {/if}

    <SettingsSection
      title="Port Guard"
      description={shared
        ? "Docker publishes container ports past the firewall. The guard covers only the database host's ports: it closes them again unless a rule below opens them. The proxy and the applications on this server are left to Docker's own rules."
        : 'Docker publishes container ports past the firewall; the guard closes them again unless a rule below opens them.'}
    >
      {#if d.guard.length === 0}
        <p class="text-[13px] text-neutral-600 dark:text-fg-dim">Not set up.</p>
      {:else}
        <ul class="flex flex-col gap-2">
          {#each d.guard as g (g.family)}
            <li class="flex items-center gap-2 text-[13px]">
              <Reicon
                name={g.active ? 'check-circle' : 'alert-circle'}
                class="size-4 shrink-0 {g.active ? 'text-emerald-600 dark:text-emerald-400' : 'text-red-600 dark:text-red-400'}"
              />
              <span class="text-black dark:text-fg">IPv{g.family}</span>
              <span class="text-neutral-600 dark:text-fg-dim">{g.active ? 'Active' : 'Missing or out of date'}</span>
            </li>
          {/each}
        </ul>
      {/if}
      {#if d.trusted_interfaces.length}
        <p class="mt-3 text-[12px] text-neutral-600 dark:text-fg-dim">
          Trusted interfaces: <span class="font-mono">{d.trusted_interfaces.join(', ')}</span>
        </p>
      {/if}
    </SettingsSection>

    <SettingsSection title="Database Engines" description="Who may reach each engine from outside. Change it in Settings.">
      {#snippet actions()}
        {#if read?.admin}<a href={settingsHref} use:link class="button normal-case!">Go to Settings</a>{/if}
      {/snippet}
      <ul class="flex flex-col divide-y divide-neutral-200 dark:divide-white/[0.07]">
        {#each d.engines as e (e.engine)}
          <li class="flex flex-col gap-1 py-2.5 first:pt-0 last:pb-0 sm:flex-row sm:items-baseline sm:justify-between sm:gap-4">
            <span class="text-[13px] font-medium text-black dark:text-fg">
              {engineName[e.engine] ?? e.engine}
              {#if e.port}<span class="ml-1 font-normal tabular-nums text-neutral-600 dark:text-fg-dim">port {e.port}</span>{/if}
            </span>
            <span class="min-w-0 text-[12px] text-neutral-600 dark:text-fg-dim">
              {#if !e.enabled}
                Off
              {:else if e.sources.length === 0}
                Closed to the outside
              {:else}
                Open to <span class="break-words font-mono text-black dark:text-fg">{e.sources.join(', ')}</span>
              {/if}
            </span>
          </li>
        {/each}
      </ul>
    </SettingsSection>

    <SettingsSection id="dbh-rules" title="Rules" description="Ports of containers on this server that other servers may reach.">
      {#snippet actions()}
        {#if can && d?.installed}
          <button type="button" class="button button-highlighted" disabled={!!job} onclick={openAdd}>
            <Reicon name="plus" class="size-3.5" />
            Add Rule
          </button>
        {/if}
      {/snippet}
      {#if closeProblem}
        <div role="alert" class="mb-3">
          <Callout type="danger" title="Port {closeProblem.port} could not be closed">{closeProblem.message}</Callout>
        </div>
      {/if}
      {#if byPort.length === 0}
        <p class="text-[13px] text-neutral-600 dark:text-fg-dim">
          {shared ? "No rules. The database host's published ports stay closed." : 'No rules. Published ports stay closed.'}
        </p>
      {:else}
        <ul class="flex flex-col divide-y divide-neutral-200 dark:divide-white/[0.07]">
          {#each byPort as p (`${p.port}/${p.proto}`)}
            <li class="flex items-center justify-between gap-3 py-2.5 first:pt-0 last:pb-0">
              <div class="min-w-0">
                <p class="text-[13px] font-medium tabular-nums text-black dark:text-fg">{p.port}/{p.proto}</p>
                <p class="break-words font-mono text-[12px] text-neutral-600 dark:text-fg-dim">{p.sources.join(', ')}</p>
              </div>
              {#if can}
                <button type="button" class="button shrink-0" disabled={!!job} onclick={(e) => askClose(p, e)}>
                  Close Port<span class="sr-only">&nbsp;{p.port}/{p.proto}</span>
                </button>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </SettingsSection>

    <SettingsSection
      title="Published Ports"
      description={shared ? 'Every port a container of the database host publishes, and who can reach it.' : 'Every port a container publishes, and who can reach it.'}
    >
      {#if d.published.length === 0}
        <p class="text-[13px] text-neutral-600 dark:text-fg-dim">
          {shared ? 'No container of the database host publishes a port.' : 'No container publishes a port.'}
        </p>
      {:else}
        <!-- A table where there is room; on a phone each port is a stacked row, as the rules are. -->
        <ul class="flex flex-col divide-y divide-neutral-200 md:hidden dark:divide-white/[0.07]">
          {#each d.published as p (`${p.container}:${p.port}/${p.proto}`)}
            <li class="flex flex-col gap-0.5 py-2.5 text-[12px] first:pt-0 last:pb-0">
              <p class="text-[13px] font-medium tabular-nums text-black dark:text-fg">{p.port}/{p.proto}</p>
              <p class="break-all font-mono text-neutral-600 dark:text-fg-dim"><span class="sr-only">Container </span>{p.container}</p>
              <p class="text-neutral-600 dark:text-fg-dim"><span class="sr-only">Reachable from: </span>{@render reachable(p)}</p>
            </li>
          {/each}
        </ul>
        <div class="hidden overflow-x-auto rounded-xl border border-neutral-200 md:block dark:border-white/[0.08]">
          <table class="w-full text-left text-[12px]">
            <thead class="border-b border-neutral-200 bg-neutral-50 text-[11px] font-medium text-neutral-600 dark:border-white/[0.08] dark:bg-white/[0.05] dark:text-fg-dim">
              <tr>
                <th scope="col" class="px-4 py-2.5 font-medium">Container</th>
                <th scope="col" class="px-4 py-2.5 font-medium">Port</th>
                <th scope="col" class="px-4 py-2.5 font-medium">Reachable From</th>
              </tr>
            </thead>
            <tbody>
              {#each d.published as p (`${p.container}:${p.port}/${p.proto}`)}
                <tr class="border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]">
                  <td class="max-w-[16rem] truncate px-4 py-2.5 font-mono text-black dark:text-fg" title={p.container}>{p.container}</td>
                  <td class="px-4 py-2.5 tabular-nums text-black dark:text-fg">{p.port}/{p.proto}</td>
                  <td class="px-4 py-2.5 text-neutral-600 dark:text-fg-dim">{@render reachable(p)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </SettingsSection>
  {/if}
</div>

{#snippet reachable(p: { local: boolean; sources: string[] })}
  {#if p.local}
    This server only
  {:else if p.sources.length === 0}
    <span class="inline-flex items-center gap-1"><Reicon name="check-circle" class="size-3.5 text-emerald-600 dark:text-emerald-400" />Nobody: closed by the guard</span>
  {:else}
    <span class="break-words font-mono">{p.sources.join(', ')}</span>
  {/if}
{/snippet}

{#if adding}
  <Modal title="Add Rule" subtitle="Opens a published port to the addresses you list." onclose={closeAdd}>
    <form id="add-rule" class="flex flex-col gap-4" onsubmit={submitRule}>
      <div class="flex flex-col gap-1.5">
        <label for="rule-port" class="text-sm font-medium text-black dark:text-fg">Port</label>
        <input
          id="rule-port"
          class="input tabular-nums"
          inputmode="numeric"
          autocomplete="off"
          placeholder="6379"
          bind:value={port}
          aria-invalid={fieldError('port') ? 'true' : undefined}
          aria-describedby={fieldError('port') ? 'rule-port-error' : undefined}
        />
        {#if fieldError('port')}
          <p id="rule-port-error" class="flex items-start gap-1.5 text-[12px] text-red-600 dark:text-red-400"><Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('port')}</p>
        {/if}
      </div>
      <div class="flex flex-col gap-1.5">
        <label for="rule-sources" class="text-sm font-medium text-black dark:text-fg">Addresses</label>
        <input
          id="rule-sources"
          class="input font-mono"
          autocomplete="off"
          spellcheck="false"
          placeholder="203.0.113.10 198.51.100.0/24"
          bind:value={sources}
          aria-invalid={fieldError('sources') ? 'true' : undefined}
          aria-describedby="rule-sources-help{fieldError('sources') ? ' rule-sources-error' : ''}"
        />
        <p id="rule-sources-help" class="text-[12px] text-neutral-600 dark:text-fg-dim">IP addresses or networks, separated by spaces.</p>
        {#if fieldError('sources')}
          <p id="rule-sources-error" class="flex items-start gap-1.5 text-[12px] text-red-600 dark:text-red-400"><Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('sources')}</p>
        {/if}
        {#if servers.length}
          <details class="w-fit">
            <summary class="button w-fit cursor-pointer list-none [&::-webkit-details-marker]:hidden">
              <Reicon name="servers" class="size-3.5" />
              Allow Servers
            </summary>
            <ul class="mt-1 flex max-h-56 w-72 flex-col overflow-y-auto rounded-lg border border-neutral-200 bg-white p-1 shadow-md dark:border-white/[0.08] dark:bg-base">
              {#each servers as s (s.uuid)}
                {@const added = list.includes(s.ip ?? '')}
                <li>
                  <button
                    type="button"
                    class="flex min-h-9 w-full items-center justify-between gap-3 rounded-md px-2.5 text-left text-[13px] hover:bg-neutral-100 aria-disabled:cursor-default aria-disabled:opacity-60 aria-disabled:hover:bg-transparent dark:hover:bg-white/[0.06]"
                    aria-disabled={added}
                    onclick={() => !added && allow(s.ip ?? '')}
                  >
                    <span class="min-w-0 truncate">{s.name ?? s.uuid}</span>
                    <span class="shrink-0 text-[12px] tabular-nums text-neutral-500 dark:text-fg-dim">{added ? 'Added' : s.ip}</span>
                  </button>
                </li>
              {/each}
            </ul>
          </details>
        {/if}
      </div>
      {#if ruleProblem}
        <div role="alert"><Callout type="danger" title="The rule could not be added">{ruleProblem}</Callout></div>
      {/if}
    </form>
    {#snippet footer()}
      <button type="button" class="button" onclick={closeAdd}>Cancel</button>
      <button type="submit" form="add-rule" class="button button-highlighted" disabled={submitting || !port.trim() || list.length === 0}>
        {submitting ? 'Adding…' : 'Add Rule'}
      </button>
    {/snippet}
  </Modal>
{/if}

{#if closing}
  <ConfirmModal
    title="Close port {closing.port}?"
    actions={[`Removes the rules for port ${closing.port}/${closing.proto}: ${closing.sources.join(', ')} can no longer reach it.`]}
    warningMessage="Servers that use this port lose their connection."
    confirmWithText={false}
    step2ButtonText="Close Port"
    onconfirm={confirmClose}
    onclose={() => {
      closing = null;
      if (!job) opener?.focus();
    }}
  />
{/if}

{#if job}
  <DatabaseHostTaskSheet
    server={uuid}
    {job}
    done={job.action === 'firewall_deny' ? 'The port is closed.' : 'The port is open to the addresses you listed.'}
    onclose={closeSheet}
    onended={(j) => {
      if (j.state === 'succeeded') load();
    }}
  />
{/if}
