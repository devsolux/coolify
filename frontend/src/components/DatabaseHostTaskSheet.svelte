<script lang="ts">
  // coolify-rs's own (ADR 0016): the activity sheet every change of a database host opens. It follows the task and
  // shows its log; closing it leaves the task running. When the task ends, the result shows in place and a toast
  // follows, and `onended` lets the page read again.
  import Modal from './Modal.svelte';
  import Callout from './Callout.svelte';
  import DatabaseHostTask from './DatabaseHostTask.svelte';
  import { notify } from '../lib/toast.svelte';
  import { isFinal, taskName, type Job } from '../lib/databaseHosts.svelte';

  let {
    server,
    job,
    done,
    onclose,
    onended,
  }: {
    server: string;
    job: Job;
    /** What the success means, in one sentence. */
    done: string;
    onclose: () => void;
    onended?: (job: Job) => void;
  } = $props();

  let ended = $state<Job | null>(null);

  function update(j: Job) {
    if (ended || !isFinal(j.state)) return;
    ended = j;
    if (j.state === 'succeeded') notify.ok(`${taskName(j.action)}: done`, done);
    else notify.error(`${taskName(j.action)}: failed`, 'The log says what went wrong.');
    onended?.(j);
  }
</script>

<Modal title={taskName(job.action)} onclose={onclose} focusFirstField={false} isLarge>
  <div class="flex flex-col gap-4">
    <DatabaseHostTask {server} id={job.id} named={false} onupdate={update} />
    {#if ended?.state === 'succeeded'}
      <Callout type="success" title="Done">{done}</Callout>
    {:else if ended?.state === 'failed'}
      <Callout type="danger" title="The task failed">The log above says what went wrong. Nothing after the failed step ran.</Callout>
    {:else}
      <p class="text-[12px] text-neutral-600 dark:text-fg-dim">You can close this; the task continues on the server.</p>
    {/if}
  </div>
  {#snippet footer()}
    <button type="button" class="button" onclick={onclose}>{ended ? 'Close' : 'Close and Keep Running'}</button>
  {/snippet}
</Modal>
