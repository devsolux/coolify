<script lang="ts">
  // coolify-rs's own (ADR 0016): the Outside Access sheet of a project's Redis. Each Redis has a port of its own for
  // applications on other servers, with TLS, open only to the addresses listed; the port guard drops everyone else.
  // Opening and closing run as tasks; the server checks the addresses first.
  import Modal from './Modal.svelte';
  import Callout from './Callout.svelte';
  import Reicon from './Reicon.svelte';
  import { ApiError } from '../lib/api';
  import { focusAfterUpdate } from '../lib/focus';
  import { link } from '../lib/router.svelte';
  import { databaseHostsUi, type DatabaseRow, type HostServer, type Job } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    row,
    publicHost,
    settingsHref,
    onclose,
    onstarted,
  }: {
    uuid: string;
    /** The project's Redis row. */
    row: DatabaseRow;
    /** The name clients outside the server connect to; empty while it is not set. */
    publicHost: string;
    settingsHref: string;
    onclose: () => void;
    onstarted: (job: Job, done: string) => void;
  } = $props();

  // svelte-ignore state_referenced_locally
  let sources = $state(row.sources.join(' '));
  let servers = $state<HostServer[]>([]);
  let errors = $state<Record<string, string[]>>({});
  let problem = $state<{ title: string; message: string } | null>(null);
  let submitting = $state(false);
  /** Close Port asks once more: applications on other servers lose their connection. */
  let confirmingClose = $state(false);
  // The footer's buttons change with the confirmation, so focus moves to the button that takes the clicked one's place.
  let keepOpenButton = $state<HTMLButtonElement | null>(null);
  let closePortButton = $state<HTMLButtonElement | null>(null);

  $effect(() => {
    void uuid;
    databaseHostsUi
      .firewallServers(uuid)
      .then((r) => (servers = r.servers.filter((s) => s.ip)))
      .catch(() => (servers = []));
  });

  const open = $derived(row.port != null);
  const list = $derived(sources.split(/[\s,]+/).filter(Boolean));
  const unchanged = $derived(open && list.join(' ') === row.sources.join(' '));
  const fieldError = (key: string) => errors[key]?.[0];

  function askClose() {
    confirmingClose = true;
    void focusAfterUpdate(null, () => keepOpenButton);
  }

  function keepOpen() {
    confirmingClose = false;
    void focusAfterUpdate(null, () => closePortButton);
  }

  /** Esc and the backdrop wait for a request that is on its way. */
  function dismiss() {
    if (!submitting) onclose();
  }

  function allow(ip: string) {
    if (confirmingClose) return;
    if (!list.includes(ip)) sources = [...list, ip].join(' ');
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    // Enter in the field submits the form too: not while the close is being confirmed, nor with nothing to save.
    if (submitting || !publicHost || confirmingClose || unchanged || list.length === 0) return;
    submitting = true;
    errors = {};
    problem = null;
    try {
      const r = await databaseHostsUi.redisAllow(uuid, row.project, list);
      onstarted(
        r.job,
        `The Redis of ${row.project} is reachable from ${list.join(', ')}. Connection has its public address.`,
      );
    } catch (err) {
      if (err instanceof ApiError && err.status === 422 && Object.keys(err.errors).length) errors = err.errors;
      else
        problem = {
          title: open ? 'The addresses could not be saved' : 'The port could not be opened',
          message: err instanceof Error ? err.message : String(err),
        };
    } finally {
      submitting = false;
    }
  }

  async function close() {
    if (submitting) return;
    submitting = true;
    problem = null;
    try {
      const r = await databaseHostsUi.redisDeny(uuid, row.project);
      onstarted(r.job, `The Redis of ${row.project} is reachable on this server only.`);
    } catch (err) {
      problem = { title: 'The port could not be closed', message: err instanceof Error ? err.message : String(err) };
      keepOpen();
    } finally {
      submitting = false;
    }
  }
</script>

