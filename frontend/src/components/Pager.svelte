<script lang="ts">
  // Port of upstream components/client-pagination.blade.php with
  // components/page-size-select.blade.php.
  import Reicon from './Reicon.svelte';
  import PageSizeSelect from './PageSizeSelect.svelte';

  let {
    total,
    page = $bindable(1),
    pageSize = $bindable(10),
    storageKey,
    options = [10, 25, 50, 100],
    separator = '-',
    sizeSelect = true,
    shownSize,
    class: cls = '',
  }: {
    total: number;
    page?: number;
    pageSize?: number;
    storageKey?: string;
    options?: number[];
    /** components/table-pagination.blade.php uses an en dash. */
    separator?: string;
    sizeSelect?: boolean;
    /** What the select shows until it is used (`page-size-select` starts at its own default). */
    shownSize?: number;
    class?: string;
  } = $props();

  const totalPages = $derived(Math.max(1, Math.ceil(total / pageSize)));
  const rangeStart = $derived(total === 0 ? 0 : (page - 1) * pageSize + 1);
  const rangeEnd = $derived(Math.min(page * pageSize, total));

  const pagerButton =
    'flex size-7 items-center justify-center rounded-md border border-neutral-200 text-neutral-500 transition-colors hover:bg-neutral-100 hover:text-black disabled:pointer-events-none disabled:opacity-35 dark:border-white/[0.08] dark:text-fg-dim dark:hover:bg-white/[0.06] dark:hover:text-fg';
</script>

<footer
  hidden={sizeSelect ? total <= Math.min(...options) : totalPages <= 1}
  class="pager flex min-h-11 items-center justify-between border-t border-neutral-200 px-4 text-[11px] text-neutral-500 dark:border-white/[0.08] dark:text-fg-faint {cls}"
>
  <div class="flex items-center gap-3">
    <span class="inline-flex h-7 items-center whitespace-nowrap tabular-nums">{rangeStart}{separator}{rangeEnd} of {total}</span>
    {#if sizeSelect}
    <PageSizeSelect bind:pageSize {options} {shownSize} {storageKey} onchange={() => (page = 1)} />
    {/if}
  </div>
  <div class="flex items-center gap-1">
    <button type="button" onclick={() => (page = Math.max(1, page - 1))} disabled={page === 1} class={pagerButton} aria-label="Previous page">
      <Reicon name="arrow-right" class="size-3.5 rotate-180" />
    </button>
    <button
      type="button"
      onclick={() => (page = Math.min(totalPages, page + 1))}
      disabled={page >= totalPages}
      class={pagerButton}
      aria-label="Next page"
    >
      <Reicon name="arrow-right" class="size-3.5" />
    </button>
  </div>
</footer>
