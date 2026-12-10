<script lang="ts">
  // coolify-rs's own (ADR 0016): the Settings of a database host. The form is the server's description of the
  // settings; the keys that cannot change after setup are read-only. As you type, the server checks the change and
  // says which components run again; Save runs them as one task and shows its log. Secrets are never shown: a set
  // secret says so, and can be replaced or removed. At the bottom, owners and admins remove the host: coolify-rs stops
  // managing it, and its databases keep running.
  import Callout from './Callout.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import Reicon from './Reicon.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import DatabaseHostCapacity from './DatabaseHostCapacity.svelte';
  import DatabaseHostSettingsForm from './DatabaseHostSettingsForm.svelte';
  import DatabaseHostTaskSheet from './DatabaseHostTaskSheet.svelte';
  import DatabaseHostRemove from './DatabaseHostRemove.svelte';
  import { focusAfterUpdate } from '../lib/focus';
  import { router } from '../lib/router.svelte';
  import { ApiError } from '../lib/api';
  import { diffForHumans } from '../lib/format';
  import {
    componentTitle,
    databaseHostsUi,
    hostNav,
    type CheckResult,
    type FormField,
    type FormGroup,
    type HostServer,
    type Job,
    type Observed,
    type SettingsChange,
    type SettingsData,
    sentence,
    type Placement,
  } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    server = '',
    placement,
    onchanged,
  }: {
    uuid: string;
    /** Where the host runs (ADR 0021): a shared host is limited to what is its own, and its pages say so. */
    placement: Placement;
    /** The server's name, typed to confirm a removal. */
    server?: string;
    /** A removal changed the host's state. */
    onchanged?: () => unknown | Promise<unknown>;
  } = $props();

  let form = $state<{ groups: FormGroup[]; fields: FormField[] } | null>(null);
  let read = $state<Observed<SettingsData> | null>(null);
  let servers = $state<HostServer[]>([]);
  let problem = $state<string | null>(null);

  let original: Record<string, string> = {};
  let values = $state<Record<string, string>>({});
  let secrets = $state<Record<string, string>>({});
  let remove = $state<string[]>([]);
  let setSecrets = $state<Record<string, boolean>>({});
  let errors = $state<Record<string, string[]>>({});
  let result = $state<CheckResult | null>(null);
  let checking = $state(false);
  let checkProblem = $state<string | null>(null);
  let dirty = $state(false);
  let saving = $state(false);
  let job = $state<Job | null>(null);
  let opener: HTMLElement | null = null;

  function seed(data: SettingsData) {
    original = {};
    const set: Record<string, boolean> = {};
    for (const [k, v] of Object.entries(data.values)) {
      if (typeof v === 'string') original[k] = v;
      else if (v && typeof v === 'object') set[k] = v.set;
    }
    values = { ...original };
    setSecrets = set;
    secrets = {};
    remove = [];
    errors = {};
    result = null;
    checkProblem = null;
    dirty = false;
  }

  async function load() {
    try {
      const [f, r] = await Promise.all([databaseHostsUi.form(uuid), databaseHostsUi.settings(uuid)]);
      form = f;
      read = r;
      seed(r.data);
      problem = null;
      if (r.admin) servers = (await databaseHostsUi.firewallServers(uuid).catch(() => ({ servers: [] }))).servers;
    } catch (e) {
      problem = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    void uuid;
    load();
  });

  /** The change against what the server has: set what differs, remove what was cleared. */
  function change(): SettingsChange {
    const out: Record<string, string> = {};
    const cleared: string[] = [];
    for (const f of form?.fields ?? []) {
      if (!f.editable || f.control === 'secret') continue;
      const was = original[f.key] ?? '';
      const now = (values[f.key] ?? '').trim();
      if (now === was || (was === '' && now === f.default)) continue;
      if (now === '') cleared.push(f.key);
      else out[f.key] = now;
    }
    const typed = Object.fromEntries(Object.entries(secrets).filter(([, v]) => v !== ''));
    return { values: out, secrets: typed, remove: [...cleared, ...remove] };
  }

  const pending = $derived.by(() => {
    const c = change();
    return Object.keys(c.values).length + Object.keys(c.secrets ?? {}).length + (c.remove?.length ?? 0);
  });

  let seq = 0;
  async function check() {
    const mine = ++seq;
    if (pending === 0) {
      result = null;
      errors = {};
      checking = false;
      return;
    }
    checking = true;
    checkProblem = null;
    try {
      const r = await databaseHostsUi.settingsCheck(uuid, change());
      if (mine !== seq) return;
      result = r;
      errors = {};
    } catch (e) {
      if (mine !== seq) return;
      result = null;
      if (e instanceof ApiError && e.status === 422) errors = e.errors;
      else checkProblem = e instanceof Error ? e.message : String(e);
    } finally {
      if (mine === seq) checking = false;
    }
  }

  let timer: ReturnType<typeof setTimeout> | undefined;
  function changed() {
    dirty = true;
    result = null;
    clearTimeout(timer);
    timer = setTimeout(check, 500);
  }
  $effect(() => () => clearTimeout(timer));

  $effect(() => {
    if (!dirty || pending === 0) return;
    const warn = (e: BeforeUnloadEvent) => e.preventDefault();
    window.addEventListener('beforeunload', warn);
    const unguard = router.leaveGuard(() => window.confirm('Leave without saving? Your changes are lost.'));
    return () => {
      window.removeEventListener('beforeunload', warn);
      unguard();
    };
  });

  function discard(e: MouseEvent) {
    if (read) seed(read.data);
    focusAfterUpdate(e.currentTarget as HTMLElement, () => document.getElementById('dbh-settings-status'));
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    if (saving || pending === 0) return;
    opener = e.submitter instanceof HTMLElement ? e.submitter : null;
    clearTimeout(timer);
    saving = true;
    try {
      const r = await databaseHostsUi.settingsSave(uuid, change());
      job = r.job;
    } catch (err) {
      if (err instanceof ApiError && err.status === 422) {
        errors = err.errors;
        checkProblem = Object.keys(err.errors).length ? null : err.message;
      } else {
        checkProblem = err instanceof Error ? err.message : String(err);
      }
    } finally {
      saving = false;
    }
  }

  // Run Again asks first: a component changes the live server.
  let rerunning = $state<string | null>(null);

  function askAgain(module: string, e: MouseEvent) {
    opener = e.currentTarget as HTMLElement;
    rerunning = module;
  }

  let againProblem = $state<{ title: string; message: string } | null>(null);

  /** The dialog closes either way; a refusal shows in Run Setup Again, and the button gets the focus back. */
  async function again() {
    const module = rerunning;
    if (!module) return;
    againProblem = null;
    try {
      job = (await databaseHostsUi.runModule(uuid, module)).job;
    } catch (err) {
      againProblem = {
        title: `${componentTitle(module)} could not run again`,
        message: err instanceof Error ? err.message : String(err),
      };
    }
  }

  const againActions = (module: string) =>
    module === 'harden' && placement === 'shared'
      ? [
          "Applies the port guard for the database host's ports again, and installs the tools the agent lacks.",
          "The server's SSH, firewall and system settings, and Docker, stay as they are.",
        ]
      : module === 'harden'
      ? [
          'Applies the saved SSH, firewall and port guard settings to the server again.',
          'If Coolify cannot connect afterwards, the server puts the old settings back within two minutes.',
        ]
      : [`Runs ${componentTitle(module)} with the saved settings. A restart it needs waits for the maintenance window.`];

  function ended(j: Job) {
    if (j.state === 'succeeded') load();
  }

  function closeSheet() {
    job = null;
    focusAfterUpdate(opener, () => document.getElementById('dbh-settings-status'));
    opener = null;
  }

  const rerun = $derived(result?.modules.filter((m) => m.available) ?? []);
