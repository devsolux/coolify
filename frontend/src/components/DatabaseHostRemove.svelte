<script lang="ts">
  // coolify-rs's own (ADR 0016): removing a database host. coolify-rs stops managing the server and its databases keep
  // running. Remove runs a task on the server, which by default leaves the timers and the agent; Forget Host only drops
  // coolify-rs's records, for a server that is gone or whose setup failed. Both need the server's name typed and the
  // password. Owners and admins only.
  import Callout from './Callout.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import DatabaseHostTaskSheet from './DatabaseHostTaskSheet.svelte';
  import { ApiError } from '../lib/api';
  import { focusAfterUpdate } from '../lib/focus';
  import { router } from '../lib/router.svelte';
  import { session } from '../lib/session.svelte';
  import { notify } from '../lib/toast.svelte';
  import { databaseHostsUi, hostNav, type Job, type Placement } from '../lib/databaseHosts.svelte';

  let {
    uuid,
    server,
    placement,
    hostState,
    onchanged,
  }: {
    uuid: string;
    /** Where the host runs (ADR 0021): a shared host is limited to what is its own, and its pages say so. */
    placement: Placement;
    /** The server's name, typed to confirm. */
    server: string;
    /** The host's state: a host that was never set up can only be forgotten. */
    hostState: string;
    /** A removal was started and its sheet closed before it succeeded: the host's state changed. */
    onchanged?: () => unknown | Promise<unknown>;
  } = $props();

  let asking = $state<'remove' | 'forget' | null>(null);
  let job = $state<Job | null>(null);
  let removed = $state(false);
  let opener: HTMLElement | null = null;
  const setUp = $derived(hostState !== 'error');
  const skipPassword = $derived(!!session.info?.user.skip_password_confirmation);

  function ask(which: 'remove' | 'forget', e: MouseEvent) {
    opener = e.currentTarget as HTMLElement;
    asking = which;
  }

  async function remove(password: string, selected: string[]): Promise<string | void> {
    // Removing the agent stops the timers too: they run it.
    const removeAgent = selected.includes('remove_agent');
    try {
      job = (
        await databaseHostsUi.remove(uuid, {
          password,
          confirm: server,
          stop_timers: removeAgent || selected.includes('stop_timers'),
          remove_agent: removeAgent,
        })
      ).job;
    } catch (e) {
      const wrong = e instanceof ApiError ? e.field('password') : undefined;
      if (wrong) return wrong;
      throw e;
    }
  }

  async function forget(password: string): Promise<string | void> {
    try {
      await databaseHostsUi.forget(uuid, { password, confirm: server });
    } catch (e) {
      const wrong = e instanceof ApiError ? e.field('password') : undefined;
      if (wrong) return wrong;
      throw e;
    }
    notify.ok('Database host forgotten', `Coolify no longer manages ${server}. Nothing on the server changed.`);
    await hostNav.load();
    router.go('/database-hosts');
  }

  async function closeSheet() {
    job = null;
    if (removed) {
      router.go('/database-hosts');
      return;
    }
    // A removal that runs on, or failed, changed the host's state: the page reads it again first, which may take this
    // section away; focus then goes to the first heading on screen.
    await onchanged?.();
    focusAfterUpdate(opener?.isConnected ? opener : null, () =>
      [...document.querySelectorAll<HTMLElement>('main h1, main h2, main h3')].find((h) => h.getClientRects().length > 0),
    );
  }
</script>

<SettingsSection
  title="Remove Database Host"
  description="Coolify stops managing this server. Its databases keep running, with their data, accounts and certificates."
