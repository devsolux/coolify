# Migration run `run-b7cbdb480-fb4bf6a36`

- Upstream range: `b7cbdb480faa..fb4bf6a3671e` (219 first-parent commits)
- Stage: Analyzed
- Branch: (analysis only)
- Verdict: **not validated**
- Recommended next action: analysis only: re-run with generation to produce a patch

## Plan

- Risk: **High**
  - security-sensitive (78 signals)
  - touches authentication/authorization
  - migration 2026_10_29_100000_create_image_scanning_tables changes mapped tables ["server_settings", "teams"]
  - migration 2026_11_15_170000_add_created_by_invitation_to_users_table changes mapped tables ["users"]
  - migration 2026_11_16_120000_add_public_ips_to_server_settings_table changes mapped tables ["server_settings"]
  - category ApiChange
  - category DomainLogic
  - category DatabaseSchema
  - category BackgroundJobs
  - category ExternalIntegrations
  - category Configuration
  - category DeploymentEngine
  - category ContainerIntegration
  - deployment/container behaviour in an implemented component
- Security sensitive: true
- Categories: [Documentation, Tests, Frontend, ApiChange, DatabaseSchema, DomainLogic, AuthenticationAuthorization, DeploymentEngine, ContainerIntegration, Configuration, ExternalIntegrations, BackgroundJobs, BuildRelease, ServiceTemplates, Localization, Unclassified]
- Mapping coverage of behaviour-relevant files: 22% (heuristic, uncalibrated)

### Escalation

Decision required: approve or reject the generated patch and assign the semantic port of the listed components

- high risk: requires explicit human approval before integration
- 161 behaviour-relevant files are not covered by the mapping registry

### Affected Rust components

- `api.auth-chain` (Verified): path app/Http/Kernel.php; path app/Http/Middleware/ApiSensitiveData.php; path app/Http/Middleware/TrustProxies.php
- `api.teams` (Verified): table teams
- `api.misc` (Verified): upstream test tests/Feature/HealthcheckVersionHeaderTest.php
- `api.route-inventory` (Verified): path app/Http/Kernel.php
- `db.schema-guard` (Implemented): path database/migrations/2026_10_19_210000_change_http_basic_auth_password_to_text_in_applications.php; path database/migrations/2026_10_29_100000_create_image_scanning_tables.php; path database/migrations/2026_11_15_120000_cascade_database_backup_executions_on_schedule_delete.php; path database/migrations/2026_11_15_130000_backfill_finished_at_of_ended_deployments.php; path database/migrations/2026_11_15_140000_remove_duplicate_environment_variables.php; path database/migrations/2026_11_15_150000_rewrite_websocket_schemes_of_domains.php; path database/migrations/2026_11_15_160000_add_installation_account_to_github_apps_table.php; path database/migrations/2026_11_15_170000_add_created_by_invitation_to_users_table.php; path database/migrations/2026_11_16_085347_clear_unchecked_health_check_response_texts.php; path database/migrations/2026_11_16_120000_add_public_ips_to_server_settings_table.php; path database/migrations/2026_11_17_161116_add_is_same_repository_to_application_previews_table.php; path database/migrations/2026_11_17_212555_add_variable_fs_path_to_local_file_volumes_table.php
- `api.servers.subroutes` (Planned): path app/Http/Controllers/Api/ServersController.php
- `api.private-keys` (Verified): upstream test tests/Feature/Security/ApiSensitiveFieldsTest.php
- `ui.session` (Implemented): path app/Http/Middleware/UseSessionTeamApiToken.php; path app/Providers/FortifyServiceProvider.php; path config/session.php; table teams; table users
- `api.servers` (Verified): path app/Actions/Server/DeleteServer.php; path app/Http/Controllers/Api/ServersController.php; path app/Models/Server.php; path app/Models/ServerSetting.php; path app/Models/SharedEnvironmentVariable.php; path app/Models/StandaloneDocker.php; table server_settings; table server_settings
- `ui.styles` (Verified): path resources/css/app.css
- `ui.frontend` (Implemented): path resources/views/components/forms/env-var-input.blade.php; path resources/views/components/forms/monaco-editor.blade.php; path resources/views/components/modal-confirmation.blade.php; path resources/views/components/server/sidebar.blade.php; path resources/views/components/server/status-summary.blade.php; path resources/views/components/top-breadcrumb.blade.php; path resources/views/livewire/project/application/general.blade.php; path resources/views/livewire/server/navbar.blade.php; path resources/views/livewire/server/new/by-ip.blade.php; path resources/views/livewire/server/security/patches.blade.php; path resources/views/livewire/server/show.blade.php; path resources/views/livewire/storage/server-endpoint-fields.blade.php; path resources/views/livewire/team/member.blade.php
- `ui.read-models` (Verified): path app/Livewire/Server/Delete.php; path app/Livewire/Server/Show.php; path app/Livewire/Team/Member.php; table server_settings; table teams; table server_settings
- `deployment.engine` (Planned): path app/Http/Controllers/Api/DeployController.php; path app/Jobs/ApplicationDeploymentJob.php; path app/Traits/ExecuteRemoteCommand.php; path bootstrap/helpers/applications.php; table applications; table application_deployment_queues; table application_settings; table applications
- `remote.execution` (Verified): path app/Helpers/SshMultiplexingHelper.php; path app/Traits/SshRetryable.php; path bootstrap/helpers/remoteProcess.php
- `server.validation` (Verified): path app/Actions/Server/ValidateServer.php; path app/Livewire/Server/ValidateAndInstall.php; table server_settings; table server_settings
- `databases.standalone` (Verified): path app/Actions/Database/RestartDatabase.php; path app/Actions/Database/StartClickhouse.php; path app/Actions/Database/StartDragonfly.php; path app/Actions/Database/StartKeydb.php; path app/Actions/Database/StartMariadb.php; path app/Actions/Database/StartMongodb.php; path app/Actions/Database/StartMysql.php; path app/Actions/Database/StartPostgresql.php; path app/Actions/Database/StartRedis.php; path app/Http/Controllers/Api/DatabasesController.php; path app/Jobs/DeleteResourceJob.php; path app/Livewire/Project/Database/Heading.php; path app/Livewire/Project/Shared/Danger.php; path app/Models/StandalonePostgresql.php; path app/Traits/HasDatabaseHealthCheck.php; path app/Traits/HasSecretManager.php; path resources/views/livewire/project/database/backup-edit/general.blade.php; path resources/views/livewire/project/database/backup-edit/retention.blade.php; path resources/views/livewire/project/database/backup/execution-history.blade.php; path resources/views/livewire/project/database/backup/execution.blade.php; path resources/views/livewire/project/database/backup/index.blade.php; path resources/views/livewire/project/database/heading.blade.php; path resources/views/livewire/project/database/postgresql/general.blade.php; path resources/views/livewire/project/database/scheduled-backups.blade.php; path resources/views/livewire/project/new/select.blade.php

