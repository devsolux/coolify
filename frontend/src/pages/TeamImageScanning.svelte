<script lang="ts">
  // Port of upstream livewire/image-scan/team-image-scanning.blade.php
  // (ImageScan\TeamImageScanning): the scan rules and ignores of the session team. Members see
  // the values, admins edit them.
  import TeamLayout from '../components/TeamLayout.svelte';
  import { setTitle } from '../lib/branding.svelte';
  import ScanSettings from '../components/imageScan/ScanSettings.svelte';

  setTitle('Team Image Scanning');
</script>

<div>
  <TeamLayout>
    <div class="application-settings-form flex flex-col gap-6">
      <ScanSettings scope="team" />
    </div>
  </TeamLayout>
</div>
