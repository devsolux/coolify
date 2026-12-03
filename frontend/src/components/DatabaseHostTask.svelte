<script lang="ts">
  // coolify-rs's own (ADR 0016): one task on a database host, followed live. coolify-rs copies the server's log
  // into its database as the task runs; this asks every second for the lines it has not shown yet, until the
  // task has ended. Only the state is announced to screen readers, not every log line. The log copies to the
  // clipboard as shown, and downloads whole as a text file.
  import Reicon from './Reicon.svelte';
  import DatabaseHostState from './DatabaseHostState.svelte';
  import { ApiError } from '../lib/api';
  import { copyTextToClipboard } from '../lib/clipboard';
  import { duration } from '../lib/format';
  import { notify } from '../lib/toast.svelte';
  import { databaseHostsUi, downloadFile, isFinal, jobLogHref, taskName, type Job, type Level, type Line } from '../lib/databaseHosts.svelte';

  let {
    server,
    id,
    onupdate,
    named = true,
  }: {
    server: string;
    id: string;
    onupdate?: (job: Job) => void;
    /** Shows the task's name; off where the dialog title already says it. */
    named?: boolean;
  } = $props();

  /** The lines in one answer: a full answer means there may be more. */
  const LINES_PER_READ = 500;
  const POLL_MS = 1000;
  /** The longest wait between tries while coolify-rs does not answer. */
  const MAX_BACKOFF_MS = 15000;

  let job = $state<Job | null>(null);
  let lines = $state.raw<Line[]>([]);
  let problem = $state<string | null>(null);
  let gone = $state(false);
  // The clock for the running duration.
  let now = $state(Date.now());

  // Deriveds compare their value: a parent that passes `job.id` of a job it replaces on every answer does not start
  // the reading over.
  const serverId = $derived(server);
  const taskKey = $derived(id);

  $effect(() => {
    const uuid = serverId;
    const taskId = taskKey;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let after = 0;
    let failures = 0;
    job = null;
    lines = [];
    problem = null;
    gone = false;

    const tick = async () => {
      let wait = POLL_MS;
      try {
        const r = await databaseHostsUi.job(uuid, taskId, after);
        if (stopped) return;
        problem = null;
        failures = 0;
        job = r.job;
        onupdate?.(r.job);
        if (r.lines.length) lines = lines.concat(r.lines);
        after = r.next;
        if (r.lines.length >= LINES_PER_READ) wait = 0;
        else if (isFinal(r.job.state)) return;
      } catch (e) {
        if (stopped) return;
        if (e instanceof ApiError && e.status === 404) {
          gone = true;
          return;
        }
        problem = 'coolify-rs did not answer. Trying again…';
        failures += 1;
        wait = Math.min(POLL_MS * 2 ** failures, MAX_BACKOFF_MS);
      }
      timer = setTimeout(tick, wait);
    };
    tick();
    const clock = setInterval(() => (now = Date.now()), 1000);
    return () => {
      stopped = true;
      clearTimeout(timer);
      clearInterval(clock);
    };
  });

  const elapsed = $derived.by(() => {
    if (!job?.started_at) return null;
    if (job.finished_at) return duration(job.started_at, job.finished_at);
    // Read `now` so a running task's duration counts up.
    void now;
    return duration(job.started_at, 'now');
  });

  // Follow the end of the log unless the reader scrolled up.
  let box: HTMLElement | undefined = $state();
  let stick = true;
  function onscroll() {
    if (box) stick = box.scrollHeight - box.scrollTop - box.clientHeight < 24;
  }
  $effect(() => {
    void lines.length;
    if (stick && box) box.scrollTop = box.scrollHeight;
  });

  const levelView: Record<Level, { icon: string; tone: string; word: string }> = {
    step: { icon: 'arrow-right', tone: 'text-neutral-500 dark:text-fg-dim', word: 'Step' },
    ok: { icon: 'check-circle', tone: 'text-emerald-600 dark:text-emerald-400', word: 'Done' },
    info: { icon: 'info-circle', tone: 'text-neutral-500 dark:text-fg-faint', word: 'Info' },
    warn: { icon: 'alert-triangle', tone: 'text-warning-700 dark:text-warning-400', word: 'Warning' },
    error: { icon: 'alert-circle', tone: 'text-red-600 dark:text-red-400', word: 'Error' },
  };
  // The same lines as the download: time, level, part, message.
  const asText = (ls: Line[]) =>
    ls.map((l) => `${l.ts.replace(/\.\d+/, '')}  ${l.level.padEnd(5)}  ${l.component}  ${l.msg}`).join('\n') + '\n';

  async function copyLog() {
    try {
      await copyTextToClipboard(asText(lines));
      notify.ok(lines.length === 1 ? 'Copied 1 line of the log' : `Copied ${lines.length} lines of the log`);
    } catch {
      notify.error('The clipboard is not available', 'Download the log instead.');
    }
  }

  /** The whole log, as the server keeps it; a failure says why in a toast. The name is the one the server gives. */
  let downloading = $state(false);
  async function downloadLog() {
    if (downloading) return;
    downloading = true;
    try {
      await downloadFile(jobLogHref(server, id), `coolify-dbhost-${job?.action ?? 'task'}-${id.slice(0, 8)}.log`);
    } catch (e) {
      notify.error('The log could not be downloaded', e instanceof Error ? e.message : String(e));
    } finally {
      downloading = false;
    }
  }

  const time = (ts: string) =>
    new Date(ts).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false });
