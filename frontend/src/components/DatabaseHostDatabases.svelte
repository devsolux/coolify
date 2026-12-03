<script lang="ts">
  // coolify-rs's own (ADR 0016): the Databases page of a database host. One row per project and engine, with its
  // state, size and who may reach it; "Show All Databases" adds every database of the server and the project it
  // belongs to. Owners and admins create projects, read the connection details (audited, never cached), run the
  // test suite, give a project a new password and delete it; a project's Redis gets its own memory limit and outside
  // access. A MySQL or PostgreSQL database exports to a file to download, and imports a dump after a safety copy. A
  // delete keeps a safety copy of whatever goes. Every member downloads the CA certificate that clients verify the
  // server with. Every value is the agent's.
  import Callout from './Callout.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import Dropdown from './Dropdown.svelte';
  import Empty from './Empty.svelte';
  import Reicon from './Reicon.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import DatabaseHostState from './DatabaseHostState.svelte';
  import DatabaseHostTaskSheet from './DatabaseHostTaskSheet.svelte';
  import DatabaseHostNewProject from './DatabaseHostNewProject.svelte';
  import DatabaseHostConnection from './DatabaseHostConnection.svelte';
  import DatabaseHostRedisMemory from './DatabaseHostRedisMemory.svelte';
  import DatabaseHostRedisAccess from './DatabaseHostRedisAccess.svelte';
  import DatabaseHostImport from './DatabaseHostImport.svelte';
  import Modal from './Modal.svelte';
  import { ApiError } from '../lib/api';
  import { diffForHumans } from '../lib/format';
  import { session } from '../lib/session.svelte';
  import { focusAfterUpdate } from '../lib/focus';
  import { link } from '../lib/router.svelte';
  import {
    caHref,
    containerStateView,
    databaseHostsUi,
    downloadFile,
    engineTitle,
    sentence,
    sizeText,
    type DatabaseRow,
    type DatabasesData,
    type Job,
    type Observed,
  } from '../lib/databaseHosts.svelte';

  let { uuid }: { uuid: string } = $props();

  let read = $state<Observed<DatabasesData> | null>(null);
  let problem = $state<string | null>(null);
  let all = $state(false);

  // Only the newest request counts: a toggle while a read is under way makes the older answer stale.
  let seq = 0;
  async function load() {
    const mine = ++seq;
    try {
      const r = await databaseHostsUi.databases(uuid, all);
      if (mine !== seq) return;
      read = r;
      problem = null;
    } catch (e) {
      if (mine !== seq) return;
      problem = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    void uuid;
    void all;
    load();
  });

  const d = $derived(read?.data ?? null);
  const can = $derived(!!read?.admin && !!read?.live);
  const settingsHref = $derived(`/server/${encodeURIComponent(uuid)}/database-host/settings`);
  /** A container that answers: healthy, or running without a health check. */
  const working = (state: string) => state === 'healthy' || state === 'none';
  const stateWord = (state: string) => containerStateView(state).label.toLowerCase();
  const unhealthy = $derived(d?.engines.filter((e) => e.enabled && !working(e.state)) ?? []);
  // The list of every database is ready once it belongs to this answer.
  const allReady = $derived(!!d && Array.isArray(d.all));

  // The sheets, and the task one of them started.
  let opener: HTMLElement | null = null;
  let creating = $state(false);
  let showing = $state<DatabaseRow | null>(null);
  let renewing = $state<DatabaseRow | null>(null);
  let resizing = $state<DatabaseRow | null>(null);
  let opening = $state<DatabaseRow | null>(null);
  let deleting = $state<DatabaseRow | null>(null);
  let importing = $state<DatabaseRow | null>(null);
  /** A project with databases of its own prefix: which one to export. */
  let choosing = $state<{ row: DatabaseRow; database: string; error: string } | null>(null);
  let starting = $state(false);
  let job = $state<Job | null>(null);
  let jobDone = $state('');
  let actionProblem = $state<{ title: string; message: string } | null>(null);

  let fetchingCa = $state(false);
  async function downloadCa() {
    if (fetchingCa) return;
    actionProblem = null;
    fetchingCa = true;
    try {
      await downloadFile(caHref(uuid), 'coolify-dbhost-ca.pem');
    } catch (err) {
      actionProblem = { title: 'The CA certificate could not be downloaded', message: err instanceof Error ? err.message : String(err) };
    } finally {
      fetchingCa = false;
    }
  }
  const busy = $derived(!!job || starting);

  function remember(e: Event) {
    opener = (e.currentTarget as HTMLElement | null) ?? null;
  }

  /** The "…" button of the row a menu item belongs to: focus goes back to it when the menu closes. */
  function menuButton(e: Event): HTMLElement | null {
    return (e.currentTarget as HTMLElement).closest('[data-row-actions]')?.querySelector<HTMLElement>('[aria-haspopup="menu"]') ?? null;
  }

  function openNew(e: MouseEvent) {
    remember(e);
    creating = true;
  }

  function started(j: Job, done: string) {
    actionProblem = null;
    job = j;
    jobDone = done;
  }

  async function test(row: DatabaseRow) {
    if (busy) return;
    starting = true;
    try {
      const r = await databaseHostsUi.databaseTest(uuid, row.project, row.engine);
      started(r.job, `The account of ${row.project} can do what it should on ${engineTitle(row.engine)}, and nothing else.`);
    } catch (err) {
      actionProblem = {
        title: `The test of ${row.project} could not start`,
        message: err instanceof Error ? err.message : String(err),
      };
      focusAfterUpdate(opener);
    } finally {
      starting = false;
    }
  }

  async function exportDatabase(row: DatabaseRow, name: string) {
    if (busy) return;
    starting = true;
    try {
      const r = await databaseHostsUi.databaseExport(uuid, row.project, row.engine, name);
      choosing = null;
      started(r.job, `${name} is exported.`);
    } catch (err) {
      const field = err instanceof ApiError ? err.field('database') : undefined;
      if (choosing && field) {
        choosing.error = field;
      } else {
        choosing = null;
        actionProblem = { title: `The export of ${name} could not start`, message: err instanceof Error ? err.message : String(err) };
        focusAfterUpdate(opener);
      }
    } finally {
      starting = false;
    }
  }

  // A refusal throws: the confirmation dialog shows the server's message and stays open.
  async function renew(): Promise<void> {
    if (!renewing) return;
    const row = renewing;
    const r = await databaseHostsUi.databasePassword(uuid, row.project, row.engine, row.project);
    started(r.job, `${row.project} has a new password. Open Connection for it, and update the applications that use it.`);
  }

  // A wrong password keeps the dialog on its password step; any other refusal shows there as a toast.
  async function remove(password: string, selected: string[]): Promise<string | void> {
    if (!deleting) return;
    const row = deleting;
    const drop = row.engine !== 'mysql' || selected.includes('drop');
    try {
      const r = await databaseHostsUi.databaseDelete(uuid, row.project, row.engine, { confirm: row.project, password, drop });
      started(
        r.job,
        drop
          ? `${row.project} is gone from ${engineTitle(row.engine)}. A safety copy of its data is kept with the backups.`
          : `The account of ${row.project} is gone from MySQL. Its databases stay.`,
      );
    } catch (e) {
      const wrong = e instanceof ApiError ? e.field('password') : undefined;
      if (wrong) return wrong;
      throw e;
    }
  }

  /** What a delete removes, in the dialog's list. */
  function consequences(r: DatabaseRow): string[] {
    switch (r.engine) {
      case 'mysql':
        return [`Removes the MySQL account of ${r.project} and its rights.`];
      case 'postgresql':
        return [
          `Removes the PostgreSQL role and the database ${r.name} of ${r.project}.`,
          'A safety copy of the database is taken first and kept with the backups.',
        ];
      default:
        return [
          `Removes the Redis container ${r.name} of ${r.project} and its data.`,
          'A safety copy of its data is taken first and kept with the backups.',
        ];
    }
  }

  function closeSheet() {
    job = null;
    focusAfterUpdate(opener, () => document.querySelector<HTMLElement>('#dbh-databases h3'));
    opener = null;
  }

  const kindLabel: Record<string, string> = {
    project: 'Project',
    tenant: 'Tenant',
    copy: 'Copy',
    none: 'No project',
  };