</script>

<div class="flex flex-col gap-6">
  {#if problem}
    <div role="alert" class="flex flex-col gap-3">
      <Callout type="danger" title="The settings could not be read">{problem}</Callout>
      <button type="button" class="button w-fit" onclick={load}>Try Again</button>
    </div>
  {:else if !form || !read}
    <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the server…</p>
  {:else}
    {#if !read.live}
      <Callout type="warning" title="Not live">
        Coolify could not reach the server{sentence(read.error)} These are the settings it read
        {diffForHumans(read.observed_at)}; they cannot change until the server is back.
      </Callout>
    {/if}
    {#if read.data.problems.length}
      <Callout type="warning" title="The server's settings have problems">
        <ul class="list-disc pl-4">
          {#each read.data.problems as p, i (i)}<li>{p.key ? `${p.key}: ` : ''}{p.message}</li>{/each}
        </ul>
      </Callout>
    {/if}
    {#if !read.admin}
      <Callout type="info" title="Read only">Team owners and admins can change these settings.</Callout>
    {/if}

    <form class="flex flex-col gap-6 xl:flex-row xl:items-start" onsubmit={save}>
      <div class="flex min-w-0 flex-col gap-4 xl:max-w-[640px] xl:flex-1">
        <DatabaseHostSettingsForm
          groups={form.groups}
          fields={form.fields}
          bind:values
          bind:secrets
          bind:remove
          {setSecrets}
          mode="settings"
          available={read.data.available}
          {errors}
          {servers}
          locked={!read.admin || !read.live}
          onchange={changed}
        />
        {#if read.admin && read.live}
          <div class="sticky bottom-0 z-10 -mx-1 flex flex-wrap items-center justify-between gap-3 border-t border-neutral-200 bg-white/90 px-1 py-3 backdrop-blur dark:border-white/[0.07] dark:bg-base/90">
            <p id="dbh-settings-status" class="text-[12px] text-neutral-600 outline-none dark:text-fg-dim" role="status">
              {#if pending === 0}
                No changes.
              {:else if checking}
                Checking {pending} {pending === 1 ? 'change' : 'changes'}…
              {:else if result}
                {pending} {pending === 1 ? 'change' : 'changes'}.
                {rerun.length ? `Saving runs ${rerun.map((m) => m.title).join(' and ')} again.` : 'Saving runs nothing again.'}
              {:else}
                {pending} {pending === 1 ? 'change' : 'changes'}: fix the marked fields.
              {/if}
            </p>
            <div class="flex gap-2">
              <button type="button" class="button" disabled={pending === 0 || saving} onclick={discard}>Discard</button>
              <button type="submit" class="button button-highlighted" disabled={pending === 0 || saving || checking || !result}>
                {saving ? 'Saving…' : 'Save'}
              </button>
            </div>
          </div>
          {#if checkProblem}
            <div role="alert"><Callout type="danger" title="The change could not be checked">{checkProblem}</Callout></div>
          {/if}
        {/if}
      </div>
      <aside class="flex flex-col gap-4 xl:sticky xl:top-4 xl:w-80 xl:shrink-0">
        <div class="rounded-xl border border-neutral-200 bg-white p-4 dark:border-white/[0.08] dark:bg-white/[0.03]">
          <h3 class="mb-3 text-[15px]! font-semibold! text-black dark:text-fg">Capacity Plan</h3>
          <DatabaseHostCapacity capacity={result?.capacity ?? read.data.capacity} compact />
          {#if result && pending}
            <p class="mt-3 text-[12px] text-neutral-600 dark:text-fg-dim">With your changes.</p>
          {/if}
        </div>
      </aside>
    </form>

    {#if read.admin && read.live}
      <SettingsSection title="Run Setup Again" description="Runs a component with the saved settings, for example after a change on the server by hand.">
        {#if againProblem}
          <div role="alert" class="mb-3"><Callout type="danger" title={againProblem.title}>{againProblem.message}</Callout></div>
        {/if}
        <ul class="flex flex-col divide-y divide-neutral-200 dark:divide-white/[0.07]">
          {#each read.data.available.filter((m) => m !== 'preflight') as m (m)}
            <li class="flex items-center justify-between gap-3 py-2.5 first:pt-0 last:pb-0">
              <span class="text-[13px] font-medium text-black dark:text-fg">{componentTitle(m)}</span>
              <button type="button" class="button" disabled={!!job} onclick={(e) => askAgain(m, e)}>
                <Reicon name="refresh" class="size-3.5" />
                Run Again<span class="sr-only">&nbsp;{componentTitle(m)}</span>
              </button>
            </li>
          {/each}
        </ul>
      </SettingsSection>
    {/if}

  {/if}

  {#if hostNav.admin && server}
    <DatabaseHostRemove {uuid} {server} {placement} hostState="ready" {onchanged} />
  {/if}
</div>

{#if rerunning}
  <ConfirmModal
    title="Run {componentTitle(rerunning)} again?"
    actions={againActions(rerunning)}
    warningMessage="The component changes the server while it runs."
    confirmWithText={false}
    step2ButtonText="Run Again"
    onconfirm={again}
    onclose={() => {
      rerunning = null;
      if (!job) focusAfterUpdate(opener);
    }}
  />
{/if}

{#if job}
  <DatabaseHostTaskSheet
    server={uuid}
    {job}
    done={job.action === 'module' ? 'The component ran again with the saved settings.' : 'The new settings are in place.'}
    onclose={closeSheet}
    onended={ended}
  />
{/if}
