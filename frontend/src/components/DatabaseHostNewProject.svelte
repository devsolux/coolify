<script lang="ts">
  // coolify-rs's own (ADR 0016): the New Project sheet of a database host. The name and options are checked as you
  // type, and the sheet shows the database and account names that result. Creating runs as a task on the server.
  import Modal from './Modal.svelte';
  import Callout from './Callout.svelte';
  import Reicon from './Reicon.svelte';
  import { ApiError } from '../lib/api';
  import {
    EXTENSION_PURPOSE,
    databaseHostsUi,
    engineTitle,
    type Job,
    type ProjectCheck,
    type ProjectInput,
  } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    available,
    supported,
    extensions = [],
    redisMemoryMb,
    postgresConnections,
    onclose,
    onstarted,
  }: {
    uuid: string;
    /** The engines a project can use on this host now. */
    available: string[];
    /** The engines the host's agent can set up at all; the others are not available yet. */
    supported: string[];
    /** The PostgreSQL extensions a project may have. */
    extensions?: string[];
    /** The limit of a new Redis unless the project names one. */
    redisMemoryMb?: number;
    /** The connections PostgreSQL takes in all. */
    postgresConnections?: number;
    onclose: () => void;
    onstarted: (job: Job, name: string) => void;
  } = $props();

  const ENGINES = ['mysql', 'postgresql', 'redis'];

  let name = $state('');
  // svelte-ignore state_referenced_locally
  let engines = $state<string[]>(available.includes('mysql') ? ['mysql'] : available.slice(0, 1));
  let prefix = $state('');
  let chosen = $state<string[]>([]);
  let connections = $state('');
  let memory = $state('');
  let cache = $state(false);
  let checked = $state<ProjectCheck | null>(null);
  let errors = $state<Record<string, string[]>>({});
  /** A failure that is not about a field, and what failed: the check as you type, or creating. */
  let problem = $state<{ title: string; message: string } | null>(null);
  let checking = $state(false);
  let submitting = $state(false);

  /** A whole number typed in a field; text that is not one goes to the server as is, which says what is wrong. */
  const number = (text: string): number | null => {
    const t = text.trim();
    return t === '' ? null : /^\d+$/.test(t) ? Number(t) : NaN;
  };

  const input = (): ProjectInput => {
    const pg = engines.includes('postgresql');
    const redis = engines.includes('redis');
    return {
      name: name.trim(),
      engines,
      prefix: engines.includes('mysql') ? prefix.trim() : '',
      extensions: pg ? chosen : [],
      connections: pg ? number(connections) : null,
      memory_mb: redis ? number(memory) : null,
      cache: redis && cache,
    };
  };

  let seq = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  async function check() {
    const mine = ++seq;
    if (!name.trim()) {
      checked = null;
      errors = {};
      checking = false;
      return;
    }
    checking = true;
    try {
      const r = await databaseHostsUi.projectCheck(uuid, input());
      if (mine !== seq) return;
      checked = r;
      errors = {};
      problem = null;
    } catch (e) {
      if (mine !== seq) return;
      checked = null;
      if (e instanceof ApiError && e.status === 422 && Object.keys(e.errors).length) {
        errors = e.errors;
        problem = null;
      } else {
        problem = { title: 'The name could not be checked', message: e instanceof Error ? e.message : String(e) };
      }
    } finally {
      if (mine === seq) checking = false;
    }
  }

  function changed() {
    checked = null;
    clearTimeout(timer);
    timer = setTimeout(check, 350);
  }

  $effect(() => () => clearTimeout(timer));

  function toggle(engine: string, on: boolean) {
    engines = on ? [...engines, engine].filter((e, i, a) => a.indexOf(e) === i) : engines.filter((e) => e !== engine);
    changed();
  }

  function choose(extension: string, on: boolean) {
    chosen = on ? [...chosen, extension].filter((e, i, a) => a.indexOf(e) === i).sort() : chosen.filter((e) => e !== extension);
    changed();
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (submitting) return;
    clearTimeout(timer);
    submitting = true;
    problem = null;
    try {
      const r = await databaseHostsUi.projectCreate(uuid, input());
      onstarted(r.job, input().name);
    } catch (err) {
      if (err instanceof ApiError && err.status === 422 && Object.keys(err.errors).length) errors = err.errors;
      else problem = { title: 'The project could not be created', message: err instanceof Error ? err.message : String(err) };
    } finally {
      submitting = false;
    }
  }

  const fieldError = (key: string) => errors[key]?.[0];
  const room = $derived(checked?.redis_room ?? null);
  /** The new Redis does not fit in the memory the plan leaves for Redis. */
  const tight = $derived(!!room && !room.fits);
  const TIGHT = 'This Redis does not fit in the memory left beside the other databases; the server may run short of memory.';
  const roomText = (more: number) =>
    more === 0
      ? 'No other Redis of this size fits beside it.'
      : `${more} more of this size ${more === 1 ? 'fits' : 'fit'} beside it.`;
  /** The Advanced options open by themselves when one of them has a problem, so no message stays hidden. */
  let advanced = $state(false);
  $effect(() => {
    if (fieldError('prefix') || fieldError('connections')) advanced = true;
  });
  /** What the Advanced options hold for the chosen engines. */
  const advancedTitle = $derived(
    [engines.includes('mysql') ? 'tenant prefix' : '', engines.includes('postgresql') ? 'connection limit' : '']
      .filter(Boolean)
      .join(', '),
  );
  /** How the chosen engines are reached: MySQL and PostgreSQL only with TLS; Redis also without, inside the server. */
  const sql = $derived(engines.filter((e) => e !== 'redis'));
  const transport = $derived(
    [
      sql.length ? `${sql.map(engineTitle).join(' and ')} accounts connect over TLS only.` : '',
      engines.includes('redis')
        ? 'Redis takes TLS, and plain connections only from containers on this server; other servers use TLS.'
        : '',
      'The password is generated on the server.',
    ]
      .filter(Boolean)
      .join(' '),
  );

  /** Esc and the backdrop wait for a request that is on its way. */
  function dismiss() {
    if (!submitting) onclose();
  }
  const anyError = $derived(Object.values(errors).some((list) => list.length > 0));
  const ready = $derived(!!checked && !checking && engines.length > 0);
