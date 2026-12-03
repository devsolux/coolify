<script lang="ts">
  // coolify-rs's own (ADR 0016): the Memory Limit sheet of a project's Redis. The server checks the new limit (a
  // durable Redis needs its data to fit in 60% of it) before a task starts; the task restarts the Redis with the new
  // limit, and puts the old one back if it does not start.
  import { tick } from 'svelte';
  import Modal from './Modal.svelte';
  import Callout from './Callout.svelte';
  import Reicon from './Reicon.svelte';
  import { ApiError } from '../lib/api';
  import { databaseHostsUi, sizeText, type DatabaseRow, type Job } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    row,
    onclose,
    onstarted,
  }: {
    uuid: string;
    /** The project's Redis row. */
    row: DatabaseRow;
    onclose: () => void;
    onstarted: (job: Job, limit: number) => void;
  } = $props();

  // svelte-ignore state_referenced_locally
  let value = $state(row.memory_mb ? String(row.memory_mb) : '');
  let errors = $state<Record<string, string[]>>({});
  let problem = $state<string | null>(null);
  let submitting = $state(false);

  const fieldError = (key: string) => errors[key]?.[0];
  const typed = $derived(value.trim());
  const unchanged = $derived(typed === String(row.memory_mb ?? ''));

  /** Esc and the backdrop wait for a request that is on its way. */
  function dismiss() {
    if (!submitting) onclose();
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (submitting) return;
    submitting = true;
    errors = {};
    problem = null;
    // Text that is not a whole number goes to the server as nothing, which says what is missing.
    const mb = /^\d+$/.test(typed) ? Number(typed) : NaN;
    try {
      const r = await databaseHostsUi.redisMemory(uuid, row.project, mb);
      onstarted(r.job, mb);
    } catch (err) {
      if (err instanceof ApiError && err.status === 422 && Object.keys(err.errors).length) {
        errors = err.errors;
        // The field says what is wrong: focus takes the reader there.
        await tick();
        document.querySelector<HTMLElement>('#redis-memory [aria-invalid="true"]')?.focus();
      } else problem = err instanceof Error ? err.message : String(err);
    } finally {
      submitting = false;
    }
  }
</script>

<Modal title="Memory Limit" subtitle="The Redis of {row.project}." onclose={dismiss}>
  <form id="redis-memory" class="flex flex-col gap-5" onsubmit={submit}>
    <dl class="grid grid-cols-[7rem_minmax(0,1fr)] gap-y-1 rounded-xl border border-neutral-200 bg-neutral-50 px-4 py-3 text-[12px] dark:border-white/[0.08] dark:bg-white/[0.03]">
      <dt class="text-neutral-600 dark:text-fg-dim">Limit now</dt>
      <dd class="tabular-nums text-black dark:text-fg">{row.memory_mb == null ? '—' : `${row.memory_mb} MB`}</dd>
      <dt class="text-neutral-600 dark:text-fg-dim">In use</dt>
      <dd class="tabular-nums text-black dark:text-fg">{sizeText(row.bytes)}</dd>
      <dt class="text-neutral-600 dark:text-fg-dim">Kind</dt>
      <dd class="text-black dark:text-fg">{row.cache ? 'Cache only' : 'Kept on disk'}</dd>
    </dl>

    <div class="flex flex-col gap-1.5">
      <label for="redis-memory-mb" class="text-sm font-medium text-black dark:text-fg">New Limit</label>
      <div class="flex items-center gap-2">
        <input
          id="redis-memory-mb"
          class="input w-40 tabular-nums"
          inputmode="numeric"
          autocomplete="off"
          bind:value
          aria-invalid={fieldError('memory_mb') ? 'true' : undefined}
          aria-describedby="redis-memory-help{fieldError('memory_mb') ? ' redis-memory-error' : ''}"
        />
        <span class="text-[13px] text-neutral-600 dark:text-fg-dim">MB</span>
      </div>
      <p id="redis-memory-help" class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
        {#if row.cache}
          As a cache, older keys give way when the limit is reached.
        {:else}
          Its data must fit in 60% of the new limit, so it loads again with room beside it.
        {/if}
      </p>
      {#if fieldError('memory_mb')}
        <p id="redis-memory-error" class="flex items-start gap-1.5 text-[12px] leading-5 text-red-600 dark:text-red-400">
          <Reicon name="alert-circle" class="mt-0.5 size-3.5 shrink-0" />{fieldError('memory_mb')}
        </p>
      {/if}
    </div>

    <p class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
      The Redis restarts with the new limit, so its connections drop for a few seconds; the data stays. If it does not
      start with the new limit, it gets the old one back.
    </p>

    {#if problem}
      <div role="alert"><Callout type="danger" title="The limit could not be changed">{problem}</Callout></div>
    {/if}
  </form>
  {#snippet footer()}
    <button type="button" class="button" onclick={dismiss}>Cancel</button>
    <button type="submit" form="redis-memory" class="button button-highlighted" disabled={submitting || !typed || unchanged}>
      {submitting ? 'Changing…' : 'Change Limit'}
    </button>
  {/snippet}
</Modal>
