<script lang="ts">
  // Port of upstream auth/register.blade.php (Fortify::registerView, CreateNewUser).
  import { onMount } from 'svelte';
  import { branding } from '../lib/branding.svelte';
  import AuthAlert from '../components/AuthAlert.svelte';
  import AuthShell from '../components/AuthShell.svelte';
  import ErrorPage from '../components/ErrorPage.svelte';
  import FormInput from '../components/FormInput.svelte';
  import Reicon from '../components/Reicon.svelte';
  import { ApiError } from '../lib/api';
  import { authUi, errorList, type GuestState } from '../lib/authApi';
  import { link, router } from '../lib/router.svelte';
  import { session } from '../lib/session.svelte';

  let guest = $state<GuestState | null>(null);
  let name = $state('');
  let email = $state('');
  let password = $state('');
  let password_confirmation = $state('');
  let errors = $state<string[]>([]);
  let failure = $state<ApiError | null>(null);
  let throttled = $state(false);
  let busy = $state(false);
  const highlighted = { ishighlighted: '' };

  onMount(async () => {
    const g = await authUi.state();
    if (!g.is_registration_enabled) {
      router.go('/login', true);
      return;
    }
    guest = g;
    requestAnimationFrame(() => document.getElementById('name')?.focus());
  });

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (busy) return;
    busy = true;
    errors = [];
    failure = null;
    try {
      const res = await authUi.register({ name, email, password, password_confirmation });
      session.set(res);
      router.go(res.redirect, true);
    } catch (err) {
      // The redirect back: the old name and email, and the first message of each field below it.
      if (err instanceof ApiError && err.status === 429) throttled = true;
      errors = errorList(err);
      failure = err instanceof ApiError ? err : null;
      password = '';
      password_confirmation = '';
      if (guest) guest = await authUi.state();
      document.getElementById('name')?.focus();
    } finally {
      busy = false;
    }
  }
</script>

{#if throttled}
  <ErrorPage code={429} />
{:else if guest}
  <AuthShell title={branding.name} description={guest.is_first_user ? 'Create the root account for this instance.' : 'Create your account to get started.'} footer={guest.is_first_user ? undefined : footer}>
    <div class="flex flex-col gap-4">
      {#if guest.is_root_user_predefined}
        <AuthAlert type="warning">
          <p class="font-medium">Root user not created</p>
          <p class="mt-0.5 text-black/70 dark:text-white/70">
            Coolify creates the root account from the ROOT_USER_* values in /data/coolify/source/.env, but it rejected them. Read the reason in the logs, then run the installer again with corrected values:
          </p>
          <code class="mt-2 block font-mono text-xs">docker logs coolify</code>
        </AuthAlert>
      {:else if guest.is_root_setup_window_closed}
        <AuthAlert type="warning">
          <p class="font-medium">Setup window closed</p>
          <p class="mt-0.5 text-black/70 dark:text-white/70">
            You can create the root account only in the first {guest.root_setup_minutes} minutes after Coolify starts. To open the window again, run this command on the server, then reload this page:
          </p>
          <code class="mt-2 block font-mono text-xs">docker restart coolify</code>
        </AuthAlert>
      {:else if guest.is_first_user}
        <AuthAlert type="warning">
          <p class="font-medium">Full instance access</p>
          <p class="mt-0.5 text-black/70 dark:text-white/70">
            This first account becomes the root user. Create it within {guest.root_setup_minutes} minutes after Coolify starts.
          </p>
        </AuthAlert>
      {/if}

      {#if errors.length}<AuthAlert type="error" messages={errors} />{/if}

      {#if !guest.is_root_setup_window_closed}
        <form onsubmit={submit} class="flex flex-col gap-4">
          <FormInput id="name" required type="text" autocomplete="name" label="Name" bind:value={name} error={failure?.field('name')} />
          <FormInput id="email" required type="email" autocomplete="email" label="Email" bind:value={email} error={failure?.field('email')} />
          <FormInput id="password" required type="password" copyable={false} autocomplete="new-password" label="Password" bind:value={password} error={failure?.field('password')} />
          <FormInput id="password_confirmation" required type="password" copyable={false} autocomplete="new-password" label="Password again" bind:value={password_confirmation} />

          <div class="auth-guidance">
            <Reicon name="info-circle" class="mt-0.5 size-4 shrink-0" />
            <p>Use at least 8 characters with uppercase, lowercase, number, and symbol.</p>
          </div>

          <button class="button w-full justify-center" type="submit" disabled={busy} {...highlighted}>Create account</button>
        </form>
      {/if}
    </div>
  </AuthShell>
{:else}
  <main class="h-full bg-neutral-50 dark:bg-base"></main>
{/if}

{#snippet footer()}
  <span>Already have an account?</span>
  <a href="/login" use:link class="auth-text-link underline">Already registered?</a>
{/snippet}