>
  <div class="flex flex-col gap-3">
    {#if setUp}
      <p class="text-[13px] leading-5 text-neutral-600 dark:text-fg-dim">
        {placement === 'shared'
          ? 'Afterwards Coolify no longer looks after these databases, and the rest of the server is unchanged.'
          : 'Afterwards the server is an ordinary server in Coolify again.'}
        A removed host is not added again: to manage its databases here later, recover its backups onto another server.
      </p>
    {:else}
      <Callout type="info" title="Never set up">
        The setup of this host did not finish, so there is nothing to remove on the server. Forget it to use the server
        for something else.
      </Callout>
    {/if}
    <div class="flex flex-wrap items-center gap-2">
      {#if setUp}
        <button type="button" class="button button-error w-fit" disabled={!!job} onclick={(e) => ask('remove', e)}>Remove Database Host</button>
      {/if}
      <button type="button" class="button w-fit" disabled={!!job} onclick={(e) => ask('forget', e)}>Forget Host</button>
    </div>
    {#if setUp}
      <p class="text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
        Forget Host is for a server that is gone for good: Coolify drops its records of the host without reaching the
        server, and changes nothing on it.
      </p>
    {/if}
  </div>
</SettingsSection>

{#if asking === 'remove'}
  <ConfirmModal
    title="Remove this database host?"
    checkboxes={[
      {
        id: 'stop_timers',
        label: 'Stop the Timers',
        actions: ['Stops the backups, the health checks and the maintenance window on the server.'],
      },
      {
        id: 'remove_agent',
        label: 'Stop the Timers and Remove the Agent',
        actions: [
          'Removes the agent, its units and the port guard, and so stops the backups, the health checks and the maintenance window, which run the agent.',
          placement === 'shared'
            ? "If a container of the database host publishes a port beyond the server, the removal stops instead and the agent stays, to keep that port guarded."
            : 'If a container publishes a port beyond the server, the removal stops instead and the agent stays, to keep that port guarded.',
        ],
        defaultWarning: 'The agent stays on the server, for the timers and its command line.',
      },
    ]}
    actions={[
      `Coolify stops managing ${server}: its pages, tasks and alerts in Coolify end.`,
      'The databases keep running on the server, with their data, accounts and certificates.',
      'A removed host is not added again. To manage its databases in Coolify later, recover its backups onto another server.',
    ]}
    warningMessage="Applications keep connecting as before. Unless you stop the timers, the host keeps backing itself up and checking its health, but nobody watches it from Coolify any more."
    confirmationText={server}
    confirmationLabel="Type the server name to confirm"
    shortConfirmationLabel="Server name"
    confirmWithPassword={!skipPassword}
    step2ButtonText={skipPassword ? 'Remove' : 'Continue'}
    step3ButtonText="Remove"
    onconfirm={remove}
    onclose={() => {
      asking = null;
      if (!job) focusAfterUpdate(opener);
    }}
  />
{:else if asking === 'forget'}
  <ConfirmModal
    title="Forget this database host?"
    actions={[
      `Coolify drops its records of the host on ${server}, without reaching the server.`,
      'Nothing on the server changes: its databases, timers and agent stay as they are.',
      'The tasks stay in Activity until they expire.',
      ...(setUp
        ? ['This cannot be undone. A host that still runs is not added to Coolify again: only a recovery onto another server brings its databases back.']
        : []),
    ]}
    warningMessage="Use this only when the server is gone for good, or when its setup failed. A host that still runs keeps backing itself up into the same place."
    confirmationText={server}
    confirmationLabel="Type the server name to confirm"
    shortConfirmationLabel="Server name"
    confirmWithPassword={!skipPassword}
    step2ButtonText={skipPassword ? 'Forget' : 'Continue'}
    step3ButtonText="Forget"
    onconfirm={(password) => forget(password)}
    onclose={() => {
      asking = null;
      focusAfterUpdate(opener);
    }}
  />
{/if}

{#if job}
  <DatabaseHostTaskSheet
    server={uuid}
    {job}
    done="Coolify no longer manages this server. Its databases keep running."
    onclose={closeSheet}
    onended={(j) => {
      removed = j.state === 'succeeded';
      if (removed) hostNav.load();
    }}
  />
{/if}
