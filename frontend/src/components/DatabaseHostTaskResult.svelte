<script lang="ts">
  // coolify-rs's own (ADR 0016): what a finished task of a database host left behind, shown wherever the task is
  // opened: the activity sheet that followed it, and the task dialog of the Activity page. A restore or an import that
  // kept a safety copy offers "Restore Safety Copy", which opens the Restore page with that copy chosen; an export
  // offers its file; a restore of everything names the parts that failed; a whole PostgreSQL server says where the
  // data directory from before was kept. The words follow the task's state, never more than the result says.
  import Callout from './Callout.svelte';
  import { link } from '../lib/router.svelte';
  import { exportHref, exportOf, restoreHref, restoreTitle, sizeText, undoOf, type Job } from '../lib/databaseHosts.svelte';

  let {
    server,
    job,
    done,
    onnavigate,
  }: {
    server: string;
    /** The task, once it has ended. */
    job: Job;
    /** What the success means, in one sentence; without it the log's last line says it. */
    done?: string;
    /** Called when a link leaves for another page, so a dialog can close. */
    onnavigate?: () => void;
  } = $props();

  const undos = $derived(undoOf(job));
  const exported = $derived(job.state === 'succeeded' ? exportOf(job) : null);
  const result = $derived((job.result ?? null) as { aside?: unknown; failed?: unknown } | null);
  const aside = $derived(typeof result?.aside === 'string' && result.aside ? result.aside : '');
  const failed = $derived(Array.isArray(result?.failed) ? result.failed.filter((f): f is string => typeof f === 'string') : []);
  const imported = $derived(job.action === 'database_import');
</script>

<div class="flex flex-col gap-4">
  {#if job.state === 'succeeded' && done}
    <Callout type="success" title="Done">{done}</Callout>
  {:else if job.state === 'failed'}
    <Callout type="danger" title="The task failed">
      {#if failed.length}
        {failed.map(restoreTitle).join(', ')} could not be restored; the log above says why. The other parts were restored.
      {:else if imported}
        The log above says what went wrong. A failed import puts the database back as it was before; the log says if that
        failed too.
      {:else}
        The log above says what went wrong.
      {/if}
    </Callout>
  {/if}
  {#if aside}
    <p class="text-[12px] text-neutral-600 dark:text-fg-dim">
      The data directory from before the restore is kept on the server at
      <span class="font-mono [overflow-wrap:anywhere]">{aside}</span> for a week, then the maintenance window removes it.
    </p>
  {/if}
  {#if exported}
    <div class="flex flex-wrap items-center gap-3">
      <a class="button button-highlighted" href={exportHref(server, exported.file)} download={exported.file}>Download</a>
      <span class="min-w-0 text-[12px] text-neutral-600 dark:text-fg-dim">
        <span class="font-mono [overflow-wrap:anywhere]">{exported.file}</span>, {sizeText(exported.size)}. The maintenance
        window removes it from the server after 7 days.
      </span>
    </div>
  {/if}
  {#if undos.length}
    <div class="flex flex-col gap-2">
      <p class="text-[12px] text-neutral-600 dark:text-fg-dim">
        {#if job.state === 'succeeded'}
          The state from before is kept in a safety copy. Restoring it undoes this task.
        {:else}
          The state from before the task is kept in a safety copy.
        {/if}
      </p>
      <div class="flex flex-wrap gap-2">
        {#each undos as u (`${u.item}|${u.run}|${u.from}`)}
          <a class="button normal-case!" href={restoreHref(server, u)} use:link onclick={() => onnavigate?.()}>
            Restore Safety Copy{undos.length > 1 ? ` of ${restoreTitle(u.item)}` : ''}
          </a>
        {/each}
      </div>
    </div>
  {/if}
</div>