### Upstream migrations

| migration | tables | mapped | destructive | raw SQL | encryption |
|---|---|---|---|---|---|
| `2026_10_19_210000_change_http_basic_auth_password_to_text_in_applications` | applications |  | false | false | false |
| `2026_10_29_100000_create_image_scanning_tables` | application_deployment_queues, application_settings, applications, image_sboms, image_scan_ignores, image_scan_notification_states, image_scan_policies, image_scans, server_settings, teams, telegram_notification_settings | server_settings, teams | false | false | false |
| `2026_11_15_120000_cascade_database_backup_executions_on_schedule_delete` | scheduled_database_backup_executions |  | false | false | false |
| `2026_11_15_130000_backfill_finished_at_of_ended_deployments` |  |  | false | false | false |
| `2026_11_15_140000_remove_duplicate_environment_variables` |  |  | false | false | false |
| `2026_11_15_150000_rewrite_websocket_schemes_of_domains` |  |  | false | false | false |
| `2026_11_15_160000_add_installation_account_to_github_apps_table` | github_apps |  | false | false | false |
| `2026_11_15_170000_add_created_by_invitation_to_users_table` | users | users | false | false | false |
| `2026_11_16_085347_clear_unchecked_health_check_response_texts` |  |  | false | false | false |
| `2026_11_16_120000_add_public_ips_to_server_settings_table` | server_settings | server_settings | false | false | false |
| `2026_11_17_161116_add_is_same_repository_to_application_previews_table` | application_previews |  | false | false | false |
| `2026_11_17_212555_add_variable_fs_path_to_local_file_volumes_table` | local_file_volumes |  | false | false | false |

### Actions

- [A] `regenerate_route_inventory`: regenerate compat/api/upstream-routes.json
- [A] `regenerate_migration_inventory`: regenerate compat/baseline/supported-migrations.txt
- [B] `update_schema_mapping:server_settings`: update the Rust column set / serializers for `server_settings` (Alter: boolean:is_image_scan_enabled, unsignedInteger:image_candidate_scans_today, date:image_candidate_scans_date)
- [B] `update_schema_mapping:teams`: update the Rust column set / serializers for `teams` (Alter: boolean:scan_images_on_new_servers)
- [B] `update_schema_mapping:users`: update the Rust column set / serializers for `users` (Alter: boolean:created_by_invitation)
- [B] `update_schema_mapping:server_settings`: update the Rust column set / serializers for `server_settings` (Alter: string:public_ipv4, string:public_ipv6)
- [D] `review_component:api.auth-chain`: port behaviour change into api.auth-chain (path app/Http/Kernel.php; path app/Http/Middleware/ApiSensitiveData.php; path app/Http/Middleware/TrustProxies.php)
- [D] `review_component:api.teams`: port behaviour change into api.teams (table teams)
- [D] `review_component:api.misc`: port behaviour change into api.misc (upstream test tests/Feature/HealthcheckVersionHeaderTest.php)
- [D] `review_component:api.route-inventory`: port behaviour change into api.route-inventory (path app/Http/Kernel.php)
- [D] `review_component:db.schema-guard`: port behaviour change into db.schema-guard (path database/migrations/2026_10_19_210000_change_http_basic_auth_password_to_text_in_applications.php; path database/migrations/2026_10_29_100000_create_image_scanning_tables.php; path database/migrations/2026_11_15_120000_cascade_database_backup_executions_on_schedule_delete.php; path database/migrations/2026_11_15_130000_backfill_finished_at_of_ended_deployments.php; path database/migrations/2026_11_15_140000_remove_duplicate_environment_variables.php; path database/migrations/2026_11_15_150000_rewrite_websocket_schemes_of_domains.php; path database/migrations/2026_11_15_160000_add_installation_account_to_github_apps_table.php; path database/migrations/2026_11_15_170000_add_created_by_invitation_to_users_table.php; path database/migrations/2026_11_16_085347_clear_unchecked_health_check_response_texts.php; path database/migrations/2026_11_16_120000_add_public_ips_to_server_settings_table.php; path database/migrations/2026_11_17_161116_add_is_same_repository_to_application_previews_table.php; path database/migrations/2026_11_17_212555_add_variable_fs_path_to_local_file_volumes_table.php)
- [D] `review_component:api.private-keys`: port behaviour change into api.private-keys (upstream test tests/Feature/Security/ApiSensitiveFieldsTest.php)
- [D] `review_component:ui.session`: port behaviour change into ui.session (path app/Http/Middleware/UseSessionTeamApiToken.php; path app/Providers/FortifyServiceProvider.php; path config/session.php; table teams; table users)
- [D] `review_component:api.servers`: port behaviour change into api.servers (path app/Actions/Server/DeleteServer.php; path app/Http/Controllers/Api/ServersController.php; path app/Models/Server.php; path app/Models/ServerSetting.php; path app/Models/SharedEnvironmentVariable.php; path app/Models/StandaloneDocker.php; table server_settings; table server_settings)
- [D] `review_component:ui.styles`: port behaviour change into ui.styles (path resources/css/app.css)
- [D] `review_component:ui.frontend`: port behaviour change into ui.frontend (path resources/views/components/forms/env-var-input.blade.php; path resources/views/components/forms/monaco-editor.blade.php; path resources/views/components/modal-confirmation.blade.php; path resources/views/components/server/sidebar.blade.php; path resources/views/components/server/status-summary.blade.php; path resources/views/components/top-breadcrumb.blade.php; path resources/views/livewire/project/application/general.blade.php; path resources/views/livewire/server/navbar.blade.php; path resources/views/livewire/server/new/by-ip.blade.php; path resources/views/livewire/server/security/patches.blade.php; path resources/views/livewire/server/show.blade.php; path resources/views/livewire/storage/server-endpoint-fields.blade.php; path resources/views/livewire/team/member.blade.php)
- [D] `review_component:ui.read-models`: port behaviour change into ui.read-models (path app/Livewire/Server/Delete.php; path app/Livewire/Server/Show.php; path app/Livewire/Team/Member.php; table server_settings; table teams; table server_settings)
- [D] `review_component:remote.execution`: port behaviour change into remote.execution (path app/Helpers/SshMultiplexingHelper.php; path app/Traits/SshRetryable.php; path bootstrap/helpers/remoteProcess.php)
- [D] `review_component:server.validation`: port behaviour change into server.validation (path app/Actions/Server/ValidateServer.php; path app/Livewire/Server/ValidateAndInstall.php; table server_settings; table server_settings)
- [D] `review_component:databases.standalone`: port behaviour change into databases.standalone (path app/Actions/Database/RestartDatabase.php; path app/Actions/Database/StartClickhouse.php; path app/Actions/Database/StartDragonfly.php; path app/Actions/Database/StartKeydb.php; path app/Actions/Database/StartMariadb.php; path app/Actions/Database/StartMongodb.php; path app/Actions/Database/StartMysql.php; path app/Actions/Database/StartPostgresql.php; path app/Actions/Database/StartRedis.php; path app/Http/Controllers/Api/DatabasesController.php; path app/Jobs/DeleteResourceJob.php; path app/Livewire/Project/Database/Heading.php; path app/Livewire/Project/Shared/Danger.php; path app/Models/StandalonePostgresql.php; path app/Traits/HasDatabaseHealthCheck.php; path app/Traits/HasSecretManager.php; path resources/views/livewire/project/database/backup-edit/general.blade.php; path resources/views/livewire/project/database/backup-edit/retention.blade.php; path resources/views/livewire/project/database/backup/execution-history.blade.php; path resources/views/livewire/project/database/backup/execution.blade.php; path resources/views/livewire/project/database/backup/index.blade.php; path resources/views/livewire/project/database/heading.blade.php; path resources/views/livewire/project/database/postgresql/general.blade.php; path resources/views/livewire/project/database/scheduled-backups.blade.php; path resources/views/livewire/project/new/select.blade.php)

