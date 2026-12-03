<script lang="ts">
  // coolify-rs's own (ADR 0016): the New Project sheet of a database host. The name and options are checked as you
  // type, and the sheet shows the database and account names that result. Creating runs as a task on the server.
  import Modal from './Modal.svelte';
  import Callout from './Callout.svelte';
  import Reicon from './Reicon.svelte';
  import { ApiError } from '../lib/api';
  import { databaseHostsUi, engineTitle, type Job, type ProjectCheck } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    available,
    supported,
    onclose,
    onstarted,
  }: {
    uuid: string;
    /** The engines a project can use on this host now. */
    available: string[];
    /** The engines the host's agent can set up at all; the others are not available yet. */
    supported: string[];
    onclose: () => void;
    onstarted: (job: Job, name: string) => void;
  } = $props();

  const ENGINES = ['mysql', 'postgresql', 'redis'];

  let name = $state('');
  // svelte-ignore state_referenced_locally
  let engines = $state<string[]>(available.includes('mysql') ? ['mysql'] : available.slice(0, 1));
  let prefix = $state('');
  let checked = $state<ProjectCheck | null>(null);
  let errors = $state<Record<string, string[]>>({});
  /** A failure that is not about a field, and what failed: the check as you type, or creating. */
  let problem = $state<{ title: string; message: string } | null>(null);
  let checking = $state(false);
  let submitting = $state(false);

  const input = () => ({ name: name.trim(), engines, prefix: engines.includes('mysql') ? prefix.trim() : '' });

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
  const anyError = $derived(Object.values(errors).some((list) => list.length > 0));
  const ready = $derived(!!checked && !checking && engines.length > 0);
</script>

<Modal title="New Project" subtitle="A database and an account of its own on each engine you choose." {onclose}>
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
          Lower-case letters, digits and underscores, ending with an underscore, for example shop_t_. With a prefix, the
          project may also create databases whose names start with it, one per tenant.
        </p>
        {#if fieldError('prefix')}
          <p id="project-prefix-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
            <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('prefix')}
          </p>
        {/if}
      </div>
    {/if}

    <div class="rounded-xl border border-neutral-200 bg-neutral-50 px-4 py-3 dark:border-white/[0.08] dark:bg-white/[0.03]" aria-live="polite">
      <h3 class="mb-1.5 text-[12px]! font-semibold! text-black dark:text-fg">What You Get</h3>
      {#if checking}
        <p class="text-[12px] text-neutral-600 dark:text-fg-dim">Checking…</p>
      {:else if anyError}
        <p class="text-[12px] text-red-600 dark:text-red-400">
          {Object.values(errors).flat().join(' ')}
        </p>
      {:else if checked?.mysql}
        <dl class="grid grid-cols-[7rem_minmax(0,1fr)] gap-y-1 text-[12px]">
          <dt class="text-neutral-600 dark:text-fg-dim">MySQL database</dt>
          <dd class="font-mono text-black dark:text-fg">{checked.mysql.database}</dd>
          <dt class="text-neutral-600 dark:text-fg-dim">MySQL account</dt>
          <dd class="font-mono text-black dark:text-fg">{checked.mysql.username}</dd>
          {#if checked.mysql.prefix}
            <dt class="text-neutral-600 dark:text-fg-dim">Tenants</dt>
            <dd class="text-black dark:text-fg">Databases named <span class="font-mono">{checked.mysql.prefix}*</span></dd>
          {/if}
        </dl>
      {:else if checked}
        <p class="text-[12px] text-neutral-600 dark:text-fg-dim">{checked.engines.map(engineTitle).join(' and ')} for {checked.name}.</p>
      {:else if !name.trim()}
        <p class="text-[12px] text-neutral-600 dark:text-fg-dim">Type a name to see the database and account names.</p>
      {/if}
      <p class="mt-2 text-[12px] text-neutral-600 dark:text-fg-dim">Accounts connect over TLS only. The password is generated on the server.</p>
    </div>

    {#if problem}
      <div role="alert"><Callout type="danger" title={problem.title}>{problem.message}</Callout></div>
    {/if}
  </form>
  {#snippet footer()}
    <button type="button" class="button" onclick={onclose}>Cancel</button>
    <button type="submit" form="new-project" class="button button-highlighted" disabled={!ready || submitting}>
      {submitting ? 'Creating…' : 'Create Project'}
    </button>
  {/snippet}
</Modal>
