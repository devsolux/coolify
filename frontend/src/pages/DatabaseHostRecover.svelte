<script lang="ts">
  // coolify-rs's own (ADR 0016): recovering a lost database host onto a new server from its backups in S3. Coolify has
  // no such page, so it follows New Database Host and the Apple guidelines. Six steps, and nothing on the server
  // changes before the sixth: 1 picks the new server; 2 installs the agent and checks the server; 3 takes the S3
  // settings and the backup key; 4 lists the backups found there and picks one; 5 says what the recovery does and asks
  // for the password; 6 recovers and shows the log. The S3 secret and the backup key go to the server with the reads
  // and the task; coolify-rs keeps neither. Owners and admins only.
  import { tick } from 'svelte';
  import Callout from '../components/Callout.svelte';
  import Empty from '../components/Empty.svelte';
  import Forbidden from '../components/Forbidden.svelte';
  import PasswordInput from '../components/PasswordInput.svelte';
  import Reicon from '../components/Reicon.svelte';
  import DatabaseHostTask from '../components/DatabaseHostTask.svelte';
  import DatabaseHostServerChoice, {
    choiceCard,
    choiceChosen,
    choiceDot,
    choiceFocus,
    choiceGlyph,
    choiceRadio,
  } from '../components/DatabaseHostServerChoice.svelte';
  import { ApiError } from '../lib/api';
  import { link, router } from '../lib/router.svelte';
  import { session } from '../lib/session.svelte';
  import {
    backupStateView,
    databaseHostsUi,
    hostNav,
    localDateTime,
    type EligibleServer,
    type FormField,
    type Job,
    type JobState,
    type RecoverInput,
    type RecoverRun,
  } from '../lib/databaseHosts.svelte';

  let { server: requested = '' }: { server?: string } = $props();

  const S3_KEYS = ['BACKUP_S3_ENDPOINT', 'BACKUP_S3_REGION', 'BACKUP_S3_BUCKET', 'BACKUP_S3_PREFIX', 'BACKUP_S3_ACCESS_KEY_ID'];
  const S3_SECRET = 'BACKUP_S3_SECRET_ACCESS_KEY';
  const KEY = 'BACKUP_KEY';
  /** The keys this page has a field for: a refusal of anything else is said above the buttons. */
  const FIELD_KEYS = [...S3_KEYS, S3_SECRET, KEY];
  const STEPS = ['Server', 'Check', 'Backups in S3', 'Choose Backup', 'Review', 'Recover'];

  let servers = $state<EligibleServer[] | null>(null);
  let forbidden = $state(false);
  let loadProblem = $state<string | null>(null);
  let selected = $state('');
  let starting = $state(false);
  let startProblem = $state<string | null>(null);
  let job = $state<Job | null>(null);
  let jobState = $state<JobState | null>(null);
  let step = $state(1);

  // Backups in S3.
  let fields = $state<FormField[] | null>(null);
  let fieldsProblem = $state<string | null>(null);
  let values = $state<Record<string, string>>({});
  let s3Secret = $state('');
  let backupKey = $state('');
  let errors = $state<Record<string, string[]>>({});
  let finding = $state(false);
  let findProblem = $state<string | null>(null);

  // Choose, review, recover.
  let runs = $state<RecoverRun[] | null>(null);
  let run = $state('');
  let password = $state('');
  let recovering = $state(false);
  let recoverProblem = $state<string | null>(null);
  let passwordProblem = $state<string | null>(null);
  let recoverJob = $state<Job | null>(null);
  let recoverState = $state<JobState | null>(null);
  const skipPassword = $derived(!!session.info?.user.skip_password_confirmation);

  const chosen = $derived(servers?.find((s) => s.uuid === selected) ?? null);
  const shared = $derived(chosen?.placement === 'shared');
  const label = (s: EligibleServer) => s.name ?? s.uuid;
  const chosenRun = $derived(runs?.find((r) => r.run === run) ?? null);
  const entered = $derived(Object.values(values).some((v) => v.trim() !== '') || s3Secret !== '' || backupKey !== '');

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

  /** A 422's errors: those of the page's fields, and the message of the rest, or null. */
  function sortErrors(all: Record<string, string[]>): { fields: Record<string, string[]>; rest: string | null } {
    const fields: Record<string, string[]> = {};
    const rest: string[] = [];
    for (const [k, v] of Object.entries(all)) {
      if (FIELD_KEYS.includes(k)) fields[k] = v;
      else rest.push(...v);
    }
    return { fields, rest: rest.length ? rest.join(' ') : null };
  }

  /** Focus on the first refused field, or else on the message above the buttons. */
  async function focusProblem() {
    await tick();
    (document.querySelector<HTMLElement>('[aria-invalid="true"]') ?? document.getElementById('find-problem'))?.focus();
  }

  /** A refusal's message, with the reasons the server gave. */
  function describe(e: unknown): string {
    if (!(e instanceof Error)) return String(e);
    const reasons = e instanceof ApiError ? e.body?.reasons : undefined;
    if (!Array.isArray(reasons) || reasons.length === 0) return e.message;
    return [e.message, ...reasons.map((r) => (r as { message?: string }).message ?? '')].filter(Boolean).join(' ');
  }

  async function check() {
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
      startProblem = describe(e);
      if (e instanceof ApiError && e.status === 422) await load();
    } finally {
      starting = false;
    }
    focusOn(started ? 'check-title' : 'start-check');
    if (started) {
      runs = null;
      run = '';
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

  async function toBackups() {
    step = 3;
    focusOn('s3-title');
    if (fields) return;
    fieldsProblem = null;
    try {
      const f = await databaseHostsUi.form();
      fields = S3_KEYS.map((k) => f.fields.find((x) => x.key === k)).filter((x): x is FormField => !!x);
    } catch (e) {
      fieldsProblem = e instanceof Error ? e.message : String(e);
    }
  }

  function input(): RecoverInput {
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(values)) {
      const t = v.trim();
      if (t !== '') out[k] = t;
    }
    const secrets: Record<string, string> = {};
    if (s3Secret !== '') secrets[S3_SECRET] = s3Secret;
    if (backupKey.trim() !== '') secrets[KEY] = backupKey.trim();
    return { values: out, secrets };
  }

  async function find() {
    if (!selected || finding) return;
    finding = true;
    findProblem = null;
    errors = {};
    try {
      const r = await databaseHostsUi.recoverRuns(selected, input());
      runs = r.runs;
      run = r.runs.find((x) => x.latest && x.files)?.run ?? r.runs.find((x) => x.files)?.run ?? '';
      step = 4;
      focusOn('choose-backup-title');
    } catch (e) {
      if (e instanceof ApiError && e.status === 422 && Object.keys(e.errors).length) {
        const sorted = sortErrors(e.errors);
        errors = sorted.fields;
        findProblem = sorted.rest;
        await focusProblem();
      } else {
        findProblem = describe(e);
      }
    } finally {
      finding = false;
    }
  }

  async function recover() {
    if (!selected || !run || recovering) return;
    recovering = true;
    recoverProblem = null;
    passwordProblem = null;
    try {
      const r = await databaseHostsUi.recover(selected, input(), run, password);
      recoverJob = r.job;
      recoverState = r.job.state;
      password = '';
      step = 6;
      focusOn('recover-title');
    } catch (e) {
      if (e instanceof ApiError && e.status === 422 && e.field('password')) {
        // As in the confirmation dialogs: the wrong password goes, and focus is on the field to type it again.
        passwordProblem = e.field('password') ?? e.message;
        password = '';
        focusOn('recover-password');
      } else if (e instanceof ApiError && e.status === 422 && Object.keys(sortErrors(e.errors).fields).length) {
        // The S3 settings or the key are refused now: back to them, with the messages at the fields.
        const sorted = sortErrors(e.errors);
        errors = sorted.fields;
        findProblem = sorted.rest;
        step = 3;
        await focusProblem();
      } else if (e instanceof ApiError && e.status === 422 && Object.keys(e.errors).length) {
        recoverProblem = sortErrors(e.errors).rest ?? e.message;
      } else {
        recoverProblem = describe(e);
      }
    } finally {
      recovering = false;
    }
  }

  function recoverUpdate(j: Job) {
    if (recoverState !== j.state && (j.state === 'succeeded' || j.state === 'failed')) {
      hostNav.load();
      // The secrets did their part: the page lets go of them once the recovery is through.
      if (j.state === 'succeeded') {
        s3Secret = '';
        backupKey = '';
      }
    }
    recoverState = j.state;
  }

  /** A backup's time, as the list and the review show it. */
  const when = (r: RecoverRun) => localDateTime(r.completed ?? r.started) || r.run;

  // Leaving with entered S3 settings or a key asks first, until the recovery has started.
  $effect(() => {
    if (!(entered && step < 6)) return;
    const warn = (e: BeforeUnloadEvent) => e.preventDefault();
    window.addEventListener('beforeunload', warn);
    const unguard = router.leaveGuard(() => window.confirm('Leave without recovering? The S3 settings and the key you entered are lost.'));
    return () => {
      window.removeEventListener('beforeunload', warn);
      unguard();
    };
  });

  const fieldError = (key: string) => errors[key]?.[0];
