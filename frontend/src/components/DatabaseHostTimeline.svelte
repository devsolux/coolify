<script lang="ts">
  // coolify-rs's own (ADR 0016): the recovery timeline of a database host. One band per engine and repository, from
  // the oldest moment a restore can reach to the newest: PostgreSQL and MySQL to any moment in their restorable period,
  // the daily backups at the moments they were taken, partial runs and safety copies marked apart by shape. The agent
  // computes every period; this only draws it. Each band has a sentence beside it, so nothing depends on seeing the
  // bars, and every end is the agent's: "now" only while the read is live and the newest end is minutes old.
  import { diffForHumans } from '../lib/format';
  import {
    backupStateView,
    repositoryTitle,
    runTime,
    shortTime,
    utcTime,
    type BackupsData,
    type PitrData,
  } from '../lib/databaseHosts.svelte';

  let {
    backups,
    pitr,
    live = true,
    observedAt = null,
    on = true,
    compact = false,
  }: {
    backups: BackupsData | null;
    pitr: PitrData | null;
    /** The read is the server's answer of this moment, not an earlier one. */
    live?: boolean;
    /** When the shown read was taken. */
    observedAt?: string | null;
    /** Backups are on, on this server or in S3. */
    on?: boolean;
    /** The Overview's smaller version: the bands and their length, without the backups' marks. */
    compact?: boolean;
  } = $props();

  interface Mark {
    at: number;
    status: string;
    run: string;
  }

  interface Lane {
    key: string;
    title: string;
    where: string;
    /** A continuous period, or none for backups that restore to their own moment only. */
    from: number | null;
    to: number | null;
    marks: Mark[];
    text: string;
  }

  const DAY = 86_400_000;
  /** An end this close to the moment of a live read is "now". */
  const RECENT = 15 * 60_000;
  const now = Date.now();

  function days(from: number, to: number): string {
    const n = Math.max(0, Math.round((to - from) / DAY));
    if (n === 0) return 'less than a day';
    return n === 1 ? '1 day' : `${n} days`;
  }

  const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

  const lanes = $derived.by<Lane[]>(() => {
    const out: Lane[] = [];
    for (const w of pitr?.postgresql?.repos ?? []) {
      const from = utcTime(w.from)?.getTime();
      const to = utcTime(w.to)?.getTime();
      if (from == null || to == null) continue;
      out.push({
        key: `postgresql-${w.repo}`,
        title: 'PostgreSQL',
        where: repositoryTitle(w.repo),
        from,
        to,
        marks: [],
        text: `Restorable to any moment from ${shortTime(new Date(from))} to ${shortTime(new Date(to))}`,
      });
    }
    const m = pitr?.mysql;
    const mFrom = utcTime(m?.from)?.getTime();
    const mTo = utcTime(m?.to)?.getTime();
    if (m?.repo && mFrom != null && mTo != null) {
      out.push({
        key: 'mysql',
        title: 'MySQL',
        where: repositoryTitle(m.repo),
        from: mFrom,
        to: mTo,
        marks: [],
        text: `Restorable to any moment from ${shortTime(new Date(mFrom))} to ${shortTime(new Date(mTo))}, one database at a time`,
      });
    }
    for (const r of backups?.repositories ?? []) {
      if (r.state !== 'ready') continue;
      const marks: Mark[] = r.runs
        .map((x) => ({ at: runTime(x.run)?.getTime() ?? NaN, status: x.status, run: x.run }))
        .filter((x) => !Number.isNaN(x.at))
        .sort((a, b) => a.at - b.at);
      if (!marks.length) continue;
      const partial = marks.filter((x) => x.status === 'partial').length;
      const safety = marks.filter((x) => x.status === 'safety').length;
      const oldest = marks[0].at;
      const newest = marks[marks.length - 1].at;
      const notes = [
        partial ? `${partial} partial (some parts failed)` : '',
        safety ? plural(safety, 'safety copy', 'safety copies') : '',
      ].filter(Boolean);
      out.push({
        key: `backups-${r.repository}`,
        title: 'Backups',
        where: repositoryTitle(r.repository),
        from: null,
        to: null,
        marks,
        text:
          `${plural(marks.length, 'backup', 'backups')} from ${shortTime(new Date(oldest))} to ${shortTime(new Date(newest))}` +
          (notes.length ? `; ${notes.join(', ')}` : ''),
      });
    }
    return out;
  });

  /** When the read was taken; the scale ends there, and "now" is claimed only for a live read. */
  const readAt = $derived.by(() => {
    if (live) return now;
    const t = observedAt ? new Date(observedAt).getTime() : NaN;
    return Number.isNaN(t) ? now : t;
  });

  // The scale: from the oldest moment any band reaches to the moment of the read.
  const start = $derived.by(() => {
    let s = readAt - DAY;
    for (const l of lanes) {
      if (l.from != null) s = Math.min(s, l.from);
      for (const m of l.marks) s = Math.min(s, m.at);
    }
    return s;
  });
  const end = $derived.by(() => {
    let e = readAt;
    for (const l of lanes) {
      if (l.to != null) e = Math.max(e, l.to);
      for (const m of l.marks) e = Math.max(e, m.at);
    }
    return e;
  });
  const span = $derived(Math.max(1, end - start));
  const pct = (t: number) => Math.min(100, Math.max(0, ((t - start) / span) * 100));
  // A mark stays whole inside the track, also at either end.
  const markAt = (t: number) => `clamp(6px, ${pct(t)}%, calc(100% - 6px))`;
  const at = (t: number) => `${pct(t)}%`;
  const width = (from: number, to: number) => `${Math.max(0.6, Math.min(100, ((to - from) / span) * 100))}%`;

  const oldest = $derived(lanes.length ? Math.min(...lanes.map((l) => l.from ?? l.marks[0]?.at ?? now)) : null);
  const newest = $derived(lanes.length ? Math.max(...lanes.map((l) => l.to ?? l.marks[l.marks.length - 1]?.at ?? 0)) : null);
  const summary = $derived.by(() => {
    if (oldest == null || newest == null) return 'Nothing to restore yet';
    const toNow = live && now - newest < RECENT;
    const tail = toNow ? 'now' : shortTime(new Date(newest));
    const age = !live && observedAt ? ` (as read ${diffForHumans(observedAt)})` : '';
    return `Restorable from ${shortTime(new Date(oldest))} to ${tail}${age}`;
  });

  // Complete: a filled dot. Partial: a diamond, darker, so it reads apart without its color. Safety: a ring.
  const markShape: Record<string, string> = {
    complete: 'size-2.5 rounded-full bg-coollabs dark:bg-brand-light',
    partial: 'size-2 rotate-45 rounded-[1px] bg-warning-700 dark:bg-warning-400',
    safety: 'size-2.5 rounded-full bg-white ring-2 ring-coollabs dark:bg-neutral-900 dark:ring-brand-light',
  };
  const used = $derived(new Set(lanes.flatMap((l) => l.marks.map((m) => m.status))));