### Unmapped behaviour-relevant files (161)

- `app/Actions/Database/DeleteScheduledDatabaseBackup.php`
- `app/Actions/Database/StartDatabaseProxy.php`
- `app/Actions/Database/StartSqlite.php`
- `app/Actions/Fortify/CreateNewUser.php`
- `app/Actions/Fortify/ResetUserPassword.php`
- `app/Actions/ImageScan/RefreshCandidates.php`
- `app/Actions/ImageScan/ScanImage.php`
- `app/Actions/Proxy/CheckProxy.php`
- `app/Actions/Proxy/StartProxy.php`
- `app/Actions/Server/CheckUpdates.php`
- `app/Actions/Server/CleanupDocker.php`
- `app/Actions/Server/ConfigureCloudflared.php`
- `app/Actions/Server/InstallDocker.php`
- `app/Actions/Server/InstallPrerequisites.php`
- `app/Actions/Server/StartLogDrain.php`
- `app/Actions/Server/UpdateCoolify.php`
- `app/Actions/Shared/EnsureContentFilesOnServer.php`
- `app/Actions/User/DeleteUserAccount.php`
- `app/Console/Commands/CleanupStuckedResources.php`
- `app/Console/Commands/Generate/Services.php`
- `app/Console/Commands/Init.php`
- `app/Console/Commands/Migration.php`
- `app/Console/Commands/RootChangeEmail.php`
- `app/Console/Commands/RootResetPassword.php`
- `app/Console/Commands/UserAllowSsoLink.php`
- `app/Console/Kernel.php`
- `app/Enums/ApplicationDeploymentStatus.php`
- `app/Enums/BackupTrigger.php`
- `app/Enums/ImageScanErrorCode.php`
- `app/Exceptions/ComposeRejectedException.php`
- `app/Helpers/SslHelper.php`
- `app/Http/Controllers/Api/ApplicationsController.php`
- `app/Http/Controllers/Api/Concerns/HandlesDatabaseImportsApi.php`
- `app/Http/Controllers/Api/EnvironmentCanvasController.php`
- `app/Http/Controllers/Api/OtherController.php`
- `app/Http/Controllers/Api/ProjectCanvasController.php`
- `app/Http/Controllers/Api/ScheduledTasksController.php`
- `app/Http/Controllers/Api/ServicesController.php`
- `app/Http/Controllers/Api/SharedEnvironmentVariablesController.php`
- `app/Http/Controllers/Api/SharedVariableCanvasController.php`
- `app/Http/Controllers/Api/TagCanvasController.php`
- `app/Http/Controllers/Controller.php`
- `app/Http/Controllers/Webhook/Bitbucket.php`
- `app/Http/Controllers/Webhook/Concerns/ValidatesPreviewDeploymentRepository.php`
- `app/Http/Controllers/Webhook/Gitea.php`
- `app/Http/Controllers/Webhook/Github.php`
- `app/Http/Controllers/Webhook/Gitlab.php`
- `app/Http/Middleware/CheckForcePasswordReset.php`
- `app/Http/Middleware/PreventHtmlTransform.php`
- `app/Http/Middleware/SwitchToResourceTeam.php`
- … 111 more

### Unresolved questions

- some files matched no classification rule; extend PATH_RULES

## Commits