</script>

{#snippet access(r: DatabaseRow)}
  {#if r.port}
    Port <span class="tabular-nums text-black dark:text-fg">{r.port}</span> from
    <span class="font-mono [overflow-wrap:anywhere]">{r.sources.join(', ')}</span>
  {:else}
    This server only
  {/if}
{/snippet}

{#snippet database(r: DatabaseRow, labelled = false)}
  <span class="font-mono text-black dark:text-fg">{r.name}</span>
  {#if r.engine === 'redis' && !labelled}
    <!-- A Redis has no database of its own: the name is its container's. -->
    <span class="block text-[12px] text-neutral-600 dark:text-fg-dim">Container</span>
  {/if}
  {#if r.prefix}
    <span class="block text-[12px] text-neutral-600 dark:text-fg-dim">
      and <span class="font-mono">{r.prefix}*</span>, {r.databases} {r.databases === 1 ? 'database' : 'databases'} in all
    </span>
  {/if}
{/snippet}

{#snippet size(r: DatabaseRow)}
  {sizeText(r.bytes)}{#if r.memory_mb}<span class="text-neutral-600 dark:text-fg-dim">{' '}of {r.memory_mb} MB</span>{/if}
{/snippet}

{#snippet rowActions(r: DatabaseRow)}
  {@const ok = working(r.state)}
  {@const where = `${r.project} on ${engineTitle(r.engine)}`}
  <div class="flex items-center justify-end gap-2" data-row-actions>
    <button type="button" class="button" aria-label="Connection of {where}" disabled={busy} onclick={(e) => { remember(e); showing = r; }}>
      Connection
    </button>
    <Dropdown role="menu" panelClass="w-56!">
      {#snippet trigger({ open })}
        <button type="button" class="icon-button" aria-haspopup="menu" aria-expanded={open} aria-label="More for {where}" disabled={busy}>
          <Reicon name="dots-horizontal" class="size-4" />
        </button>
      {/snippet}
      {#snippet children({ close })}
        <button
          type="button"
          role="menuitem"
          class="listbox-option"
          disabled={!ok}
          onclick={(e) => {
            opener = menuButton(e);
            close();
            test(r);
          }}
        >
          Test
        </button>
        <button
          type="button"
          role="menuitem"
          class="listbox-option"
          disabled={!ok}
          onclick={(e) => {
            opener = menuButton(e);
            close();
            renewing = r;
          }}
        >
          New Password
        </button>
        {#if r.engine === 'redis'}
          <button
            type="button"
            role="menuitem"
            class="listbox-option"
            onclick={(e) => {
              opener = menuButton(e);
              close();
              resizing = r;
            }}
          >
            Memory Limit
          </button>
          <button
            type="button"
            role="menuitem"
            class="listbox-option"
            onclick={(e) => {
              opener = menuButton(e);
              close();
              opening = r;
            }}
          >
            Outside Access
          </button>
        {:else}
          <div role="separator" class="my-1 border-t border-neutral-200 dark:border-white/[0.08]"></div>
          <button
            type="button"
            role="menuitem"
            class="listbox-option flex-col! items-start! whitespace-normal!"
            disabled={!ok}
            onclick={(e) => {
              opener = menuButton(e);
              close();
              if (r.prefix) choosing = { row: r, database: r.name, error: '' };
              else exportDatabase(r, r.name);
            }}
          >
            <span class="block">{r.prefix ? 'Export…' : 'Export'}</span>
            <span class="block text-[12px] leading-4 text-neutral-600 dark:text-fg-dim">A file to download</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="listbox-option flex-col! items-start! whitespace-normal!"
            disabled={!ok}
            onclick={(e) => {
              opener = menuButton(e);
              close();
              importing = r;
            }}
          >
            <span class="block">Import…</span>
            <span class="block text-[12px] leading-4 text-neutral-600 dark:text-fg-dim">From a dump, after a safety copy</span>
          </button>
          <div role="separator" class="my-1 border-t border-neutral-200 dark:border-white/[0.08]"></div>
          <!-- MySQL and PostgreSQL are one server each, so who may reach them is a setting of the host. -->
          <a href={settingsHref} use:link role="menuitem" class="listbox-option flex-col! items-start! whitespace-normal!" onclick={close}>
            <span class="block">Outside Access</span>
            <span class="block text-[12px] leading-4 text-neutral-600 dark:text-fg-dim">{engineTitle(r.engine)} allowed addresses, in Settings</span>
          </a>
        {/if}
        <div role="separator" class="my-1 border-t border-neutral-200 dark:border-white/[0.08]"></div>
        <button
          type="button"
          role="menuitem"
          class="listbox-option text-red-600! dark:text-red-400!"
          disabled={!ok && r.engine !== 'redis'}
          onclick={(e) => {
            opener = menuButton(e);
            close();
            deleting = r;
          }}
        >
          Delete
        </button>
        {#if !ok}
          <p class="px-3 py-2 text-[12px] leading-4 text-neutral-600 dark:text-fg-dim">
            {engineTitle(r.engine)} is {stateWord(r.state)}: Test, New Password{r.engine === 'redis' ? '' : ', Export, Import and Delete'} wait until it is healthy.
          </p>
        {/if}
      {/snippet}
    </Dropdown>
  </div>
{/snippet}

<div class="flex flex-col gap-6">
  {#if problem && !read}
    <div role="alert" class="flex flex-col gap-3">
      <Callout type="danger" title="The databases could not be read">{problem}</Callout>
      <button type="button" class="button w-fit" onclick={load}>Try Again</button>
    </div>
  {:else if !read || !d}
    <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading the server…</p>
  {:else}
    <div class="flex flex-col gap-3" aria-live="polite">
      {#if problem}
        <div role="alert" class="flex flex-col gap-3">
          <Callout type="danger" title="The list could not be refreshed">
            {problem} This is the list coolify-rs read before.
          </Callout>
          <button type="button" class="button w-fit" onclick={load}>Try Again</button>
        </div>
      {/if}
      {#if !read.live}
        <Callout type="warning" title="Not live">
          coolify-rs could not reach the server{sentence(read.error)} This is the list from {diffForHumans(read.observed_at)}.
        </Callout>
      {/if}
      {#each unhealthy as e (e.engine)}
        <Callout type="warning" title="{engineTitle(e.engine)} is {stateWord(e.state)}">
          Its databases cannot be read, tested or given new passwords until it is healthy again.
        </Callout>
      {/each}
      {#if actionProblem}
        <div role="alert"><Callout type="danger" title={actionProblem.title}>{actionProblem.message}</Callout></div>
      {/if}
    </div>

    <SettingsSection id="dbh-databases" title="Databases" description="The databases of your projects on this server.">
      {#snippet actions()}
        <button type="button" class="button" onclick={() => (all = !all)}>
          {all ? 'Show Projects Only' : 'Show All Databases'}
        </button>
        {#if d.available.length && read?.live}
          <!-- Every member may: clients need the CA to verify the server, and it is public material. The server is
               asked for it, so the button needs the server reachable. -->
          <!-- aria-disabled, not disabled, while it downloads: a disabled button would drop the focus. -->
          <button type="button" class="button aria-disabled:cursor-default aria-disabled:opacity-60" aria-disabled={fetchingCa} onclick={downloadCa}>
            <Reicon name="download" class="size-3.5" />
            {fetchingCa ? 'Downloading…' : 'Download CA Certificate'}
          </button>
        {/if}
        {#if can}
          <button type="button" class="button button-highlighted" disabled={busy || d.available.length === 0} onclick={openNew}>
            <Reicon name="plus" class="size-3.5" />
            New Project
          </button>
        {/if}
      {/snippet}
      {#if d.rows.length === 0}
        <Empty
          size="sm"
          iconName="database"
          title="No projects yet"
          description={d.available.length
            ? 'A project gets its own database and account on each engine you choose.'
            : 'Turn on an engine in Settings first.'}
        />
        {#if !d.available.length && can}
          <a href={settingsHref} use:link class="button mx-auto w-fit">Open Settings</a>
        {/if}
      {:else}
        <!-- Wide screens: a table; the Access column wraps, so the actions stay in view. -->
        <div class="hidden overflow-x-auto rounded-xl border border-neutral-200 md:block dark:border-white/[0.08]">
          <table class="w-full text-left text-[12px]">
            <thead class="border-b border-neutral-200 bg-neutral-50 text-[12px] dark:border-white/[0.08] dark:bg-white/[0.05]">
              <tr>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Project</th>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">State</th>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Database</th>
                <th scope="col" class="px-4! py-2.5! text-right! font-medium text-neutral-600! dark:text-fg-dim!">Size</th>
                <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Access</th>
                {#if can}<th scope="col" class="px-4! py-2.5!"><span class="sr-only">Actions</span></th>{/if}
              </tr>
            </thead>
            <tbody>
              {#each d.rows as r (`${r.project}/${r.engine}`)}
                <tr class="border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]">
                  <th scope="row" class="px-4! py-2.5! align-top text-black! dark:text-fg!">
                    <span class="block text-[13px] font-medium">{r.project}</span>
                    <span class="block text-[12px] font-normal text-neutral-600 dark:text-fg-dim">{engineTitle(r.engine)}</span>
                  </th>
                  <td class="px-4! py-2.5! align-top"><DatabaseHostState container={r.state} /></td>
                  <td class="px-4! py-2.5! align-top">{@render database(r)}</td>
                  <td class="px-4! py-2.5! text-right align-top tabular-nums text-black dark:text-fg">{@render size(r)}</td>
                  <td class="max-w-[13rem] px-4! py-2.5! align-top whitespace-normal! text-neutral-600 dark:text-fg-dim">{@render access(r)}</td>
                  {#if can}<td class="px-4! py-2.5! align-top">{@render rowActions(r)}</td>{/if}
                </tr>
              {/each}
            </tbody>
          </table>
        </div>

        <!-- Narrow screens: one card per project, every value labelled. -->
        <ul class="flex flex-col gap-3 md:hidden">
          {#each d.rows as r (`${r.project}/${r.engine}`)}
            <li class="rounded-xl border border-neutral-200 p-3 dark:border-white/[0.08]">
              <div class="flex items-start justify-between gap-3">
                <div class="min-w-0">
                  <p class="text-[13px] font-medium text-black dark:text-fg">{r.project}</p>
                  <p class="text-[12px] text-neutral-600 dark:text-fg-dim">{engineTitle(r.engine)}</p>
                </div>
                <DatabaseHostState container={r.state} />
              </div>
              <dl class="mt-2 grid grid-cols-[5rem_minmax(0,1fr)] gap-x-3 gap-y-1 text-[12px]">
                <dt class="text-neutral-600 dark:text-fg-dim">{r.engine === 'redis' ? 'Container' : 'Database'}</dt>
                <dd>{@render database(r, true)}</dd>
                <dt class="text-neutral-600 dark:text-fg-dim">Size</dt>
                <dd class="tabular-nums text-black dark:text-fg">{@render size(r)}</dd>
                <dt class="text-neutral-600 dark:text-fg-dim">Access</dt>
                <dd class="text-neutral-600 dark:text-fg-dim">{@render access(r)}</dd>
              </dl>
              {#if can}<div class="mt-3">{@render rowActions(r)}</div>{/if}
            </li>
          {/each}
        </ul>
      {/if}
    </SettingsSection>

    {#if all}
      <SettingsSection title="All Databases" description="Every database on this server, also those that belong to no project.">
        {#if !allReady}
          <p role="status" class="text-[13px] text-neutral-600 dark:text-fg-dim">Reading every database…</p>
        {:else}
          {@const list = d.all ?? []}
          {#if unhealthy.length}
            <p class="mb-3 text-[12px] text-neutral-600 dark:text-fg-dim">
              The databases of {unhealthy.map((e) => engineTitle(e.engine)).join(' and ')} cannot be listed until it is healthy again.
            </p>
          {/if}
          {#if list.length === 0 && !unhealthy.length}
            <p class="text-[13px] text-neutral-600 dark:text-fg-dim">No databases yet.</p>
          {:else if list.length}
            <div class="overflow-x-auto rounded-xl border border-neutral-200 dark:border-white/[0.08]">
              <table class="w-full text-left text-[12px]">
                <thead class="border-b border-neutral-200 bg-neutral-50 text-[12px] dark:border-white/[0.08] dark:bg-white/[0.05]">
                  <tr>
                    <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Database</th>
                    <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Engine</th>
                    <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Project</th>
                    <th scope="col" class="px-4! py-2.5! font-medium text-neutral-600! dark:text-fg-dim!">Kind</th>
                    <th scope="col" class="px-4! py-2.5! text-right! font-medium text-neutral-600! dark:text-fg-dim!">Size</th>
                  </tr>
                </thead>
                <tbody>
                  {#each list as a (`${a.engine}/${a.database}`)}
                    <tr class="border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]">
                      <th scope="row" class="max-w-[18rem] truncate px-4! py-2.5! font-mono font-normal text-black! dark:text-fg!" title={a.database}>{a.database}</th>
                      <td class="px-4! py-2.5! text-black dark:text-fg">{engineTitle(a.engine)}</td>
                      <td class="px-4! py-2.5! text-black dark:text-fg">{a.project || '—'}</td>
                      <td class="px-4! py-2.5! text-neutral-600 dark:text-fg-dim">{kindLabel[a.kind] ?? a.kind}</td>
                      <td class="px-4! py-2.5! text-right tabular-nums text-black dark:text-fg">{sizeText(a.bytes)}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}
        {/if}
      </SettingsSection>
    {/if}
  {/if}
</div>

{#if creating && d}
  <DatabaseHostNewProject
    {uuid}
    available={d.available}
    supported={d.supported ?? d.available}
    extensions={d.extensions ?? []}
    redisMemoryMb={d.redis_memory_mb}
    postgresConnections={d.postgres_connections}
    onclose={() => {
      creating = false;
      focusAfterUpdate(opener);
    }}
    onstarted={(j, name) => {
      creating = false;
      started(j, `${name} is ready. Its connection details are under Connection.`);
    }}
  />
{/if}

{#if showing}
  <DatabaseHostConnection
    {uuid}
    project={showing.project}
    engine={showing.engine}
    onclose={() => {
      showing = null;
      focusAfterUpdate(opener);
    }}
  />
{/if}

{#if renewing}
  <ConfirmModal
    title="New password for {renewing.project}?"
    actions={[
      `Gives the ${engineTitle(renewing.engine)} account of ${renewing.project} a new password at once.`,
      'Applications that use the old password cannot connect until they get the new one.',
    ]}
    warningMessage="Update every application that uses this database right after."
    confirmationText={renewing.project}
    confirmationLabel="Type the project name to confirm"
    shortConfirmationLabel="Project name"
    step2ButtonText="Set New Password"
    onconfirm={renew}
    onclose={() => {
      renewing = null;
      if (!job) focusAfterUpdate(opener);
    }}
  />
{/if}

{#if deleting}
  {@const row = deleting}
  <ConfirmModal
    title="Delete {row.project} on {engineTitle(row.engine)}?"
    checkboxes={row.engine === 'mysql'
      ? [
          {
            id: 'drop',
            label: 'Also Delete the Databases',
            actions: [
              `Deletes the database ${row.name}${row.prefix ? ` and every ${row.prefix}* database` : ''} of ${row.project}` +
                (row.databases > 1 ? `, ${row.databases} databases in all.` : '.'),
              'A safety copy of the databases is taken first and kept with the backups.',
            ],
            defaultWarning: 'The databases stay; only the account goes.',
          },
        ]
      : []}
    actions={consequences(row)}
    warningMessage="Applications that use this project's {engineTitle(row.engine)} account cannot connect any more."
    confirmationText={row.project}
    confirmationLabel="Type the project name to confirm"
    shortConfirmationLabel="Project name"
    confirmWithPassword={!session.info?.user.skip_password_confirmation}
    step2ButtonText={session.info?.user.skip_password_confirmation ? 'Delete' : 'Continue'}
    step3ButtonText="Delete"
    onconfirm={remove}
    onclose={() => {
      deleting = null;
      if (!job) focusAfterUpdate(opener);
    }}
  />
{/if}

{#if resizing}
  {@const row = resizing}
  <DatabaseHostRedisMemory
    {uuid}
    {row}
    onclose={() => {
      resizing = null;
      focusAfterUpdate(opener);
    }}
    onstarted={(j, limit) => {
      resizing = null;
      started(j, `The Redis of ${row.project} has a limit of ${limit} MB.`);
    }}
  />
{/if}

{#if opening && d}
  <DatabaseHostRedisAccess
    {uuid}
    row={opening}
    publicHost={d.public_host ?? ''}
    {settingsHref}
    onclose={() => {
      opening = null;
      focusAfterUpdate(opener);
    }}
    onstarted={(j, done) => {
      opening = null;
      started(j, done);
    }}
  />
{/if}

{#if importing}
  {@const row = importing}
  <DatabaseHostImport
    {uuid}
    {row}
    onclose={() => {
      importing = null;
      focusAfterUpdate(opener);
    }}
    onstarted={(j, name) => {
      importing = null;
      started(j, `The dump is imported into ${name}.`);
    }}
  />
{/if}

{#if choosing}
  {@const c = choosing}
  <Modal
    title="Export a database of {c.row.project}"
    subtitle={engineTitle(c.row.engine)}
    onclose={() => {
      choosing = null;
      focusAfterUpdate(opener);
    }}
  >
    <form
      id="dbh-export"
      class="flex flex-col gap-1.5"
      onsubmit={(e) => {
        e.preventDefault();
        exportDatabase(c.row, c.database.trim());
      }}
    >
      <label for="dbh-export-database" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">Database</label>
      <input
        id="dbh-export-database"
        type="text"
        class="input w-full font-mono"
        bind:value={c.database}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={c.error ? 'true' : undefined}
        aria-describedby={c.error ? 'dbh-export-error dbh-export-help' : 'dbh-export-help'}
      />
      {#if c.error}<p id="dbh-export-error" role="alert" class="text-[12px] text-red-600 dark:text-red-400">{c.error}</p>{/if}
      <p id="dbh-export-help" class="text-[12px] text-neutral-600 dark:text-fg-dim">
        {c.row.name}, or a database whose name starts with <span class="font-mono">{c.row.prefix}</span>. The file is offered for
        download when the export ends.
      </p>
    </form>
    {#snippet footer()}
      <button
        type="button"
        class="button"
        onclick={() => {
          choosing = null;
          focusAfterUpdate(opener);
        }}>Cancel</button
      >
      <button type="submit" form="dbh-export" class="button button-highlighted" disabled={starting || !c.database.trim()}>
        {starting ? 'Starting…' : 'Export'}
      </button>
    {/snippet}
  </Modal>
{/if}

{#if job}
  <DatabaseHostTaskSheet server={uuid} {job} done={jobDone} onclose={closeSheet} onended={(j) => j.state === 'succeeded' && load()} />
{/if}
