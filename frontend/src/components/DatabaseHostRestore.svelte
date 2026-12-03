<script lang="ts">
  // coolify-rs's own (ADR 0016): the Restore page of a database host, in five steps. What: a database, a Redis, every
  // MySQL database, the whole PostgreSQL server, or everything, as the server lists them for the backup. From: a
  // backup (the newest at first), or a point in time within the restorable period, picked on its timeline or typed to
  // the second. Into: in place, or a copy with a
  // new name; every MySQL database may bring the projects' accounts back. Review: the server says what is replaced,
  // the safety copy, how long it may take and how to undo it. Confirm: the typed name and the password. The activity
  // sheet then follows the restore and offers "Restore Safety Copy" when it ends. The page starts at the first step it
  // has no answer for: the Backups page and a safety copy open it with the backup, and the part when there is one,
  // chosen. Every rule and every sentence of the review is the server's.
  import Callout from './Callout.svelte';
  import Checkbox from './Checkbox.svelte';
  import Empty from './Empty.svelte';
  import Reicon from './Reicon.svelte';
  import DatabaseHostTimePicker from './DatabaseHostTimePicker.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import DatabaseHostTaskSheet from './DatabaseHostTaskSheet.svelte';
  import { ApiError } from '../lib/api';
  import { session } from '../lib/session.svelte';
  import { focusAfterUpdate } from '../lib/focus';
  import { link, router } from '../lib/router.svelte';
  import {
    backupStateView,
    databaseHostsUi,
    localDateTime,
    repositoryTitle,
    restoreTitle,
    runTime,
    sentence,
    shortTime,
    sizeText,
    utcTime,
    type BackupDetail,
    type BackupsData,
    type Job,
    type Observed,
    type PitrData,
    type PitrWindow,
    type Restorable,
    type RestoreReview,
    type RestoreSpec,
  } from '../lib/databaseHosts.svelte';

  let { uuid }: { uuid: string } = $props();

  const STEPS = ['What', 'From', 'Into', 'Review', 'Confirm'] as const;
  const TITLES = ['What to Restore', 'Restore From', 'Restore Into', 'Review', 'Confirm'] as const;
  /** The step a field of the server's refusal belongs to. */
  const STEP_OF: Record<string, number> = { item: 1, run: 2, from: 2, until: 2, as: 3, with_accounts: 3, confirm: 5, password: 5 };

  // What the page was opened with.
  const opened = router.search;
  const asked = {
    item: router.query('item') ?? '',
    run: router.query('run') ?? '',
    from: router.query('from') ?? '',
    until: router.query('until') ?? '',
  };

  let read = $state<Observed<BackupsData> | null>(null);
  let pitr = $state<PitrData | null>(null);
  let detail = $state<{ backup: BackupDetail; restorable: Restorable[] } | null>(null);
  let problem = $state<string | null>(null);
  /** The reads besides the list that failed, and what they said. */
  let pitrError = $state('');
  let detailError = $state('');
  let loading = $state(false);

  // The answers.
  let item = $state(asked.item);
  let mode = $state<'backup' | 'time' | 'latest'>(asked.until === 'latest' ? 'latest' : asked.until ? 'time' : 'backup');
  /** `run|repository` of the backup the reader chose; until then the one the parts come from. */
  let chosen = $state(asked.run ? `${asked.run}|${asked.from || 'server'}` : '');
  let until = $state(asked.until && asked.until !== 'latest' ? asked.until : '');
  let into = $state<'replace' | 'copy'>('replace');
  let copyName = $state('');
  let withAccounts = $state(false);
  let rollForward = $state(false);
  let rollUntil = $state('');
  let step = $state(asked.item ? (asked.run || asked.until ? 3 : 2) : 1);

  /** The server's review, for the spec it was given. */
  let checked = $state<{ key: string; review: RestoreReview } | null>(null);
  let reviewing = $state(false);
  let refusal = $state<{ field: string; message: string } | null>(null);
  let typed = $state('');
  let password = $state('');
  let passwordError = $state('');
  let passwordInput: HTMLInputElement | undefined = $state();
  let starting = $state(false);
  let job = $state<Job | null>(null);
  const needsPassword = $derived(!session.info?.user.skip_password_confirmation);

  const said = (e: unknown) => (e instanceof Error ? e.message : String(e));

  async function load() {
    problem = null;
    pitrError = '';
    detailError = '';
    loading = true;
    try {
      const [b, p, d] = await Promise.all([
        databaseHostsUi.backups(uuid),
        databaseHostsUi.pitr(uuid).catch((e) => {
          pitrError = said(e);
          return null;
        }),
        databaseHostsUi.backup(uuid, asked.run || 'latest').catch((e) => {
          // No backup yet is not a failed read: step 1 says so.
          if (!(e instanceof ApiError && e.status === 404)) detailError = said(e);
          return null;
        }),
      ]);
      read = b;
      pitr = p?.data ?? null;
      detail = d;
    } catch (e) {
      problem = said(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    void uuid;
    load();
  });

  const admin = $derived(!!read?.admin);
  const live = $derived(!!read?.live);

  // The part, and what it allows.
  const database = $derived(/^managed-(mysql|postgresql)\/./.test(item) ? item.slice(item.indexOf('/') + 1) : '');
  const isMysqlDb = $derived(item.startsWith('managed-mysql/') && item !== 'managed-mysql/full');
  const isPgDb = $derived(item.startsWith('managed-postgresql/'));
  const isPgServer = $derived(item === 'managed-postgresql');
  const isMysqlServer = $derived(item === 'managed-mysql');
  const isRedis = $derived(item.startsWith('redis/'));
  const mysqlWindow = $derived<PitrWindow | null>(pitr?.mysql?.from && pitr.mysql.to ? (pitr.mysql as PitrWindow) : null);
  const pgWindows = $derived(pitr?.postgresql?.repos ?? []);
  const windows = $derived<PitrWindow[]>(isMysqlDb ? (mysqlWindow ? [mysqlWindow] : []) : isPgDb || isPgServer ? pgWindows : []);
  const canTime = $derived(windows.length > 0);
  const earliest = $derived(windows.map((w) => w.from).sort()[0] ?? '');
  const latest = $derived(windows.map((w) => w.to).sort().at(-1) ?? '');

  /** The parts the server says the backup holds, and the whole PostgreSQL server while it has a restorable period. */
  const parts = $derived.by(() => {
    const out = (detail?.restorable ?? []).map((r) => r.item);
    if (pgWindows.length && !out.includes('managed-postgresql')) {
      const at = out.indexOf('everything');
      out.splice(at < 0 ? out.length : at, 0, 'managed-postgresql');
    }
    if (asked.item && !out.includes(asked.item)) out.unshift(asked.item);
    return out;
  });
  const sizeOf = (part: string) => detail?.restorable.find((r) => r.item === part)?.size;

  /** One row per backup and place it is kept, newest first. */
  const backups = $derived.by(() => {
    const out: { key: string; run: string; status: string; repository: string }[] = [];
    for (const r of read?.data.repositories ?? []) {
      for (const x of r.runs) out.push({ key: `${x.run}|${r.repository}`, run: x.run, status: x.status, repository: r.repository });
    }
    return out.sort((a, b) => (a.run < b.run ? 1 : a.run > b.run ? -1 : a.repository.localeCompare(b.repository)));
  });
  /** The backup in effect: the one chosen, else the one whose parts step 1 lists, else the newest. */
  const chosenKey = $derived(chosen || (detail ? `${detail.backup.run}|${detail.backup.repository}` : (backups[0]?.key ?? '')));

  /** The choice in effect: a part keeps one it can have (the PostgreSQL server has no single backup, Redis no time). */
  const how = $derived<'backup' | 'time' | 'latest'>(mode === 'time' && canTime ? 'time' : isPgServer ? 'latest' : 'backup');
  /** A MySQL database restored from a backup can roll forward with the binary logs. */
  const canRoll = $derived(
    isMysqlDb && how === 'backup' && !!chosenKey && !!mysqlWindow && backups.find((b) => b.key === chosenKey)?.status !== 'safety',
  );
  const rollTo = $derived(rollUntil || mysqlWindow?.to || '');

  // Times: the server's are UTC `YYYY-MM-DD HH:MM:SS`; the field shows the reader's own time.
  const pad = (n: number) => String(n).padStart(2, '0');
  function toUtcText(local: string): string {
    const d = new Date(local);
    if (Number.isNaN(d.getTime())) return '';
    return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`;
  }
  function toLocalInput(utc: string): string {
    const d = utcTime(utc);
    if (!d) return '';
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  }
  const windowText = (w: PitrWindow) => {
    const f = utcTime(w.from);
    const t = utcTime(w.to);
    return `${repositoryTitle(w.repo)}: ${f ? localDateTime(f.toISOString()) : w.from} to ${t ? localDateTime(t.toISOString()) : w.to}`;
  };

  /** The point in time: the one chosen, or the end of the newest period. */
  const when = $derived(until || latest);

  const spec = $derived.by((): RestoreSpec => {
    const s: RestoreSpec = { item };
    if (how === 'backup' && chosenKey) {
      const [run, from] = chosenKey.split('|');
      s.run = run;
      s.from = from;
    }
    if (how === 'time' && when) s.until = when;
    if (canRoll && rollForward && rollTo) s.until = rollTo;
    if (how === 'latest') s.until = 'latest';
    if (database && into === 'copy' && copyName.trim()) s.as = copyName.trim();
    if (isMysqlServer && withAccounts) s.with_accounts = true;
    return s;
  });

  /** Why the step's Continue is not available yet. */
  const missing = $derived.by(() => {
    if (step === 1 && !item) return 'Choose what to restore.';
    if (step === 2 && how === 'backup' && !chosenKey) return 'Choose a backup.';
    if (step === 2 && how === 'time' && !when) return 'Choose the point in time.';
    if (step === 3 && database && into === 'copy' && !copyName.trim()) return 'Name the copy.';
    if (step === 3 && canRoll && rollForward && !rollTo) return 'Choose the point in time.';
    return '';
  });

  // A review answers one spec: anything that changes the spec asks for a new one.
  const specKey = $derived(JSON.stringify(spec));
  const review = $derived(checked && checked.key === specKey ? checked.review : null);

  /** What the confirmation is: the name of a database or Redis, or a phrase for more than one. */
  const confirmWhat = $derived(database || isRedis ? 'the name' : 'the phrase');
  const descriptions = $derived([
    'A database, a Redis, every MySQL database, the whole PostgreSQL server, or everything.',
    'A backup, or a moment within the restorable period.',
    'In place, or beside the original under a new name.',
    'What the restore changes, and how to undo it.',
    `Type ${confirmWhat}${needsPassword ? ', then enter your password' : ' to confirm'}.`,
  ]);

  /** The step a refused field is answered on; a roll forward's time is chosen with the copy. */
  const stepOf = (field: string | undefined) => (field === 'until' && canRoll && rollForward ? 3 : field ? STEP_OF[field] : undefined);

  let heading: HTMLElement | undefined = $state();
  function go(n: number) {
    step = n;
    refusal = refusal && stepOf(refusal.field) === n ? refusal : null;
    focusAfterUpdate(heading ?? null);
    if (n === 4) check();
  }

  async function check() {
    reviewing = true;
    refusal = null;
    const key = specKey;
    try {
      checked = { key, review: await databaseHostsUi.restoreCheck(uuid, spec) };
      typed = '';
    } catch (e) {
      const field = e instanceof ApiError ? Object.keys(e.errors ?? {})[0] : undefined;
      refusal = { field: field ?? '', message: said(e) };
      const at = stepOf(field);
      if (at && at < 4) step = at;
      focusAfterUpdate(heading ?? null);
    } finally {
      reviewing = false;
    }
  }

  async function start() {
    if (!review) return;
    starting = true;
    passwordError = '';
    refusal = null;
    try {
      const r = await databaseHostsUi.restoreStart(uuid, spec, typed, password);
      job = r.job;
    } catch (e) {
      if (e instanceof ApiError && e.field('password')) {
        passwordError = e.field('password') ?? '';
        password = '';
        focusAfterUpdate(passwordInput ?? null);
      } else {
        const field = e instanceof ApiError ? Object.keys(e.errors ?? {})[0] : undefined;
        refusal = { field: field ?? '', message: said(e) };
        const at = stepOf(field);
        if (at && at < 5) step = at;
        focusAfterUpdate(heading ?? null);
      }
    } finally {
      starting = false;
    }
  }

  const backupsHref = $derived(`/server/${encodeURIComponent(uuid)}/database-host/backups`);
  const partHint = (p: string): string => {
    if (p === 'everything') return 'For a server that lost its data: MySQL with the accounts, the PostgreSQL databases that are missing, and every Redis';
    if (p === 'managed-postgresql') return 'Every PostgreSQL project, from the physical backups and the WAL archive';
    if (p === 'managed-mysql') return 'Every MySQL database of the backup; the others stay';
    const size = sizeOf(p);
    return size != null ? sizeText(size) : '';
  };
  const selectedCard = 'border-coollabs bg-coollabs/[0.04] dark:border-brand-light dark:bg-white/[0.04]';
  const focusRing = 'has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-coollabs dark:has-[:focus-visible]:outline-brand-light';
</script>

<div class="flex flex-col gap-6">
  {#if problem && !read}
    <div role="alert" class="flex flex-col gap-3">
      <Callout type="danger" title="The backups could not be read">{problem}</Callout>
      <button type="button" class="button w-fit" onclick={load} disabled={loading}>Try Again</button>
    </div>
  {:else if !read}
    <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the backups…</p>
  {:else if !admin}
    <Callout type="warning" title="Owners and admins restore">Only team owners and admins can restore the databases of this host.</Callout>
  {:else}
    {#if problem}
      <div role="alert"><Callout type="danger" title="The backups could not be read again">{problem}</Callout></div>
    {/if}
    {#if !live}
      <div class="flex flex-col gap-3">
        <Callout type="warning" title="Not live">
          coolify-rs cannot reach the server{sentence(read.error)} A restore needs the server.
        </Callout>
        <button type="button" class="button w-fit" onclick={load} disabled={loading}>{loading ? 'Trying…' : 'Try Again'}</button>
      </div>
    {:else if pitrError || detailError}
      <div class="flex flex-col gap-3">
        <Callout type="warning" title="Part of the backups could not be read">
          {#if detailError}The parts of the backup: {detailError}{/if}
          {#if detailError && pitrError}<br />{/if}
          {#if pitrError}The restorable period: {pitrError}{/if}
        </Callout>
        <button type="button" class="button w-fit" onclick={load} disabled={loading}>{loading ? 'Trying…' : 'Try Again'}</button>
      </div>
    {/if}

    <nav aria-label="Restore steps">
      <ol class="flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px]">
        {#each STEPS as name, i (name)}
          {@const n = i + 1}
          <li class="flex items-center gap-2">
            {#if n < step}
              <button
                type="button"
                class="inline-flex items-center gap-1.5 rounded-md px-1.5 py-1 text-neutral-700 hover:bg-neutral-100 focus-visible:outline-2 focus-visible:outline-coollabs dark:text-fg-dim dark:hover:bg-white/[0.06] dark:focus-visible:outline-brand-light"
                onclick={() => go(n)}
              >
                <Reicon name="check-circle" class="size-3.5 text-emerald-600 dark:text-emerald-400" />
                {n}. {name}<span class="sr-only">, done</span>
              </button>
            {:else}
              <span
                class="inline-flex items-center gap-1.5 px-1.5 py-1 {n === step ? 'font-semibold text-black dark:text-fg' : 'text-neutral-500 dark:text-fg-faint'}"
                aria-current={n === step ? 'step' : undefined}
              >
                {n}. {name}
              </span>
            {/if}
            {#if n < STEPS.length}<Reicon name="chevron-down" class="size-3 -rotate-90 text-neutral-400 dark:text-fg-faint" />{/if}
          </li>
        {/each}
      </ol>
    </nav>

    {#if refusal}
      <div role="alert"><Callout type="danger" title="This restore cannot start">{refusal.message}</Callout></div>
    {/if}

    <SettingsSection title={TITLES[step - 1]} description={descriptions[step - 1]}>
      <h4 bind:this={heading} tabindex="-1" class="mb-4 text-[12px] font-medium text-neutral-600 outline-none dark:text-fg-dim">
        Step {step} of {STEPS.length}<span class="sr-only">: {TITLES[step - 1]}</span>
      </h4>

      {#if step === 1}
        {#if parts.length === 0}
          <Empty
            size="sm"
            iconName="time-back"
            title={backups.length === 0 ? 'No backup yet' : 'Nothing to list'}
            description={backups.length === 0
              ? 'There is no backup to restore from yet.'
              : !live
                ? 'The parts of a backup are read from the server, and it cannot be reached now.'
                : detailError
                  ? 'The parts of the backup could not be read.'
                  : 'The backup holds no database or Redis to restore.'}
          >
            {#snippet contents()}
              <a href={backupsHref} use:link class="button">Go to Backups</a>
            {/snippet}
          </Empty>
        {:else}
          <fieldset>
            <legend class="sr-only">What to restore</legend>
            <div class="flex flex-col gap-2">
              {#each parts as p (p)}
                <label
                  class="flex min-h-11 cursor-pointer items-center gap-3 rounded-xl border px-4 py-2.5 transition-colors {focusRing} {item === p
                    ? selectedCard
                    : 'border-neutral-200 hover:bg-neutral-50 dark:border-white/[0.08] dark:hover:bg-white/[0.03]'}"
                >
                  <input type="radio" name="restore-item" value={p} bind:group={item} class="size-4 shrink-0 accent-coollabs" />
                  <span class="flex min-w-0 flex-1 flex-col">
                    <span class="text-[13px] font-medium text-black [overflow-wrap:anywhere] dark:text-fg">{restoreTitle(p)}</span>
                    {#if partHint(p)}<span class="text-[12px] text-neutral-600 dark:text-fg-dim">{partHint(p)}</span>{/if}
                  </span>
                </label>
              {/each}
            </div>
          </fieldset>
          {#if detail}
            <p class="mt-3 text-[12px] text-neutral-600 dark:text-fg-dim">
              The parts of the backup of {shortTime(runTime(detail.backup.run)) || detail.backup.run}. A part that is only in an older
              backup is restored from there: open that backup on the <a href={backupsHref} use:link class="underline">Backups page</a> and
              choose Restore beside it.
            </p>
          {/if}
        {/if}
      {:else if step === 2}
        <fieldset class="flex flex-col gap-4">
          <legend class="sr-only">Restore from</legend>
          {#if !isPgServer}
            <label class="flex items-start gap-3">
              <input type="radio" name="restore-mode" value="backup" checked={how === 'backup'} onchange={() => (mode = 'backup')} class="mt-0.5 size-4 shrink-0 accent-coollabs" />
              <span class="flex flex-col">
                <span class="text-[13px] font-medium text-black dark:text-fg">A backup</span>
                <span class="text-[12px] text-neutral-600 dark:text-fg-dim">The state at the moment the backup was taken.</span>
              </span>
            </label>
            {#if how === 'backup'}
              <fieldset class="ml-7">
                <legend class="sr-only">Backup</legend>
                <div class="max-h-80 overflow-y-auto rounded-xl border border-neutral-200 dark:border-white/[0.08]">
                  {#each backups as b (b.key)}
                    {@const v = backupStateView(b.status)}
                    {@const t = runTime(b.run)}
                    <label class="flex min-h-11 cursor-pointer items-center gap-3 border-b border-neutral-200 px-4 py-2 last:border-b-0 dark:border-white/[0.07]">
                      <input
                        type="radio"
                        name="restore-run"
                        value={b.key}
                        checked={chosenKey === b.key}
                        onchange={() => (chosen = b.key)}
                        class="size-4 shrink-0 accent-coollabs"
                      />
                      <span class="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-0.5 text-[13px]">
                        <span class="text-black dark:text-fg" title={t ? localDateTime(t.toISOString()) : b.run}>{shortTime(t) || b.run}</span>
                        <span class="inline-flex items-center gap-1 text-[12px] text-neutral-600 dark:text-fg-dim">
                          <Reicon name={v.icon} class="size-3.5 {v.tone}" />{v.label}
                        </span>
                        <span class="text-[12px] text-neutral-600 dark:text-fg-dim">{repositoryTitle(b.repository)}</span>
                      </span>
                    </label>
                  {:else}
                    <p class="px-4 py-3 text-[13px] text-neutral-600 dark:text-fg-dim">There is no backup yet.</p>
                  {/each}
                </div>
              </fieldset>
            {/if}
          {/if}

          <label class="flex items-start gap-3 {canTime ? '' : 'opacity-55'}">
            <input
              type="radio"
              name="restore-mode"
              value="time"
              checked={how === 'time'}
              onchange={() => (mode = 'time')}
              disabled={!canTime}
              class="mt-0.5 size-4 shrink-0 accent-coollabs"
            />
            <span class="flex flex-col">
              <span class="text-[13px] font-medium text-black dark:text-fg">A point in time</span>
              <span class="text-[12px] text-neutral-600 dark:text-fg-dim">
                {#if canTime}
                  Any second within the restorable period.
                {:else if isRedis}
                  Redis restores to the moment of a backup only.
                {:else if item === 'everything' || isMysqlServer}
                  A point in time is for one database, or the whole PostgreSQL server.
                {:else if pitrError}
                  The restorable period could not be read.
                {:else}
                  There is no restorable period for this engine yet.
                {/if}
              </span>
            </span>
          </label>
          {#if how === 'time'}
            <div class="ml-7 flex flex-col gap-2">
              <DatabaseHostTimePicker {windows} value={when} onpick={(t) => (until = t)} />
              <label for="restore-until" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">Point in time (your time zone)</label>
              <input
                id="restore-until"
                type="datetime-local"
                step="1"
                class="input w-full max-w-xs"
                value={toLocalInput(when)}
                min={toLocalInput(earliest) || undefined}
                max={toLocalInput(latest) || undefined}
                oninput={(e) => (until = toUtcText(e.currentTarget.value))}
                aria-describedby="restore-until-help restore-until-gap"
              />
              <p id="restore-until-help" class="text-[12px] text-neutral-600 dark:text-fg-dim">
                {#if when}<span class="font-mono">{when} UTC</span>. {/if}Restorable:
                {#each windows as w, i (w.repo)}{i ? '; ' : ' '}{windowText(w)}{/each}.
              </p>
            </div>
          {/if}

          {#if isPgServer}
            <label class="flex items-start gap-3">
              <input type="radio" name="restore-mode" value="latest" checked={how === 'latest'} onchange={() => (mode = 'latest')} class="mt-0.5 size-4 shrink-0 accent-coollabs" />
              <span class="flex flex-col">
                <span class="text-[13px] font-medium text-black dark:text-fg">The newest state</span>
                <span class="text-[12px] text-neutral-600 dark:text-fg-dim">Everything the WAL archive holds, up to its end.</span>
              </span>
            </label>
          {/if}
        </fieldset>
      {:else if step === 3}
        {#if database}
          <fieldset class="flex flex-col gap-3">
            <legend class="sr-only">Restore into</legend>
            <label class="flex items-start gap-3">
              <input type="radio" name="restore-into" value="replace" bind:group={into} class="mt-0.5 size-4 shrink-0 accent-coollabs" />
              <span class="flex min-w-0 flex-col">
                <span class="text-[13px] font-medium text-black [overflow-wrap:anywhere] dark:text-fg">Replace {database}</span>
                <span class="text-[12px] text-neutral-600 dark:text-fg-dim">If it exists, its present state is kept in a safety copy first.</span>
              </span>
            </label>
            <label class="flex items-start gap-3">
              <input type="radio" name="restore-into" value="copy" bind:group={into} class="mt-0.5 size-4 shrink-0 accent-coollabs" />
              <span class="flex min-w-0 flex-col">
                <span class="text-[13px] font-medium text-black dark:text-fg">A copy with a new name</span>
                <span class="text-[12px] text-neutral-600 [overflow-wrap:anywhere] dark:text-fg-dim">{database} stays as it is; compare, then move what you need.</span>
              </span>
            </label>
            {#if into === 'copy'}
              <div class="ml-7 flex flex-col gap-1.5">
                <label for="restore-as" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">Name of the copy</label>
                <input
                  id="restore-as"
                  type="text"
                  class="input w-full max-w-xs font-mono"
                  placeholder="{database}_copy"
                  bind:value={copyName}
                  autocomplete="off"
                  spellcheck="false"
                  aria-invalid={refusal?.field === 'as' ? 'true' : undefined}
                  aria-describedby={refusal?.field === 'as' ? 'restore-as-error' : undefined}
                  onkeydown={(e) => {
                    if (e.key === 'Enter' && !missing && live) {
                      e.preventDefault();
                      go(step + 1);
                    }
                  }}
                />
                {#if refusal?.field === 'as'}
                  <p id="restore-as-error" class="text-[12px] text-red-600 [overflow-wrap:anywhere] dark:text-red-400">{refusal.message}</p>
                {/if}
              </div>
            {/if}
          </fieldset>
          {#if canRoll && mysqlWindow}
            <div class="mt-5 flex flex-col gap-2 border-t border-neutral-200 pt-4 dark:border-white/[0.08]">
              <Checkbox id="restore-roll" label="Roll forward to a point in time" describedby="restore-roll-what" bind:checked={rollForward} />
              <p id="restore-roll-what" class="px-2.5 text-[12px] text-neutral-600 dark:text-fg-dim">
                After the backup, the binary logs replay every change up to the moment you choose.
              </p>
              {#if rollForward}
                <div class="ml-7 flex flex-col gap-1.5">
                  <label for="restore-roll-until" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">Roll forward to (your time zone)</label>
                  <input
                    id="restore-roll-until"
                    type="datetime-local"
                    step="1"
                    class="input w-full max-w-xs"
                    value={toLocalInput(rollTo)}
                    min={toLocalInput(mysqlWindow.from) || undefined}
                    max={toLocalInput(mysqlWindow.to) || undefined}
                    oninput={(e) => (rollUntil = toUtcText(e.currentTarget.value))}
                    aria-describedby="restore-roll-help"
                  />
                  <p id="restore-roll-help" class="text-[12px] text-neutral-600 dark:text-fg-dim">
                    {#if rollTo}<span class="font-mono">{rollTo} UTC</span>. {/if}Restorable: {windowText(mysqlWindow)}.
                  </p>
                </div>
              {/if}
            </div>
          {/if}
        {:else if isMysqlServer}
          <p class="mb-2 text-[13px] text-neutral-700 dark:text-fg-dim">Every MySQL database of the backup is replaced in place; databases that are not in the backup stay.</p>
          <Checkbox id="restore-accounts" label="Also restore the projects' accounts" describedby="restore-accounts-what" bind:checked={withAccounts} />
          <p id="restore-accounts-what" class="px-2.5 text-[12px] text-neutral-600 dark:text-fg-dim">
            The accounts get the passwords they had at the time of the backup. Applications that use a newer password cannot connect
            until it is set again.
          </p>
        {:else if isPgServer}
          <p class="text-[13px] text-neutral-700 dark:text-fg-dim">The whole PostgreSQL server is set back in place. The present data directory is kept aside on the server.</p>
        {:else if isRedis}
          <p class="text-[13px] text-neutral-700 dark:text-fg-dim">The Redis's data is replaced in place. It stops while the data is swapped.</p>
        {:else}
          <p class="text-[13px] text-neutral-700 dark:text-fg-dim">
            Every MySQL database of the backup is replaced, and the projects' accounts get their passwords from the backup. PostgreSQL
            databases that exist now stay as they are; those that are missing are restored. Every Redis of the backup is replaced. This
            is for a server that lost its data: stop the applications first.
          </p>
        {/if}
      {:else if step === 4}
        <div aria-live="polite">
          {#if reviewing}
            <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Asking the server…</p>
          {:else if review}
            <dl class="flex flex-col gap-4 text-[13px]">
              <div>
                <dt class="text-[12px] font-medium text-neutral-600 dark:text-fg-dim">What Changes</dt>
                <dd class="mt-1 text-black [overflow-wrap:anywhere] dark:text-fg">{review.review.changes}</dd>
              </div>
              <div>
                <dt class="text-[12px] font-medium text-neutral-600 dark:text-fg-dim">Safety Copy</dt>
                <dd class="mt-1 text-black [overflow-wrap:anywhere] dark:text-fg">{review.review.safety}</dd>
              </div>
              <div>
                <dt class="text-[12px] font-medium text-neutral-600 dark:text-fg-dim">How Long It May Take</dt>
                <dd class="mt-1 text-black [overflow-wrap:anywhere] dark:text-fg">{review.review.duration}</dd>
              </div>
              <div>
                <dt class="text-[12px] font-medium text-neutral-600 dark:text-fg-dim">How to Undo It</dt>
                <dd class="mt-1 text-black [overflow-wrap:anywhere] dark:text-fg">{review.review.undo}</dd>
              </div>
            </dl>
          {:else}
            <button type="button" class="button" onclick={check} disabled={!live}>Review Again</button>
          {/if}
        </div>
      {:else if review}
        <form
          class="flex flex-col gap-4"
          onsubmit={(e) => {
            e.preventDefault();
            start();
          }}
        >
          <Callout type="danger" title="Restore"><span class="[overflow-wrap:anywhere]">{review.review.changes}</span></Callout>
          <div class="flex flex-col gap-1.5">
            <label for="restore-confirm" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">
              Type <span class="font-mono font-semibold text-black [overflow-wrap:anywhere] dark:text-fg">{review.confirmation}</span> to confirm
            </label>
            <input id="restore-confirm" type="text" class="input w-full max-w-sm font-mono" bind:value={typed} autocomplete="off" spellcheck="false" />
          </div>
          {#if needsPassword}
            <input type="text" name="username" autocomplete="username" value={session.info?.user.email ?? ''} hidden />
            <div class="flex flex-col gap-1.5">
              <label for="restore-password" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">Your Password</label>
              <input
                bind:this={passwordInput}
                id="restore-password"
                type="password"
                class="input w-full max-w-sm"
                bind:value={password}
                autocomplete="current-password"
                aria-invalid={passwordError ? 'true' : undefined}
                aria-describedby={passwordError ? 'restore-password-error' : undefined}
              />
              {#if passwordError}<p id="restore-password-error" role="alert" class="text-[12px] text-red-600 dark:text-red-400">{passwordError}</p>{/if}
            </div>
          {/if}
          <div>
            <button
              type="submit"
              class="button button-error"
              disabled={!live || starting || typed !== review.confirmation || (needsPassword && !password)}
            >
              {starting ? 'Starting…' : 'Restore'}
            </button>
          </div>
        </form>
      {/if}

      {#if step < 5}
        <div class="mt-6 flex flex-wrap items-center gap-3 border-t border-neutral-200 pt-4 dark:border-white/[0.08]">
          {#if step > 1}<button type="button" class="button" onclick={() => go(step - 1)}>Back</button>{/if}
          <button
            type="button"
            class="button button-highlighted"
            disabled={!!missing || !live || (step === 4 && (!review || reviewing))}
            aria-describedby={missing ? 'dbh-restore-missing' : undefined}
            onclick={() => go(step + 1)}
          >
            Continue
          </button>
          {#if missing}<span id="dbh-restore-missing" class="text-[12px] text-neutral-600 dark:text-fg-dim">{missing}</span>{/if}
        </div>
      {:else}
        <div class="mt-6 border-t border-neutral-200 pt-4 dark:border-white/[0.08]">
          <button type="button" class="button" onclick={() => go(4)}>Back</button>
        </div>
      {/if}
    </SettingsSection>
  {/if}
</div>

{#if job}
  <DatabaseHostTaskSheet
    server={uuid}
    {job}
    done={isPgServer
      ? 'The restore finished. The data directory from before is kept on the server for a week.'
      : 'The restore finished.'}
    onclose={() => {
      job = null;
      // "Restore Safety Copy" has already moved on; otherwise the task goes on in Activity.
      if (router.search === opened) router.go(`/server/${encodeURIComponent(uuid)}/database-host/activity`);
    }}
  />
{/if}