</script>

{#if gone}
  <p class="text-[13px] text-neutral-600 dark:text-fg-dim">This task no longer exists. Tasks are kept for 14 days.</p>
{:else}
  <div class="flex flex-col gap-3">
    <div class="flex flex-wrap items-center justify-between gap-x-4 gap-y-1">
      {#if named}
        <p class="text-[13px] font-semibold text-black dark:text-fg">{job ? taskName(job.action) : 'Task'}</p>
      {:else}
        <span></span>
      {/if}
      <div class="flex items-center gap-3 text-[12px] text-neutral-500 dark:text-fg-dim">
        {#if elapsed}<span>{elapsed}</span>{/if}
        <span aria-live="polite" aria-atomic="true">
          {#if job}
            <span class="sr-only">Task state:</span>
            <DatabaseHostState job={job.state} />
          {/if}
        </span>
      </div>
    </div>
    {#if job?.progress && !isFinal(job.state)}
      <div class="flex items-center gap-3">
        <progress
          class="h-1.5 w-full overflow-hidden rounded-full [&::-moz-progress-bar]:bg-coollabs [&::-webkit-progress-bar]:bg-neutral-200 [&::-webkit-progress-value]:bg-coollabs dark:[&::-webkit-progress-bar]:bg-white/[0.08]"
          max={job.progress.total}
          value={job.progress.done}
          aria-label="Steps done"
        ></progress>
        <span class="shrink-0 text-[12px] text-neutral-500 tabular-nums dark:text-fg-dim">{job.progress.done} of {job.progress.total}</span>
      </div>
    {/if}
    {#if problem}
      <p role="status" class="flex items-center gap-1.5 text-[12px] text-warning-700 dark:text-warning-400">
        <Reicon name="alert-triangle" class="size-3.5 shrink-0" />
        {problem}
      </p>
    {/if}
    <!-- A scrolling region takes focus so that it scrolls with the keyboard too (WCAG 2.1.1). -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div
      bind:this={box}
      {onscroll}
      role="region"
      aria-label="Task log"
      tabindex="0"
      class="max-h-[28rem] min-h-32 overflow-auto rounded-lg border border-neutral-200 bg-neutral-50 px-3 py-2 font-mono text-[12px] leading-5 focus-visible:outline-2 focus-visible:outline-coollabs dark:border-white/[0.08] dark:bg-black/20"
    >
      {#if lines.length === 0}
        <p class="text-neutral-500 dark:text-fg-faint">{job && isFinal(job.state) ? 'The task wrote no log.' : 'Waiting for the server…'}</p>
      {:else}
        <ol>
          {#each lines as line (line.seq)}
            {@const v = levelView[line.level] ?? levelView.info}
            <li class="flex gap-2 {line.level === 'step' ? 'mt-2 font-semibold text-black first:mt-0 dark:text-fg' : 'text-neutral-700 dark:text-fg-dim'}">
              <time class="shrink-0 text-neutral-500 tabular-nums dark:text-fg-faint" datetime={line.ts}>{time(line.ts)}</time>
              <Reicon name={v.icon} class="mt-0.5 size-3.5 shrink-0 {v.tone}" />
              <span class="sr-only">{v.word}:</span>
              <span class="min-w-0 break-words whitespace-pre-wrap">{line.msg}</span>
            </li>
          {/each}
        </ol>
      {/if}
    </div>
    {#if lines.length > 0}
      <div class="flex flex-wrap justify-end gap-2">
        <button type="button" class="button" onclick={copyLog}>
          <Reicon name="copy" class="size-3.5" />
          Copy Log
        </button>
        <button type="button" class="button aria-disabled:cursor-default aria-disabled:opacity-60" aria-disabled={downloading} onclick={downloadLog}>
          <Reicon name="download" class="size-3.5" />
          {downloading ? 'Downloading…' : 'Download Log'}
        </button>
      </div>
    {/if}
  </div>
{/if}