| commit | subject | categories | security |
|---|---|---|---|
| `37aaf6074` | fix(storages): check write access in the SFTP, FTPS, and WebDAV connection test | [Documentation, Frontend, DomainLogic] |  |
| `d9ab3d1e8` | fix(migrations): avoid lock upgrade deadlock and retry migration on deadlock | [Documentation, DatabaseSchema, BackgroundJobs] |  |
| `4907bf16d` | fix(backups): name the backup timeout when a dump or upload times out | [Documentation, Tests, BackgroundJobs] |  |
| `6f29ae7be` | feat(service-backups): show the end time and duration of backup runs | [Documentation, Frontend] |  |
| `5a4357979` | feat(database-backups): show schedules and executions like service backups | [Documentation, Tests, Frontend] | yes |
| `93c7e53e9` | test: remove tests that only check UI copy and markup | [Tests] |  |
| `cee5c92ac` | docs(readme): remove dataforest Cloud from big sponsors and add vaultbase.sh to small sponsors | [Documentation] |  |
| `edae42914` | fix(mcp): return compose files from get_service to read:sensitive tokens | [Documentation, Tests, DomainLogic] | yes |
| `ce06a7981` | fix(backups): delete database backup files with their resource on request | [Documentation, Tests, Frontend, ApiChange, DatabaseSchema, ContainerIntegration, BackgroundJobs, Localization] |  |
| `aecfa5959` | fix(image-scan): use the scanner time limits for the database check and docker save | [Documentation, Tests, Frontend, DomainLogic, BackgroundJobs] | yes |
| `a703d2d4d` | fix(upgrade): report unhealthy until database migrations finish | [Documentation, Tests, ApiChange] |  |
| `6690e9471` | fix(webhooks): deploy every branch of a Bitbucket push | [Documentation, Tests, ExternalIntegrations] | yes |
| `e2bb747a4` | fix(deployments): write .env variables in the order of the environment variables page | [Documentation, Tests, DeploymentEngine] |  |
| `17590a84f` | fix(github): record skipped PR preview deployments with the reason | [Documentation, Tests, Frontend, DomainLogic, DeploymentEngine, BackgroundJobs] |  |
| `f801ae6a6` | fix(theme): show checked checkboxes in light custom themes | [Documentation, Frontend] |  |
| `27d4c2bd5` | fix(volume-backups): say the storage upload failed in backup notifications | [Documentation, Tests, ExternalIntegrations, BackgroundJobs] |  |
| `a1fe2be12` | test(image-scan): update scanner command tests for dbUpdate without a URL | [Tests] |  |
| `a2351f441` | fix(image-scan): resolve compose variables in service images before scanning | [Documentation, Tests, DomainLogic] |  |
| `9da88e47d` | fix(servers): delete resources before the server and keep pages working without a server | [Documentation, Tests, Frontend, ApiChange, DomainLogic, ContainerIntegration, BackgroundJobs] |  |
| `28f7d91ac` | fix(deployments): remove the helper container of a failed deployment | [Documentation, Tests, DeploymentEngine, BackgroundJobs] |  |
| `809fd6bb3` | fix(deployments): ignore skipped deployments when reusing commit message | [DeploymentEngine] |  |
| `98636ee7b` | fix(docker): bump cloudflared to 2026.11.0 | [Documentation, BuildRelease] |  |
| `d0f539a31` | fix(terminal): send the terminal size to each new PTY | [Documentation, Frontend] |  |
| `a276f7ba0` | fix(log-drain): mount a user files directory for custom Fluent Bit drains | [Documentation, Tests, Frontend, ContainerIntegration] |  |
| `cd99514b0` | fix(deployments): fail deployments whose worker stopped | [Documentation, Tests, DeploymentEngine, BackgroundJobs] |  |
| `0d1aa7c7d` | Merge remote-tracking branch 'origin/main' | [Tests, DatabaseSchema] |  |
| `6ef4f603c` | fix(ssl): rewrite the CA file in place so bind mounts stay readable | [Documentation, Tests, DomainLogic] |  |
| `6f0bb2a5c` | fix(deployments): record the end time of timed out and cancelled deployments | [Documentation, Tests, ApiChange, DatabaseSchema, DomainLogic, DeploymentEngine, BackgroundJobs] |  |
| `108195d73` | test(applications): cover saving manual container labels with non-ASCII text | [Tests] |  |
| `33d39c5f9` | fix(metrics): show resource chart times in the browser time zone | [Documentation, Frontend] |  |
| `8016d5f3f` | fix(github): report GitHub API rate limits instead of a missing repository | [Documentation, Tests, ApiChange, DomainLogic] |  |
| `df860bc9f` | fix(service): re-enable Windmill with a pinned image and serial workers | [Documentation, ServiceTemplates] |  |
| `fa0b9d334` | fix(env): remove duplicate environment variables left by older versions | [Documentation, Tests, DatabaseSchema] | yes |
| `7aafa3729` | fix(deployments): start a local Docker image when its pull fails | [Documentation, Tests, DomainLogic, DeploymentEngine] | yes |
| `86286a03c` | fix(service): check edited Compose files with Docker Compose before saving | [Documentation, Tests, Frontend, ApiChange, DomainLogic, ContainerIntegration] | yes |
| `7cf733963` | fix(ui): stop stacking Monaco editors in one field | [Documentation, Frontend] |  |
| `eb169b435` | fix(ssh): retry refused SSH handshakes for longer | [Documentation, Tests, DomainLogic, DeploymentEngine, Configuration] |  |
| `76b4abc4c` | fix(deploy): use root's Docker config in the helper on non-root servers | [Documentation, Tests, DeploymentEngine] | yes |
| `370edc48a` | fix(database): keep the Supabase config directory when SSL is on | [Documentation, Tests, ContainerIntegration] |  |
| `2103f224e` | fix(api): document the response of the application deployments list | [Documentation, Tests, ApiChange, DomainLogic] |  |
| `df9be21c9` | fix(install): show why the predefined root user was not created | [Documentation, Tests, DatabaseSchema, BackgroundJobs, BuildRelease] |  |
| `5c42313f2` | fix(service): repair Chaskiq template and hide it from the catalog | [Documentation, ServiceTemplates] |  |
| `02b647a06` | fix(deployment): trust the server CA bundle in git and curl of the helper | [Documentation, Tests, DeploymentEngine] |  |
| `5a3372709` | fix(backups): use an account that MySQL and MariaDB service databases accept | [Documentation, Tests, DomainLogic, BackgroundJobs] | yes |
| `21a2141a0` | fix(ui): stop proxies from rewriting dashboard HTML | [Documentation, Tests, DomainLogic, AuthenticationAuthorization] | yes |
| `3b933c51b` | fix(backups): keep backups for each database and keep files that fail to delete | [Documentation, Tests, Frontend, ApiChange, DomainLogic, BackgroundJobs] |  |
| `706c4fe89` | fix(domains): rewrite saved ws:// and wss:// domains to http:// and https:// | [Documentation, Tests, DatabaseSchema] |  |
| `16636d091` | fix(domains): keep saved domains when the websocket scheme rewrite fails | [DatabaseSchema] |  |
| `cabf01cc2` | fix(compose): keep COOLIFY_RESOURCE_UUID when the compose file references it | [Documentation, Tests, DomainLogic, DeploymentEngine] |  |
| `b90a55af3` | fix(service): stop duplicate database parts that show as exited | [Documentation, Tests, DomainLogic] |  |
| `4eaab87a9` | fix(proxy): keep Caddy dynamic files that Caddy rejects from being saved | [Documentation, Tests, Frontend] |  |
| `b5445dcbc` | fix(deploy): reuse the existing image on restart of Dockerfile applications | [Documentation, Tests, DeploymentEngine] |  |
| `4d47f03a1` | fix(compose): keep compose service names in preview deployments | [Documentation, Tests, Frontend, DomainLogic, DeploymentEngine] |  |
| `0018a5e69` | fix(github): warn when no webhook endpoint is public | [Documentation, Tests, Frontend] |  |
| `1a497c0d0` | fix(postgres): pass init args and host auth method to the container | [Documentation, Tests, Frontend, ContainerIntegration] |  |
| `b0f2d37a0` | test(webhook): cover pushes to Docker Compose apps with auto deploy disabled | [Tests] |  |
| `66f78fa62` | fix(deploy): ignore the build server setting for Compose and Docker image apps | [Documentation, Tests, Frontend, DomainLogic, DeploymentEngine] |  |
| `b5dd73b40` | Merge remote-tracking branch 'origin/main' | [Documentation, BuildRelease] |  |
| `c1b1db160` | test(webhook): cover shared repositories with one webhook per application | [Tests] |  |
| `1dec72a50` | fix(install): detect Arch based distributions from ID_LIKE | [Documentation, Tests, BuildRelease] |  |
| `64d044050` | fix(api): pull the latest images on service deploy and start | [Documentation, ApiChange] |  |
| `16f68d80d` | fix(compose): stop the build when a build context is outside the repository | [Documentation, Tests, DeploymentEngine] |  |
| `bcb640ff2` | fix(scheduler): lower the CPU use of the coolify container every minute | [Documentation, Tests, BackgroundJobs, BuildRelease] |  |
| `96a503832` | fix(proxy): stop Traefik compressing video and other media | [Documentation, Tests, DomainLogic, ContainerIntegration] |  |
| `c9f39402d` | fix(service): move Plunk template to Plunk v2 with separate API domain | [Documentation, ServiceTemplates] |  |
| `2ffa934f8` | fix(deploy): stop with a clear error when the git source of an application is missing | [Documentation, Tests, DomainLogic] |  |
| `78abe27be` | fix(github): add a source for each account that installs a GitHub App | [Documentation, Tests, Frontend, DatabaseSchema, DomainLogic, ExternalIntegrations, BackgroundJobs] | yes |
| `fd4c932ce` | fix(log-drain): require a forward input in custom configs and keep localhost log lines | [Documentation, Tests, Frontend, DomainLogic, ContainerIntegration] | yes |
| `5900b8d7d` | fix(backups): mount backup files with --mount for storage uploads | [Documentation, Tests, DomainLogic, ContainerIntegration, BackgroundJobs] | yes |
| `ac23e4f62` | fix(parser): explain that volume container paths cannot use variables | [Documentation, Tests, DomainLogic] |  |
| `809d110eb` | fix(deploy): turn off the build cache of custom Compose build commands on forced rebuilds | [Documentation, Tests, DeploymentEngine] |  |
| `63ce4ed64` | fix(service): keep the database part when its image changes | [Documentation, Tests, DomainLogic] |  |
| `6b9618824` | fix(previews): deploy the Compose file of the pull request | [Documentation, Tests, DomainLogic, DeploymentEngine] | yes |
| `4ef73d26a` | fix(compose): warn when a preview on a shared network uses service hostnames | [Documentation, Tests, Frontend, DomainLogic, DeploymentEngine] |  |
| `7efe4879f` | fix(compose): keep preview service names with external: false networks | [Tests, DomainLogic] |  |
| `0d2496261` | fix(postgres): connect to Supabase images over 127.0.0.1 and default to supabase_admin | [Documentation, Tests, DomainLogic, ContainerIntegration, BackgroundJobs] | yes |
| `62acb3879` | test(scheduler): cover task occurrences skipped during deployment | [Tests] |  |
| `ccdc5a967` | fix(scripts): retry a failed page when listing the ghcr.io versions | [BuildRelease] |  |
| `d093cdd91` | fix(install): use only the predefined root user when it is set | [Documentation, Tests, Frontend, DomainLogic, AuthenticationAuthorization, Configuration, BuildRelease] | yes |
| `b78e32282` | fix(docker): bind php-fpm to the loopback interface | [Documentation, BuildRelease] |  |
| `410a3fddd` | fix(auth): harden the first SSO sign-in of invited accounts | [Documentation, Tests, Frontend, DatabaseSchema, DomainLogic, AuthenticationAuthorization, BackgroundJobs, Localization] | yes |
| `289c086ed` | fix(logging): rotate the default log file daily | [Documentation, Tests, Configuration, BuildRelease] |  |
| `01b965c9c` | fix(git): send source tokens to submodules with SSH URLs | [Documentation, Tests, DomainLogic] | yes |
| `437c09fb1` | fix(deployments): cancel running builds when the application is deleted | [Documentation, Tests, BackgroundJobs] |  |
| `f73cbb972` | fix(env): keep the edge spaces of environment variable values | [Documentation, Tests, Frontend, DomainLogic] | yes |
| `7c0134edf` | fix(storage): make content files readable on servers with a strict umask | [Documentation, Tests, DomainLogic] |  |
| `71f675c3c` | fix(env): quote old plain variables with a multiline value | [Documentation, Tests, DomainLogic] |  |
| `f73a9de35` | fix(compose): parse anchors on their own line below the key | [Documentation, Tests, DomainLogic] |  |
| `e3fa2560c` | fix(proxy): create the proxy networks with IPv6 to keep IPv6 client IPs | [Documentation, Tests, DomainLogic, ContainerIntegration] | yes |
| `d26200492` | test(upgrade): set the status lock file in the coolify network test | [Tests] |  |
| `cd8ad2607` | fix(session): give plain HTTP its own session and XSRF cookies | [Documentation, Tests, AuthenticationAuthorization, ContainerIntegration, Configuration] | yes |
| `020513ff8` | fix(compose): resolve variables in short-syntax volume host paths | [Documentation, Tests, DomainLogic] | yes |
| `e6f9eb9fd` | fix(databases): make init scripts and file mounts readable on servers with a strict umask | [Documentation, Tests, DomainLogic, ContainerIntegration] |  |
| `e69e7521c` | fix(previews): keep the custom non-proxy labels on preview containers | [Documentation, Tests, DomainLogic, DeploymentEngine] |  |
| `67fbec849` | fix(deployment): hint when the helper container cannot reach the Git host | [Documentation, Tests, DeploymentEngine] |  |
| `bf1189837` | fix(services): save service parts built without an image | [Documentation, Tests, Frontend, DomainLogic] |  |
| `a90c8094b` | fix(deploy): explain where to log in when a registry refuses an image | [Documentation, Tests, DeploymentEngine] |  |
| `97eb2162d` | fix(auth): let users log out of the forced password reset page | [Documentation, Tests, Frontend, DomainLogic, AuthenticationAuthorization] | yes |
| `a6d767146` | Merge remote-tracking branch 'origin/main' | [Documentation, Tests, ContainerIntegration, BackgroundJobs, DependencyUpgrade] |  |
| `941e0b54f` | fix(service): keep the Appwrite domain free of the API path | [Documentation, Tests, ServiceTemplates] |  |
| `e9c24ae7d` | chore(service): update one-click service images and pin moving tags | [Documentation, ServiceTemplates] |  |
| `7ee0a6b22` | fix(storage): keep Compose binds with is_directory false as files | [Documentation, Tests, DomainLogic, DeploymentEngine] | yes |
| `e9dfd0dfb` | fix(healthcheck): check the expected code and response text | [Documentation, Tests, Frontend, DatabaseSchema, DomainLogic, DeploymentEngine] | yes |
| `b3c55da65` | fix(ssh): replace a mux master that refuses new sessions | [Documentation, Tests, ContainerIntegration] | yes |
| `e457a9061` | fix(compose): keep the env files of Compose services at deployment | [Documentation, Tests, DomainLogic, DeploymentEngine] | yes |
| `a3efda157` | fix(ui): match the pull request skeleton to the loaded rows | [Frontend] |  |
| `9f7d2b5ea` | Merge remote-tracking branch 'origin/main' | [Documentation, BuildRelease] |  |
| `7c3c94803` | fix(dns): check domains against the public IP of servers reached over a private IP | [Documentation, Tests, Frontend, ApiChange, DatabaseSchema, DomainLogic] |  |
| `304ab3b42` | fix(ui): space status badges and join breadcrumb switcher hover | [Frontend] |  |
| `409950003` | fix(ui): harden preview and server page input handling, fix repository links | [Documentation, Tests, Frontend, DomainLogic] |  |
| `7c152e9e2` | docs(readme): add Groundmail to big sponsors | [Documentation] |  |
| `4223d20f7` | chore(service): update one-click services to new major versions | [Documentation, ServiceTemplates] |  |
| `3f9af193d` | chore(service): pin moving tags and update database sidecars | [Documentation, ServiceTemplates] |  |
| `b1d5f6ad3` | Merge remote-tracking branch 'origin/main' | [Documentation, Tests, DomainLogic] |  |
| `a65ba7f9c` | chore(deps): trust packages updated by the Laravel 12.71.0 bump in vet.json | [Unclassified] |  |
| `163eeeb7d` | fix(env): parse shared variable references the same way everywhere | [Documentation, Tests, DomainLogic] | yes |
| `cd34bd548` | fix(import): restore MySQL and MariaDB with the root login that the container accepts | [Documentation, Tests, DomainLogic] |  |
| `b68c53e1b` | docs(security): list MCP without REST API access as intended behavior | [Documentation, Frontend] |  |
| `da7792d22` | test(compose): cover saving a changed Docker Compose location | [Tests] |  |
| `6455af7d7` | chore(service): move Grafana, LobeChat, and Overseerr to maintained images | [Documentation, ServiceTemplates] |  |
| `b051da4e9` | feat(service): show an Outdated badge on services with stale images | [Documentation, Frontend, BackgroundJobs, ServiceTemplates] |  |
| `2bcbfa1b4` | fix(proxy): pull the image before stopping the proxy on restart | [Documentation, Tests, ContainerIntegration, BackgroundJobs] |  |
| `b8854fa34` | fix(database): pull the image before stopping a database on restart | [Documentation, Tests, ContainerIntegration] |  |
| `05cdef9c8` | fix(github): warn when GitHub registers the app outside the organization | [Documentation, Tests, Frontend, ExternalIntegrations] | yes |
| `abee38f20` | fix(image-scan): scan images pinned by tag and digest by their digest | [Documentation, Tests, DomainLogic] |  |
| `7f1b3d6c6` | fix(application): explain why a shared Docker image name needs different names, not tags | [Documentation, Frontend, DomainLogic] |  |
| `ea75708df` | fix(ssh): do not retry a remote command that exits 255 without output | [Documentation, Tests, DeploymentEngine] |  |
| `583a2727f` | fix(auth): mark only invited accounts in the created_by_invitation backfill | [Tests, DatabaseSchema] |  |
| `16187c156` | fix(servers): keep the delete choice of recently deleted servers in the stuck resource cleanup | [Documentation, Tests, BackgroundJobs] |  |
| `01e1ecf3d` | fix(dns): keep the server IPv4 when only a public IPv6 is set | [Documentation, Tests, Frontend, DomainLogic] |  |
| `a3a616f5f` | fix(migrations): make the http basic auth password column change irreversible | [DatabaseSchema] |  |
| `662171bee` | docs(api): regenerate the OpenAPI files | [ApiChange] |  |
| `7b0411ab6` | fix(previews): deploy previews from their own folder and trust only same-repository Compose files | [Documentation, Tests, Frontend, DatabaseSchema, DomainLogic, DeploymentEngine, ExternalIntegrations, BackgroundJobs] | yes |
| `7da108e7e` | fix(backups): restore execution deletes, expire dumps of removed databases, and allow API deletes on unreachable servers | [Documentation, Tests, Frontend, ApiChange, DomainLogic] | yes |
| `a9b087d08` | fix(api): redact locked values in MCP resources and roll back rejected service creates | [Documentation, Tests, ApiChange, DomainLogic] |  |
| `0dd1e0b85` | fix(logging): compress the old laravel.log once at startup | [Documentation, Tests, BackgroundJobs] |  |
| `10d1968f3` | docs(readme): revamp overview, features and layout (#11889) | [Documentation, BuildRelease] |  |
| `171eae00a` | fix(compose): keep the saved host path of existing storages when their variable gets a value | [Documentation, Tests, Frontend, DatabaseSchema, DomainLogic] | yes |
| `7b3511c73` | fix(templates): load the one-click services of the update channel of the build (#12588) | [Documentation, Tests, DomainLogic, BackgroundJobs] |  |
| `a0a90968c` | chore(deps): upgrade docker dependencies | [Documentation, Tests, BuildRelease] |  |
| `5953545b5` | chore(dev): upgrade the testing host to Debian 13 and Docker 29 | [BuildRelease] |  |
| `3a2b4c4e9` | fix(docker): use the nginx config of the base image | [Documentation, BuildRelease] |  |
| `558963eae` | chore(deps): update npm dependencies | [ContainerIntegration, DependencyUpgrade] | yes |
| `364649c14` | chore(deps): update composer dependencies | [DependencyUpgrade, Unclassified] |  |
| `8d0f8f8ba` | chore(deps): upgrade dotenv to v18 | [ContainerIntegration] | yes |
| `dc3325ae1` | chore(service): update service json files | [ServiceTemplates] |  |
| `98e388b97` | fix(service): gotenberg healthcheck fails (#12580) | [ServiceTemplates] |  |
| `5b80c9adf` | feat(service): add netbird (#12577) | [ServiceTemplates] |  |
| `b38c8f736` | fix(service): netbird-client incorrect host details (#12578) | [ServiceTemplates] |  |
| `7961d1b79` | feat(service): add netbird-proxy (#12579) | [ServiceTemplates] |  |
| `d551f29c7` | fix(deployments): read commit message from repository root (#12575) | [Tests, DeploymentEngine] | yes |
| `e29cfca90` | fix(service): trigger, replace Electric with native realtime backend (#12269) | [ServiceTemplates] |  |
| `405e8f48d` | feat(service): add n8n Assistant one-click service (#11796) | [ServiceTemplates] |  |
| `9787beaf3` | feat(service): add wordpress with openlitespeed (#11751) | [ServiceTemplates] |  |
| `5f282389a` | fix(access): honor member access grants for secrets, tags, and canvases (#12597) | [Documentation, Tests, Frontend, ApiChange, DomainLogic, AuthenticationAuthorization, ContainerIntegration] | yes |
| `8119eaaab` | fix(server): bound remote docker commands of logs, status checks, and pages with timeout (#12595) | [Documentation, Tests, Frontend, DomainLogic, DeploymentEngine, ContainerIntegration, BackgroundJobs] | yes |
| `e0af42d27` | docs(readme): add pckt.sh to small sponsors | [Documentation] |  |
| `f980962d8` | Merge remote-tracking branch 'origin/main' | [Documentation, Tests, ServiceTemplates] |  |
| `c3d137e16` | fix(docker): bump serversideup/php to v5.1.5 for PHP 8.4.28 | [Documentation, BuildRelease] |  |
| `b009a8e2b` | feat(backups): show existing volume backup schedule in create form | [Documentation, Frontend] |  |
| `a51bb97e8` | v4.7.6 (#12602) | [Documentation, Unclassified] |  |
| `1f1949a29` | fix(database): healthchecks and hardened images compatibility (#12085) | [Documentation, DomainLogic, ContainerIntegration, BuildRelease] |  |
| `e8f89a164` | fix(logs): align deployment log buttons on mobile | [Documentation, Frontend] |  |
| `9a01adfac` | fix(service): mount only the files folder of vikunja in its volume (#12553) | [Documentation, ServiceTemplates] |  |
| `664891656` | fix: filter port conflict checks (#8205) | [Documentation, Tests, DomainLogic, ContainerIntegration] | yes |
| `094f9ada2` | test(sentinel): read the Sentinel variables from the env file (#12539) | [Tests] |  |
| `f7d753c10` | feat(proxy): redesign the default error and maintenance pages | [Documentation, Tests, Frontend] |  |
| `91b7e3e50` | fix(proxy): report all non-proxy listeners as port conflicts (#12612) | [Documentation, Tests, ContainerIntegration] | yes |
| `27cc4c3a3` | fix(server): link the server row of the system status menu | [Documentation, Tests, Frontend] |  |
| `89424496a` | fix(service): drain the logs of database components in compose services | [Documentation, Tests, DomainLogic] |  |
| `8dc9f9946` | fix(backup): check the S3 object before an upload counts as failed | [Documentation, Tests, DomainLogic, BackgroundJobs] | yes |
| `a966b61c4` | fix(compose): keep top-level volumes without options | [Documentation, Tests, DomainLogic] |  |
| `7c9f7f3fe` | fix(github-runners): cancel the run of a job whose runner stopped | [Documentation, Tests, Frontend, DomainLogic, ExternalIntegrations, BackgroundJobs] | yes |
| `77fd82df1` | fix(github-runners): move queued demand when a runner takes another job (#12589) | [Documentation, Tests, DomainLogic] |  |
| `eb3ac0bc3` | fix(sentinel): update Sentinel versions without the push status endpoint | [Documentation, Tests, BackgroundJobs] |  |
| `b8bc8abfd` | fix(github-runners): keep the queue when every runner configuration is disabled | [Documentation, Tests, BackgroundJobs] |  |
| `9d261b53d` | fix(service): send VueTorrent API requests to the qbit container | [Documentation, ServiceTemplates] |  |
| `0f473e8f6` | fix(compose): keep service networks declared with a null value | [Documentation, Tests, DomainLogic] |  |
| `62383aebc` | fix(server): support Amazon Linux 2023 installs, patches, and releases | [Documentation, Frontend, DomainLogic, ContainerIntegration, BackgroundJobs, BuildRelease] |  |
| `633a3ea36` | fix(gitea): keep unsaved source edits when testing the connection | [Documentation, Tests, Frontend] | yes |
| `ff3465b15` | fix(image-scan): resolve variables in Compose application images | [Documentation, Tests, DomainLogic] |  |
| `0b69efa53` | fix(subscription): keep paying teams when cancel also deletes the account (#12618) | [Documentation, Tests, Frontend, DomainLogic] |  |
| `619e9a78d` | Add Anthropic OSS Scanner Dockerfile and threat model (#12346) | [Documentation, Unclassified] |  |
| `0e810177e` | fix(docker): bundle the nginx.org signing key in the images (#12629) | [Documentation, BuildRelease] |  |
| `6bbe6c8ed` | feat(compose): support top-level include in Docker Compose files (#12528) | [Documentation, Tests, DomainLogic, DeploymentEngine] | yes |
| `5c987814e` | fix(preview): delete preview folders when the application is deleted (#12632) | [Documentation, Tests, DomainLogic] | yes |
| `5edcb6663` | fix(cleanup): prune the Railpack builder only when it exists | [Documentation, Tests, ContainerIntegration] |  |
| `fca179da6` | Merge remote-tracking branch 'origin/main' | [Documentation, Tests, DomainLogic, BackgroundJobs] | yes |
| `8a69d4b54` | fix(backups): show the trigger of a backup in its notifications | [Documentation, Frontend, DomainLogic, ContainerIntegration, ExternalIntegrations, BackgroundJobs] |  |
| `7289358c7` | fix(ui): use the same labels for the predefined network setting of applications and services | [Documentation, Frontend] |  |
| `37d7a0acf` | fix(image-scan): trust the server CA bundle in scanner containers | [Documentation, Tests, DomainLogic, DeploymentEngine] | yes |
| `2b2421b1d` | fix(ui): explain when a restart needs a rebuild | [Documentation, Frontend, DomainLogic] |  |
| `b3b3fd2a8` | fix(storage): show a disabled delete for volumes declared in the compose file | [Documentation, Frontend] |  |
| `7b666d986` | fix(previews): apply public PR rules only while previews are enabled (#12651) | [Documentation, Tests, Frontend, DomainLogic, DeploymentEngine] |  |
| `78a3997f7` | fix(previews): validate a non-numeric manual preview id instead of a page expired error | [Documentation, Tests, Frontend] |  |
| `830a6e99f` | fix(horizon): skip deleted deployments when a deployment job is reserved | [Documentation, Tests, DomainLogic] |  |
| `6f4b6715d` | fix(team): keep the root user an owner of the root team | [Documentation, Tests, Frontend, DomainLogic] |  |
| `b164dfb9d` | feat(release): bump coolify version to v4.7.7 | [Documentation, Unclassified] |  |
| `c7259828b` | fix(compose): keep saved named volumes when their variable gets a host path | [Documentation, Tests, Frontend, DomainLogic] |  |
| `c8930de26` | feat(release): bump coolify version to v4.7.8 | [Documentation, Unclassified] |  |
| `f9c194193` | fix(proxy): default new Traefik proxies to v3.8 | [Documentation, Tests, ContainerIntegration, Unclassified] |  |
| `abe5adad0` | fix(servers): clarify that only build-only servers build for other servers | [Documentation, Frontend] |  |
| `d4f893397` | fix(server): show Swarm menu on servers that still have a Swarm role | [Documentation, Frontend] |  |
| `a163d1e7c` | fix(service): add DISABLE_REGISTRATION env to postiz template (#12662) | [ServiceTemplates] |  |
| `003884dd8` | feat(service): add Zammad one-click service template (#11650) | [Tests, Frontend, ServiceTemplates] |  |
| `961209542` | feat(service): add OpenSearch (#10588) | [Documentation, Frontend, DomainLogic, ServiceTemplates] |  |
| `7dd1e8e92` | fix(scripts): skip a deleted tag that docker.io still lists | [BuildRelease] |  |
| `293ec38b9` | feat(service): add airbyte  (#11568) | [Frontend, ServiceTemplates] |  |
| `c5962b7f7` | feat(service): add Sim Studio (#9981) | [Frontend, ServiceTemplates] |  |
| `75838f11b` | feat(service): add Monica service template (#11713) | [Frontend, ServiceTemplates] |  |
| `51be367dc` | feat(service): add MCPHub (#11274) | [Documentation, Frontend, ServiceTemplates] |  |
| `4b8e42751` | feat(service): add dograh (#10951) | [Frontend, ServiceTemplates] |  |
| `d107368af` | feat(service): add ClassroomIO (#10863) | [Frontend, ServiceTemplates] |  |
| `4f6d73605` | feat(service): add superplane (#12298) | [Frontend, ServiceTemplates] |  |
| `b395925e9` | fix(image-scan): read tags of GitLab dependency proxy images from Docker Hub | [Documentation, Tests, DomainLogic] |  |
| `8dbaecc49` | fix(compose): leave out empty ports and volumes lists instead of writing {} | [Documentation, Tests, DomainLogic] |  |
| `e7454c0fa` | fix(compose): attach services only to the networks they declare | [Documentation, Tests, DomainLogic] |  |
| `a54b814bb` | fix(teams): switch to the resource team on direct links | [Documentation, Tests, DomainLogic, AuthenticationAuthorization] | yes |
| `fb4bf6a36` | feat(release): bump coolify version to v4.7.9 | [Documentation, Unclassified] |  |
