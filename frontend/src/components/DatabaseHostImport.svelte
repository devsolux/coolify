<script lang="ts">
  // coolify-rs's own (ADR 0016): Import… of a project's MySQL or PostgreSQL database on a database host, from the "…"
  // menu of the Databases page. The dump goes up in chunks the way a database's Import Backup sends it
  // (lib/chunkedUpload) and waits on the server; typing the database's name starts the import. The host keeps a
  // safety copy of the present state first and puts it back when the import fails. What the server refuses shows
  // beside the field it concerns. Closing the dialog stops an upload; it waits while the import is being started.
  import { untrack } from 'svelte';
  import Modal from './Modal.svelte';
  import Callout from './Callout.svelte';
  import { ApiError } from '../lib/api';
  import { focusAfterUpdate } from '../lib/focus';
  import { uploadInChunks } from '../lib/chunkedUpload';
  import { databaseHostsUi, engineTitle, sizeText, type DatabaseRow, type Job } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    row,
    onstarted,
    onclose,
  }: {
    uuid: string;
    row: DatabaseRow;
    onstarted: (job: Job, database: string) => void;
    onclose: () => void;
  } = $props();

  const mysql = $derived(row.engine === 'mysql');
  /** What each engine imports: SQL for MySQL, the custom format for PostgreSQL; `.gz` covers both compressed. */
  const accept = $derived(mysql ? '.sql,.gz' : '.dump,.pgdump,.gz');

  let database = $state(untrack(() => row.name));
  let picker: HTMLInputElement | undefined = $state();
  let databaseInput: HTMLInputElement | undefined = $state();
  let confirmInput: HTMLInputElement | undefined = $state();
  let dropButton: HTMLButtonElement | undefined = $state();
  let dragging = $state(false);
  let uploading = $state(false);
  let progress = $state(0);
  let file = $state<{ upload: string; filename: string; size: number } | null>(null);
  let typed = $state('');
  let starting = $state(false);
  let errors = $state<Record<string, string>>({});
  let problem = $state('');
  let stop: AbortController | null = null;

  const target = $derived(database.trim());
  /** Progress for a screen reader, in quarters: every percent would be noise. */
  const spoken = $derived(uploading ? `Uploading, ${Math.floor(progress / 25) * 25}%.` : '');

  async function upload(f: File) {
    stop?.abort();
    const controller = new AbortController();
    stop = controller;
    uploading = true;
    progress = 0;
    // "Choose Another File" goes away with the file; the drop zone that replaces it keeps the focus in the dialog.
    const hadFocus = !!file && document.activeElement instanceof HTMLElement && document.activeElement.closest('#dbh-import') !== null;
    file = null;
    errors = {};
    if (hadFocus) focusAfterUpdate(dropButton ?? null);
    try {
      const { last } = await uploadInChunks(
        f,
        (form, signal) => databaseHostsUi.importChunk(uuid, form, signal),
        (p) => (progress = p),
        controller.signal,
      );
      if (!last.upload) throw new Error('The upload did not finish. Try again.');
      file = { upload: last.upload, filename: last.filename ?? f.name, size: last.size ?? f.size };
      focusAfterUpdate(row.prefix ? (databaseInput ?? null) : (confirmInput ?? null));
    } catch (e) {
      if (!controller.signal.aborted) errors = { upload: e instanceof Error ? e.message : String(e) };
    } finally {
      if (stop === controller) {
        uploading = false;
        stop = null;
      }
    }
  }

  /** Closing stops the upload; an import being started is waited for, so its task is not lost. */
  function close() {
    if (starting) return;
    stop?.abort();
    onclose();
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (!file || starting) return;
    starting = true;
    errors = {};
    problem = '';
    try {
      const r = await databaseHostsUi.databaseImport(uuid, row.project, row.engine, { database: target, upload: file.upload, confirm: typed });
      onstarted(r.job, target);
    } catch (err) {
      if (err instanceof ApiError && Object.keys(err.errors).length) {
        errors = Object.fromEntries(Object.entries(err.errors).map(([k, v]) => [k, v[0] ?? err.message]));
        // A dump the server no longer holds goes up again.
        if (errors.upload) file = null;
      } else {
        problem = err instanceof Error ? err.message : String(err);
      }
    } finally {
      starting = false;
    }
  }

  const described = (...ids: (string | false)[]) => ids.filter(Boolean).join(' ') || undefined;
</script>