</script>

{#snippet problemAt(key: string)}
  {#if fieldError(key)}
    <p id="{key}-problem" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
      <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />
      {fieldError(key)}
    </p>
  {/if}
{/snippet}

{#if forbidden}
  <Forbidden />
{:else}
  <div class="application-settings-form mx-auto flex w-full max-w-3xl flex-col gap-6">
    <div>
      <a href="/database-hosts" use:link class="inline-flex items-center gap-1 text-[12px] text-neutral-500 hover:text-black dark:text-fg-dim dark:hover:text-fg">
        <Reicon name="arrow-right" class="size-3 rotate-180" />
        Database Hosts
      </a>
      <h1 class="mt-2 min-w-0 text-[24px]! leading-7! font-semibold! tracking-tight!">Recover Database Host</h1>
      <p class="mt-1 text-[13px] text-neutral-600 dark:text-fg-dim">Step {step} of {STEPS.length} · {STEPS[step - 1]}</p>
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
          <h2 id="choose-title" tabindex="-1" class="text-[15px]! font-semibold! text-black outline-none dark:text-fg"><span class="sr-only">Step {step} of {STEPS.length}{': '}</span>Choose a Server</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            A recovery brings a lost database host back onto another server, from its backups in S3: its databases,
            accounts, certificates and settings. The server must not hold managed databases yet. Coolify installs its
            agent there and checks the server first; the check changes nothing else.
          </p>
        </div>

        <DatabaseHostServerChoice
          servers={servers}
          bind:selected
          emptyTitle="No server can take over"
          emptyDescription={servers.some((s) => !s.eligible)
            ? 'Add an empty Ubuntu 24.04 server that Coolify reaches as root, with a pinned host key and nothing deployed on it, or fix what keeps one of the servers below from taking over.'
            : 'Add an empty Ubuntu 24.04 server that Coolify reaches as root, with a pinned host key and nothing deployed on it.'}
          unavailableTitle="Servers That Cannot Take Over"
        />

        {#if startProblem}
          <div role="alert"><Callout type="danger" title="The check could not start">{startProblem}</Callout></div>
        {/if}

        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <a href="/database-hosts" use:link class="button">Cancel</a>
          <button id="start-check" type="button" class="button button-highlighted" disabled={!selected || starting} onclick={check}>
            {starting ? 'Starting…' : 'Check Server'}
          </button>
        </div>
      </section>
    {:else if step === 2 && job && chosen}
      <section aria-labelledby="check-title" class="flex flex-col gap-4">
        <div>
          <h2 id="check-title" tabindex="-1" class="truncate text-[15px]! font-semibold! text-black outline-none dark:text-fg" title={label(chosen)}><span class="sr-only">Step {step} of {STEPS.length}{': '}</span>Check {label(chosen)}</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            The check runs on the server and keeps running if you leave this page. Its log stays in the server's Activity.
          </p>
        </div>
        <div class="rounded-xl border border-neutral-200 bg-white p-4 shadow-sm dark:border-white/[0.08] dark:bg-white/[0.05]">
          <DatabaseHostTask server={chosen.uuid} id={job.id} onupdate={(j) => (jobState = j.state)} />
        </div>
        {#if jobState === 'succeeded'}
          <Callout type="success" title="The server passed the check">
            coolify-dbhost is installed on {label(chosen)}. Nothing else on the server changed. Find the backups next.
          </Callout>
        {:else if jobState === 'failed'}
          <Callout type="danger" title="The check failed">The log above says what went wrong. Fix it, then check again.</Callout>
        {/if}
        {#if startProblem}
          <div role="alert"><Callout type="danger" title="The check could not start">{startProblem}</Callout></div>
        {/if}
        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <a href="/server/{chosen.uuid}/database-host/activity" use:link class="button">Show Activity</a>
          {#if jobState === 'failed'}
            <button type="button" class="button" onclick={back}>Choose Another Server</button>
            <button id="start-check" type="button" class="button button-highlighted" disabled={starting} onclick={check}>Check Again</button>
          {:else if jobState === 'succeeded'}
            <button type="button" class="button button-highlighted" onclick={toBackups}>Continue</button>
          {/if}
        </div>
      </section>
    {:else if step === 3 && chosen}
      <section aria-labelledby="s3-title" class="flex flex-col gap-4">
        <div>
          <h2 id="s3-title" tabindex="-1" class="text-[15px]! font-semibold! text-black outline-none dark:text-fg"><span class="sr-only">Step {step} of {STEPS.length}{': '}</span>Backups in S3</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            Where the lost host kept its backups, as in its Settings, and its backup key. The server reads the list of
            backups with them. Nothing changes on it yet.
          </p>
        </div>
        {#if fieldsProblem}
          <div role="alert" class="flex flex-col gap-3">
            <Callout type="danger" title="The form could not be loaded">{fieldsProblem}</Callout>
            <button type="button" class="button w-fit" onclick={toBackups}>Try Again</button>
          </div>
        {:else if !fields}
          <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Loading…</p>
        {:else}
          <form
            class="flex flex-col gap-4"
            onsubmit={(e) => {
              e.preventDefault();
              find();
            }}
          >
            <div class="grid grid-cols-1 gap-4 rounded-xl border border-neutral-200 bg-white p-4 sm:grid-cols-2 dark:border-white/[0.08] dark:bg-white/[0.03]">
              {#each fields as f (f.key)}
                <div class="flex min-w-0 flex-col gap-1.5">
                  <label for="s3-{f.key}" class="text-sm font-medium text-black dark:text-fg">{f.label}</label>
                  <input
                    id="s3-{f.key}"
                    class="input"
                    autocomplete="off"
                    spellcheck="false"
                    placeholder={f.default}
                    bind:value={values[f.key]}
                    aria-invalid={fieldError(f.key) ? 'true' : undefined}
                    aria-describedby={[f.help ? `s3-${f.key}-help` : '', fieldError(f.key) ? `${f.key}-problem` : ''].filter(Boolean).join(' ') || undefined}
                  />
                  {#if f.help}
                    <p id="s3-{f.key}-help" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">{f.help}</p>
                  {/if}
                  {@render problemAt(f.key)}
                </div>
              {/each}
              <div class="flex min-w-0 flex-col gap-1.5">
                <label for="s3-secret" class="text-sm font-medium text-black dark:text-fg">S3 Secret Key</label>
                <PasswordInput
                  id="s3-secret"
                  name="s3-secret"
                  autocomplete="off"
                  bind:value={s3Secret}
                  invalid={!!fieldError(S3_SECRET)}
                  describedby={fieldError(S3_SECRET) ? `${S3_SECRET}-problem` : undefined}
                />
                {@render problemAt(S3_SECRET)}
              </div>
            </div>

            <div class="flex flex-col gap-1.5 rounded-xl border border-neutral-200 bg-white p-4 dark:border-white/[0.08] dark:bg-white/[0.03]">
              <label for="backup-key" class="text-sm font-medium text-black dark:text-fg">Backup Key</label>
              <PasswordInput
                id="backup-key"
                name="backup-key"
                autocomplete="off"
                bind:value={backupKey}
                invalid={!!fieldError(KEY)}
                describedby={['backup-key-help', fieldError(KEY) ? `${KEY}-problem` : ''].filter(Boolean).join(' ')}
              />
              <p id="backup-key-help" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
                The key you saved when the lost host was set up: the one line of its backup.key. The backups cannot be
                read without it. It goes to the new server, and Coolify keeps no copy.
              </p>
              {@render problemAt(KEY)}
            </div>

            {#if findProblem}
              <div id="find-problem" tabindex="-1" role="alert" class="outline-none">
                <Callout type="danger" title="The backups could not be read">{findProblem}</Callout>
              </div>
            {/if}
            {#if finding}
              <p role="status" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
                Looking for backups… The first time takes a minute: the server fetches the backup program.
              </p>
            {/if}

            <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
              <button type="button" class="button" onclick={() => { step = 2; focusOn('check-title'); }}>Back</button>
              <button type="submit" class="button button-highlighted" disabled={finding || backupKey.trim() === ''}>
                {finding ? 'Looking…' : 'Find Backups'}
              </button>
            </div>
          </form>
        {/if}
      </section>
    {:else if step === 4 && chosen && runs}
      <section aria-labelledby="choose-backup-title" class="flex flex-col gap-4">
        <div>
          <h2 id="choose-backup-title" tabindex="-1" class="text-[15px]! font-semibold! text-black outline-none dark:text-fg"><span class="sr-only">Step {step} of {STEPS.length}{': '}</span>Choose a Backup</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            The newest complete backup is chosen. PostgreSQL comes back to the end of its archive when you recover from the
            newest one, and to the time of the backup otherwise.
          </p>
        </div>
        {#if runs.length === 0}
          <Empty title="No backups here" description="The bucket and folder hold no backups of a database host. Check the S3 settings." iconName="database" />
        {:else}
          <fieldset class="flex min-w-0 flex-col gap-2">
            <legend class="sr-only">Backup</legend>
            {#each runs as r (r.run)}
              {@const look = backupStateView(r.status ?? 'Status unknown')}
              <label class="{choiceCard} {r.files ? '' : 'cursor-not-allowed!'}">
                <span class={choiceChosen} aria-hidden="true"></span>
                <span class={choiceFocus} aria-hidden="true"></span>
                <span class="relative flex size-[18px] shrink-0 {r.files ? '' : 'opacity-60'}">
                  <input
                    type="radio"
                    name="run"
                    value={r.run}
                    bind:group={run}
                    disabled={!r.files}
                    class={choiceRadio}
                    aria-describedby={r.files ? undefined : `no-files-${r.run}`}
                  />
                  <span class={choiceDot}></span>
                </span>
                <span class="{choiceGlyph} {r.files ? '' : 'opacity-60'}"><Reicon name="database" class="size-4" /></span>
                <span class="min-w-0 grow">
                  <span class="flex flex-wrap items-center gap-x-2 gap-y-0.5 {r.files ? '' : 'opacity-60'}">
                    <span class="text-[13px] font-semibold text-black dark:text-fg">{when(r)}</span>
                    {#if r.latest}
                      <span class="rounded-full bg-neutral-100 px-2 py-0.5 text-[11px] font-medium text-neutral-700 dark:bg-white/[0.08] dark:text-fg">Newest</span>
                    {/if}
                  </span>
                  <span class="mt-0.5 flex flex-wrap items-center gap-x-3 text-[11px] text-neutral-600 dark:text-fg-dim">
                    <span class="inline-flex items-center gap-1"><Reicon name={look.icon} class="size-3 {look.tone}" />{look.label}</span>
                    <span class="font-mono">{r.run}</span>
                  </span>
                  {#if !r.files}
                    <span id="no-files-{r.run}" class="mt-1 block text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
                      This backup has no keys, certificates and settings: a recovery cannot start from it.
                    </span>
                  {/if}
                </span>
              </label>
            {/each}
          </fieldset>
        {/if}
        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <button type="button" class="button" onclick={() => { step = 3; focusOn('s3-title'); }}>Back</button>
          <button type="button" class="button button-highlighted" disabled={!chosenRun} onclick={() => { step = 5; focusOn('review-title'); }}>Continue</button>
        </div>
      </section>
    {:else if step === 5 && chosen && chosenRun}
      <section aria-labelledby="review-title" class="flex flex-col gap-4">
        <div>
          <h2 id="review-title" tabindex="-1" class="text-[15px]! font-semibold! text-black outline-none dark:text-fg"><span class="sr-only">Step {step} of {STEPS.length}{': '}</span>Review</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            {label(chosen)} becomes the database host of the backup from {when(chosenRun)}. It takes a while, longer the more
            data there is.
          </p>
        </div>
        <ol class="flex flex-col gap-2">
          {#each [
            shared
              ? ['Prepare the server', 'Only what the databases need: the agent\'s directories, the port guard for their ports, and the tools it lacks. Coolify, its proxy and its applications stay as they are, and Docker is not restarted.']
              : ['Check and harden the server', 'As for a new database host: the firewall, SSH, and the system settings.'],
            ['Bring back the keys and settings', "The lost host's certificates, accounts, keys and settings, with the S3 settings you entered."],
            ['Start the databases', 'MySQL and Redis start, and PostgreSQL starts from its own backup.'],
            ['Restore the data', 'MySQL with its accounts, the PostgreSQL databases, and every Redis, from this backup.'],
            ['Back up and watch again', 'The backups, the health checks and the maintenance window start on this server.'],
          ] as [title, text], i (title)}
            <li class="flex gap-3 rounded-xl border border-neutral-200 bg-white px-4 py-3 dark:border-white/[0.08] dark:bg-white/[0.03]">
              <span class="flex size-6 shrink-0 items-center justify-center rounded-full bg-neutral-100 text-[12px] font-semibold tabular-nums text-neutral-700 dark:bg-white/[0.08] dark:text-fg">{i + 1}</span>
              <div class="min-w-0">
                <p class="text-[13px] font-semibold text-black dark:text-fg">{title}</p>
                <p class="mt-0.5 text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">{text}</p>
              </div>
            </li>
          {/each}
        </ol>
        {#if shared}
          <Callout type="warning" title="The databases share this server with Coolify">
            The lost host's settings for the server itself (SSH, firewall, swap, time zone and the like) are not used here,
            and the databases are sized for the lost host's share of the memory, or half of it when the lost host had a
            server of its own. Memory for Databases (%) in Settings changes that afterwards. If this server fails, Coolify, its applications and the databases go down together, and a restore starts with
            reinstalling Coolify. The applications and the databases also compete for its memory, CPU and disk.
          </Callout>
        {/if}
        <Callout type="warning" title="Keep the lost server off">
          {label(chosen)} takes over the lost host's settings, including its public host name. Point that name at
          {shared ? "this server's public address" : (chosen.ip ?? label(chosen))} once the recovery has finished, and do
          not start the old server again: two hosts would back up into the same place.
        </Callout>
        <form class="flex flex-col gap-3 border-t border-neutral-200 pt-4 dark:border-white/[0.07]" onsubmit={(e) => { e.preventDefault(); recover(); }}>
          {#if !skipPassword}
            <div class="flex max-w-sm flex-col gap-1.5">
              <label for="recover-password" class="text-sm font-medium text-black dark:text-fg">Your Password</label>
              <input id="recover-password" type="password" class="input" autocomplete="current-password" bind:value={password} aria-describedby={passwordProblem ? 'password-problem' : undefined} aria-invalid={passwordProblem ? 'true' : undefined} />
              {#if passwordProblem}
                <p id="password-problem" role="alert" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
                  <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />
                  {passwordProblem}
                </p>
              {/if}
            </div>
          {/if}
          {#if recoverProblem}
            <p role="alert" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
              <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />
              {recoverProblem}
            </p>
          {/if}
          <div class="flex flex-wrap items-center justify-end gap-2">
            <button type="button" class="button" onclick={() => { step = 4; focusOn('choose-backup-title'); }}>Back</button>
            <button type="submit" class="button button-highlighted" disabled={recovering || (!skipPassword && !password)}>
              {recovering ? 'Starting…' : 'Recover Database Host'}
            </button>
          </div>
        </form>
      </section>
    {:else if step === 6 && chosen && recoverJob}
      <section aria-labelledby="recover-title" class="flex flex-col gap-4">
        <div>
          <h2 id="recover-title" tabindex="-1" class="truncate text-[15px]! font-semibold! text-black outline-none dark:text-fg" title={label(chosen)}><span class="sr-only">Step {step} of {STEPS.length}{': '}</span>Recover onto {label(chosen)}</h2>
          <p class="mt-1 text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
            The recovery runs on the server and keeps running if you leave this page. Its log stays in the server's Activity.
          </p>
        </div>
        <div class="rounded-xl border border-neutral-200 bg-white p-4 shadow-sm dark:border-white/[0.08] dark:bg-white/[0.05]">
          <DatabaseHostTask server={chosen.uuid} id={recoverJob.id} onupdate={recoverUpdate} />
        </div>
        {#if recoverState === 'succeeded'}
          <Callout type="success" title="{label(chosen)} is the database host now">
            Its databases are back. Point the public host name at this server, then check the Overview.
          </Callout>
        {:else if recoverState === 'failed'}
          <Callout type="danger" title="The recovery stopped">
            The log above says what went wrong. Fix it, then recover again: the recovery goes on from the same backup.
          </Callout>
        {/if}
        <div class="flex flex-wrap items-center justify-end gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.07]">
          <a href="/server/{chosen.uuid}/database-host/activity" use:link class="button">Show Activity</a>
          {#if recoverState === 'failed'}
            <button type="button" class="button button-highlighted" onclick={() => { step = 5; focusOn('review-title'); }}>Recover Again</button>
          {:else if recoverState === 'succeeded'}
            <a href="/server/{chosen.uuid}/database-host" use:link class="button button-highlighted">Go to Overview</a>
          {/if}
        </div>
      </section>
    {/if}
  </div>
{/if}
