<script lang="ts">
  // coolify-rs's own (ADR 0016): the activity sheet every change of a database host opens. It follows the task and
  // shows its log; closing it leaves the task running. When the task ends, what it left behind shows in place
  // (DatabaseHostTaskResult: a safety copy to restore, an export to download) and a toast follows; `onended` lets the
  // page read again. The Activity page shows the same result for any task opened later.
  import Modal from './Modal.svelte';
  import DatabaseHostTask from './DatabaseHostTask.svelte';
  import DatabaseHostTaskResult from './DatabaseHostTaskResult.svelte';
  import { notify } from '../lib/toast.svelte';
  import { isFinal, taskName, type Job } from '../lib/databaseHosts.svelte';

  let {
    server,
    job,
    done,
    title = '',
    onclose,
    onended,
  }: {
    server: string;
    job: Job;
    /** What the success means, in one sentence. */
    done: string;
    /** The name of the action the user chose, when it says more than the task's name. */
    title?: string;
    onclose: () => void;
    onended?: (job: Job) => void;
  } = $props();

  let ended = $state<Job | null>(null);
  const name = $derived(title || taskName(job.action));

  function update(j: Job) {
    if (ended || !isFinal(j.state)) return;
    ended = j;
    if (j.state === 'succeeded') notify.ok(`${name}: done`, done);
    else notify.error(`${name}: failed`, 'The log says what went wrong.');
    onended?.(j);
  }
</script>

<Modal title={name} onclose={onclose} focusFirstField={false} isLarge>
  <div class="flex flex-col gap-4">
    <DatabaseHostTask {server} id={job.id} named={false} onupdate={update} />
    {#if ended}
      <DatabaseHostTaskResult {server} job={ended} {done} onnavigate={onclose} />
    {:else}
      <p class="text-[12px] text-neutral-600 dark:text-fg-dim">You can close this; the task continues on the server.</p>
    {/if}
  </div>
  {#snippet footer()}
    <button type="button" class="button normal-case!" onclick={onclose}>{ended ? 'Close' : 'Close and Keep Running'}</button>
  {/snippet}
</Modal>