</script>

<figure class="flex flex-col gap-3" aria-label="Recovery timeline">
  <figcaption class="text-[13px] font-medium text-black dark:text-fg">{summary}</figcaption>
  {#if lanes.length === 0}
    <p class="text-[13px] text-neutral-600 dark:text-fg-dim">
      {on
        ? 'No backup has been taken yet. The first one runs on schedule.'
        : 'Backups are off, so there is nothing to restore from.'}
    </p>
  {:else}
    <ul class="flex flex-col {compact ? 'gap-2' : 'gap-4'}">
      {#each lanes as l (l.key)}
        <li class="grid grid-cols-1 gap-1 sm:grid-cols-[9rem_minmax(0,1fr)] sm:items-center sm:gap-3">
          <div class="min-w-0">
            <span class="block text-[13px] font-medium text-black dark:text-fg">{l.title}</span>
            <span class="block text-[12px] text-neutral-600 dark:text-fg-dim">
              {l.where}{#if compact && l.from != null && l.to != null}{' '}· {days(l.from, l.to)}{/if}
            </span>
          </div>
          <div class="min-w-0">
            <div
              class="relative {compact ? 'h-2.5' : 'h-4'} w-full rounded-full bg-neutral-100 dark:bg-white/[0.06]"
              aria-hidden="true"
            >
              {#if l.from != null && l.to != null}
                <div
                  class="absolute inset-y-0 rounded-full bg-coollabs/80 dark:bg-brand-light/80"
                  style="left: {at(l.from)}; width: {width(l.from, l.to)}"
                ></div>
              {/if}
              {#if !compact}
                {#each l.marks as m (m.run)}
                  <span
                    class="absolute top-1/2 -translate-x-1/2 -translate-y-1/2 {markShape[m.status] ?? markShape.complete}"
                    style="left: {markAt(m.at)}"
                    title="{shortTime(new Date(m.at))} · {backupStateView(m.status).label}"
                  ></span>
                {/each}
              {:else if l.marks.length}
                <div
                  class="absolute inset-y-0 rounded-full bg-coollabs/40 dark:bg-brand-light/40"
                  style="left: {at(l.marks[0].at)}; width: {width(l.marks[0].at, l.marks[l.marks.length - 1].at)}"
                ></div>
              {/if}
            </div>
            <p class="mt-1 text-[12px] leading-4 text-neutral-600 dark:text-fg-dim">{l.text}.</p>
          </div>
        </li>
      {/each}
    </ul>
    {#if !compact}
      <div class="flex flex-col gap-2 text-[12px] text-neutral-600 sm:pl-[10.5rem] dark:text-fg-dim">
        <div class="flex items-center justify-between gap-4 tabular-nums" aria-hidden="true">
          <span>{shortTime(new Date(start))}</span>
          <span>{live ? 'Now' : shortTime(new Date(end))}</span>
        </div>
        <ul class="flex flex-wrap items-center gap-x-4 gap-y-1" aria-label="Legend">
          <li class="flex items-center gap-1.5">
            <span class="h-2.5 w-5 rounded-full bg-coollabs/80 dark:bg-brand-light/80" aria-hidden="true"></span>
            Any moment
          </li>
          {#each ['complete', 'partial', 'safety'] as s (s)}
            {#if used.has(s)}
              <li class="flex items-center gap-1.5">
                <span class="inline-flex size-3 items-center justify-center" aria-hidden="true"><span class={markShape[s]}></span></span>
                {backupStateView(s).label}
              </li>
            {/if}
          {/each}
        </ul>
      </div>
    {/if}
  {/if}
</figure>
