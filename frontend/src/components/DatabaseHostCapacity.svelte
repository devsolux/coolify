<script lang="ts">
  // coolify-rs's own (ADR 0016): the capacity plan of a database host, as the agent computes it for the server's
  // hardware. A stacked bar of the memory budget with a legend that carries every figure (so nothing depends on the
  // shades), then the disk and how many more Redis fit. A shared host's plan (ADR 0021) is the databases' share of the
  // memory, and says so, and its disk is shared with Coolify and its applications.
  import Callout from './Callout.svelte';
  import type { Capacity } from '../lib/databaseHosts.svelte';

  let { capacity, compact = false }: { capacity: Capacity; compact?: boolean } = $props();

  const plan = $derived(capacity.plan);
  const memory = $derived(
    plan
      ? [
          { label: 'System, Docker, SSH, health checks', mb: plan.system, shade: 'bg-neutral-500 dark:bg-white/55' },
          ...(plan.mysql_enabled ? [{ label: 'MySQL', mb: plan.mysql, shade: 'bg-neutral-700 dark:bg-white/80' }] : []),
          ...(plan.postgres_enabled ? [{ label: 'PostgreSQL', mb: plan.postgresql, shade: 'bg-neutral-600 dark:bg-white/70' }] : []),
          { label: 'File cache', mb: plan.cache, shade: 'bg-neutral-300 dark:bg-white/30' },
          { label: 'Left for Redis', mb: plan.left, shade: 'bg-white ring-1 ring-inset ring-neutral-300 dark:bg-transparent dark:ring-white/25' },
        ].filter((p) => p.mb > 0)
      : [],
  );
  const disk = $derived(
    plan
      ? [
          { label: plan.share ? 'Data, shared with Coolify and its applications' : 'Data', gb: plan.disk_data },
          { label: 'Backups on this server', gb: plan.disk_backups },
          { label: plan.share ? 'System and images' : 'System, images and swap', gb: plan.disk_system },
          { label: 'Kept free', gb: plan.disk_free },
        ]
      : [],
  );
  const pct = (mb: number) => (plan && plan.ram > 0 ? Math.max(0, (mb / plan.ram) * 100) : 0);
  const summary = $derived(
    plan ? memory.map((p) => `${p.label} ${p.mb} MB`).join(', ') + ` of ${plan.ram} MB` : '',
  );
</script>

{#if !plan}
  <Callout type="warning" title="No capacity plan">{capacity.error ?? 'The settings do not give a plan yet.'}</Callout>
{:else}
  <div class="flex flex-col gap-4">
    <div>
      <div class="flex items-baseline justify-between gap-3">
        <p class="text-sm font-medium text-black dark:text-fg">{plan.share ? 'Memory for Databases' : 'Memory'}</p>
        <p class="text-[12px] tabular-nums text-neutral-600 dark:text-fg-dim">
          {#if plan.share}
            {plan.ram} of {plan.share.server_ram} MB ({plan.share.percent}%) · {plan.cpus} vCPU
          {:else}
            {plan.ram} MB · {plan.cpus} vCPU
          {/if}
        </p>
      </div>
      <div class="mt-2 flex h-3 w-full overflow-hidden rounded-full bg-neutral-100 dark:bg-white/[0.06]" role="img" aria-label={summary}>
        {#each memory as p (p.label)}
          <span class="h-full {p.shade}" style="width: {pct(p.mb)}%"></span>
        {/each}
      </div>
      <dl class="mt-3 grid gap-x-4 gap-y-1.5 {compact ? '' : 'sm:grid-cols-2'}">
        {#each memory as p (p.label)}
          <div class="flex items-center justify-between gap-3 text-[12px]">
            <dt class="flex min-w-0 items-center gap-2 text-neutral-600 dark:text-fg-dim">
              <span class="size-2.5 shrink-0 rounded-sm {p.shade}" aria-hidden="true"></span>
              <span class="truncate">{p.label}</span>
            </dt>
            <dd class="tabular-nums text-black dark:text-fg">{p.mb} MB</dd>
          </div>
        {/each}
      </dl>
      <p class="mt-2 text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
        {#if plan.redis_count > 0}
          Room for <span class="tabular-nums font-medium text-black dark:text-fg">{plan.redis_count}</span> Redis at
          <span class="tabular-nums">{plan.redis_limit} MB</span> each.
        {:else}
          No room for Redis with these settings.
        {/if}
      </p>
    </div>

    <div>
      <div class="flex items-baseline justify-between gap-3">
        <p class="text-sm font-medium text-black dark:text-fg">Disk</p>
        <p class="text-[12px] tabular-nums text-neutral-600 dark:text-fg-dim">{plan.disk} GB</p>
      </div>
      <dl class="mt-2 grid gap-x-4 gap-y-1.5 {compact ? '' : 'sm:grid-cols-2'}">
        {#each disk as d (d.label)}
          <div class="flex items-center justify-between gap-3 text-[12px]">
            <dt class="text-neutral-600 dark:text-fg-dim">{d.label}</dt>
            <dd class="tabular-nums text-black dark:text-fg">{d.gb} GB</dd>
          </div>
        {/each}
      </dl>
    </div>

    {#if capacity.warning}
      <Callout type="warning" title="Check the plan">{capacity.warning}</Callout>
    {/if}
  </div>
{/if}
