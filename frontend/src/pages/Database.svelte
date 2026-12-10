<script lang="ts">
  // Port of upstream livewire/project/database/configuration.blade.php (+
  // Project\Database\Configuration): the heading, the database menu (shown by the
  // main sidebar) and the section; backup/index.blade.php for the Backups page. v4.7.9: a schedule
  // opens in a modal on that page, and the old pages of a schedule redirect to it (`?schedule=`).
  import Empty from '../components/Empty.svelte';
  import { setTitle } from '../lib/branding.svelte';
  import DatabaseHeading from '../components/DatabaseHeading.svelte';
  import DatabaseGeneral from '../components/DatabaseGeneral.svelte';
  import DatabaseDanger from '../components/DatabaseDanger.svelte';
  import DatabaseSqliteGeneral from '../components/DatabaseSqliteGeneral.svelte';
  import DatabaseHealth from '../components/DatabaseHealth.svelte';
  import DatabaseBackups from '../components/DatabaseBackups.svelte';
  import EnvironmentVariables from '../components/shared/EnvironmentVariables.svelte';
  import Metrics from '../components/shared/Metrics.svelte';
  import ResourceLimits from '../components/shared/ResourceLimits.svelte';
  import RuntimeLogs from '../components/shared/RuntimeLogs.svelte';
  import SecretManagerLinks from '../components/shared/SecretManagerLinks.svelte';
  import Storages from '../components/shared/Storages.svelte';
  import Tags from '../components/shared/Tags.svelte';
  import Webhooks from '../components/shared/Webhooks.svelte';
  import ResourceOperations from '../components/shared/ResourceOperations.svelte';
  import Destination from '../components/shared/Destination.svelte';
  import FileBrowser from '../components/shared/FileBrowser.svelte';
  import ExecuteContainerCommand from '../components/shared/ExecuteContainerCommand.svelte';
  import { dbUi, uiApi, ApiError, type DatabaseRecord, type DatabaseState } from '../lib/api';
  import ResourceSecurity from '../components/imageScan/ResourceSecurity.svelte';
  import { securityStatus } from '../lib/imageScanApi';
  import { databaseNavContext, databaseSection, DATABASE_SECTIONS } from '../lib/databaseMenu';
  import { router } from '../lib/router.svelte';
  import { resourceSwitchItems, setProjectCrumbs } from '../lib/crumbs';
  import { page } from '../lib/page.svelte';
  import { session } from '../lib/session.svelte';

  let {
    uuid,
    env,
    db,
    section,
    backup,
    backupSection,
  }: { uuid: string; env: string; db: string; section: string; backup?: string; backupSection?: string } = $props();

  let record = $state<DatabaseRecord | null>(null);
  let dbState = $state<DatabaseState | null>(null);
  let resources = $state<{ label: string; href: string; active: boolean; uuid?: string }[]>([]);
  let missing = $state(false);

  const active = $derived(databaseSection(section));
  $effect(() => {
    const r = router.current;
    if (r?.name === 'database-section' && !DATABASE_SECTIONS.includes(r.params.section)) router.go('/', true);
  });
  // `Route::redirect('/import-backup', '.../database/{database_uuid}/backups')`: the import is on the Backups page.
  $effect(() => {
    if (active === 'import-backup') router.go(`${base}/backups`, true);
  });
  // v4.7.9 routes/web.php: `/backups/{backup_uuid}/{section?}` (executions, danger, s3, retention)
  // redirects to `/backups?schedule={backup_uuid}`.
  $effect(() => {
    if (!backup) return;
    if (backupSection === undefined || ['executions', 'danger', 's3', 'retention'].includes(backupSection)) {
      router.go(`${base}/backups?schedule=${encodeURIComponent(backup)}`, true);
    } else {
      router.go('/', true);
    }
  });
  const base = $derived(`/project/${uuid}/environment/${env}/database/${db}`);
  const canUpdate = $derived(dbState?.can_update ?? false);
  const kind = $derived(dbState?.kind ?? '');

  async function loadState(): Promise<DatabaseState> {
    try {
      return await dbUi.state(db);
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) {
        // The state endpoint is optional for rendering; permissions follow the team role then.
        return { activity: null, configuration_changed: false, can_update: session.isAdmin };
      }
      throw e;
    }
  }

  async function refresh() {
    const [r, s] = await Promise.all([dbUi.get(db), loadState()]);
    record = r;
    dbState = s;
    // `name-changed`: the breadcrumb shows a saved rename.
    page.nameChanged(db, r.name);
  }

  let loadSecurity: () => void = () => {};

  async function load() {
    let r: DatabaseRecord;
    try {
      r = await dbUi.get(db);
    } catch (e) {
      if (e instanceof ApiError && (e.status === 404 || e.status === 403)) {
        missing = true;
        return;
      }
      throw e;
    }
    dbState = await loadState();
    record = r;
    setTitle(`${r.name.slice(0, 10)} > ${active === 'backups' ? 'Backups' : 'Configuration'}`);
    const menu = databaseNavContext(base, active, {
      canUpdate: dbState.can_update,
      canAccessTerminal: session.isAdmin,
      // `isBackupSolutionAvailable()`: not for Redis, KeyDB and Dragonfly.
      backups: !['redis', 'keydb', 'dragonfly'].includes(dbState.kind ?? ''),
      initScripts: (dbState.kind ?? 'postgresql') === 'postgresql',
      sqlite: dbState.kind === 'sqlite',
    });
    menu.name = r.name;
    page.navContext = menu;
    // `SecurityStatus::stored($database)->status->value`: the security dot of the menu.
    const state = dbState;
    loadSecurity = () =>
      securityStatus('database', db).then((security) => {
        if (backup || !state) return;
        const next = databaseNavContext(base, active, {
          canUpdate: state.can_update,
          canAccessTerminal: session.isAdmin,
          backups: !['redis', 'keydb', 'dragonfly'].includes(state.kind ?? ''),
          initScripts: (state.kind ?? 'postgresql') === 'postgresql',
          sqlite: state.kind === 'sqlite',
          security,
        });
        next.name = r.name;
        page.navContext = next;
      });
    loadSecurity();
    uiApi.project(uuid).then((d) => setProjectCrumbs(d, env));
    dbUi
      .resources(uuid, env)
      .then((r) => {
        resources = resourceSwitchItems(r, uuid, env, db);
      })
      .catch(() => {
        resources = record ? [{ label: record.name, uuid: db, href: base, active: true }] : [];
      });
  }

  $effect(() => {
    load();
    // Heading: `wire:poll.10000ms="checkStatus"`.
    const poll = setInterval(() => record && refresh().catch(() => {}), 10000);
    return () => clearInterval(poll);
  });

