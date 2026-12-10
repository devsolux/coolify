<script lang="ts">
  // Port of upstream livewire/settings/updates.blade.php (App\Livewire\Settings\Updates).
  import Callout from '../components/Callout.svelte';
  import { setTitle } from '../lib/branding.svelte';
  import FormInput from '../components/FormInput.svelte';
  import Listbox from '../components/Listbox.svelte';
  import LoadState from '../components/LoadState.svelte';
  import Reicon from '../components/Reicon.svelte';
  import SettingsLayout from '../components/SettingsLayout.svelte';
  import SettingsSection from '../components/SettingsSection.svelte';
  import UnsavedBar from '../components/UnsavedBar.svelte';
  import UpgradeBadge from '../components/UpgradeBadge.svelte';
  import { ApiError } from '../lib/api';
  import { router } from '../lib/router.svelte';
  import { settingsUi, type ActionResult, type UpgradeState, type Values } from '../lib/settingsApi';
  import { notify } from '../lib/toast.svelte';

  setTitle('Update Settings');

  let form = $state<Values | null>(null);
  let saved = $state<Values>({});
  let autoupdate = $state<unknown>(null);
  let upgrade = $state<UpgradeState | null>(null);
  let saving = $state(false);
  let errors = $state<Record<string, string[]>>({});
  /** What the page's request threw; the form replaces the placeholder once it answered. */
  let failure = $state<unknown>(null);

  const targets = ['update_check_frequency', 'auto_update_frequency', 'update_channel', 'update_custom_tag'];
  const dirty = $derived(!!form && targets.some((k) => (form![k] ?? '') !== (saved[k] ?? '')));
  const onOff = [
    { value: true, label: 'Enabled' },
    { value: false, label: 'Disabled' },
  ];

  /** The page's request; the error's Try Again sends it again. */
  function load() {
    return settingsUi.updates().then((d) => {
      if (d.redirect) return router.go(d.redirect, true);
      autoupdate = d.autoupdate;
      upgrade = d.upgrade;
      apply(d.settings!);
    }).catch((e) => (failure = e));
  }
  load();

  function apply(s: Values) {
    saved = { ...s };
    form = { ...s };
  }

  function outcome(r: ActionResult) {
    if (r.errors) errors = r.errors;
    if (r.auto_update_frequency && form) form.auto_update_frequency = r.auto_update_frequency;
    if (r.settings) apply(r.settings);
    if (r.upgrade) upgrade = r.upgrade;
    if (r.error) notify.failure(r.error);
    if (r.message) notify.success(r.message);
  }

  async function run(action: 'submit' | 'instant' | 'check') {
    if (!form) return;
    saving = true;
    errors = {};
    try {
      outcome(await settingsUi.updatesAction(action, $state.snapshot(form)));
    } catch (e) {
      notify.failure(e instanceof ApiError ? e.message : String(e));
    } finally {
      saving = false;
    }
  }
</script>

<div>
  <SettingsLayout>
    {#if form}
      <form
        class="application-settings-form flex min-w-0 flex-col gap-6"
        onsubmit={(e) => {
          e.preventDefault();
          run('submit');
        }}
      >
        <UnsavedBar {dirty} {saving} onsave={() => run('submit')} onreset={() => form && (form = { ...saved })} />
        <SettingsSection title="Updates" description="Install the latest Coolify version manually when an update is available.">
          {#snippet actions()}
            <UpgradeBadge fullButton state={upgrade} />
            <button type="button" class="button" onclick={() => run('check')}>
              <Reicon name="refresh" class="size-3.5" />
              Check now
            </button>
          {/snippet}
          <div class="grid gap-4 lg:grid-cols-2">
            <Listbox
              id="update_channel"
              label="Channel"
              helper="The releases this instance upgrades to."
              bind:value={form.update_channel}
              options={[
                { value: 'stable', label: 'Stable', description: 'The newest stable release published at github.com/devsolux/coolify' },
                { value: 'custom', label: 'Custom image', description: 'A tag of the Coolify image, such as the build of a pull request' },
              ]}
            />

            {#if form.update_channel === 'custom'}
              <FormInput
                required
                id="update_custom_tag"
                label="Image tag"
                placeholder="pr-1234"
                error={errors.update_custom_tag?.[0]}
                helper="A tag of ghcr.io/devsolux/coolify-rs, such as pr-1234 for the build of pull request 1234."
                bind:value={form.update_custom_tag}
              />
            {:else}
              <div class="hidden lg:block"></div>
            {/if}

            {#if upgrade?.updates_off}
              <div class="lg:col-span-2">
                <Callout type="warning" title="Updates are off">
                  This installation has no release source, so it does not check for or install updates, and the frequencies below have
                  no effect. Set COOLIFY_RS_CDN in /data/coolify/source/.env (the installer sets it), then recreate the Coolify container
                  as described in
                  <a
                    class="underline"
                    href="https://github.com/devsolux/coolify/blob/v{upgrade.current_version}/docs/INSTALL.md#change-a-setting"
                    target="_blank"
                    rel="noopener noreferrer">Change a setting</a
                  >: a restart keeps the old values.
                </Callout>
              </div>
            {:else if upgrade?.local_image}
              <div class="lg:col-span-2">
                <Callout type="info" title="This instance runs a local image">
                  COOLIFY_RS_PULL is false, so Coolify never upgrades on a schedule. An upgrade you start here needs its image, of a
                  release or a custom tag, on this server already.
                </Callout>
              </div>
            {/if}
            {#if form.update_channel === 'custom'}
              <div class="lg:col-span-2">
                <Callout type="danger" title="A custom image can break this instance">
                  The image installs only when you upgrade to it here, never on a schedule: automatic updates pause until you switch back to
                  Stable. Pull request builds are untested and can include database changes a later release does not expect.
                </Callout>
              </div>
            {/if}

            <FormInput
              required
              id="update_check_frequency"
              label="Check frequency"
              placeholder="0 * * * *"
              error={errors.update_check_frequency?.[0]}
              helper="A cron expression or preset such as hourly, daily, weekly, monthly, or yearly."
              bind:value={form.update_check_frequency}
            />
            <Listbox
              id="docker_registry_url"
              label="Docker registry"
              helper="Switch registries if the current source is rate limited."
              bind:value={form.docker_registry_url}
              options={[
                { value: 'docker.io', label: 'Docker Hub' },
                { value: 'ghcr.io', label: 'GitHub Container Registry' },
              ]}
            />
            {#if autoupdate !== null}
              <Listbox disabled id="is_auto_update_enabled" label="Automatic updates" helper="Controlled by the AUTOUPDATE environment variable." bind:value={form.is_auto_update_enabled} options={onOff} />
            {:else}
              <Listbox id="is_auto_update_enabled" label="Automatic updates" bind:value={form.is_auto_update_enabled} onchange={() => run('instant')} options={onOff} />
            {/if}
            {#if autoupdate === null && form.is_auto_update_enabled}
              <FormInput
                required
                id="auto_update_frequency"
                label="Update frequency"
                placeholder="0 0 * * *"
                error={errors.auto_update_frequency?.[0]}
                helper="Cron expression or preset for installing updates."
                bind:value={form.auto_update_frequency}
              />
            {:else}
              <FormInput id="update-frequency-disabled" label="Update frequency" disabled placeholder="Disabled" value="" />
            {/if}
          </div>
        </SettingsSection>
      </form>
    {:else}
      <LoadState {failure} onretry={load} />
    {/if}
  </SettingsLayout>
</div>
