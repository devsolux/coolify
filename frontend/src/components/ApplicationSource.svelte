<script lang="ts">
  // Port of upstream livewire/project/application/source.blade.php (+
  // Project\Application\Source): repository, branch and commit, the deploy key
  // the SSH host keys, the deploy key and the Git provider App.
  import Callout from './Callout.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import Empty from './Empty.svelte';
  import FormInput from './FormInput.svelte';
  import FormTextarea from './FormTextarea.svelte';
  import Loading from './Loading.svelte';
  import Reicon from './Reicon.svelte';
  import SettingsSection from './SettingsSection.svelte';
  import StatusBadge from './StatusBadge.svelte';
  import UnsavedBar from './UnsavedBar.svelte';
  import { appUi, ApiError, type ApplicationSource, type SourceCard } from '../lib/api';
  import { link } from '../lib/router.svelte';
  import { sourceHostKeysUi, type FetchedHostKey, type HostKeyFingerprint, type SourceHostKeys } from '../lib/sourceHostKeysApi';
  import { notify } from '../lib/toast.svelte';

  let { uuid, onsaved }: { uuid: string; onsaved: () => Promise<void> } = $props();

  type Form = { gitRepository: string; gitBranch: string; gitCommitSha: string; gitHttpsUsername: string; gitHttpsPassword: string; gitSshKnownHosts: string };
  const empty: Form = { gitRepository: '', gitBranch: '', gitCommitSha: '', gitHttpsUsername: '', gitHttpsPassword: '', gitSshKnownHosts: '' };
  let data = $state<(ApplicationSource & SourceHostKeys) | null>(null);
  // `$loadedGitSshKnownHosts`: the saved host keys when the form was loaded. Save writes the host
  // keys only when the user changed them.
  let loadedGitSshKnownHosts = $state<string | null>(null);
  // `$fetchedHostKeys`: the keys that the Git host sends now.
  let fetchedHostKeys = $state<FetchedHostKey[]>([]);
  let editManually = $state(false);
  let fetching = $state(false);
  let knownHostsError = $state<string | undefined>(undefined);
  let removing = $state<HostKeyFingerprint | null>(null);
  let settingKey = $state<number | null>(null);
  let form = $state<Form>({ ...empty });
  let saved = $state<Form>({ ...empty });
  let saving = $state(false);
  let changing = $state<SourceCard | null>(null);
  const dirty = $derived(JSON.stringify(form) !== JSON.stringify(saved));
  const canUpdate = $derived(data?.can_update ?? false);

  const GITHUB = 'App\\Models\\GithubApp';
  const GITLAB = 'App\\Models\\GitlabApp';
  const GITEA = 'App\\Models\\GiteaApp';

  async function load() {
    const d = (await appUi.source(uuid)) as ApplicationSource & SourceHostKeys;
    data = d;
    loadedGitSshKnownHosts = d.git_ssh_known_hosts ?? null;
    const next = {
      gitRepository: d.git_repository ?? '',
      gitBranch: d.git_branch ?? '',
      gitCommitSha: d.git_commit_sha ?? '',
      gitHttpsUsername: d.git_https_username ?? '',
      gitHttpsPassword: '',
      gitSshKnownHosts: d.git_ssh_known_hosts ?? '',
    };
    form = { ...next };
    saved = { ...next };
  }

  $effect(() => {
    load().catch((e) => notify.failure(e instanceof ApiError ? e.message : String(e)));
  });

  /** `submit()`. */
  async function submit() {
    if (!canUpdate || saving) return;
    saving = true;
    knownHostsError = undefined;
    try {
      const body = {
        git_repository: form.gitRepository,
        git_branch: form.gitBranch,
        git_commit_sha: form.gitCommitSha,
        git_https_username: form.gitHttpsUsername,
        git_https_password: form.gitHttpsPassword,
        // Only sent while the section shows, as the textarea is only rendered then.
        ...(data?.show_ssh_host_keys ? { git_ssh_known_hosts: form.gitSshKnownHosts, loaded_git_ssh_known_hosts: loadedGitSshKnownHosts } : {}),
      };
      const r = await appUi.updateSource(uuid, body);
      notify.success(r.message);
      await load();
      await onsaved();
    } catch (e) {
      const fieldError = e instanceof ApiError ? e.field('gitSshKnownHosts') : undefined;
      if (fieldError) {
        // `known-hosts-invalid`: the error shows under the field in the manual editor.
        knownHostsError = fieldError;
        editManually = true;
      } else {
        notify.failure(e instanceof ApiError ? e.message : String(e));
      }
    } finally {
      saving = false;
    }
  }

  /** `fetchHostKeys()`. */
  async function fetchHostKeys() {
    if (fetching) return;
    fetching = true;
    fetchedHostKeys = [];
    try {
      const r = await sourceHostKeysUi.fetch(uuid);
      for (const message of r.success) notify.success(message);
      if (r.error) notify.failure(r.error);
      fetchedHostKeys = r.fetched_host_keys;
    } catch (e) {
      notify.failure(e instanceof ApiError ? e.message : String(e));
    } finally {
      fetching = false;
    }
  }

  /** `acceptFetchedHostKeys()`. */
  async function acceptFetchedHostKeys() {
    try {
      const r = await sourceHostKeysUi.accept(uuid);
      fetchedHostKeys = [];
      notify.success(r.message);
      await load();
    } catch (e) {
      notify.failure(e instanceof ApiError ? e.message : String(e));
    }
  }

  /** `declineFetchedHostKeys()`. */
  function declineFetchedHostKeys() {
    fetchedHostKeys = [];
    sourceHostKeysUi.decline(uuid).catch(() => {});
  }

  /** `removeHostKey($id)`. */
  async function removeHostKey(key: HostKeyFingerprint): Promise<string | void> {
    try {
      const r = await sourceHostKeysUi.remove(uuid, key.id);
      notify.success(r.message);
    } catch (e) {
      notify.failure(e instanceof ApiError ? e.message : String(e));
    }
    removing = null;
    await load();
  }

  /** `removeGitHttpsCredential()`. */
  async function removeGitHttpsCredential() {
    try {
      const r = await appUi.removeGitHttpsCredential(uuid);
      notify.success(r.message);
      await load();
      await onsaved();
    } catch (e) {
      notify.failure(e instanceof ApiError ? e.message : String(e));
    }
  }

  /** `setPrivateKey()`. */
  async function setPrivateKey(id: number) {
    if (settingKey !== null) return;
    settingKey = id;
    try {
      const r = await appUi.changeSource(uuid, { private_key_id: id });
      notify.success(r.message);
      await load();
      await onsaved();
    } catch (e) {
      notify.failure(e instanceof ApiError ? e.message : String(e));
    } finally {
      settingKey = null;
    }
  }

  /** `changeSource()`. */
  async function changeSource(card: SourceCard): Promise<string | void> {
    try {
      const r = await appUi.changeSource(uuid, { source_id: card.id, source_type: card.type });
      notify.success(r.message);
    } catch (e) {
      notify.failure(e instanceof ApiError ? e.message : String(e));
    }
    changing = null;
    await load();
    await onsaved();
  }