</script>

{#if missing}
  <div class="application-settings-form w-full">
    <Empty title="Database not found" description="It may have been deleted, or it belongs to another team." iconName="database" size="lg" />
  </div>
{:else if record && dbState}
  <div>
    <DatabaseHeading {record} {dbState} healthcheckUrl="{base}/healthcheck" {resources} onrefresh={() => refresh().catch(() => {})} />


    <section class="application-settings-workspace mt-4 w-full max-w-none lg:mt-0">
      <div class="grid min-w-0 gap-8 xl:grid-cols-[210px_minmax(0,1fr)] xl:gap-8">
        <aside class="application-settings-navigation in-main-nav min-w-0"></aside>
        <div class="min-w-0">
          {#if backup}
            <!-- Redirects to the Backups page. -->
          {:else if active === 'backups'}
            <DatabaseBackups {record} {base} {canUpdate} />
          {:else if active === 'healthcheck'}
            <DatabaseHealth {record} {canUpdate} onsaved={() => refresh().catch(() => {})} />
          {:else if active === 'general'}
            {#if kind === 'sqlite'}
              <DatabaseSqliteGeneral {record} {canUpdate} onsaved={() => refresh().catch(() => {})} />
            {:else if dbState}
              <DatabaseGeneral
                {record}
                {kind}
                extras={dbState.form ?? { credential_locked: false }}
                {canUpdate}
                onsaved={() => refresh().catch(() => {})}
              />
            {/if}
          {:else if active === 'danger'}
            {#if dbState}
              <DatabaseDanger {record} canDelete={canUpdate} flushable={dbState?.flushable === true} back="/project/{uuid}/environment/{env}" />
            {/if}
          {:else if active === 'environment-variables'}
            <EnvironmentVariables kind="database" uuid={db} onconfigurationchanged={() => refresh().catch(() => {})} />
            <SecretManagerLinks kind="database" uuid={db} />
          {:else if active === 'persistent-storage'}
            <Storages kind="database" uuid={db} onchange={() => refresh().catch(() => {})} />
          {:else if active === 'webhooks'}
            <Webhooks kind="database" uuid={db} />
          {:else if active === 'resource-limits'}
            <ResourceLimits kind="database" uuid={db} />
          {:else if active === 'metrics'}
            <Metrics kind="database" uuid={db} />
          {:else if active === 'vulnerabilities'}
            <ResourceSecurity kind="database" uuid={db} onchanged={() => loadSecurity()} />
          {:else if active === 'files'}
            <FileBrowser kind="database" uuid={db} />
          {:else if active === 'servers'}
            <Destination kind="database" uuid={db} />
          {:else if active === 'resource-operations'}
            <ResourceOperations kind="database" uuid={db} />
          {:else if active === 'tags'}
            <Tags kind="database" uuid={db} />
          {:else if active === 'logs'}
            <div class="runtime-logs-column min-w-0"><RuntimeLogs kind="database" uuid={db} /></div>
          {:else if active === 'terminal'}
            <ExecuteContainerCommand kind="database" uuid={db} />
          {/if}
        </div>
      </div>
    </section>
  </div>
{/if}