<Modal title="Import into {row.project}" subtitle={engineTitle(row.engine)} onclose={close}>
  <form id="dbh-import" class="flex flex-col gap-5" onsubmit={submit}>
    <div class="flex flex-col gap-2">
      <span id="dbh-import-file-label" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">Dump</span>
      {#if file}
        <div class="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-neutral-200 bg-white p-3 dark:border-white/[0.08] dark:bg-white/[0.03]">
          <div class="min-w-0">
            <p class="text-[12px] font-medium text-black [overflow-wrap:anywhere] dark:text-fg">{file.filename}</p>
            <p class="mt-0.5 text-[11px] text-neutral-600 dark:text-fg-dim">{sizeText(file.size)}, on the server</p>
          </div>
          <button type="button" class="button" onclick={() => picker?.click()}>Choose Another File</button>
        </div>
      {:else}
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          class="dropzone dz-clickable rounded-lg! border! border-dashed! border-neutral-300! bg-white! dark:border-white/[0.12]! dark:bg-white/[0.05]! {dragging ? 'dz-drag-hover' : ''}"
          ondragover={(e) => {
            e.preventDefault();
            dragging = true;
          }}
          ondragleave={() => (dragging = false)}
          ondrop={(e) => {
            e.preventDefault();
            dragging = false;
            const f = e.dataTransfer?.files?.[0];
            if (f && !uploading) upload(f);
          }}
        >
          <div class="dz-default dz-message">
            <button
              bind:this={dropButton}
              class="dz-button"
              type="button"
              aria-disabled={uploading ? 'true' : undefined}
              aria-describedby="dbh-import-file-help"
              onclick={() => {
                if (!uploading) picker?.click();
              }}
            >
              {uploading ? `Uploading… ${progress}%` : 'Select or drop a dump here.'}
            </button>
          </div>
        </div>
      {/if}
      <input
        bind:this={picker}
        type="file"
        {accept}
        class="hidden"
        aria-labelledby="dbh-import-file-label"
        onchange={(e) => {
          const f = e.currentTarget.files?.[0];
          if (f) upload(f);
          e.currentTarget.value = '';
        }}
      />
      {#if uploading}
        <div
          class="h-1.5 overflow-hidden rounded-full bg-neutral-200 dark:bg-white/[0.08]"
          role="progressbar"
          aria-label="Upload"
          aria-valuemin="0"
          aria-valuemax="100"
          aria-valuenow={progress}
        >
          <div class="h-full rounded-full bg-coollabs dark:bg-brand" style="width: {progress}%"></div>
        </div>
      {/if}
      <p role="status" class="sr-only">{file ? `Uploaded ${file.filename}, ${sizeText(file.size)}.` : spoken}</p>
      {#if errors.upload}
        <p class="text-[12px] text-red-600 dark:text-red-400" role="alert">{errors.upload}</p>
      {/if}
      <p id="dbh-import-file-help" class="text-[12px] text-neutral-600 dark:text-fg-dim">
        {#if mysql}
          A SQL file (.sql or .sql.gz) of one database, such as an export of this host or a mysqldump.
        {:else}
          A dump in the custom format (.dump or .pgdump, gzip allowed), such as an export of this host or pg_dump --format=custom.
          Plain SQL is not imported.
        {/if}
      </p>
    </div>

    <div class="flex flex-col gap-1.5">
      <label for="dbh-import-database" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">Database</label>
      {#if row.prefix}
        <input
          bind:this={databaseInput}
          id="dbh-import-database"
          type="text"
          class="input w-full max-w-sm font-mono"
          bind:value={database}
          autocomplete="off"
          spellcheck="false"
          aria-invalid={errors.database ? 'true' : undefined}
          aria-describedby={described(!!errors.database && 'dbh-import-database-error', 'dbh-import-database-help')}
        />
        <p id="dbh-import-database-help" class="text-[12px] text-neutral-600 dark:text-fg-dim">
          {row.name}, or a database whose name starts with <span class="font-mono">{row.prefix}</span>; a new one is created.
        </p>
      {:else}
        <input
          id="dbh-import-database"
          type="text"
          class="input w-full max-w-sm font-mono"
          value={row.name}
          readonly
          aria-describedby={described(!!errors.database && 'dbh-import-database-error')}
        />
      {/if}
      {#if errors.database}<p id="dbh-import-database-error" role="alert" class="text-[12px] text-red-600 dark:text-red-400">{errors.database}</p>{/if}
    </div>

    <Callout type="warning" title="Import replaces {target || 'the database'}">
      <span class="[overflow-wrap:anywhere]">
        If {target || 'the database'} exists, its present state is stored as a safety copy before the import replaces it; if the
        import fails, that state is put back. Afterwards, Restore Safety Copy undoes the import. A database that does not exist yet
        is created.
      </span>
    </Callout>

    <div class="flex flex-col gap-1.5">
      <label for="dbh-import-confirm" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">
        Type <span class="font-mono font-semibold text-black [overflow-wrap:anywhere] dark:text-fg">{target}</span> to confirm
      </label>
      <input
        bind:this={confirmInput}
        id="dbh-import-confirm"
        type="text"
        class="input w-full max-w-sm font-mono"
        bind:value={typed}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={errors.confirm ? 'true' : undefined}
        aria-describedby={described(!!errors.confirm && 'dbh-import-confirm-error')}
      />
      {#if errors.confirm}<p id="dbh-import-confirm-error" role="alert" class="text-[12px] text-red-600 dark:text-red-400">{errors.confirm}</p>{/if}
    </div>

    {#if problem}
      <div role="alert"><Callout type="danger" title="The import could not start">{problem}</Callout></div>
    {/if}
  </form>
  {#snippet footer()}
    <button type="button" class="button" onclick={close} disabled={starting}>Cancel</button>
    <button type="submit" form="dbh-import" class="button button-error" disabled={!file || uploading || starting || !target || typed !== target}>
      {starting ? 'Starting…' : 'Import'}
    </button>
  {/snippet}
</Modal>
