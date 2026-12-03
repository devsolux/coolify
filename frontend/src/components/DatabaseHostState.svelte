<script lang="ts">
  // coolify-rs's own (ADR 0016): a task's, a database host's or a database container's state, as an icon and a word
  // (never color alone).
  import Reicon from './Reicon.svelte';
  import { containerStateView, hostStateView, jobStateView, type JobState } from '../lib/databaseHosts.svelte';

  let { job, host, container }: { job?: JobState; host?: string; container?: string } = $props();

  const view = $derived(
    job ? jobStateView(job) : container !== undefined ? containerStateView(container) : hostStateView(host ?? ''),
  );
</script>

<span class="inline-flex items-center gap-1.5 text-[13px] text-neutral-700 dark:text-fg">
  <Reicon
    name={view.icon}
    class="size-3.5 shrink-0 {view.tone} {'spin' in view && view.spin ? 'motion-safe:animate-spin' : ''}"
  />
  <span>{view.label}</span>
</span>
