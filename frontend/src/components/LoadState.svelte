<script lang="ts">
  // The state of a settings page, or a part of one, while the request for its data runs: a form
  // placeholder, then the error if the request failed. Upstream renders these Livewire pages on the
  // server, so it shows neither; its `abort(403)` is errors/403.blade.php, which `Forbidden` ports.
  import { ApiError } from '../lib/api';
  import Forbidden from './Forbidden.svelte';
  import LoadFailure from './LoadFailure.svelte';
  import SkeletonForm from './SkeletonForm.svelte';

  let {
    failure = null,
    title = 'The settings could not be loaded',
    label = 'Loading settings',
    fields = 4,
    card = true,
    onretry,
  }: {
    /** What the request threw; `null` while it runs. A retry keeps the last error until it answers. */
    failure?: unknown;
    /** The title of the error. */
    title?: string;
    /** What a screen reader announces while the request runs. */
    label?: string;
    /** The number of placeholder fields. */
    fields?: number;
    /** The placeholder sits in a settings card, for a page; without one inside a card. */
    card?: boolean;
    /** Sends the request again (the error's Try Again); the retry runs until what it returns settles. */
    onretry?: () => unknown;
  } = $props();
</script>

{#if failure instanceof ApiError && failure.status === 403}
  <Forbidden />
{:else if failure}
  <LoadFailure {failure} {title} {label} {onretry} />
{:else if card}
  <section class="application-settings-section">
    <div class="application-settings-section-body">
      <SkeletonForm {fields} {label} />
    </div>
  </section>
{:else}
  <SkeletonForm {fields} {label} />
{/if}
