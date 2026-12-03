<script lang="ts">
  // The pages under /server/{uuid}/{section}: the ported page, or the "not
  // available" one inside the server frame (the sidebar keeps the server menu).
  import type { Component } from 'svelte';
  import ServerAdvanced from './ServerAdvanced.svelte';
  import ServerRegistries from './ServerRegistries.svelte';
  import ServerAnalytics from './ServerAnalytics.svelte';
  import ServerCharts from './ServerCharts.svelte';
  import ServerDockerCleanup from './ServerDockerCleanup.svelte';
  import ServerImages from './ServerImages.svelte';
  import ServerLogDrains from './ServerLogDrains.svelte';
  import ServerSentinel from './ServerSentinel.svelte';
  import ServerSentinelLogs from './ServerSentinelLogs.svelte';
  import ServerProxy from './ServerProxy.svelte';
  import ServerTransfer from './ServerTransfer.svelte';
  import ServerProxyDynamic from './ServerProxyDynamic.svelte';
  import ServerProxyCertificates from './ServerProxyCertificates.svelte';
  import ServerLogsPage from './ServerLogsPage.svelte';
  import ServerCaCertificate from './ServerCaCertificate.svelte';
  import ServerCloudProviderToken from './ServerCloudProviderToken.svelte';
  import ServerDestinations from './ServerDestinations.svelte';
  import ServerPrivateKey from './ServerPrivateKey.svelte';
  import ServerResources from './ServerResources.svelte';
  import ServerSwarm from './ServerSwarm.svelte';
  import ServerTerminal from './ServerTerminal.svelte';
  import ServerTerminalAccess from './ServerTerminalAccess.svelte';
  import ServerPatches from './ServerPatches.svelte';
  import ServerCloudflareTunnel from './ServerCloudflareTunnel.svelte';
  import ServerGithubRunners from './ServerGithubRunners.svelte';
  import ServerPlugins from './ServerPlugins.svelte';
  import ServerVulnerabilities from './ServerVulnerabilities.svelte';
  import ServerDatabaseHost from './ServerDatabaseHost.svelte';
  import { router } from '../lib/router.svelte';

  let { uuid, section, sub }: { uuid: string; section: string; sub?: string } = $props();

  const pages: Record<string, Component<{ uuid: string; sub?: string }>> = {
    advanced: ServerAdvanced,
    registries: ServerRegistries,
    analytics: ServerAnalytics,
    metrics: ServerCharts,
    'docker-cleanup': ServerDockerCleanup,
    images: ServerImages,
    'log-drains': ServerLogDrains,
    sentinel: ServerSentinel,
    'sentinel/logs': ServerSentinelLogs,
    proxy: ServerProxy,
    transfer: ServerTransfer,
    'proxy/dynamic': ServerProxyDynamic,
    'proxy/certificates': ServerProxyCertificates,
    'proxy/logs': ServerLogsPage,
    'ca-certificate': ServerCaCertificate,
    'cloud-provider-token': ServerCloudProviderToken,
    destinations: ServerDestinations,
    'private-key': ServerPrivateKey,
    resources: ServerResources,
    swarm: ServerSwarm,
    terminal: ServerTerminal,
    // v4.7.5: `/server/{uuid}/security` is the Security page (host key and terminal access);
    // upstream redirects `/security/terminal-access` to its section there.
    security: ServerTerminalAccess,
    'security/terminal-access': ServerTerminalAccess,
    'security/patches': ServerPatches,
    'security/vulnerabilities': ServerVulnerabilities,
    'cloudflare-tunnel': ServerCloudflareTunnel,
    'github-runners': ServerGithubRunners,
    // coolify-rs plugins (ADR 0013); the page itself goes home when the team has no server panel.
    plugins: ServerPlugins,
    // coolify-rs database hosts (ADR 0016); the page itself goes home while the feature is off.
    'database-host': ServerDatabaseHost,
    'database-host/activity': ServerDatabaseHost,
    'database-host/databases': ServerDatabaseHost,
    'database-host/backups': ServerDatabaseHost,
    'database-host/restore': ServerDatabaseHost,
    'database-host/settings': ServerDatabaseHost,
    'database-host/firewall': ServerDatabaseHost,
  };
  const Page = $derived(pages[sub ? `${section}/${sub}` : section]);
  // A path routes/web.php does not have, also `/security` (`redirect(route('dashboard'))`), goes home.
  $effect(() => {
    // `/security/image-scanning` redirects to the Vulnerabilities page.
    if (section === 'security' && sub === 'image-scanning') router.go(`/server/${uuid}/security/vulnerabilities`, true);
    else if (!Page) router.go('/', true);
  });
</script>

{#if Page}
  <Page {uuid} {sub} />
{/if}
