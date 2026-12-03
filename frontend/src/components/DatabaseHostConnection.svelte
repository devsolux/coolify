<script lang="ts">
  // coolify-rs's own (ADR 0016): the Connection sheet of a project's database. The public endpoint comes first,
  // because applications usually run on other servers; then the values for containers on this server, the CA
  // certificate and the `connection.env` block. The details hold the password: coolify-rs reads them from the server
  // each time, never keeps them, and records in the audit log that they were viewed.
  import Modal from './Modal.svelte';
  import Callout from './Callout.svelte';
  import Reicon from './Reicon.svelte';
  import { notify } from '../lib/toast.svelte';
  import { link } from '../lib/router.svelte';
  import { databaseHostsUi, engineTitle, type Connection } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    project,
    engine,
    onclose,
  }: { uuid: string; project: string; engine: string; onclose: () => void } = $props();

  let details = $state<Connection | null>(null);
  let problem = $state<string | null>(null);
  let reveal = $state(false);

  function load() {
    details = null;
    problem = null;
    databaseHostsUi
      .connection(uuid, project, engine)
      .then((c) => (details = c))
      .catch((err) => (problem = err instanceof Error ? err.message : String(err)));
  }

  $effect(() => {
    void [uuid, project, engine];
    load();
  });

  const settingsHref = $derived(`/server/${encodeURIComponent(uuid)}/database-host/settings`);
  const allowed = $derived(`${engineTitle(engine)} Allowed Addresses`);

  const value = (key: string) => details?.values.find((v) => v.key === key)?.value ?? '';
  const SECRET = /PASSWORD$|_URL$/;
  const masked = (key: string, v: string) => (!reveal && SECRET.test(key) && v ? '•'.repeat(12) : v);
  const shownEnv = $derived(
    (details?.env ?? '')
      .split('\n')
      .map((l) => {
        const i = l.indexOf('=');
        if (l.startsWith('#') || i < 0) return l;
        const k = l.slice(0, i);
        return `${k}=${masked(k, l.slice(i + 1))}`;
      })
      .join('\n'),
  );

  type Key = { label: string; key: string };
  /** Which of `connection.env`'s values each engine shows, and the one that is there once other servers may connect. */
  const KEYS: Record<string, { open: string; outside: Key[]; inside: Key[] }> = {
    mysql: {
      open: 'DB_PUBLIC_HOST',
      outside: [
        { label: 'Host', key: 'DB_PUBLIC_HOST' },
        { label: 'Port', key: 'DB_PUBLIC_PORT' },
        { label: 'Database', key: 'DB_DATABASE' },
        { label: 'Account', key: 'DB_USERNAME' },
        { label: 'Password', key: 'DB_PASSWORD' },
      ],
      inside: [
        { label: 'Host', key: 'DB_HOST' },
        { label: 'Port', key: 'DB_PORT' },
        { label: 'Database', key: 'DB_DATABASE' },
        { label: 'Account', key: 'DB_USERNAME' },
        { label: 'Password', key: 'DB_PASSWORD' },
      ],
    },
    postgresql: {
      open: 'DATABASE_PUBLIC_URL',
      outside: [{ label: 'URL', key: 'DATABASE_PUBLIC_URL' }],
      inside: [
        { label: 'Host', key: 'PGHOST' },
        { label: 'Port', key: 'PGPORT' },
        { label: 'Database', key: 'PGDATABASE' },
        { label: 'Role', key: 'PGUSER' },
        { label: 'Password', key: 'PGPASSWORD' },
        { label: 'URL', key: 'DATABASE_URL' },
      ],
    },
    redis: {
      open: 'REDIS_PUBLIC_URL',
      outside: [{ label: 'URL', key: 'REDIS_PUBLIC_URL' }],
      inside: [
        { label: 'Host', key: 'REDIS_HOST' },
        { label: 'Port', key: 'REDIS_PORT' },
        { label: 'Password', key: 'REDIS_PASSWORD' },
        { label: 'URL', key: 'REDIS_URL' },
        { label: 'TLS URL', key: 'REDIS_TLS_URL' },
      ],
    },
  };
  const keys = $derived(KEYS[engine] ?? KEYS.mysql);
  const outside = $derived(value(keys.open) ? keys.outside : []);
  const inside = $derived(keys.inside);
  /** A Redis has a port of its own, opened from the Databases page; MySQL and PostgreSQL follow the settings. */
  const ownPort = $derived(engine === 'redis');
  /** MySQL and PostgreSQL take TLS only; a Redis also takes plain connections from containers on this server. */
  const transport = $derived(
    engine === 'redis'
      ? 'Other servers connect with TLS only. On this server, the TLS URL encrypts the connection too. Clients verify the server with the CA certificate.'
      : 'Connections need TLS, and clients verify the server with the CA certificate.',
  );
  /** A row's label in a sentence: lower case, except for abbreviations such as URL and TLS. */
  const noun = (label: string) =>
    label
      .split(' ')
      .map((w) => (/^[A-Z]{2,}$/.test(w) ? w : w.toLowerCase()))
      .join(' ');

  async function copy(text: string, what: string) {
    try {
      await navigator.clipboard.writeText(text);
      notify.ok(`Copied the ${what}`);
    } catch {
      notify.error('The clipboard is not available', 'Select the text and copy it instead.');
    }
  }

  function downloadCa() {
    if (!details?.ca) return;
    const url = URL.createObjectURL(new Blob([details.ca], { type: 'application/x-pem-file' }));
    const a = document.createElement('a');
    a.href = url;
    a.download = 'coolify-dbhost-ca.pem';
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
</script>

{#snippet rows(list: { label: string; key: string }[], where: string)}
  <dl class="flex flex-col divide-y divide-neutral-200 rounded-xl border border-neutral-200 dark:divide-white/[0.07] dark:border-white/[0.08]">
    {#each list as r (r.key)}
      {@const v = value(r.key)}
      <div class="flex min-h-10 items-center gap-3 px-3 py-1.5">
        <dt class="w-20 shrink-0 text-[12px] text-neutral-600 dark:text-fg-dim">{r.label}</dt>
        <dd class="min-w-0 flex-1 truncate font-mono text-[12px] text-black dark:text-fg" title={SECRET.test(r.key) ? undefined : v}>{masked(r.key, v)}</dd>
        <button type="button" class="icon-button shrink-0 text-neutral-600! dark:text-fg-dim!" aria-label="Copy the {noun(r.label)} {where}" disabled={!v} onclick={() => copy(v, noun(r.label))}>
          <Reicon name="copy" class="size-3.5" />
        </button>
      </div>
    {/each}
  </dl>
{/snippet}

<Modal title="Connect to {project}" subtitle={engineTitle(engine)} {onclose} focusFirstField={false}>
  {#if problem}
    <div role="alert" class="flex flex-col gap-3">
      <Callout type="danger" title="The connection details could not be read">{problem}</Callout>
      <button type="button" class="button w-fit" onclick={load}>Try Again</button>
    </div>
  {:else if !details}
    <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the details from the server…</p>
  {:else}
    <div class="flex flex-col gap-5">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <p class="min-w-0 flex-1 text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">{transport}</p>
        <button type="button" class="button" onclick={() => (reveal = !reveal)}>
          <Reicon name={reveal ? 'eye-off' : 'eye'} class="size-3.5" />
          {reveal ? 'Hide Password' : 'Show Password'}
        </button>
      </div>

      {#if outside.length}
        <section aria-labelledby="conn-outside" class="flex flex-col gap-2">
          <h3 id="conn-outside" class="text-[13px]! font-semibold! text-black dark:text-fg">From Other Servers</h3>
          {@render rows(outside, 'for other servers')}
          <p class="text-[12px] text-neutral-600 dark:text-fg-dim">
            {#if ownPort}
              Only from the addresses of Outside Access, in the "…" menu of this project.
            {:else}
              Only from the {allowed} in <a href={settingsHref} use:link class="underline" onclick={onclose}>Settings</a>.
            {/if}
            Clients verify the host name against the certificate.
          </p>
        </section>
      {:else if ownPort}
        <Callout type="info" title="This server only">
          Other servers cannot reach this Redis yet. Choose Outside Access in the "…" menu of this project to open a port
          for their addresses.
        </Callout>
      {:else}
        <Callout type="info" title="This server only">
          Other servers cannot reach {engineTitle(engine)} yet. Add their addresses to the {allowed} in
          <a href={settingsHref} use:link class="underline" onclick={onclose}>Settings</a>.
        </Callout>
      {/if}

      <section aria-labelledby="conn-inside" class="flex flex-col gap-2">
        <h3 id="conn-inside" class="text-[13px]! font-semibold! text-black dark:text-fg">From Containers on This Server</h3>
        {@render rows(inside, 'for containers on this server')}
        <p class="text-[12px] text-neutral-600 dark:text-fg-dim">Attach the container to the Docker network <span class="font-mono">databases</span>.</p>
      </section>

      <section aria-labelledby="conn-ca" class="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h3 id="conn-ca" class="text-[13px]! font-semibold! text-black dark:text-fg">CA Certificate</h3>
          <p class="text-[12px] text-neutral-600 dark:text-fg-dim">
            Mount it read-only at <span class="font-mono">{value('MYSQL_ATTR_SSL_CA') || value('PGSSLROOTCERT') || 'the path in connection.env'}</span>.
          </p>
        </div>
        <button type="button" class="button" disabled={!details.ca} onclick={downloadCa}>
          <Reicon name="download" class="size-3.5" />
          Download CA Certificate
        </button>
      </section>

      <section aria-labelledby="conn-env" class="flex flex-col gap-2">
        <div class="flex items-center justify-between gap-2">
          <h3 id="conn-env" class="text-[13px]! font-semibold! text-black dark:text-fg">connection.env</h3>
          <button type="button" class="button normal-case!" onclick={() => details && copy(details.env, 'connection.env')}>
            <Reicon name="copy" class="size-3.5" />
            Copy connection.env
          </button>
        </div>
        <textarea
          readonly
          rows="10"
          spellcheck="false"
          aria-labelledby="conn-env"
          class="w-full resize-none overflow-auto rounded-xl border border-neutral-200 bg-neutral-50 p-3 font-mono text-[12px] leading-5 whitespace-pre text-black dark:border-white/[0.08] dark:bg-white/[0.03] dark:text-fg"
          value={shownEnv}
        ></textarea>
      </section>

      <p class="text-[12px] text-neutral-600 dark:text-fg-dim">coolify-rs recorded in the audit log that you viewed these details.</p>
    </div>
  {/if}
  {#snippet footer()}
    <button type="button" class="button" onclick={onclose}>Done</button>
  {/snippet}
</Modal>
