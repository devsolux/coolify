<script lang="ts">
  // Port of upstream livewire/server/show.blade.php (General). Validation runs
  // over SSH (ADR 0009); fetching server details is not ported yet.
  import Reicon from '../components/Reicon.svelte';
  import ServerProviderLink from '../components/ServerProviderLink.svelte';
  import Callout from '../components/Callout.svelte';
  import ServerTransferFinish from '../components/ServerTransferFinish.svelte';
  import { link } from '../lib/router.svelte';
  import { post as pagePost, failure as pageFailure } from '../lib/serverApi';
  import Empty from '../components/Empty.svelte';
  import FormInput from '../components/FormInput.svelte';
  import Listbox from '../components/Listbox.svelte';
  import UnsavedBar from '../components/UnsavedBar.svelte';
  import StatusBadge from '../components/StatusBadge.svelte';
  import SettingsSection from '../components/SettingsSection.svelte';
  import ConfirmModal from '../components/ConfirmModal.svelte';
  import ServerLayout from '../components/ServerLayout.svelte';
  import ProcessDialog from '../components/ProcessDialog.svelte';
  import ValidateServer from '../components/ValidateServer.svelte';
  import { sanitizeHtml } from '../lib/sanitize';
  import { api, serversUi, ApiError, type ServerDetail, type ServerFacts, type ValidationProgress } from '../lib/api';
  import { get, post, failure } from '../lib/serverApi';
  import { loadServerContext } from '../lib/serverPage.svelte';
  import { session } from '../lib/session.svelte';
  import { notify } from '../lib/toast.svelte';

  let { uuid }: { uuid: string } = $props();

  type Form = { name: string; description: string; ip: string; user: string; port: string; connectionTimeout: string; serverTimezone: string; wildcardDomain: string; publicIpv4: string; publicIpv6: string };

  let facts = $state<ServerFacts | null>(null);
  let missing = $state(false);
  let form = $state<Form | null>(null);
  let saved = $state<Form | null>(null);
  let role = $state<string>('both');
  // The saved role; `role` follows the picker.
  let committedRole = $state<string>('both');
  let timezones = $state<string[]>([]);
  let saving = $state(false);
  let error = $state<ApiError | null>(null);
  let confirmBoth = $state(false);
  let validating = $state(false);
  let progress = $state<ValidationProgress | null>(null);
  let validationLogs = $state<string | null>(null);
  let poll: ReturnType<typeof setTimeout> | undefined;

  const canEdit = $derived(session.isAdmin);
  const dirty = $derived(!!form && !!saved && JSON.stringify(form) !== JSON.stringify(saved));

  async function load() {
    const ctx = await loadServerContext(uuid, 'general');
    if (!ctx) {
      missing = true;
      return;
    }
    facts = ctx.facts;
    document.title = `${ctx.facts.name.slice(0, 24)} | Server | coolify-rs`;
    const d = await api.get<ServerDetail>(`/servers/${encodeURIComponent(uuid)}`);
    const f: Form = {
      name: d.name,
      description: d.description ?? '',
      ip: d.ip,
      user: d.user,
      port: String(d.port),
      connectionTimeout: String(d.settings.connection_timeout),
      serverTimezone: d.settings.server_timezone,
      wildcardDomain: d.settings.wildcard_domain ?? '',
      publicIpv4: d.settings.public_ipv4 ?? '',
      publicIpv6: d.settings.public_ipv6 ?? '',
    };
    saved = { ...f };
    form = { ...f };
    role = d.settings.server_role ?? (d.settings.is_build_server ? 'build' : 'both');
    committedRole = role;
    const v = await serversUi.validation(uuid);
    validationLogs = v.validation_logs;
    details = await get<Details>(`/server-page/${encodeURIComponent(uuid)}/details`).catch(() => null);
  }

  type Gpu = { index: number | string; uuid: string; name: string; memory_mb: number };
  type Details = {
    metadata: { os?: string; arch?: string; kernel?: string; cpus?: number | string; memory_bytes?: number; uptime_since?: string; gpus?: Gpu[] | null; nvidia_container_toolkit?: boolean } | null;
    docker_version: string | null;
    compose_version: string | null;
  };
  let details = $state<Details | null>(null);
  let fetchingDetails = $state(false);
  const hasMetadata = $derived(!!details?.metadata && Object.keys(details.metadata).length > 0);

  /** `refreshServerMetadata`. */
  async function refreshDetails() {
    fetchingDetails = true;
    try {
      const r = await post<{ message: string }>(`/server-page/${encodeURIComponent(uuid)}/details`);
      details = await get<Details>(`/server-page/${encodeURIComponent(uuid)}/details`);
      notify.success(r.message);
    } catch (e) {
      failure(e);
    } finally {
      fetchingDetails = false;
    }
  }
  /** `checkLocalhostConnection`. */
  async function checkLocalhost() {
    try {
      if (dirty) await save();
      const r = await post<{ message: string }>(`/server-page/${encodeURIComponent(uuid)}/check-localhost`);
      notify.success(r.message);
      await load();
    } catch (e) {
      failure(e);
    }
  }
  $effect(() => {
    void uuid;
    load();
  });
  serversUi.timezones().then((t) => (timezones = t));

  async function save() {
    if (!form) return;
    saving = true;
    error = null;
    try {
      await api.patch(`/servers/${encodeURIComponent(uuid)}`, {
        name: form.name,
        description: form.description,
        ip: form.ip,
        user: form.user,
        port: form.port === '' ? null : Number(form.port),
        connection_timeout: form.connectionTimeout === '' ? null : Number(form.connectionTimeout),
        server_timezone: form.serverTimezone,
        wildcard_domain: form.wildcardDomain === '' ? null : form.wildcardDomain,
        // `Server/Show::syncData()`: the public IPs of localhost are the instance settings.
        ...(facts?.is_localhost
          ? {}
          : {
              public_ipv4: form.publicIpv4.trim() === '' ? null : form.publicIpv4,
              public_ipv6: form.publicIpv6.trim() === '' ? null : form.publicIpv6,
            }),
      });
      if (form.wildcardDomain === '' && saved?.wildcardDomain) await post(`/server-page/${encodeURIComponent(uuid)}/clear-wildcard`);
      notify.success('Server settings updated.');
      saved = { ...form };
      await load();
    } catch (e) {
      error = e instanceof ApiError ? e : new ApiError(0, String(e));
      if (!Object.keys(error.errors).length) notify.error(error.message);
    } finally {
      saving = false;
    }
  }

  async function saveRole(next: string) {
    try {
      await api.patch(`/servers/${encodeURIComponent(uuid)}`, { server_role: next });
      role = committedRole = next;
      notify.success('Server settings updated.');
    } catch (e) {
      role = committedRole;
      notify.error(e instanceof ApiError ? (Object.values(e.errors).flat()[0] ?? e.message) : String(e));
    }
  }

  /** `requestServerRoleChange`: switching to "both" from another role asks first. */
  function requestRole(next: string) {
    if (next === 'both' && committedRole !== 'both') {
      role = committedRole;
      confirmBoth = true;
      return;
    }
    saveRole(next);
  }

  /** `validateServer`, then the component's checkpoints until the job ends. */
  async function validate() {
    clearTimeout(poll);
    progress = null;
    background = false;
    validating = true;
    try {
      await serversUi.validate(uuid);
    } catch (e) {
      validating = false;
      if (e instanceof ApiError && e.status === 501) {
        notify.info('Not available in coolify-rs yet', 'Validating this server needs a feature coolify-rs does not have yet.');
      } else {
        notify.error('Cannot revalidate', e instanceof ApiError ? e.message : String(e));
      }
      return;
    }
    watch();
  }

  async function watch() {
    const v = await serversUi.validation(uuid);
    progress = v.progress;
    validationLogs = v.validation_logs;
    if (v.progress?.running) {
      poll = setTimeout(watch, 1000);
      return;
    }
    if (background) {
      // v4.7.5 `background-validation-finished`: the dialog was opened for a background
      // validation job, which does not drive its checkpoints; it closes when the job ends.
      background = false;
      validating = false;
      await load();
      return;
    }
    if (v.progress && !v.progress.error) {
      notify.ok('Server validated.');
      await load();
    } else {
      // The flags may have changed either way.
      const ctx = await loadServerContext(uuid, 'general');
      if (ctx) facts = ctx.facts;
    }
  }

  /** `:open="$isValidating"`: a validation that runs in the background opens the dialog. */
  let background = $state(false);
  $effect(() => {
    void uuid;
    serversUi
      .validation(uuid)
      .then((v) => {
        if (!v.progress?.running || validating) return;
        background = true;
        progress = v.progress;
        validating = true;
        watch();
      })
      .catch(() => {});
  });

  $effect(() => () => clearTimeout(poll));

  const err = (k: string) => error?.field(k);

  let takingBack = $state(false);
  /** `Show::enableManagement`. */
  async function enableManagement(): Promise<string | void> {
    try {
      const r = await pagePost<{ message?: string }>(`/server-page/${encodeURIComponent(uuid)}/transfer/enable-management`);
      if (r.message) notify.success(r.message);
      location.reload();
    } catch (e) {
      pageFailure(e);
    } finally {
      takingBack = false;
    }
  }