</script>

<Modal title="New Project" subtitle="A database and an account of its own on each engine you choose." onclose={dismiss}>
  <form id="new-project" class="flex flex-col gap-5" onsubmit={submit}>
    <div class="flex flex-col gap-1.5">
      <label for="project-name" class="text-sm font-medium text-black dark:text-fg">Name</label>
      <input
        id="project-name"
        class="input font-mono"
        autocomplete="off"
        spellcheck="false"
        autocapitalize="none"
        maxlength="24"
        placeholder="shop"
        bind:value={name}
        oninput={changed}
        aria-invalid={fieldError('name') ? 'true' : undefined}
        aria-describedby="project-name-help{fieldError('name') ? ' project-name-error' : ''}"
      />
      <p id="project-name-help" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
        2 to 24 lower-case letters, digits and dashes, starting with a letter. Dashes become underscores in the database
        and account names.
      </p>
      {#if fieldError('name')}
        <p id="project-name-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
          <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('name')}
        </p>
      {/if}
    </div>

    <fieldset class="flex flex-col gap-2" aria-describedby={fieldError('engines') ? 'project-engines-error' : undefined}>
      <legend class="mb-1 text-sm font-medium text-black dark:text-fg">Engines</legend>
      {#each ENGINES as engine (engine)}
        {@const missing = !available.includes(engine)}
        {@const later = !supported.includes(engine)}
        <label class="flex min-h-9 items-center gap-3 rounded-lg px-1 text-[13px] {missing ? 'opacity-60' : 'cursor-pointer'}">
          <input
            type="checkbox"
            class="size-4 shrink-0 accent-coollabs"
            checked={engines.includes(engine)}
            disabled={missing}
            onchange={(e) => toggle(engine, e.currentTarget.checked)}
          />
          <span class="text-black dark:text-fg">{engineTitle(engine)}</span>
          {#if missing}<span class="text-[12px] text-neutral-600 dark:text-fg-dim">{later ? 'Not available yet' : 'Off in Settings'}</span>{/if}
        </label>
      {/each}
      {#if fieldError('engines')}
        <p id="project-engines-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
          <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('engines')}
        </p>
      {/if}
    </fieldset>

    {#if engines.includes('postgresql') && extensions.length}
      <fieldset class="flex flex-col gap-1" aria-describedby="project-extensions-help{fieldError('extensions') ? ' project-extensions-error' : ''}">
        <legend class="mb-1 text-sm font-medium text-black dark:text-fg">
          PostgreSQL Extensions <span class="font-normal text-neutral-600 dark:text-fg-dim">(optional)</span>
        </legend>
        <p id="project-extensions-help" class="mb-1 text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
          Created in the project's database. The account cannot add others itself.
        </p>
        <div class="grid gap-x-4 sm:grid-cols-2">
          {#each extensions as extension (extension)}
            <label class="flex min-h-9 cursor-pointer items-start gap-3 rounded-lg px-1 py-1.5 text-[13px]">
              <input
                type="checkbox"
                class="mt-0.5 size-4 shrink-0 accent-coollabs"
                checked={chosen.includes(extension)}
                onchange={(e) => choose(extension, e.currentTarget.checked)}
              />
              <span class="min-w-0">
                <span class="block font-mono text-black dark:text-fg">{extension}</span>
                {#if EXTENSION_PURPOSE[extension]}
                  <span class="block text-[12px] leading-4 text-neutral-600 dark:text-fg-dim">{EXTENSION_PURPOSE[extension]}</span>
                {/if}
              </span>
            </label>
          {/each}
        </div>
        {#if fieldError('extensions')}
          <p id="project-extensions-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
            <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('extensions')}
          </p>
        {/if}
      </fieldset>
    {/if}

    {#if engines.includes('redis')}
      <div class="flex flex-col gap-1.5">
        <label for="project-memory" class="text-sm font-medium text-black dark:text-fg">
          Redis Memory Limit{#if redisMemoryMb}&nbsp;<span class="font-normal text-neutral-600 dark:text-fg-dim">(optional)</span>{/if}
        </label>
        <div class="flex items-center gap-2">
          <input
            id="project-memory"
            class="input w-40 tabular-nums"
            inputmode="numeric"
            autocomplete="off"
            placeholder={redisMemoryMb ? String(redisMemoryMb) : ''}
            bind:value={memory}
            oninput={changed}
            aria-invalid={fieldError('memory_mb') ? 'true' : undefined}
            aria-describedby="project-memory-help{tight ? ' project-memory-tight' : ''}{fieldError('memory_mb') ? ' project-memory-error' : ''}"
          />
          <span class="text-[13px] text-neutral-600 dark:text-fg-dim">MB</span>
        </div>
        <p id="project-memory-help" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
          {#if redisMemoryMb}Empty: {redisMemoryMb} MB, this server's default.{/if}
          {#if room && room.fits}{roomText(room.more)}{/if}
        </p>
        {#if tight}
          <p id="project-memory-tight" class="flex items-start gap-1.5 text-[12px] leading-5 text-amber-700 dark:text-amber-300">
            <Reicon name="alert-triangle" class="mt-0.5 size-3.5 shrink-0" />{TIGHT}
          </p>
        {/if}
        {#if fieldError('memory_mb')}
          <p id="project-memory-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
            <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('memory_mb')}
          </p>
        {/if}
      </div>
      <label class="flex cursor-pointer items-start gap-3 rounded-lg px-1 text-[13px]">
        <input type="checkbox" class="mt-0.5 size-4 shrink-0 accent-coollabs" bind:checked={cache} onchange={changed} />
        <span>
          <span class="block text-black dark:text-fg">Cache Only</span>
          <span class="block text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
            Older keys give way when the limit is reached, and nothing is kept on disk or backed up. For data you can lose,
            such as caches and sessions.
          </span>
        </span>
      </label>
    {/if}

    {#if engines.includes('mysql') || engines.includes('postgresql')}
      <!-- Rare options: closed until opened, or until one of them has a problem. -->
      <details class="group rounded-xl border border-neutral-200 dark:border-white/[0.08]" bind:open={advanced}>
        <summary class="flex min-h-11 cursor-pointer list-none items-center justify-between gap-3 rounded-xl px-4 text-sm font-medium text-black outline-none focus-visible:ring-2 focus-visible:ring-coollabs dark:text-fg dark:focus-visible:ring-brand-light [&::-webkit-details-marker]:hidden">
          <span>Advanced <span class="font-normal text-neutral-600 dark:text-fg-dim">{advancedTitle}</span></span>
          <Reicon name="chevron-down" class="size-3.5 shrink-0 text-neutral-500 transition-transform group-open:rotate-180 motion-reduce:transition-none dark:text-fg-dim" />
        </summary>
        <div class="flex flex-col gap-5 border-t border-neutral-200 p-4 dark:border-white/[0.07]">
          {#if engines.includes('mysql')}
            <div class="flex flex-col gap-1.5">
              <label for="project-prefix" class="text-sm font-medium text-black dark:text-fg">
                MySQL Tenant Prefix <span class="font-normal text-neutral-600 dark:text-fg-dim">(optional)</span>
              </label>
              <input
                id="project-prefix"
                class="input font-mono"
                autocomplete="off"
                spellcheck="false"
                autocapitalize="none"
                maxlength="32"
                placeholder="shop_t_"
                bind:value={prefix}
                oninput={changed}
                aria-invalid={fieldError('prefix') ? 'true' : undefined}
                aria-describedby="project-prefix-help{fieldError('prefix') ? ' project-prefix-error' : ''}"
              />
              <p id="project-prefix-help" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
                Lower-case letters, digits and underscores, ending with an underscore, for example shop_t_. With a prefix,
                the project may also create databases whose names start with it, one per tenant.
              </p>
              {#if fieldError('prefix')}
                <p id="project-prefix-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
                  <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('prefix')}
                </p>
              {/if}
            </div>
          {/if}
          {#if engines.includes('postgresql')}
            <div class="flex flex-col gap-1.5">
              <label for="project-connections" class="text-sm font-medium text-black dark:text-fg">
                PostgreSQL Connection Limit <span class="font-normal text-neutral-600 dark:text-fg-dim">(optional)</span>
              </label>
              <input
                id="project-connections"
                class="input w-40 tabular-nums"
                inputmode="numeric"
                autocomplete="off"
                placeholder={postgresConnections ? String(postgresConnections) : ''}
                bind:value={connections}
                oninput={changed}
                aria-invalid={fieldError('connections') ? 'true' : undefined}
                aria-describedby="project-connections-help{fieldError('connections') ? ' project-connections-error' : ''}"
              />
              <p id="project-connections-help" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
                The most connections the account may hold at once.
                {#if postgresConnections}Empty: up to the server's {postgresConnections}.{:else}Empty: up to the server's limit.{/if}
              </p>
              {#if fieldError('connections')}
                <p id="project-connections-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
                  <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('connections')}
                </p>
              {/if}
            </div>
          {/if}
        </div>
      </details>
    {/if}

    <div class="rounded-xl border border-neutral-200 bg-neutral-50 px-4 py-3 dark:border-white/[0.08] dark:bg-white/[0.03]" aria-live="polite">
      <h3 class="mb-1.5 text-[12px]! font-semibold! text-black dark:text-fg">What You Get</h3>
      {#if checking}
        <p class="text-[12px] text-neutral-600 dark:text-fg-dim">Checking…</p>
      {:else if anyError}
        <p class="text-[12px] text-red-600 dark:text-red-400">
          {Object.values(errors).flat().join(' ')}
        </p>
      {:else if checked && (checked.mysql || checked.postgresql || checked.redis)}
        <dl class="grid grid-cols-[9rem_minmax(0,1fr)] gap-y-1 text-[12px]">
          {#if checked.mysql}
            <dt class="text-neutral-600 dark:text-fg-dim">MySQL database</dt>
            <dd class="font-mono text-black dark:text-fg">{checked.mysql.database}</dd>
            <dt class="text-neutral-600 dark:text-fg-dim">MySQL account</dt>
            <dd class="font-mono text-black dark:text-fg">{checked.mysql.username}</dd>
            {#if checked.mysql.prefix}
              <dt class="text-neutral-600 dark:text-fg-dim">Tenants</dt>
              <dd class="text-black dark:text-fg">Databases named <span class="font-mono">{checked.mysql.prefix}*</span></dd>
            {/if}
          {/if}
          {#if checked.postgresql}
            <dt class="text-neutral-600 dark:text-fg-dim">PostgreSQL database</dt>
            <dd class="font-mono text-black dark:text-fg">{checked.postgresql.database}</dd>
            <dt class="text-neutral-600 dark:text-fg-dim">PostgreSQL role</dt>
            <dd class="text-black dark:text-fg">
              <span class="font-mono">{checked.postgresql.username}</span>{#if checked.postgresql.connections}, at most
                <span class="tabular-nums">{checked.postgresql.connections}</span> connections{/if}
            </dd>
            {#if checked.postgresql.extensions.length}
              <dt class="text-neutral-600 dark:text-fg-dim">Extensions</dt>
              <dd class="font-mono [overflow-wrap:anywhere] text-black dark:text-fg">{checked.postgresql.extensions.join(', ')}</dd>
            {/if}
          {/if}
          {#if checked.redis}
            <dt class="text-neutral-600 dark:text-fg-dim">Redis</dt>
            <dd class="text-black dark:text-fg">
              <span class="tabular-nums">{checked.redis.memory_mb} MB</span>, {checked.redis.cache ? 'cache only' : 'kept on disk'}
            </dd>
          {/if}
        </dl>
        {#if tight}
          <p class="mt-1.5 flex items-start gap-1.5 text-[12px] leading-5 text-amber-700 dark:text-amber-300">
            <Reicon name="alert-triangle" class="mt-0.5 size-3.5 shrink-0" />{TIGHT}
          </p>
        {/if}
      {:else if checked}
        <p class="text-[12px] text-neutral-600 dark:text-fg-dim">{checked.engines.map(engineTitle).join(' and ')} for {checked.name}.</p>
      {:else if !name.trim()}
        <p class="text-[12px] text-neutral-600 dark:text-fg-dim">Type a name to see the database and account names.</p>
      {/if}
      <p class="mt-2 text-[12px] text-neutral-600 dark:text-fg-dim">{transport}</p>
    </div>

    {#if problem}
      <div role="alert"><Callout type="danger" title={problem.title}>{problem.message}</Callout></div>
    {/if}
  </form>
  {#snippet footer()}
    <button type="button" class="button" onclick={dismiss}>Cancel</button>
    <button type="submit" form="new-project" class="button button-highlighted" disabled={!ready || submitting}>
      {submitting ? 'Creating…' : 'Create Project'}
    </button>
  {/snippet}
</Modal>
