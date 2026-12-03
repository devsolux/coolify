<script lang="ts">
  // coolify-rs's own (ADR 0016): making a server a database host. Coolify has no such page, so it follows the
  // Apple guidelines with the app's own components. Five steps, and nothing on the server changes before the
  // fifth: 1 picks the server; 2 installs or updates the agent and checks the server; 3 configures it, starting
  // from the server's profile, with the capacity plan beside the form and the server's checks as you type; 4
  // reviews what each component will do and asks for the password; 5 sets the server up and shows its log. With
  // backups on, one more page after the setup explains how to copy the backup key off the server; it is not counted
  // as a step, so the count does not change halfway. The key never reaches coolify-rs.
  // Owners and admins only.
  import { tick } from 'svelte';
  import Callout from '../components/Callout.svelte';
  import Empty from '../components/Empty.svelte';
  import Forbidden from '../components/Forbidden.svelte';
  import Reicon from '../components/Reicon.svelte';
  import DatabaseHostTask from '../components/DatabaseHostTask.svelte';
  import DatabaseHostCapacity from '../components/DatabaseHostCapacity.svelte';
  import DatabaseHostSettingsForm from '../components/DatabaseHostSettingsForm.svelte';
  import DatabaseHostBackupKey from '../components/DatabaseHostBackupKey.svelte';
  import DatabaseHostTaskSheet from '../components/DatabaseHostTaskSheet.svelte';
  import { ApiError } from '../lib/api';
  import { link, router } from '../lib/router.svelte';
  import { session } from '../lib/session.svelte';
  import {
    databaseHostsUi,
    hostNav,
    reasonFix,
    type CheckResult,
    type EligibleServer,
    type FormField,
    type FormGroup,
    type Job,
    type JobState,
    type SettingsChange,
    type Setup,
  } from '../lib/databaseHosts.svelte';


  let { server: requested = '' }: { server?: string } = $props();

  let servers = $state<EligibleServer[] | null>(null);
  let forbidden = $state(false);
  let loadProblem = $state<string | null>(null);
  let selected = $state('');
  let starting = $state(false);
  let startProblem = $state<string | null>(null);
  let job = $state<Job | null>(null);
  let jobState = $state<JobState | null>(null);
  let step = $state(1);

  // Configure and Review.
  let form = $state<{ groups: FormGroup[]; fields: FormField[] } | null>(null);
  let setup = $state<Setup | null>(null);
  let configProblem = $state<string | null>(null);
  let values = $state<Record<string, string>>({});
  let secrets = $state<Record<string, string>>({});
  let errors = $state<Record<string, string[]>>({});
  let result = $state<CheckResult | null>(null);
  let lastCapacity = $state<CheckResult['capacity'] | null>(null);
  let checking = $state(false);
  let checkProblem = $state<string | null>(null);
  let dirty = $state(false);
  let password = $state('');
  let enrolling = $state(false);
  let enrollProblem = $state<string | null>(null);
  let passwordProblem = $state<string | null>(null);
  let setupJob = $state<Job | null>(null);
  let setupState = $state<JobState | null>(null);
  const skipPassword = $derived(!!session.info?.user.skip_password_confirmation);

  const eligible = $derived(servers?.filter((s) => s.eligible) ?? []);
  const unavailable = $derived(servers?.filter((s) => !s.eligible) ?? []);
  const chosen = $derived(servers?.find((s) => s.uuid === selected) ?? null);
  const label = (s: EligibleServer) => s.name ?? s.uuid;

  /** Moves focus to the step's heading (or a button) after the step changed, so it does not drop to the page. */
  async function focusOn(id: string) {
    await tick();
    document.getElementById(id)?.focus();
  }

  $effect(() => {
    if (hostNav.loaded && !hostNav.enabled) router.go('/', true);
  });

  async function load() {
    try {
      const r = await databaseHostsUi.eligible();
      servers = r.servers;
      loadProblem = null;
      const ok = r.servers.filter((s) => s.eligible);
      if (!ok.some((s) => s.uuid === selected)) {
        selected = ok.find((s) => s.uuid === requested)?.uuid ?? (ok.length === 1 ? ok[0].uuid : '');
      }
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) router.go('/', true);
      else if (e instanceof ApiError && e.status === 403) forbidden = true;
      else loadProblem = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    load();
  });

  async function start() {
    if (!selected || starting) return;
    starting = true;
    startProblem = null;
    let started = false;
    try {
      const r = await databaseHostsUi.preflight(selected);
      jobState = r.job.state;
      job = r.job;
      started = true;
      step = 2;
    } catch (e) {
      startProblem = e instanceof Error ? e.message : String(e);
      // The server's facts changed since the list loaded: show why.
      if (e instanceof ApiError && e.status === 422) await load();
    } finally {
      starting = false;
    }
    // A new check moves to its heading; a check that did not start leaves focus on the button.
    focusOn(started ? 'check-title' : 'start-check');
    // A new check starts the configuration afresh.
    if (started) {
      form = null;
      setup = null;
      result = null;
      lastCapacity = null;
      errors = {};
    }
  }

  async function back() {
    job = null;
    jobState = null;
    startProblem = null;
    step = 1;
    await load();
    focusOn('choose-title');
  }

  async function configure() {
    if (!selected) return;
    step = 3;
    configProblem = null;
    focusOn('configure-title');
    if (form && setup) return;
    try {
      const [f, s] = await Promise.all([databaseHostsUi.form(), databaseHostsUi.setup(selected)]);
      form = f;
      setup = s;
      values = { ...s.values };
      secrets = {};
      dirty = false;
      await check();
    } catch (e) {
      configProblem = e instanceof Error ? e.message : String(e);
    }
  }

  /** The values to send: empty means the default. The server refuses SSH addresses that would shut coolify-rs out. */
  function change(): SettingsChange {
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(values)) {
      const t = v.trim();
      if (t !== '') out[k] = t;
    }
    const typed = Object.fromEntries(Object.entries(secrets).filter(([, v]) => v !== ''));
    return { values: out, secrets: typed };
  }

  /** A refusal's message, with the reasons the server gave (a server that gained a proxy meanwhile, say). */
  function describe(e: unknown): string {
    if (!(e instanceof Error)) return String(e);
    const reasons = e instanceof ApiError ? e.body?.reasons : undefined;
    if (!Array.isArray(reasons) || reasons.length === 0) return e.message;
    return [e.message, ...reasons.map((r) => (r as { message?: string }).message ?? '')].filter(Boolean).join(' ');
  }

  let seq = 0;
  async function check() {
    if (!selected) return;
    const mine = ++seq;
    checking = true;
    checkProblem = null;
    try {
      const r = await databaseHostsUi.check(selected, change());
      if (mine !== seq) return;
      result = r;
      lastCapacity = r.capacity;
      errors = {};
    } catch (e) {
      if (mine !== seq) return;
      result = null;
      if (e instanceof ApiError && e.status === 422 && Object.keys(e.errors).length) errors = e.errors;
      else checkProblem = describe(e);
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

  async function review() {
    clearTimeout(timer);
    if (!result) await check();
    if (!result) {
      await tick();
      document.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
      return;
    }
    step = 4;
    focusOn('review-title');
  }

  async function enroll() {
    if (!selected || enrolling) return;
    enrolling = true;
    enrollProblem = null;
    passwordProblem = null;
    try {
      const r = await databaseHostsUi.enroll(selected, change(), password);
      setupJob = r.job;
      setupState = r.job.state;
      password = '';
      dirty = false;
      step = 5;
      focusOn('setup-title');
    } catch (e) {
      if (e instanceof ApiError && e.status === 422 && e.field('password')) {
        passwordProblem = e.field('password') ?? e.message;
      } else if (e instanceof ApiError && e.status === 422 && Object.keys(e.errors).length) {
        // The server changed since the check: back to the form, with the messages at the fields.
        errors = e.errors;
        result = null;
        step = 3;
        focusOn('configure-title');
      } else {
        enrollProblem = describe(e);
      }
    } finally {
      enrolling = false;
    }
  }

  function setupUpdate(j: Job) {
    if (setupState !== j.state && (j.state === 'succeeded' || j.state === 'failed')) hostNav.load();
    setupState = j.state;
  }

  const labelOf = (key: string) => form?.fields.find((f) => f.key === key)?.label ?? key;
  /** What the review lists: the values that differ from the defaults, and the secrets that are set. */
  const chosen_values = $derived.by(() => {
    if (!form) return [] as { key: string; label: string; value: string }[];
    const c = change();
    const list = form.fields
      .filter((f) => f.control !== 'secret' && c.values[f.key] !== undefined && c.values[f.key] !== f.default)
      .map((f) => ({
        key: f.key,
        label: f.label,
        value: f.control === 'toggle' ? (c.values[f.key] === 'true' ? 'On' : 'Off') : c.values[f.key],
      }));
    for (const k of Object.keys(c.secrets ?? {})) list.push({ key: k, label: labelOf(k), value: 'Set' });
    return list;
  });
  const noBackups = $derived(!!result?.backups && !result.backups.local && !result.backups.s3);
  // Backups bring a key that must leave the server: one more page after the setup.
  const withKey = $derived(!!result?.backups && (result.backups.local || result.backups.s3));
  const STEPS = ['Server', 'Check', 'Configure', 'Review', 'Set Up'];
  let keyJob = $state<Job | null>(null);
  let keySaved = $state(false);

  // Leaving with entered settings asks first: a reload or close through the browser, a link through the router.
  $effect(() => {
    if (!(dirty && (step === 3 || step === 4))) return;
    const warn = (e: BeforeUnloadEvent) => e.preventDefault();
    window.addEventListener('beforeunload', warn);
    const unguard = router.leaveGuard(() => window.confirm('Leave without setting up the server? The settings you entered are lost.'));
    return () => {
      window.removeEventListener('beforeunload', warn);
      unguard();
    };
  });

  $effect(() => () => clearTimeout(timer));

  const card =
    'group relative flex cursor-pointer items-center gap-3 rounded-xl border border-neutral-200 bg-white px-4 py-3 shadow-sm transition-colors hover:border-neutral-300 dark:border-white/[0.08] dark:bg-white/[0.05] dark:hover:border-white/[0.14]';
  // The dark theme pins card borders (`!important`), so the chosen card and the keyboard focus are drawn on
  // overlays of their own.
  const chosenMark =
    'pointer-events-none absolute -inset-px rounded-xl border-2 border-coollabs opacity-0 transition-opacity group-has-[:checked]:opacity-100 motion-reduce:transition-none dark:border-brand-light';
  const focusMark =
    'pointer-events-none absolute -inset-[3px] hidden rounded-[14px] border-2 border-coollabs group-has-[:focus-visible]:block dark:border-brand-light';
  const glyph = 'flex size-8 shrink-0 items-center justify-center rounded-lg border border-neutral-200 bg-neutral-50 text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.04] dark:text-fg-dim';
</script>

{#if forbidden}
  <Forbidden />
{:else}
  <div class="application-settings-form mx-auto flex w-full {step === 3 ? 'max-w-5xl' : 'max-w-3xl'} flex-col gap-6">
    <div>
      <a href="/database-hosts" use:link class="inline-flex items-center gap-1 text-[12px] text-neutral-500 hover:text-black dark:text-fg-dim dark:hover:text-fg">
        <Reicon name="arrow-right" class="size-3 rotate-180" />
        Database Hosts
      </a>
      <h1 class="mt-2 min-w-0 text-[24px]! leading-7! font-semibold! tracking-tight!">New Database Host</h1>
      <p class="mt-1 text-[13px] text-neutral-600 dark:text-fg-dim">
        {step <= STEPS.length ? `Step ${step} of ${STEPS.length} · ${STEPS[step - 1]}` : 'After Setup · Backup Key'}
      </p>
    </div>

    {#if loadProblem}
      <div role="alert" class="flex flex-col gap-3">
        <Callout type="danger" title="The servers could not be loaded">{loadProblem}</Callout>
        <button type="button" class="button w-fit" onclick={load}>Try Again</button>
      </div>
    {:else if !servers}
      <p role="status" class="flex items-center gap-2 text-[13px] text-neutral-500 dark:text-fg-dim">
        <svg class="loading-indicator size-4 shrink-0 motion-safe:animate-spin" viewBox="0 0 24 24" fill="none" aria-hidden="true">
          <circle class="opacity-20" cx="12" cy="12" r="9" stroke="currentColor" stroke-width="2" />
          <path class="opacity-80" d="M21 12a9 9 0 0 0-9-9" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
        </svg>
        Loading servers…
      </p>
    {:else if step === 1}
      <section aria-labelledby="choose-title" class="flex flex-col gap-4">
        <div>
          <h2 id="choose-title" tabindex="-1" class="text-[15px]! font-semibold! text-black outline-none dark:text-fg">Choose a Server</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            coolify-rs installs its agent, coolify-dbhost, on the server and checks that the server suits a database
            host. The check reads the server and changes nothing else.
          </p>
        </div>

        {#if eligible.length === 0}
          <Empty
            title="No server can become a database host"
            description="Add a dedicated Ubuntu 24.04 server that coolify-rs reaches as root, with a pinned host key and nothing deployed on it."
            iconName="servers"
          >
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
              <label class={card}>
                <span class={chosenMark} aria-hidden="true"></span>
                <span class={focusMark} aria-hidden="true"></span>
                <span class="relative flex size-[18px] shrink-0">
                  <input
                    type="radio"
                    name="server"
                    value={s.uuid}
                    bind:group={selected}
                    class="peer absolute inset-0 z-10 m-0 h-full w-full cursor-pointer appearance-none opacity-0"
                  />
                  <span
                    class="pointer-events-none absolute inset-0 rounded-full border border-neutral-300 bg-white transition-colors peer-checked:border-[5px] peer-checked:border-coollabs dark:border-white/[0.18] dark:bg-white/[0.045] dark:peer-checked:border-brand-light"
                  ></span>
                </span>
                <span class={glyph}><Reicon name="servers" class="size-4" /></span>
                <span class="min-w-0">
                  <span class="block truncate text-[13px] font-semibold text-black dark:text-fg" title={label(s)}>{label(s)}</span>
                  <span class="block truncate text-[11px] text-neutral-500 dark:text-fg-faint" title={s.ip ?? undefined}>{s.ip ?? ''}</span>
                </span>
              </label>
            {/each}
          </fieldset>
        {/if}

        {#if unavailable.length}
          <details class="group rounded-xl border border-neutral-200 bg-white dark:border-white/[0.08] dark:bg-white/[0.03]">
            <summary class="flex cursor-pointer list-none items-center justify-between gap-3 rounded-xl px-4 py-3 text-[13px] font-medium text-neutral-700 outline-none focus-visible:ring-2 focus-visible:ring-coollabs dark:text-fg dark:focus-visible:ring-brand-light [&::-webkit-details-marker]:hidden">
              <span>Servers That Cannot Become a Database Host ({unavailable.length})</span>
              <Reicon name="chevron-down" class="size-3.5 text-neutral-400 transition-transform group-open:rotate-180 motion-reduce:transition-none dark:text-fg-faint" />
            </summary>
            <ul class="border-t border-neutral-200 dark:border-white/[0.07]">
              {#each unavailable as s (s.uuid)}
                <li class="flex gap-3 border-b border-neutral-200 px-4 py-3 last:border-b-0 dark:border-white/[0.07]">
                  <span class={glyph}><Reicon name="servers" class="size-4" /></span>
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

        {#if startProblem}
          <div role="alert"><Callout type="danger" title="The check could not start">{startProblem}</Callout></div>
        {/if}

        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <a href="/database-hosts" use:link class="button">Cancel</a>
          <button id="start-check" type="button" class="button button-highlighted" disabled={!selected || starting} onclick={start}>
            {starting ? 'Starting…' : 'Check Server'}
          </button>
        </div>
      </section>
    {:else if step === 2 && job && chosen}
      <section aria-labelledby="check-title" class="flex flex-col gap-4">
        <div>
          <h2 id="check-title" tabindex="-1" class="truncate text-[15px]! font-semibold! text-black outline-none dark:text-fg" title={label(chosen)}>Check {label(chosen)}</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            The check runs on the server and keeps running if you leave this page. Its log stays in the server's
            Activity.
          </p>
        </div>

        <div class="rounded-xl border border-neutral-200 bg-white p-4 shadow-sm dark:border-white/[0.08] dark:bg-white/[0.05]">
          <DatabaseHostTask server={chosen.uuid} id={job.id} onupdate={(j) => (jobState = j.state)} />
        </div>

        {#if jobState === 'succeeded'}
          <Callout type="success" title="The server passed the check">
            coolify-dbhost is installed on {label(chosen)}, and the server suits a database host. Nothing else on the
            server changed. Configure it next.
          </Callout>
        {:else if jobState === 'failed'}
          <Callout type="danger" title="The check failed">
            The log above says what went wrong. Fix it, then check again.
          </Callout>
        {/if}
        {#if startProblem}
          <div role="alert"><Callout type="danger" title="The check could not start">{startProblem}</Callout></div>
        {/if}

        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <a href="/server/{chosen.uuid}/database-host/activity" use:link class="button">Show Activity</a>
          {#if jobState === 'failed'}
            <button type="button" class="button" onclick={back}>Choose Another Server</button>
            <button id="start-check" type="button" class="button button-highlighted" disabled={starting} onclick={start}>Check Again</button>
          {:else if jobState === 'succeeded'}
            <button id="to-configure" type="button" class="button button-highlighted" onclick={configure}>Continue</button>
          {/if}
        </div>
      </section>
    {:else if step === 3 && chosen}
      <section aria-labelledby="configure-title" class="flex flex-col gap-4">
        <div>
          <h2 id="configure-title" tabindex="-1" class="text-[15px]! font-semibold! text-black outline-none dark:text-fg">Configure {label(chosen)}</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            {#if setup?.profile}
              This server is a {setup.profile.name}: its recommended settings are filled in.
            {/if}
            The server checks the settings as you type. Nothing changes on it yet.
          </p>
        </div>
        {#if configProblem}
          <div role="alert" class="flex flex-col gap-3">
            <Callout type="danger" title="The settings could not be loaded">{configProblem}</Callout>
            <button type="button" class="button w-fit" onclick={() => { form = null; setup = null; configure(); }}>Try Again</button>
          </div>
        {:else if !form || !setup}
          <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the server…</p>
        {:else}
          <div class="flex flex-col gap-6 xl:flex-row xl:items-start">
            <div class="min-w-0 xl:max-w-[640px] xl:flex-1">
              <DatabaseHostSettingsForm
                groups={form.groups}
                fields={form.fields}
                bind:values
                bind:secrets
                mode="enroll"
                available={setup.available}
                {errors}
                client={setup.client}
                servers={(servers ?? []).filter((s) => s.uuid !== chosen.uuid)}
                onchange={changed}
              />
            </div>
            <aside class="rounded-xl border border-neutral-200 bg-white p-4 xl:sticky xl:top-4 xl:w-80 xl:shrink-0 dark:border-white/[0.08] dark:bg-white/[0.03]" aria-labelledby="plan-title">
              <div class="mb-3 flex items-center justify-between gap-2">
                <h3 id="plan-title" class="text-[15px]! font-semibold! text-black dark:text-fg">Capacity Plan</h3>
                <span class="text-[12px] text-neutral-600 dark:text-fg-dim" role="status">{checking ? 'Checking…' : result ? 'Up to date' : ''}</span>
              </div>
              {#if lastCapacity}
                <DatabaseHostCapacity capacity={lastCapacity} compact />
                {#if !result && !checking}
                  <p class="mt-3 text-[12px] text-neutral-600 dark:text-fg-dim">The plan shows the last valid settings.</p>
                {/if}
              {:else}
                <p class="text-[12px] text-neutral-600 dark:text-fg-dim">The plan appears once the settings are valid.</p>
              {/if}
            </aside>
          </div>
          {#if checkProblem}
            <div role="alert"><Callout type="danger" title="The server could not check the settings">{checkProblem}</Callout></div>
          {/if}
        {/if}
        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <button type="button" class="button" onclick={() => { step = 2; focusOn('check-title'); }}>Back</button>
          <button type="button" class="button button-highlighted" disabled={!form || !setup || checking} onclick={review}>Continue</button>
        </div>
      </section>
    {:else if step === 4 && chosen && result}
      <section aria-labelledby="review-title" class="flex flex-col gap-4">
        <div>
          <h2 id="review-title" tabindex="-1" class="text-[15px]! font-semibold! text-black outline-none dark:text-fg">Review</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            Setting up runs these components on {label(chosen)}, in this order. It takes a few minutes.
          </p>
        </div>
        <ol class="flex flex-col gap-2">
          {#each result.modules.filter((m) => m.available) as m, i (m.module)}
            <li class="flex gap-3 rounded-xl border border-neutral-200 bg-white px-4 py-3 dark:border-white/[0.08] dark:bg-white/[0.03]">
              <span class="flex size-6 shrink-0 items-center justify-center rounded-full bg-neutral-100 text-[12px] font-semibold tabular-nums text-neutral-700 dark:bg-white/[0.08] dark:text-fg">{i + 1}</span>
              <div class="min-w-0">
                <p class="text-[13px] font-semibold text-black dark:text-fg">{m.title}</p>
                <p class="mt-0.5 text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">{m.description}</p>
              </div>
            </li>
          {/each}
        </ol>
        {#if result.modules.some((m) => !m.available)}
          <p class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
            Not set up by this version of coolify-dbhost: {result.modules.filter((m) => !m.available).map((m) => m.title).join(', ')}.
            Their settings are kept for when it can.
          </p>
        {/if}
        {#if noBackups}
          <Callout type="warning" title="No backups">Backups are off, on this server and in S3. Turn them on in Settings once the host is set up.</Callout>
        {/if}
        {#if result.capacity.warning}
          <Callout type="warning" title="Check the plan">{result.capacity.warning}</Callout>
        {/if}
        {#if chosen_values.length}
          <div class="rounded-xl border border-neutral-200 bg-white p-4 dark:border-white/[0.08] dark:bg-white/[0.03]">
            <h3 class="mb-2 text-[13px]! font-semibold! text-black dark:text-fg">Your Settings</h3>
            <dl class="grid grid-cols-1 gap-x-4 gap-y-1.5 text-[12px] sm:grid-cols-[minmax(0,14rem)_minmax(0,1fr)]">
              {#each chosen_values as v (v.key)}
                <dt class="text-neutral-600 dark:text-fg-dim">{v.label}</dt>
                <dd class="min-w-0 break-words font-mono text-black dark:text-fg">{v.value}</dd>
              {/each}
            </dl>
          </div>
        {/if}
        <form class="flex flex-col gap-3 border-t border-neutral-200 pt-4 dark:border-white/[0.07]" onsubmit={(e) => { e.preventDefault(); enroll(); }}>
          {#if !skipPassword}
            <div class="flex max-w-sm flex-col gap-1.5">
              <label for="setup-password" class="text-sm font-medium text-black dark:text-fg">Your Password</label>
              <input id="setup-password" type="password" class="input" autocomplete="current-password" bind:value={password} aria-describedby={passwordProblem ? 'password-problem' : undefined} aria-invalid={passwordProblem ? 'true' : undefined} />
              {#if passwordProblem}
                <p id="password-problem" role="alert" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
                  <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />
                  {passwordProblem}
                </p>
              {/if}
            </div>
          {/if}
          {#if enrollProblem}
            <p id="setup-problem" role="alert" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
              <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />
              {enrollProblem}
            </p>
          {/if}
          <div class="flex flex-wrap items-center justify-end gap-2">
            <button type="button" class="button" onclick={() => { step = 3; focusOn('configure-title'); }}>Back</button>
            <button type="submit" class="button button-highlighted" disabled={enrolling || (!skipPassword && !password)}>
              {enrolling ? 'Starting…' : 'Set Up Database Host'}
            </button>
          </div>
        </form>
      </section>
    {:else if step === 5 && chosen && setupJob}
      <section aria-labelledby="setup-title" class="flex flex-col gap-4">
        <div>
          <h2 id="setup-title" tabindex="-1" class="truncate text-[15px]! font-semibold! text-black outline-none dark:text-fg" title={label(chosen)}>Set Up {label(chosen)}</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            The setup runs on the server and keeps running if you leave this page. Its log stays in the server's Activity.
          </p>
        </div>
        <div class="rounded-xl border border-neutral-200 bg-white p-4 shadow-sm dark:border-white/[0.08] dark:bg-white/[0.05]">
          <DatabaseHostTask server={chosen.uuid} id={setupJob.id} onupdate={setupUpdate} />
        </div>
        {#if setupState === 'succeeded'}
          <Callout type="success" title="{label(chosen)} is a database host">The server is set up and hardened. Its Overview shows what it can hold.</Callout>
        {:else if setupState === 'failed'}
          <Callout type="danger" title="The setup failed">
            The log above says what went wrong. Fix it, then set up again with the same or changed settings.
          </Callout>
        {/if}
        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <a href="/server/{chosen.uuid}/database-host/activity" use:link class="button">Show Activity</a>
          {#if setupState === 'failed'}
            <button type="button" class="button button-highlighted" onclick={() => { step = 3; result = null; check(); focusOn('configure-title'); }}>Back to Settings</button>
          {:else if setupState === 'succeeded' && withKey}
            <button type="button" class="button button-highlighted" onclick={() => { step = 6; focusOn('key-title'); }}>Continue</button>
          {:else if setupState === 'succeeded'}
            <a href="/server/{chosen.uuid}/database-host" use:link class="button button-highlighted">Go to Overview</a>
          {/if}
        </div>
      </section>
    {:else if step === 6 && chosen}
      <section aria-labelledby="key-title" class="flex flex-col gap-4">
        <div>
          <h2 id="key-title" tabindex="-1" class="text-[15px]! font-semibold! text-black outline-none dark:text-fg">Save the Backup Key</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            One last thing, and the most important one for your backups.
          </p>
        </div>
        <div class="rounded-xl border border-neutral-200 bg-white p-4 shadow-sm dark:border-white/[0.08] dark:bg-white/[0.05]">
          <DatabaseHostBackupKey uuid={chosen.uuid} saved={keySaved} admin onstarted={(j) => (keyJob = j)} />
        </div>
        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <a href="/server/{chosen.uuid}/database-host" use:link class="button {keySaved ? 'button-highlighted' : ''}">
            {keySaved ? 'Go to Overview' : 'Later'}
          </a>
        </div>
      </section>
      {#if keyJob}
        <DatabaseHostTaskSheet
          server={chosen.uuid}
          job={keyJob}
          done="A copy of the backup key outside this server is confirmed."
          onclose={() => {
            keyJob = null;
            focusOn('key-title');
          }}
          onended={(j) => (keySaved = j.state === 'succeeded')}
        />
      {/if}
    {/if}
  </div>
{/if}