</script>

{#if takingBack && facts}
  <ConfirmModal
    title="Take back a transferred server?"
    confirmWithPassword={false}
    step2ButtonText="I understand, enable management"
    confirmationText={facts.name}
    confirmationLabel="Enter the server name to take the server back."
    shortConfirmationLabel="Server name"
    actions={[
      'This instance starts to run deployments, webhooks, scheduled tasks, backups, proxy updates, and monitoring for this server again.',
      'The server records that this instance owns it. The next time the other instance connects to the server, it stops managing it automatically.',
      'Sentinel on the server is reconfigured to send its data to this instance.',
      'This instance takes back its DNS records and shows the steps that finish the take back: webhooks, DNS, Sentinel, backups, and runners.',
    ]}
    onconfirm={enableManagement}
    onclose={() => (takingBack = false)}
  />
{/if}

{#snippet serverDetails()}
  {#if hasMetadata && details?.metadata}
    {@const meta = details.metadata}
    <dl class="mt-4 grid gap-x-6 gap-y-5 border-t border-neutral-200 pt-4 sm:grid-cols-2 lg:grid-cols-3 dark:border-white/[0.08]">
      {#each [['Operating system', meta.os ?? 'N/A'], ['Architecture', meta.arch ?? 'N/A'], ['Kernel', meta.kernel ?? 'N/A'], ['CPU cores', meta.cpus ?? 'N/A'], ['Memory', meta.memory_bytes != null ? `${Math.round((meta.memory_bytes / 1073741824) * 10) / 10} GB` : 'N/A'], ['Docker version', details.docker_version ?? 'N/A'], ['Compose version', details.compose_version ?? 'N/A'], ['Up since', meta.uptime_since ?? 'N/A']] as [label, value] (label)}
        <div>
          <dt class="text-xs font-medium text-neutral-500 dark:text-fg-dim">{label}</dt>
          <dd class="mt-1 text-sm font-medium text-neutral-950 dark:text-fg">{value}</dd>
        </div>
      {/each}
    </dl>
    {#if meta.gpus == null || meta.gpus.length > 0}
      <div class="mt-5">
        <p class="text-xs font-medium text-neutral-500 dark:text-fg-dim">GPUs</p>
        <div class="mt-2 text-[12px] leading-5 text-neutral-600 dark:text-fg-dim">
          {#if meta.gpus == null}
            <p>Not checked yet. Refresh to find GPUs.</p>
          {:else}
            <ul>
              {#each meta.gpus as gpu (gpu.uuid)}
                <li><span class="font-mono font-medium text-neutral-950 dark:text-fg">{gpu.index}</span> · {gpu.name} · {Math.round((gpu.memory_mb / 1024) * 10) / 10} GB · <span class="font-mono">{gpu.uuid}</span></li>
              {/each}
            </ul>
            {#if !meta.nvidia_container_toolkit}
              <p class="mt-1 text-warning-900 dark:text-warning">
                NVIDIA Container Toolkit not found. Containers cannot use these GPUs until you
                <a href="https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html" class="underline" target="_blank" rel="noreferrer">install it</a> and restart Docker.
              </p>
            {/if}
          {/if}
        </div>
      </div>
    {/if}
  {/if}
{/snippet}

{#snippet forceDisabledCallout()}
  <!-- Port of upstream livewire/server/partials/force-disabled-callout.blade.php. -->
  {#if facts?.can_be_re_enabled}
    <Callout type="danger" title="Server disabled" class="mb-4">
      coolify-rs disabled this server because it was unreachable for more than 7 days. coolify-rs does not connect to it. Correct the connection settings,
      then click <strong>Validate connection</strong>. When the connection works, the server is enabled again.
    </Callout>
  {/if}
{/snippet}

{#snippet hostKeyChangedCallout()}
  <!-- v4.7.5 livewire/server/show.blade.php: outside the layout switch, so that the localhost server shows it too. -->
  {#if facts?.ssh_host_key_changed}
    <Callout type="danger" title="The SSH host key of this server changed" class="mb-4">
      The server sent a host key that does not match the key that coolify-rs trusts. Check it on the
      <a href={`/server/${uuid}/security#server-host-key-section`} use:link class="underline">Security</a> page.
    </Callout>
  {/if}
{/snippet}

{#snippet refreshDetailsButton()}
  <span class="relative inline-flex" title={facts?.functional ? undefined : 'Validate the connection first.'}>
    <button type="button" class="button" disabled={!facts?.functional || fetchingDetails} onclick={refreshDetails}>
      <Reicon name="refresh" class="size-3.5" />
      {hasMetadata ? 'Refresh details' : 'Fetch server details'}
    </button>
  </span>
{/snippet}

{#snippet previousValidation()}
  {#if validationLogs}
    <SettingsSection title="Previous validation output" description="The latest output produced while checking this server.">
      <div class="max-h-72 overflow-auto rounded-lg bg-neutral-950 p-4 font-mono text-xs leading-5 text-neutral-300">{@html sanitizeHtml(validationLogs)}</div>
    </SettingsSection>
  {/if}
{/snippet}

{#if missing}
  <div class="application-settings-form w-full">
    <Empty title="Server not found" description="It may have been deleted, or it belongs to another team." iconName="servers" size="lg" />
  </div>
{:else if facts}
  <ServerLayout name={facts.name}>
    {@render hostKeyChangedCallout()}
    {#if facts.is_localhost && form}
      <!-- Port of upstream livewire/server/partials/localhost-general.blade.php. -->
      <form
        onsubmit={(e) => {
          e.preventDefault();
          save();
        }}
        class="application-settings-form flex flex-col gap-6"
      >
        <UnsavedBar {dirty} {saving} onsave={save} onreset={() => ((form = { ...saved! }), (error = null))} />
        <SettingsSection id="server-overview-section" title="Server overview" description="Operating system and hardware details for the server running this coolify-rs instance.">
          {#snippet actions()}
            {@render refreshDetailsButton()}
            <button type="button" class="button" {...facts?.functional ? {} : { ishighlighted: '' }} disabled={!canEdit} onclick={checkLocalhost}>
              <Reicon name={facts?.functional ? 'refresh' : 'alert-circle'} class="size-3.5" />
              {facts?.functional ? 'Revalidate connection' : 'Validate connection'}
            </button>
          {/snippet}
          {@render forceDisabledCallout()}
          <div class="flex items-start gap-3">
            <div class="flex size-9 shrink-0 items-center justify-center rounded-lg bg-neutral-100 text-neutral-600 dark:bg-white/[0.06] dark:text-fg-dim">
              <Reicon name="servers" class="size-4.5" />
            </div>
            <div>
              <p class="text-sm font-medium text-neutral-950 dark:text-fg">Localhost</p>
              <p class="mt-1 text-xs leading-5 text-neutral-500 dark:text-fg-dim">
                {#if facts.functional}
                  The server is reachable, validated, and ready to host resources.
                {:else}
                  Validate the local Docker connection before using this server.
                {/if}
              </p>
            </div>
          </div>
          {@render serverDetails()}
        </SettingsSection>
        {@render previousValidation()}
        <SettingsSection id="server-connection-section" title="Connection" description="Configure how coolify-rs identifies and connects to this server.">
          <div class="grid gap-4 sm:grid-cols-2">
            <FormInput id="name" label="Name" required disabled={!canEdit} bind:value={form.name} error={err('name')} />
            <FormInput id="description" label="Description" disabled={!canEdit} bind:value={form.description} error={err('description')} />
          </div>
          <div class="mt-4 grid gap-4 lg:grid-cols-3">
            <FormInput type="password" id="ip" label="IP address or domain" helper="Enter a hostname or IP address without http:// or https://." required disabled={!canEdit} bind:value={form.ip} error={err('ip')} />
            <FormInput id="user" label="SSH user" required disabled={!canEdit} bind:value={form.user} error={err('user')} />
            <FormInput type="number" id="port" label="SSH port" required disabled={!canEdit} bind:value={form.port} error={err('port')} />
          </div>
          <div class="mt-4 grid gap-4 lg:grid-cols-3">
            <FormInput type="number" id="connectionTimeout" label="Connection timeout" helper="Seconds to wait before an SSH connection fails." min="1" max="300" required disabled={!canEdit} bind:value={form.connectionTimeout} error={err('connection_timeout')} />
            <Listbox searchable id="serverTimezone" label="Server timezone" helper="Used for backup schedules, cron jobs, and displayed timestamps." searchPlaceholder="Search timezones" searchEmptyText="No matching timezone" disabled={!canEdit} bind:value={form.serverTimezone} options={timezones.map((t) => ({ value: t, label: t }))} />
            <FormInput placeholder="https://example.com" id="wildcardDomain" label="Wildcard domain" helper="New resources can receive generated subdomains from this domain." disabled={!canEdit} bind:value={form.wildcardDomain} error={err('wildcard_domain')} />
          </div>
        </SettingsSection>
      </form>
    {:else if form}
      <form
        onsubmit={(e) => {
          e.preventDefault();
          save();
        }}
        class="application-settings-form flex flex-col gap-6"
      >
        <UnsavedBar {dirty} {saving} onsave={save} onreset={() => ((form = { ...saved! }), (error = null))} />
        <SettingsSection title="Connection" description="Configure how coolify-rs identifies, reaches, and validates this server.">
          {#snippet badges()}
            {#if facts?.transferred}
              <StatusBadge label="Transferred away" type="warning" />
            {:else}
              <StatusBadge label={facts?.functional ? 'Ready' : 'Validation required'} type={facts?.functional ? 'success' : 'warning'} />
            {/if}
          {/snippet}
          {#snippet actions()}
            <ServerProviderLink uuid={uuid} onlinked={load} />
            {#if !facts?.transferred}
              <button
                type="button"
                class="button"
                {...facts?.functional ? {} : { ishighlighted: '' }}
                disabled={!canEdit}
                onclick={validate}
              >
                <Reicon name={facts?.functional ? 'refresh' : 'alert-circle'} class="size-3.5" />
                {facts?.functional ? 'Revalidate connection' : 'Validate connection'}
              </button>
            {/if}
            {#if facts?.transferred && !facts.is_coolify_host}
              <button type="button" class="button button-error" disabled={!canEdit} onclick={() => (takingBack = true)}>
                <Reicon name="alert-triangle" class="size-3.5" />
                Enable management
              </button>
            {/if}
          {/snippet}
          {#if facts?.transferred}
            <Callout type="danger" title="Transferred to another instance" class="mb-4">
              This server was transferred to
              <strong>{facts.transfer_target_url || 'another coolify-rs instance'}</strong>,
              which manages it now. Use that instance. To undo the transfer, use
              <a href={`/server/${uuid}/transfer`} use:link class="underline">Transfer back</a>. Keep this archive until you are sure: it is the
              copy that an undo uses.
            </Callout>
          {/if}
          <ServerTransferFinish {uuid} />

          {@render forceDisabledCallout()}

          <div class="grid gap-4 sm:grid-cols-2">
            <FormInput id="name" label="Name" required disabled={!canEdit} bind:value={form.name} error={err('name')} />
            <FormInput id="description" label="Description" disabled={!canEdit} bind:value={form.description} error={err('description')} />
          </div>
          <div class="mt-4 grid gap-4 lg:grid-cols-3">
            <FormInput
              type="password"
              id="ip"
              label="IP address or domain"
              helper="Enter a hostname or IP address without http:// or https://."
              required
              disabled={!canEdit || facts.transferred}
              bind:value={form.ip}
              error={err('ip')}
            />
            <FormInput id="user" label="SSH user" required disabled={!canEdit || facts.transferred} bind:value={form.user} error={err('user')} />
            <FormInput type="number" id="port" label="SSH port" required disabled={!canEdit || facts.transferred} bind:value={form.port} error={err('port')} />
          </div>
          <div class="mt-4 grid gap-4 lg:grid-cols-3">
            <FormInput
              type="number"
              id="connectionTimeout"
              label="Connection timeout"
              helper="Seconds to wait before an SSH connection fails."
              min="1"
              max="300"
              required
              disabled={!canEdit}
              bind:value={form.connectionTimeout}
              error={err('connection_timeout')}
            />
            <Listbox
              searchable
              id="serverTimezone"
              label="Server timezone"
              helper="Used for backups, cron jobs, and displayed timestamps."
              searchPlaceholder="Search timezones"
              searchEmptyText="No matching timezone"
              disabled={!canEdit}
              bind:value={form.serverTimezone}
              options={timezones.map((t) => ({ value: t, label: t }))}
            />
            {#if !facts.is_swarm_worker && role !== 'build'}
              <FormInput
                placeholder="https://example.com"
                id="wildcardDomain"
                label="Wildcard domain"
                helper="New resources can receive generated subdomains from this domain."
                disabled={!canEdit}
                bind:value={form.wildcardDomain}
                error={err('wildcard_domain')}
              />
            {/if}
          </div>
          {#if !facts.is_swarm_worker && role !== 'build'}
            <div class="mt-4 grid gap-4 lg:grid-cols-3">
              <FormInput
                id="publicIpv4"
                label="Public IPv4"
                placeholder="203.0.113.10"
                helper="Set this when coolify-rs connects to the server over a private network. DNS checks and DNS records use this address instead of the IP address above."
                disabled={!canEdit || validating}
                bind:value={form.publicIpv4}
                error={err('public_ipv4')}
              />
              <FormInput
                id="publicIpv6"
                label="Public IPv6"
                placeholder="2001:db8::10"
                helper="Set this when coolify-rs connects to the server over a private network. DNS checks and DNS records use this address instead of the IP address above."
                disabled={!canEdit || validating}
                bind:value={form.publicIpv6}
                error={err('public_ipv6')}
              />
            </div>
          {/if}
          <div class="mt-4 border-t border-neutral-200 pt-4 dark:border-white/[0.08]">
            <Listbox
              id="serverRole"
              label="Server role"
              helper="Builds can use large amounts of CPU and memory. Deployments on the same server can become slow or unreachable during a build. GitHub Actions runners need the Builds only or the Deployments and builds role."
              disabled={!canEdit}
              bind:value={role}
              onchange={(v) => requestRole(v)}
              options={[
                { value: 'deployment', label: 'Deployments only', description: 'Runs your resources. Images are built on a build server.' },
                { value: 'build', label: 'Builds only', description: 'The only role that builds images for other servers. Can also run GitHub Actions runners.' },
                { value: 'both', label: 'Deployments and builds', description: 'Builds and runs only the resources on this server. Not used as a build server for other servers. Can also run GitHub Actions runners.' },
              ]}
            />
          </div>
        </SettingsSection>

        <SettingsSection title="Server overview" description="Provider state, operating system, and hardware details.">
          {#snippet actions()}
            {@render refreshDetailsButton()}
          {/snippet}
          <div class="flex items-start gap-3">
            <div class="flex size-9 shrink-0 items-center justify-center rounded-lg bg-neutral-100 text-neutral-600 dark:bg-white/[0.06] dark:text-fg-dim">
              <Reicon name="servers" class="size-4.5" />
            </div>
            <div class="min-w-0">
              <p class="truncate text-sm font-medium text-neutral-950 dark:text-fg">{facts.name}</p>
              <p class="mt-1 text-xs leading-5 text-neutral-500 dark:text-fg-dim">
                {#if facts.transferred}
                  This server was migrated away from this coolify-rs instance and cannot be managed here.
                {:else if facts.functional}
                  The server is reachable, validated, and ready to host resources.
                {:else}
                  Validate the SSH connection before using this server.
                {/if}
              </p>
            </div>
          </div>
          {@render serverDetails()}
        </SettingsSection>

        {#if validationLogs}
          <SettingsSection title="Previous validation output" description="The latest output produced while checking this server.">
            <div class="max-h-72 overflow-auto rounded-lg bg-neutral-950 p-4 font-mono text-xs leading-5 text-neutral-300">
              {@html sanitizeHtml(validationLogs)}
            </div>
          </SettingsSection>
        {/if}
      </form>
    {/if}
  </ServerLayout>
{/if}

{#if validating}
  <ProcessDialog title="Validate and configure" closeWithX mobileFullscreen size="xl" onclose={() => (validating = false)}>
    <ValidateServer {progress} canRetry={canEdit} onretry={validate} onclose={() => (validating = false)} />
  </ProcessDialog>
{/if}

{#if confirmBoth}
  <ConfirmModal
    title="Use this server for deployments and builds?"
    confirmWithText={false}
    step2ButtonText="Enable deployments and builds"
    warningMessage="Builds can use a large amount of CPU and memory. During a build, deployed resources on this server can become slow or unreachable."
    actions={['Enable builds on this deployment server.']}
    onconfirm={() => saveRole('both')}
    onclose={() => (confirmBoth = false)}
  />
{/if}
