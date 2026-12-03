<script lang="ts">
  // coolify-rs's own (ADR 0016): the restorable period of a restore as a time picker. One band per repository shows
  // where a restore can reach; the slider below picks any minute from the oldest end to the newest, by pointer or
  // keyboard (arrows a minute, Page Up and Page Down an hour, Home and End the ends). The slider reads its moment
  // out, not a number. The date and time field beside it stays for the exact second; both write the same value.
  import Reicon from './Reicon.svelte';
  import { repositoryTitle, shortTime, utcTime, type PitrWindow } from '../lib/databaseHosts.svelte';

  let {
    windows,
    value,
    onpick,
  }: {
    windows: PitrWindow[];
    /** The chosen moment, UTC `YYYY-MM-DD HH:MM:SS`; empty for the newest end. */
    value: string;
    onpick: (utc: string) => void;
  } = $props();

  const MINUTE = 60_000;

  const bands = $derived(
    windows
      .map((w) => ({ repo: w.repo, from: utcTime(w.from)?.getTime(), to: utcTime(w.to)?.getTime() }))
      .filter((b): b is { repo: string; from: number; to: number } => b.from != null && b.to != null && b.to >= b.from),
  );
  const start = $derived(bands.length ? Math.min(...bands.map((b) => b.from)) : 0);
  const end = $derived(bands.length ? Math.max(...bands.map((b) => b.to)) : 0);
  const span = $derived(Math.max(1, end - start));
  /** The slider counts minutes from the oldest end; its last step is the newest end itself. */
  const steps = $derived(Math.max(1, Math.ceil(span / MINUTE)));
  /** The moment as typed, which may lie outside every period; the marker and the slider stop at the ends. */
  const typed = $derived(utcTime(value)?.getTime() ?? end);
  const chosen = $derived(Math.min(end, Math.max(start, typed)));
  const position = $derived(Math.round((chosen - start) / MINUTE));

  const pct = (t: number) => Math.min(100, Math.max(0, ((t - start) / span) * 100));
  const pad = (n: number) => String(n).padStart(2, '0');
  const toUtc = (t: number) => {
    const d = new Date(t);
    return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`;
  };
  /** Whether a moment falls in a gap between the repositories' periods. */
  const covered = (t: number) => bands.some((b) => t >= b.from && t <= b.to);
  const spoken = (t: number) =>
    new Date(t).toLocaleString('en-US', { dateStyle: 'medium', timeStyle: 'short' }) + (covered(t) ? '' : ', not restorable');

  function pick(n: number) {
    const clamped = Math.min(steps, Math.max(0, n));
    onpick(toUtc(clamped === steps ? end : start + clamped * MINUTE));
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.key !== 'PageUp' && e.key !== 'PageDown') return;
    e.preventDefault();
    pick(position + (e.key === 'PageUp' ? 60 : -60));
  }
</script>

{#if bands.length}
  <div class="flex max-w-xl flex-col">
    <div class="flex flex-col gap-1.5">
      <div class="flex flex-col gap-1" aria-hidden="true">
        {#each bands as b (b.repo)}
          <div class="grid grid-cols-[6.5rem_minmax(0,1fr)] items-center gap-2">
            <span class="truncate text-[12px] text-neutral-600 dark:text-fg-dim">{repositoryTitle(b.repo)}</span>
            <span class="relative h-2.5 rounded-full bg-neutral-100 dark:bg-white/[0.06]">
              <span
                class="absolute inset-y-0 rounded-full bg-coollabs/80 dark:bg-brand-light/80"
                style="left: {pct(b.from)}%; width: {Math.max(0.6, pct(b.to) - pct(b.from))}%"
              ></span>
              <span class="absolute -inset-y-1 w-0.5 -translate-x-1/2 rounded bg-black dark:bg-white" style="left: {pct(chosen)}%"></span>
            </span>
          </div>
        {/each}
      </div>
      <div class="grid grid-cols-[6.5rem_minmax(0,1fr)] items-center gap-2">
        <label for="restore-until-slider" class="text-[12px] font-medium text-neutral-700 dark:text-fg-dim">Point in time</label>
        <input
          id="restore-until-slider"
          type="range"
          min="0"
          max={steps}
          step="1"
          value={position}
          aria-valuetext={spoken(chosen)}
          oninput={(e) => pick(Number(e.currentTarget.value))}
          {onkeydown}
          class="w-full accent-coollabs dark:accent-brand-light"
        />
      </div>
      <div class="ml-[7rem] flex items-center justify-between gap-4 text-[12px] text-neutral-600 tabular-nums dark:text-fg-dim" aria-hidden="true">
        <span>{shortTime(new Date(start))}</span>
        <span>{shortTime(new Date(end))}</span>
      </div>
    </div>
    <!-- Always present and never hidden, so the warning is spoken when it appears; the date and time field points here
         too. Empty, it takes no room. -->
    <p id="restore-until-gap" role="status" class="flex items-center gap-1 text-[12px] text-neutral-700 dark:text-fg {covered(typed) ? '' : 'mt-1.5'}">
      {#if !covered(typed)}
        <Reicon name="alert-triangle" class="size-3 shrink-0 text-warning-700 dark:text-warning-400" />
        This point in time is outside the restorable periods: choose one inside a restorable period.
      {/if}
    </p>
  </div>
{/if}
