<script lang="ts">
  // A request for a page's data that failed: the error, and Try Again when the page can send it again.
  // The error and the button stay while the retry runs, so keyboard focus stays on the button; a new
  // error is announced again. The markup is the load errors of DatabaseHosts and DatabaseHostNew.
  import Callout from './Callout.svelte';
  import Loading from './Loading.svelte';

  let {
    failure,
    title,
    label = 'Loading',
    onretry,
  }: {
    /** What the request threw. */
    failure: unknown;
    title: string;
    /** What the progress next to Try Again says while the retry runs. */
    label?: string;
    /** Sends the request again; the retry runs until what it returns settles. */
    onretry?: () => unknown;
  } = $props();

  let retrying = $state(false);
  const message = $derived(failure instanceof Error ? failure.message : String(failure));

  async function retry() {
    if (retrying || !onretry) return;
    retrying = true;
    try {
      await onretry();
    } finally {
      retrying = false;
    }
  }
</script>

<div class="flex flex-col gap-3">
  <div role="alert">
    {#key failure}
      <Callout type="danger" {title}>{message}</Callout>
    {/key}
  </div>
  {#if onretry}
    <div class="flex items-center gap-3">
      <button type="button" class="button w-fit" aria-disabled={retrying ? 'true' : undefined} onclick={retry}>Try Again</button>
      {#if retrying}
        <Loading text={label} />
      {/if}
    </div>
  {/if}
</div>