<Modal title="Outside Access" subtitle="The Redis of {row.project}, for applications on other servers." onclose={dismiss}>
  <form id="redis-access" class="flex flex-col gap-5" onsubmit={submit}>
    <div class="rounded-xl border border-neutral-200 bg-neutral-50 px-4 py-3 text-[12px] dark:border-white/[0.08] dark:bg-white/[0.03]">
      {#if open}
        <p class="text-black dark:text-fg">
          Open on <span class="font-mono [overflow-wrap:anywhere]">{publicHost || 'this server'}:{row.port}</span>, with TLS, to
          <span class="font-mono [overflow-wrap:anywhere]">{row.sources.join(', ')}</span>.
        </p>
      {:else}
        <p class="text-black dark:text-fg">Reachable on this server only.</p>
      {/if}
    </div>

    {#if !publicHost}
      <Callout type="warning" title="Set the public host name first">
        Clients on other servers check the certificate against it. It is under Settings, with the server's other names.
      </Callout>
      <a href={settingsHref} use:link class="button w-fit" onclick={onclose}>Open Settings</a>
    {:else}
      <div class="flex flex-col gap-1.5">
        <label for="redis-sources" class="text-sm font-medium text-black dark:text-fg">Allowed Addresses</label>
        <input
          id="redis-sources"
          class="input font-mono"
          autocomplete="off"
          spellcheck="false"
          autocapitalize="none"
          placeholder="203.0.113.10 198.51.100.0/24"
          bind:value={sources}
          readonly={confirmingClose}
          aria-invalid={fieldError('sources') ? 'true' : undefined}
          aria-describedby="redis-sources-help{fieldError('sources') ? ' redis-sources-error' : ''}"
        />
        <p id="redis-sources-help" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
          IP addresses or networks, separated by spaces. {open
            ? 'The port stays the same.'
            : 'The Redis gets the first free port from 26379.'} Everyone else is refused by the port guard.
        </p>
        {#if fieldError('sources')}
          <p id="redis-sources-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
            <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('sources')}
          </p>
        {/if}
        {#if fieldError('port')}
          <p class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
            <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('port')}
          </p>
        {/if}
        {#if servers.length && !confirmingClose}
          <details class="w-fit">
            <summary class="button w-fit cursor-pointer list-none [&::-webkit-details-marker]:hidden">
              <Reicon name="servers" class="size-3.5" />
              Allow Servers
            </summary>
            <ul class="mt-1 flex max-h-56 w-72 max-w-full flex-col overflow-y-auto rounded-lg border border-neutral-200 bg-white p-1 shadow-md dark:border-white/[0.08] dark:bg-base">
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
    {/if}

    {#if confirmingClose}
      <div role="alert">
        <Callout type="warning" title="Close the port?">
          Applications on other servers lose their connection to this Redis. Those on this server keep theirs.
        </Callout>
      </div>
    {/if}
    {#if problem}
      <div role="alert"><Callout type="danger" title={problem.title}>{problem.message}</Callout></div>
    {/if}
  </form>
  {#snippet footer()}
    {#if confirmingClose}
      <button type="button" class="button" bind:this={keepOpenButton} onclick={keepOpen}>Keep Open</button>
      <button type="button" class="button button-error" disabled={submitting} onclick={close}>
        {submitting ? 'Closing…' : 'Close Port'}
      </button>
    {:else}
      <button type="button" class="button" onclick={dismiss}>Cancel</button>
      {#if open}
        <button type="button" class="button" bind:this={closePortButton} disabled={submitting} onclick={askClose}>Close Port</button>
      {/if}
      {#if publicHost}
        <button type="submit" form="redis-access" class="button button-highlighted" disabled={submitting || list.length === 0 || unchanged}>
          {#if submitting}{open ? 'Saving…' : 'Opening…'}{:else}{open ? 'Save Addresses' : 'Open Port'}{/if}
        </button>
      {/if}
    {/if}
  {/snippet}
</Modal>
