<script lang="ts">
  // Port of upstream components/error-page.blade.php with errors/{400,403,404,429}.blade.php.
  import { onMount } from 'svelte';
  import { holdErrorTitle } from '../lib/branding.svelte';
  import { inertOutside } from '../lib/focus';
  import { portal } from '../lib/portal';
  import { link } from '../lib/router.svelte';

  let {
    code,
    description,
    above = false,
  }: {
    code: 400 | 401 | 402 | 403 | 404 | 419 | 429 | 500 | 503;
    description?: string;
    /** For a page inside the shell: the error page is drawn above it, and the shell under it is inert, as upstream's
     *  error page is the whole document. Without it, the page is rendered in place of the shell. */
    above?: boolean;
  } = $props();

  // `<body class="error-page-body">` of upstream's error views. Above the shell, its own root carries the class.
  $effect(() => {
    if (above) return;
    document.body.classList.add('error-page-body');
    return () => document.body.classList.remove('error-page-body');
  });
  // Upstream's error views set no `$title`, so the tab shows the name alone.
  onMount(holdErrorTitle);

  const titles = {
    400: 'Bad request',
    401: 'You shall not pass!',
    402: 'Payment required',
    403: 'You shall not pass!',
    404: 'How did you get here?',
    419: 'This page is definitely old, not like you!',
    429: 'Woah, slow down there!',
    500: 'Wait, this is not cool...',
    503: 'We are working on serious things.',
  };
  const descriptions = {
    400: 'The request could not be understood by the server due to malformed syntax.',
    401: "You don't have permission to access this page.",
    402: 'A valid subscription or payment is required to continue.',
    419: 'Your session has expired. Please log in again to continue.',
    500: 'There has been an error with the following error message:',
    503: 'Service unavailable. Be right back. Thanks for your patience.',
    403: "You don't have permission to access this page.",
    404: "Sorry, we couldn't find the page you're looking for.",
    429: "You're making too many requests. Please wait a few seconds before trying again.",
  };
</script>

{#snippet page()}
  <div class="error-shell-content">
    <p class="error-code">{code}</p>
    <h1 class="error-title">{titles[code]}</h1>
    <p class="error-description">{description || descriptions[code]}</p>
    <div class="error-actions">
      {#if code === 419}
        <a href="/login"><button type="button" class="button">Back to login</button></a>
      {:else}
        <a href="/" onclick={(e) => { e.preventDefault(); history.back(); }}><button type="button" class="button">Go back</button></a>
        <a href="/" use:link><button type="button" class="button">Dashboard</button></a>
      {/if}
      <a target="_blank" rel="noopener noreferrer" href="https://coolify.io/docs/contact">
        <button type="button" class="button">
          Contact support
          <svg class="inline-flex size-3 text-current" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M10 6H6a2 2 0 00-2 2v10a2 2 0 002 2h10a2 2 0 002-2v-4M14 4h6m0 0v6m0-6L10 14" /></svg>
        </button>
      </a>
    </div>
  </div>
{/snippet}

{#if above}
  <div class="error-page-body fixed inset-0 z-[10000] text-black dark:text-inherit" use:portal use:inertOutside>
    <main class="error-shell">{@render page()}</main>
  </div>
{:else}
  <!-- The page has a root element between it and `<body>`, so the height is set here. -->
  <main class="error-shell" style:height="100dvh">{@render page()}</main>
{/if}