</script>

{#snippet externalLink()}
  <svg class="inline-flex w-3 h-3 dark:text-neutral-400 text-black" fill="none" stroke="currentColor" viewBox="0 0 24 24">
    <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M10 6H6a2 2 0 00-2 2v10a2 2 0 002 2h10a2 2 0 002-2v-4M14 4h6m0 0v6m0-6L10 14" />
  </svg>
{/snippet}

{#snippet gitIcon(git: string)}
  <!-- components/git-icon.blade.php -->
  <svg xmlns="http://www.w3.org/2000/svg" class="w-6 h-6 size-4" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" fill="none" stroke-linecap="round" stroke-linejoin="round">
    <path stroke="none" d="M0 0h24v24H0z" fill="none" />
    {#if git === GITHUB}
      <path
        d="M9 19c-4.3 1.4 -4.3 -2.5 -6 -3m12 5v-3.5c0 -1 .1 -1.4 -.5 -2c2.8 -.3 5.5 -1.4 5.5 -6a4.6 4.6 0 0 0 -1.3 -3.2a4.2 4.2 0 0 0 -.1 -3.2s-1.1 -.3 -3.5 1.3a12.3 12.3 0 0 0 -6.2 0c-2.4 -1.6 -3.5 -1.3 -3.5 -1.3a4.2 4.2 0 0 0 -.1 3.2a4.6 4.6 0 0 0 -1.3 3.2c0 4.6 2.7 5.7 5.5 6c-.6 .6 -.6 1.2 -.5 2v3.5"
      />
    {:else if git === GITLAB}
      <path d="M21 14l-9 7l-9 -7l3 -11l3 7h6l3 -7z" />
    {:else if git === GITEA}
      <path d="M3 7h14v5a5 5 0 0 1 -5 5h-4a5 5 0 0 1 -5 -5z" />
      <path d="M17 9h1.5a2.5 2.5 0 0 1 0 5h-1.5" />
      <path d="M9 9.5v4" />
      <path d="M9 11.5l2.5 -1.5" />
      <path d="M5 20h10" />
    {:else}
      <path d="M16 12m-1 0a1 1 0 1 0 2 0a1 1 0 1 0 -2 0" />
      <path d="M12 8m-1 0a1 1 0 1 0 2 0a1 1 0 1 0 -2 0" />
      <path d="M12 16m-1 0a1 1 0 1 0 2 0a1 1 0 1 0 -2 0" />
      <path d="M12 15v-6" />
      <path d="M15 11l-2 -2" />
      <path d="M11 7l-1.9 -1.9" />
      <path
        d="M13.446 2.6l7.955 7.954a2.045 2.045 0 0 1 0 2.892l-7.955 7.955a2.045 2.045 0 0 1 -2.892 0l-7.955 -7.955a2.045 2.045 0 0 1 0 -2.892l7.955 -7.955a2.045 2.045 0 0 1 2.892 0z"
      />
    {/if}
  </svg>
{/snippet}

{#if data}
  <div class="application-settings-form flex flex-col gap-6">
    <form
      class="flex flex-col gap-6"
      onsubmit={(e) => {
        e.preventDefault();
        submit();
      }}
    >
      <UnsavedBar {dirty} {saving} onsave={submit} onreset={() => (form = { ...saved })} />

      <SettingsSection title="Repository" description="Configure the Git repository, branch, and commit coolify-rs deploys.">
        {#snippet actions()}
          <div class="flex flex-wrap items-center gap-2">
            <!-- v4.7.9 (409950003): only a link that exists is shown. -->
            {#if data?.branch_location}
              <a target="_blank" class="button" href={data.branch_location}>
                Repository
                {@render externalLink()}
              </a>
            {/if}
            {#if data?.installation_path}
              <a target="_blank" class="button" href={data.installation_path}>
                Git app
                {@render externalLink()}
              </a>
            {/if}
            {#if data?.commits_url}
              <a target="_blank" class="button" href={data.commits_url}>
                Commits
                {@render externalLink()}
              </a>
            {/if}
          </div>
        {/snippet}

        <div class="grid gap-4 lg:grid-cols-2">
          <FormInput placeholder="coollabsio/coolify-example" id="gitRepository" label="Repository" disabled={!canUpdate} bind:value={form.gitRepository} />
          <FormInput placeholder="main" id="gitBranch" label="Branch" disabled={!canUpdate} bind:value={form.gitBranch} />
          <FormInput placeholder="HEAD" id="gitCommitSha" label="Commit SHA" disabled={!canUpdate} bind:value={form.gitCommitSha} />
        </div>
      </SettingsSection>

      {#if data.show_ssh_host_keys}
        <SettingsSection
          id="ssh-host-keys"
          title="SSH host keys"
          flush
          description="The host keys that git over SSH accepts for self-hosted Git hosts. On the first deployment, coolify-rs saves the key that the host sends, and later deployments fail if the key changes. To accept a new key (also of a submodule host), click Fetch current host key, compare the fingerprint with the fingerprint from the administrator of the Git host, and click Accept. GitHub, GitLab.com, and Bitbucket Cloud always accept their published keys. If GitHub or Bitbucket Cloud changes its keys, click Fetch current host key to read the new keys from their official HTTPS endpoint. If GitLab.com changes its keys, click Fetch current host key and compare the fingerprint with the keys on docs.gitlab.com."
        >
          {#snippet actions()}
            {#if canUpdate}
              <button type="button" class="button" onclick={() => (editManually = !editManually)} aria-expanded={editManually} aria-controls="manual-host-keys">
                <Reicon name="edit" class="size-3.5" />
                Edit manually
              </button>
              <button type="button" class="button" onclick={fetchHostKeys} disabled={fetching}>Fetch current host key</button>
            {/if}
          {/snippet}
          {#if fetchedHostKeys.length > 0}
            <Callout type="warning" title="Compare these fingerprints before you accept them" class="mb-4">
              <p>These are the keys that the Git host sends now. Accept them only if the fingerprint is the same as the fingerprint from the administrator of the Git host.</p>
              <ul class="my-2 flex flex-col gap-1">
                {#each fetchedHostKeys as fingerprint (`${fingerprint.host} ${fingerprint.type} ${fingerprint.fingerprint}`)}
                  <li class="break-all">
                    <span class="font-medium">{fingerprint.host}</span>
                    {fingerprint.type} <span class="font-mono">{fingerprint.fingerprint}</span>
                  </li>
                {/each}
              </ul>
              <div class="flex flex-wrap gap-2">
                <button type="button" class="button" onclick={acceptFetchedHostKeys}>Accept</button>
                <button type="button" class="button" onclick={declineFetchedHostKeys}>Decline</button>
              </div>
            </Callout>
          {/if}
          {#if data.host_key_fingerprints.length === 0}
            <Empty size="sm" iconName="keys" title="No saved host keys" description="The next deployment saves the key that the Git host sends. To save it now, click Fetch current host key." />
          {:else}
            <div class="data-table">
              <div class="min-w-[36rem]">
                <div
                  class="grid grid-cols-[minmax(0,1fr)_7rem_minmax(0,2fr)_1.75rem] items-center gap-3 border-b border-neutral-200 bg-neutral-50 px-4 py-2.5 text-[13px] font-medium text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.05] dark:text-fg-faint"
                >
                  <span class="pl-11">Host</span><span>Type</span><span>Fingerprint</span><span></span>
                </div>
                <ul class="divide-y divide-neutral-200 dark:divide-white/[0.07]">
                  {#each data.host_key_fingerprints as fingerprint (fingerprint.id)}
                    <li class="grid min-h-14 grid-cols-[minmax(0,1fr)_7rem_minmax(0,2fr)_1.75rem] items-center gap-3 px-4 py-2.5 transition-colors hover:bg-neutral-50 dark:hover:bg-white/[0.025]">
                      <div class="flex min-w-0 items-center gap-3">
                        <div
                          class="flex size-8 shrink-0 items-center justify-center rounded-lg border border-neutral-200 bg-neutral-50 text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.04] dark:text-fg-dim"
                        >
                          <Reicon name="keys" class="size-4" />
                        </div>
                        <div class="min-w-0">
                          <span class="break-all text-[13px] font-semibold text-black dark:text-fg">{fingerprint.host}</span>
                          {#if fingerprint.published}
                            <p class="text-[12px] text-neutral-500 dark:text-fg-dim">Published by the provider, used for every deployment</p>
                          {/if}
                        </div>
                      </div>
                      <span class="text-[12px] text-neutral-500 dark:text-fg-dim">{fingerprint.type}</span>
                      <span class="break-all font-mono text-[12px] text-neutral-500 dark:text-fg-dim">{fingerprint.fingerprint}</span>
                      {#if fingerprint.published}
                        <span></span>
                      {:else if canUpdate}
                        <button
                          type="button"
                          class="icon-button shrink-0 text-red-500 hover:text-red-600 dark:text-red-400 dark:hover:text-red-300"
                          title="Remove host key"
                          aria-label="Remove host key of {fingerprint.host}"
                          onclick={() => (removing = fingerprint)}
                        >
                          <Reicon name="trash" class="size-3.5" />
                        </button>
                      {/if}
                    </li>
                  {/each}
                </ul>
              </div>
            </div>
          {/if}
          {#if canUpdate && editManually}
            <div id="manual-host-keys" class="p-4">
              <div>
                <FormTextarea
                  id="gitSshKnownHosts"
                  rows={4}
                  label="Known hosts"
                  helper="One line for each key: host key-type key. Use [host]:port for a custom SSH port. GitHub and Bitbucket Cloud use their published keys and cannot be added here. Click Save to apply."
                  placeholder="[git.example.com]:2222 ssh-ed25519 AAAA..."
                  bind:value={form.gitSshKnownHosts}
                  error={knownHostsError}
                />
              </div>
            </div>
          {/if}
        </SettingsSection>
      {/if}

      {#if data.deployment_type_other}
        <SettingsSection
          title="HTTPS credentials"
          description="The username and password or access token coolify-rs uses to clone a private repository from a custom Git host (Azure DevOps, Bitbucket, Gitea, and others) over HTTP(S). coolify-rs sends them only to the host of the repository URL and never shows the saved password or token."
        >
          {#snippet actions()}
            {#if data?.has_git_https_password && canUpdate}
              <button type="button" class="button button-error" onclick={removeGitHttpsCredential}>Remove credentials</button>
            {/if}
          {/snippet}
          <div class="grid gap-4 lg:grid-cols-2">
            <FormInput
              id="gitHttpsUsername"
              label="Username"
              autocomplete="off"
              helper="Some hosts accept any username with an access token (for example Azure DevOps)."
              disabled={!canUpdate}
              bind:value={form.gitHttpsUsername}
            />
            <FormInput
              id="gitHttpsPassword"
              type="password"
              label="Password or token"
              autocomplete="new-password"
              placeholder={data.has_git_https_password ? 'Saved. Enter a new value to replace it.' : ''}
              disabled={!canUpdate}
              bind:value={form.gitHttpsPassword}
            />
          </div>
        </SettingsSection>
      {/if}
    </form>

    {#if data.private_key_id != null}
      <SettingsSection title="Deploy key" description="The SSH key coolify-rs uses to clone this private repository." flush>
        <div class="data-table">
          <div
            class="grid grid-cols-[minmax(0,1fr)_7rem] items-center gap-3 border-b border-neutral-200 bg-neutral-50 px-4 py-2.5 text-[13px] font-medium text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.05] dark:text-fg-faint"
          >
            <span class="pl-11">Private key</span>
            <span class="text-right">Selection</span>
          </div>
          <div
            class="grid min-h-14 w-full grid-cols-[minmax(0,1fr)_7rem] items-center gap-3 px-4 py-2.5 text-left transition-colors hover:bg-neutral-50 dark:hover:bg-white/[0.025] border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]"
          >
            <div class="flex min-w-0 items-center gap-3">
              <div
                class="flex size-8 shrink-0 items-center justify-center rounded-lg border border-neutral-200 bg-neutral-50 text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.04] dark:text-fg-dim"
              >
                <Reicon name="keys" class="size-4" />
              </div>
              <span class="truncate text-[13px] font-semibold text-black dark:text-fg">{data.private_key_name ?? ''}</span>
            </div>
            <div class="flex justify-end"><StatusBadge label="Selected" type="success" /></div>
          </div>
          {#if canUpdate}
            {#each data.private_keys as key (key.id)}
              <div
                class="grid min-h-14 w-full grid-cols-[minmax(0,1fr)_7rem] items-center gap-3 px-4 py-2.5 text-left transition-colors hover:bg-neutral-50 dark:hover:bg-white/[0.025] border-b border-neutral-200 last:border-b-0 dark:border-white/[0.07]"
              >
                <div class="flex min-w-0 items-center gap-3">
                  <div
                    class="flex size-8 shrink-0 items-center justify-center rounded-lg border border-neutral-200 bg-neutral-50 text-neutral-500 dark:border-white/[0.08] dark:bg-white/[0.04] dark:text-fg-dim"
                  >
                    <Reicon name="keys" class="size-4" />
                  </div>
                  <span class="truncate text-[13px] font-semibold text-black dark:text-fg">{key.name}</span>
                </div>
                <div class="flex justify-end">
                  <button
                    type="button"
                    onclick={() => setPrivateKey(key.id)}
                    disabled={settingKey !== null}
                    title="Select {key.name}"
                    aria-label="Select {key.name}"
                    class="icon-button disabled:cursor-wait disabled:opacity-60"
                  >
                    {#if settingKey === key.id}
                      <span><Loading compact /><span class="sr-only">Applying {key.name}</span></span>
                    {:else}
                      <span><Reicon name="link" class="size-3.5" /></span>
                    {/if}
                  </button>
                </div>
              </div>
            {/each}
          {/if}
        </div>
      </SettingsSection>
    {:else if canUpdate}
      <SettingsSection title="Git source" description="Switch the Git provider App coolify-rs uses to clone this repository.">
        <div class="grid gap-2 sm:grid-cols-2">
          {#if data.current_source}
            <div
              class="relative flex min-h-16 items-center gap-3 rounded-xl border border-coollabs/30 bg-coollabs/[0.06] p-3 ring-1 ring-coollabs/20 dark:border-brand-light/30 dark:bg-brand/[0.12] dark:ring-brand-light/15"
              aria-current="true"
            >
              <div
                class="flex size-9 shrink-0 items-center justify-center rounded-lg border border-coollabs/20 bg-white text-coollabs dark:border-brand-light/20 dark:bg-white/[0.04] dark:text-brand-light"
              >
                {@render gitIcon(data.current_source.type)}
              </div>
              <div class="min-w-0 flex-1">
                <div class="flex min-w-0 flex-wrap items-center gap-2">
                  <span class="truncate text-[13px] font-semibold text-black dark:text-fg">{data.current_source.name}</span>
                  <StatusBadge label="Current" type="success" />
                </div>
                <p class="mt-0.5 truncate text-[11px] text-neutral-500 dark:text-fg-faint">{data.current_source.subtitle}</p>
              </div>
            </div>
          {/if}

          {#each data.sources as source (`${source.type}-${source.id}`)}
            <div class="relative w-full h-full">
              <button
                type="button"
                onclick={() => (changing = source)}
                class="group flex h-full w-full min-h-16 items-center gap-3 rounded-xl border border-neutral-200 bg-white p-3 text-left shadow-sm transition-all hover:-translate-y-px hover:border-neutral-300 hover:bg-neutral-50 hover:shadow-md focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-accent dark:border-white/[0.08] dark:bg-white/[0.05] dark:hover:border-white/[0.14] dark:hover:bg-white/[0.05]"
              >
                <div
                  class="flex size-9 shrink-0 items-center justify-center rounded-lg border border-neutral-200 bg-neutral-50 text-neutral-500 transition-colors group-hover:border-neutral-300 group-hover:text-neutral-700 dark:border-white/[0.08] dark:bg-white/[0.04] dark:text-fg-dim dark:group-hover:border-white/[0.12] dark:group-hover:text-fg"
                >
                  {@render gitIcon(source.type)}
                </div>
                <div class="min-w-0 flex-1">
                  <span class="block truncate text-[13px] font-semibold text-black dark:text-fg">{source.name}</span>
                  <span class="mt-0.5 block truncate text-[11px] text-neutral-500 dark:text-fg-faint">{source.subtitle}</span>
                </div>
                <Reicon
                  name="arrow-right"
                  class="size-3.5 shrink-0 text-neutral-300 opacity-0 transition-all group-hover:translate-x-0.5 group-hover:opacity-100 dark:text-fg-faint"
                />
              </button>
            </div>
          {:else}
            {#if !data.current_source}
              <div class="col-span-full">
                <Empty title="No other sources" description="Connect another Git source before moving this application." iconName="sources" size="sm">
                  {#snippet contents()}
                    <a href="/sources" use:link class="button">Connect source</a>
                  {/snippet}
                </Empty>
              </div>
            {/if}
          {/each}
        </div>
        {#if data.current_source && data.sources.length === 0}
          <p class="mt-3 text-[12px] leading-5 text-neutral-500 dark:text-fg-dim">
            No other sources available.
            <a href="/sources" use:link class="font-medium text-coollabs underline-offset-2 hover:underline dark:text-brand-light">Connect another source</a>
            to switch providers.
          </p>
        {/if}
      </SettingsSection>
    {/if}
  </div>
{/if}

{#if removing}
  {@const key = removing}
  <ConfirmModal
    title="Remove host key?"
    actions={[`The host key ${key.fingerprint} of ${key.host} will be removed.`, 'The next deployment saves the key that the Git host sends then, without a check.']}
    confirmWithPassword={false}
    confirmWithText={false}
    step2ButtonText="Remove host key"
    onconfirm={() => removeHostKey(key)}
    onclose={() => (removing = null)}
  />
{/if}

{#if changing}
  {@const card = changing}
  <ConfirmModal
    title="Change Git source?"
    actions={['Change Git source to ' + card.name]}
    confirmationText="Change Git Source"
    confirmationLabel="Enter the text below to confirm changing the Git source."
    shortConfirmationLabel="Confirmation text"
    onconfirm={() => changeSource(card)}
    onclose={() => (changing = null)}
  />
{/if}
