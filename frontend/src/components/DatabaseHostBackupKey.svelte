<script lang="ts">
  // coolify-rs's own (ADR 0016): the backup key step. Every backup and PostgreSQL's change log are encrypted with a key
  // that exists only on the server. coolify-rs never shows or stores it: this explains how to copy it over SSH, and
  // "I Have Saved It" records that a copy exists elsewhere, which ends the reminder.
  import Callout from './Callout.svelte';
  import Reicon from './Reicon.svelte';
  import { KEY_NOTICE, databaseHostsUi, type Job } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    saved,
    admin,
    live = true,
    onstarted,
  }: {
    uuid: string;
    /** A copy outside the server is confirmed. */
    saved: boolean;
    /** Team owners and admins confirm it. */
    admin: boolean;
    /** The server answers now; the confirmation is a task on it. */
    live?: boolean;
    onstarted: (job: Job) => void;
  } = $props();

  const PATH = '/etc/coolify-dbhost/backup.key';
  const COMMAND = `sudo cat ${PATH}`;

  let starting = $state(false);
  let problem = $state<string | null>(null);
  let copied = $state(false);

  async function confirm() {
    starting = true;
    problem = null;
    try {
      const r = await databaseHostsUi.keySaved(uuid);
      onstarted(r.job);
    } catch (e) {
      problem = e instanceof Error ? e.message : String(e);
    } finally {
      starting = false;
    }
  }

  async function copy() {
    try {
      await navigator.clipboard.writeText(COMMAND);
      copied = true;
      setTimeout(() => (copied = false), 1500);
    } catch {
      // Clipboard access can be denied; the command is still selectable.
    }
  }
</script>

<div class="flex flex-col gap-4">
  {#if saved}
    <p class="flex items-center gap-2 text-[13px] text-black dark:text-fg">
      <Reicon name="check-circle" class="size-4 shrink-0 text-emerald-600 dark:text-emerald-400" />
      A copy of the backup key outside this server is confirmed.
    </p>
  {:else}
    <p class="max-w-[640px] text-[13px] leading-5 text-neutral-700 dark:text-fg-dim">
      {KEY_NOTICE} That holds for the backups in S3 too. coolify-rs never shows or stores the key.
    </p>
    <ol class="flex max-w-[640px] list-decimal flex-col gap-2 pl-5 text-[13px] leading-5 text-neutral-700 dark:text-fg-dim">
      <li>
        Connect to the server over SSH and print the key, one line of text:
        <div class="mt-2 flex items-center gap-2 rounded-lg border border-neutral-200 bg-neutral-50 px-3 py-2 dark:border-white/[0.08] dark:bg-white/[0.04]">
          <code class="min-w-0 flex-1 overflow-x-auto font-mono text-[12px] whitespace-nowrap text-black dark:text-fg">{COMMAND}</code>
          <button type="button" class="button shrink-0" onclick={copy} aria-label="Copy the command">
            <Reicon name={copied ? 'check' : 'copy'} class="size-3.5" />
            {copied ? 'Copied' : 'Copy'}
          </button>
        </div>
        <span class="sr-only" role="status">{copied ? 'Command copied' : ''}</span>
      </li>
      <li>Save it in your password manager, named after this server.</li>
      <li>Confirm it here. The daily reminder stops.</li>
    </ol>
    {#if problem}
      <div role="alert"><Callout type="danger" title="The confirmation could not start">{problem}</Callout></div>
    {/if}
    {#if admin}
      <button type="button" class="button button-highlighted w-fit" disabled={starting || !live} onclick={confirm}>
        {starting ? 'Confirming…' : 'I Have Saved It'}
      </button>
      {#if !live}
        <p class="text-[12px] text-neutral-600 dark:text-fg-dim">The server cannot be reached now; confirm it once it answers.</p>
      {/if}
    {:else}
      <p class="text-[12px] text-neutral-600 dark:text-fg-dim">Team owners and admins can confirm it.</p>
    {/if}
  {/if}
</div>
