# Feature Inventory

Status legend: **verified** (implemented + contract tests + differential match against the upstream reference, now `main` @ b5823c7),
**implemented**, **partial**, **not started**, **out of scope (for now)**.
Upstream references are relative to the upstream repository root.

## 1. REST API coverage

All 321 upstream operations (excluding the catch-all) are implemented and listed in
`crates/coolify-api/src/routes/mod.rs` (`ROUTES`). `scripts/parity.py` compares them, the web pages and the Livewire
components with upstream; `compat/diff/` holds the differential scripts per area.

## 2. Cross-cutting foundations

| Feature | Upstream source | Status | Evidence |
|---|---|---|---|
| Sanctum token auth (`id|secret`, sha256, expiry, tokenable check) | `app/Models/User.php:266`, Sanctum 4 | verified | `tests/auth_chain.rs`, differential |
| Token team binding, membership + role re-check per request | `EnsureTokenBelongsToCurrentTeamMember` | verified | `removed_member_loses_access`, `members_with_elevated_tokens_are_refused` |
| Scoped access grants of members and tokens: `team_user.access`, token `scopes`, paused tokens, `delete` ability, `tokenWithinCreatorAccess`, scoped API routes, `VisibleThroughAccessGrants`, `access.team-wide` pages | `AccessResolver`, `AccessGrants`, `Grant`, `ApiAbility`, `EnsureTeamWideAccess`, policies | ported; Rust tests only (no reference stack) | `crates/coolify-api/tests/access_grants.rs`, `crates/coolify-db/tests/access.rs`, unit tests in `coolify_domain::grants` |
| API tokens page (scopes, edit, pause, resume, roll, 7-day expiry warning) and member access editor, invitations with scopes | `Security\ApiTokens`, `Forms\ApiTokenForm`, `Team\Member\Access`, `Team\InviteLink` | ported; not compared by screenshot | `ui_api_tokens.rs`, `ui_team_access.rs` unit tests |
| API enabled switch, IP allowlist (IP/CIDR/IPv6, `0.0.0.0`) | `ApiAllowed`, `ApiIpAllowed`, `checkIPAgainstAllowlist` | verified (`main` semantics incl. `CF-Connecting-IP` from Cloudflare peers) | `api_disabled_and_ip_allowlist`, unit tests, 5 differential allowlist cases |
| Ability middleware (`root` superset, any-of, stacked all-of) | `ApiAbility` | verified | `abilities_are_enforced`, route inventory test |
| `can_read_sensitive` flag | `ApiSensitiveData` | implemented (no ported endpoint exposes sensitive fields yet) | unit-level |
| Error vocabulary and status codes | `Handler.php`, controllers | verified for ported routes | differential (102/102) |
| PHP `json_encode` byte compatibility (`\/`, `\uXXXX`) | Laravel `JsonResponse` | verified | `php_json` tests, byte-identical differential |
| `serializeApiResponse` key ordering | `bootstrap/helpers/api.php:45` | verified | unit + differential |
| Input normalization (TrimStrings, ConvertEmptyStringsToNull, query merge) | Laravel middleware | verified for ported fields | `input.rs` tests, differential |
| Laravel validation messages (required/string/min/max/regex/boolean, custom messages) | `ValidationPatterns.php`, `lang/en` | verified for ported rules | differential |
| Laravel encrypter (APP_KEY, previous keys) | `config/app.php` | verified both directions | `laravel_interop.rs`, `verify-encrypter-interop.sh` |
| Upstream schema adoption + schema guard (read-only on unknown migrations; a database from a Coolify before v4.7.9 is refused at startup and left unchanged) | `database/migrations` | implemented | `read_only_mode_refuses_writes`, `a_database_older_than_the_baseline_is_refused`, `check_schema_reports_what_boot_leaves`, `schema.rs` tests |
| Health / readiness / liveness | `/api/health` | verified (`/api/health`); `/readyz`, `/livez` are coolify-rs additions | tests |
| Structured JSON logging, request ids, graceful shutdown, body limit, timeouts | — | implemented | `apps/coolify-rs` |
| Rate limiting (`throttle:api`, 200/min) | `RouteServiceProvider.php:47` | not started (login throttle implemented) | KNOWN_LIMITATIONS |
| SSH private key parsing (OpenSSH Ed25519/ECDSA/RSA, RSA PKCS#1/PKCS#8), public key + fingerprint | phpseclib in `PrivateKey` | verified against upstream output | `sshkey_interop.rs` |
| Browser login (bcrypt, throttle), sessions, CSRF, team switching, the web middleware order | Fortify, `UseSessionTeamApiToken`, `CheckForcePasswordReset`, `DecideWhatToDoWithUser`, `RequireTeamTwoFactor` | verified | `ui_session.rs`, `compat/ui/flow_auth.mjs`, `flow_auth5.mjs` |
| Registration and root setup | `CreateNewUser`, `RootSetupWindow`, `auth/register.blade.php` | verified: rows and audit against `CreateNewUser` run by tinker, errors and screens on both sides; root setup on an empty database against the rendered Blade | `flow_auth2.mjs`, `first_user.mjs` |
| Password reset, forced password change | `Controller::forgot_password`, password broker, `ResetUserPassword`, `ForcePasswordReset` | verified with a local mailpit; tokens and passwords written by coolify-rs are accepted by the reference and the other way around | `flow_auth2.mjs`, `flow_auth5.mjs` |
| Email verification | `VerifyEmail`, `Controller::email_verify` | verified: signatures cross-checked with the reference's key | `flow_auth2.mjs` |
| Two-factor challenge and requirement | Fortify, `TwoFactorRequired` | verified by flows on both sides | `flow_auth.mjs` |
| Passkey sign-in and confirmation | `laravel/passkeys` | verified with Chrome's virtual authenticator on both sides | `flow_auth3.mjs` |
| OAuth/SSO and `/settings/oauth` | `SettingsOauth`, `OauthController`, `OauthLoginService`, Socialite providers, `OidcProvider` | Authentik round trip against a local fake on both sides; other providers' redirects compared; OIDC by unit tests (KNOWN_LIMITATIONS) | `flow_auth4.mjs` |
| Web UI: upstream layout and navigation, dashboard, projects, environments, private keys, team settings, members, appearance | Blade views and Livewire components listed in `compat/mapping/registry.toml` (`ui.frontend`) | implemented | screenshot comparison with the reference 2026-10-27; `ui_pages.rs` (5 tests) |

## 3. Product areas (from upstream inventory; all not started unless stated)

| Area | Upstream entry points | Notes |
|---|---|---|
| Web UI beyond the ported areas | Livewire (272 components) | started (ADR 0007, 0008): sign-in screens, dashboard, projects, environments, keys, team, members, profile, 2FA enrollment, passkey management, appearance |
| Teams, invitations, roles | `app/Livewire/Team`, `TeamPolicy`, `Controller::{showInvitation,acceptInvitation,link,acceptLink}` | verified by UI flows on both sides (`compat/ui/flow_teams.mjs`, `flow_teams2.mjs`): new team, danger zone, member actions, invitations, audit log, instance users, avatar |
| Profile, two-factor, passkeys, select-team | `app/Livewire/Profile`, `SelectTeam`, `SettingsDropdown`, Fortify, `laravel/passkeys` | verified by UI flows on both sides (`compat/ui/flow_profile.mjs`, `flow_whatsnew.mjs`); see KNOWN_LIMITATIONS for what is left |
| Remote execution (`instant_remote_process`, `parseCommandsByLineForSudo`, `SshRetryable`) | `bootstrap/helpers/remoteProcess.php`, `sudo.php`, `app/Traits/SshRetryable.php` | verified: upstream's unit cases + live test host | `coolify-remote` tests |
| Log redaction (`SensitiveDataRedactor::redactText`) and the `validation_logs` purifier | `app/Services/Security`, `config/purify.php` | verified: upstream's unit cases + reference container output | `coolify-compat` tests |
| Private keys | `SecurityController`, `PrivateKey` | verified (API + UI) |
| Git sources (GitHub/GitLab/Gitea/Bitbucket apps, webhooks) | `app/Http/Controllers/Webhook/*` | |
| Applications and build packs (nixpacks, railpack, dockerfile, compose, static, image) | `ApplicationDeploymentJob` (6,479 lines) | Docker image build pack verified (same commands, logs, Compose file, labels, env file, rolling update, health check; UI: Docker Image form, General, Deployment Logs, Danger zone, screenshot-compared 2026-10-28). UI for public git applications: Public Git Repository form (`loadBranch()` with the GitHub branch lookup and rate-limit callout, Smart Scan = `RepositoryDetector` on the destination server, env file import), General page for Dockerfile/Static/Nixpacks/Railpack (build strategy and its side effects, site type, web server, paths, build commands, Nginx configuration, image registry) and the Git Source page; screenshot-compared and rows diffed against the reference UI 2026-10-28 |
| Shared resource sections (environment variables, storages, runtime logs, limits, healthcheck, tags, webhooks, Advanced) | `Project\Shared\*`, `Project\Service\{Storage, FileStorage}`, `Project\Application\Advanced` | Ported as components taking a resource kind and uuid and mounted on application pages. Compared by screenshot, rows and audit events with `compat/ui/flow_shared_{envs,storages,config,logs,advanced}.mjs`; storage file work run on the test VM through the `ssh-via-orb` wrapper. See KNOWN_LIMITATIONS for what is left |
| Deployment queue, logs, cancellation, previews | `application_deployment_queues`, `bootstrap/helpers/applications.php` | |
| Symfony YAML dump (`Yaml::dump($compose, 10)`) | symfony/yaml 7 | verified against the reference image (48 golden cases) | `symfony_yaml.rs` |
| One-click services: API, `serviceParser()`, actions, status polling, and the pages `Project/Service/{Configuration,StackForm,EditCompose,Heading,Status,ResourceCard,Index,Domains,Storage,FileStorage}` with one-click creation (`crates/coolify-api/src/ui_services*`, `frontend/src/pages/Service.svelte`) | `templates/service-templates-latest.json`, `bootstrap/helpers/parsers.php`, `app/Actions/Service` | verified: `compat/diff/services_diff.py`, `crates/coolify-jobs/tests/service_parser.rs` |
| Domains, Traefik/Caddy labels, TLS (ACME) | `bootstrap/helpers/docker.php`, `proxy.php` | |
| Environment variables, shared variables, secret managers | `EnvironmentVariable`, `SharedEnvironmentVariable`, `HasSecretManager`, `SecretManagerLinks` | secret managers verified against a local fake and on the test VM (`compat/diff/integrations_diff.py`, `secret_deploy_diff.py`); application deployments compared, database and service starts not; the loading, key list, empty and failure states of the `{{ vault.` autocomplete checked in the browser against a local fake, light and dark |
| Cloudflare, DNS, GitHub runners | `CloudflareTunnelService`, `CloudflareDnsProvider`, `ManagedDnsRecordCleanup`, `CheckDomainDns`, `GithubRunner*` | verified against local fakes (`integrations_diff.py`, `github_runners_diff.py`), see `KNOWN_LIMITATIONS.md`; the API for DNS records, integration tokens and resource secret managers (`DnsController`, `IntegrationTokensController`, `SecretManagerController`) has contract tests only |
| Private repositories to a deploy | `Project/New/{Github,Gitlab,Gitea}PrivateRepository` | `compat/diff/private_repo_e2e.py`: a real Gitea container, fakes for GitLab and GitHub |
| Database backups to S3, restore | `DatabaseBackupJob`, `StartDatabaseImport` | implemented for every engine with a backup solution; `database_server_diff.py` |
| Database pages | `Project/Database/*`: General and StatusInfo for all types, SQLite with ConnectApplication, Health, Import, Backups, executions | ported; `compat/ui/flow_database_pages.mjs` compares both UIs |
| Scheduled tasks, scheduler, Horizon queues | `app/Console/Kernel.php`, 72 jobs | |
| Sending notifications (email, Discord, Slack, Telegram, Pushover, webhook), delivery failure tracking, transactional mail | `app/Notifications/*`, `TracksDeliveryFailures` | verified: `compat/diff/notifications_diff.py` (subject, mail HTML, request bodies), `compat/diff/notifications_e2e.py` (delivery to mailpit and a local endpoint), `crates/coolify-jobs/tests/notifications_delivery.rs`; triggers not wired are in KNOWN_LIMITATIONS |
| Terminal page | `Terminal\Index`, `can.access.terminal` | target list, filter and gate compared on both sides (`compat/ui/flow_terminal.mjs`); the shell is ported, see Terminal shell |
| Terminal shell | `docker/coolify-terminal`, `Project\Shared\Terminal`, `Project\Shared\ExecuteContainerCommand`, `TerminalSessionService`, `can.access.terminal` | websocket `/terminal/ws` in this server (`terminal_ws.rs`), upstream's `terminal.js` vendored; real shells in a browser on server, application, database, service and `/terminal` (`compat/ui/terminal_ui.mjs`), screens and socket messages against the reference (`compat/ui/terminal_states.mjs`), refusals in `crates/coolify-api/tests/terminal.rs` |
| Instance settings | `Settings\Index`, `Advanced`, `Updates`, `SettingsEmail`, `SettingsBackup` | rows, toasts and audit events compared on both sides (`compat/ui/flow_settings.mjs`, `flow_mail.mjs`); see KNOWN_LIMITATIONS |
| Layout | `GlobalSearch`, `DeploymentsIndicator`, `Dashboard\ActiveDeployments`, `LayoutPopups`, `Upgrade` | results of the same queries and the screens compared (`compat/ui/flow_layout.mjs`); no sponsorship popup (ADR 0020) |
| What's New, title and brand (coolify-rs's own, ADR 0020) | `SettingsDropdown`, `ChangelogService`, `UserChangelogRead`; `instance_name` in titles | the shipped `CHANGELOG.md` with per-user read marks (`ui_changelog.rs` tests, `whats_new_reads_the_shipped_changelog_per_user`); the display name in the HTML shell and the session (`shell.rs` tests, `the_shell_shows_the_instance_display_name`); `compat/ui/flow_whatsnew.mjs` |
| Feedback and sponsorship | `OtherController::feedback`, `Help`, `LayoutPopups` (sponsorship), `is_sponsorship_popup_enabled` | removed (ADR 0020): `feedback_routes_are_gone`, `the_sponsorship_setting_is_ignored_and_kept`, `compat/diff/settings_diff.py` |
| Stars | `Star`, `HasStars`, `StarToggle`, `Dashboard::starredResources()`, `unstar()`, `reorderStars()` | ported, not yet compared with the reference: `crates/coolify-db/src/stars.rs`, `crates/coolify-api/src/ui_stars.rs`, `crates/coolify-api/tests/ui_stars.rs` |
| Onboarding | `Boarding\Index`, `Server\New\By*` modals | remote path through the SSH test host compared on both sides (`compat/ui/flow_onboarding.mjs`), provider cards in `compat/ui/flow_onboarding_cloud.mjs` |
| Support form | `Help` | validation on both sides, SMTP path through mailpit on both, Cloud API path against a local fake on coolify-rs (`compat/ui/flow_mail.mjs`) |
| Cloud providers (Hetzner, DigitalOcean, Vultr, Hostinger), cloud-init | controllers + jobs | UI: cloud tokens and cloud-init scripts verified on both UIs (`compat/ui/flow_security.mjs`) up to the calls to the providers |
| UI: notifications (email, Discord, Slack, Telegram, Pushover, webhook) | `Livewire/Notifications/*` | verified on both UIs (`compat/ui/flow_notifications.mjs`): toasts, rows, audit events, member and instance admin states |
| UI: S3 storage | `Livewire/Storage/*` | verified on both UIs against a local MinIO (`compat/ui/flow_storages.mjs`) |
| Backup storage types: SFTP, FTPS and WebDAV next to S3, rclone uploads, pinned SFTP host key, S3 endpoints with a path (curl), skip TLS verification | `BackupStorageType`, `S3Storage`, `RcloneTransfer`, `App\Support\{Sftp,Ftps,Webdav}FilesystemAdapter`, `PinnedSftpConnectionProvider` | ported from the PHP, unit tests of the pure parts only; not run against a server (see KNOWN_LIMITATIONS) |
| Persistent storage, volume backups | `LocalPersistentVolume`, `VolumeBackupJob` | |
| Database backups to S3, restore | `DatabaseBackupJob` | |
| Scheduled tasks, scheduler, Horizon queues | `app/Console/Kernel.php`, 72 jobs | one scheduler (`coolify_jobs::scheduler`, `kernel`, `schedule_sources`): every source of `ScheduledJobManager`, `ServerManagerJob`, the Kernel's jobs and commands; `compat/diff/kernel_schedule_diff.py`, `compat/diff/scheduler_window.py` |
| Application and service screens | `Project\Shared\ScheduledTask\*`, `Project\Application\{Previews, Preview\Form, PreviewDomains}`, `Project\Shared\ResourceDetails`, `Application\General` | scheduled tasks for applications and services; previews with domains, stop and delete; service details; Compose settings, basic auth, deployment commands and Docker options on General (`compat/ui/flow_appui_*.mjs`); DNS checks not |
| Notifications (email, Discord, Slack, Telegram, Pushover, webhook) | `app/Notifications/*` | SSRF protections must be ported with them |
| Cloud providers (Hetzner, DigitalOcean, Vultr, Hostinger), cloud-init | controllers + jobs | |
| MCP server, Sentinel metrics, traffic analytics | `routes/ai.php`, `SentinelController` | |
| Traffic analytics charts (server page and `/analytics`) | `Livewire\Analytics`, `SentinelTrafficClient`, `TrafficAnalyticsAggregator`, `TrafficResource` | `crates/coolify-api/src/ui_server_analytics.rs`, `frontend/src/components/analytics/`, compared by `compat/ui/analytics_compare.mjs` |
| Fleet metrics, resource and dashboard charts, dashboard and resource traffic analytics | `Fleet\Metrics`, `HasMetrics`, `SentinelMetricsClient`, `Dashboard\{ServerMetricsChart,TrafficAnalytics}`, `Project\Shared\{Metrics,ResourceTrafficAnalytics}` | `crates/coolify-api/src/ui_fleet_metrics.rs`, `ui_server_metrics.rs`, `ui_server_analytics/widgets.rs`, compared by `compat/diff/metrics_diff.py` and `compat/ui/metrics_compare.mjs` |
| Install / upgrade scripts, self-update | `scripts/install.sh`, `upgrade.sh`, `ProductionSeeder`, `UpdateCoolify`, `UpdateCoolifyJob`, `CheckForUpdatesJob`, `Upgrade` | ported (`scripts/install`, `coolify-rs boot`, `crates/coolify-jobs/src/first_run.rs`, `updates.rs`), compared on two fresh VMs (`compat/diff/install_diff.py`, `compat/ui/install_firstrun.mjs`). Since ADR 0020: Stable and Custom image only, releases of devsolux/coolify or a mirror, every file checked against `SHA256SUMS` (`updates/release.rs` with fakes of GitHub and of a mirror; `what_is_never_upgraded_on_a_schedule`; `update_channel_settings`; `compat/diff/scheduler_window.py`). Anonymous downloads from the public repository: not yet verified, see KNOWN_LIMITATIONS |
| Canvases | `Livewire/{DeployCanvas, Dashboard/Canvas, Project/*Canvas, Server/Canvas, SharedVariables/Canvas, Tags/Canvas}`, `Concerns/RemembersCanvasView`, `Api/*CanvasController`, `Services/*Canvas` | verified on both sides (`compat/diff/canvas_diff.mjs`, `compat/ui/canvas_flow.mjs`, screenshots) |
| Project icons | `ProjectIconController`, `ProjectIconStorageService`, `Project/Edit` | verified in `compat/diff/canvas_diff.mjs`; local disk only |
| Admin (cloud or dev) | `Livewire/Admin/Index` | self-hosted 403 compared; root path in `tests/ui_admin.rs` |
| Billing (Stripe, cloud only) | `Livewire/Subscription/*`, `Actions/Stripe/*`, `Webhook/Stripe`, `StripeProcessJob` | self-hosted redirects compared; Cloud path against a local fake only (`compat/diff/subscription_fake.mjs`) |

## 4. Migration engine features

| Capability | Status | Evidence |
|---|---|---|
| Read-only upstream mirror, fetch, commit ranges, first-parent units | implemented | `git.rs`, `coolify-port sync/status` |
| Persistent tracking state (baseline / last analysed / last integrated; forward-only) | implemented | `migration/state.json` |
| Classification with path + content + message evidence | implemented (uncalibrated) | `classify.rs` tests, ledger |
| Laravel route extraction | verified (321/321 identical to `route:list`) | `tests/route_parser_reference.rs` |
| Migration summaries (`up()` table/column ops, destructive/raw SQL/encryption flags) | implemented | `migrations.rs` tests |
| Mapping registry and impact query | implemented | `compat/mapping/registry.toml`, `mapping.rs` |
| Plans with risk, actions per layer (A–D), validation commands, escalation | implemented | `plan.rs`, ledger |
| Layer A generation (route inventory, supported migrations) in an isolated branch/worktree | implemented | run `run-5ca69705d-b5823c777` |
| Validation with 5-state outcomes, allowlisted programs, required-env preconditions | implemented | `validate.rs` |
| Bounded repair via external agent + test-tampering guard | implemented, **agent disabled by default** | `run.rs` tests |
| Reports, ledger, outcome metrics, prompt packs | implemented | `migration/ledger/` |
| Resume interrupted runs | implemented (stage file) | `run.rs` |
| Layer B templates (e.g. optional column registration) | not started | roadmap |
| Classification calibration against labelled history | not started | roadmap |

## Server transfer

`ServerTransferController` (`GET /servers/import/check`, `POST /servers/import`, `POST /servers/{uuid}/migrate`,
`POST /servers/{uuid}/transfer/complete`, `GET /servers/{uuid}/transfer`), `ServerTransferExporter`, `ServerTransferImporter`,
`ServerTransferClaimer` (claim, mark transferred, owner marker in `ServerConnectionCheckJob`, delete archive, take back),
`ServerTransferMigrator` with `MigrateServerToInstanceJob`, `TransferFinishChecklist` with `CheckTransferFinishStepsJob`, and the
pages `Server/Transfer` and `Server/TransferFinish`. Differential: `compat/diff/transfer_diff.py`.

## Resource operations and shared sections

| Section | Upstream | Status |
|---|---|---|
| Clone and move a resource, clone an environment | `Project\Shared\ResourceOperations`, `Project\CloneMe` | application, database and service: rows compared with the reference after clones and moves through both UIs (`compat/ui/flow_operations.mjs`) |
| Maintenance mode | `Project\Shared\Maintenance`, `Server::setupMaintenancePages` | Traefik files on the VM compared (`compat/ui/flow_files.mjs`) |
| Files | `Project\Shared\FileBrowser`, `ContainerFilesystemService` | create, edit, chmod, rename, upload, download and delete compared inside a running database container |
| Danger on service pages, application delete with file storages | `Project\Shared\Danger`, `DeleteResourceJob` | rows, directory and volume compared after deletes through both UIs |
| Swarm settings, rollback start, Refresh GPUs, server status badge | `Application\Swarm`, `Rollback`, `Advanced`, `ServerStatusBadge` | compared, except the badge's warning states |

## Coolify 4.7.10

The behaviour fixes of `v4.7.9..v4.7.10` (migration run `run-fb4bf6a36-f55221789`). Each is ported as upstream
made it; the tests use upstream's own cases where it has them.

| Fix | Upstream | Status | Evidence |
|---|---|---|---|
| Git credentials of a pull request preview from a fork sent only to its repository: the token or HTTPS credential as an `http.<url>.extraHeader` of the repository, not in the remote URL; the deploy key used only to fetch; no submodules | `9f2c812bd`, `ApplicationDeploymentJob`, `Application::setGitImportSettings` | implemented | `git.rs` tests `an_untrusted_preview_sends_the_github_token_only_to_its_repository`, `…_https_credential_…`, `an_untrusted_preview_uses_the_deploy_key_only_to_fetch`, `repository_credential_options`, `user_info_moves_out_of_the_url`; credentials redacted from the deployment log |
| A deploy, start or restart of a commit that is already queued returns the uuid of that deployment; start and restart answer `429` when the queue is full | `62a1cabb6`, `DeployController`, `ApplicationsController` | implemented | `api_deployments_and_storages.rs`: `a_second_deploy_of_the_same_commit_returns_the_queued_deployment`, `start_and_restart_answer_429_when_the_queue_is_full` |
| `GET /api/v1/services/{uuid}/storages` with file storages | `3e0c7724a` | matched already (the port never loaded the wrong morph class); tested | `the_storages_of_a_service_list_its_file_storages` |
| A cloned service keeps the content, type, owner and mode of each file storage | `937acada3`, `ResourceOperations`, `ServicesController::clone` | implemented (API and web UI) | `a_cloned_service_keeps_its_bind_mounted_files_as_files` |
| Image scans resolve every variable of a Compose image (`${REPO:-a}:${TAG:-b}`) | `ae2da15aa`, `ComposeImageVariable`, `ResourceScans` | implemented | `compose_image_variable.rs` tests `resolves_every_variable_of_an_image`, `lists_the_variables_of_an_image`; `resource_scans.rs` |
| The proxy ensures only the stack network and the external networks of a service | `6a6c7a8a6`, `bootstrap/helpers/proxy.php` | implemented | `the_proxy_needs_the_stack_and_external_networks_of_a_service`, `an_invalid_compose_file_still_gives_the_stack_network` |
| `+ Add` of a Caddy dynamic configuration creates the file, and says "File already exists" for an existing one | `75e498685` | matched already (the page sends `new_file: true`) | `ServerProxyDynamic.svelte`, `ui_server_proxy::save_dynamic` |
| Shared variable suggestions from the resource's own team, project, environment and server (databases too), each only when the user may view that scope (`viewSharedVariables`); `EnvVarInput`'s `$scopeUrls` with the resource's environment and server (its "Add variables" link shows only for a scope without keys, which the dropdown never lists, upstream and here) | `ca4087e6e`, `HasSharedVariableAutocomplete`, `EnvVarInput` | implemented | `a_database_suggests_the_shared_variables_of_its_server` (owner, and a member with read on the project only); `npm run check` |
| Helper, Sentinel and Traefik versions never older than the minimum of their line in `upstream.json` (`crates/coolify-jobs/upstream.json`, upstream's file of the release), also before the first update check | `bf55cbcec`, `get_versions_data()`, `refresh_versions_file()` | implemented | `server_ops` tests `never_offers_an_older_version_than_the_pin` (upstream's two cases), `keeps_a_newer_version_of_the_line`, `reads_the_pins_without_a_versions_file`; `cdn_jobs_use_a_local_fake` |
| Service templates: the release's bundle, byte for byte (adds ALTCHA Sentinel and DBX), and the logos of the five new templates. Like upstream's image, the bundle still has the old Pi-hole compose and no Backrest, Notifuse or LiveKit: those arrive with the CDN pull of the template bundle (`PullTemplatesFromCDN`) | `a6dc4ca87`, `92f528bf4`, `b055cfef4`, `6f8c7e94b`, `ceb35c2d5`, `7acd6f7aa` | implemented | `templates/service-templates-latest.json` and `frontend/public/svgs/` equal `v4.7.10`'s files |

Not applicable: the dependency updates of the PHP image, the CI and release scripts, the changelog, and `3f9f5d0f4`
(upstream's tests and a renamed PHP method).

## Database hosts (coolify-rs's own)

No upstream counterpart: ADR 0016, [DATABASE_HOSTS.md](DATABASE_HOSTS.md). Behind `COOLIFY_RS_DATABASE_HOSTS=on`.

| Part | Status | Evidence |
|---|---|---|
| Protocol `coolify-dbhost@<release>` (`@1.2.0`), fixed `rpc` script with a base64 heredoc | implemented | `crates/coolify-dbhost` tests |
| Agent: `agent_info`, preflight (the platform checks), jobs under `systemd-run`, log, `job_follow`, `job_status`, `job_list` | implemented; built for x86_64 and aarch64 Linux (musl) by `scripts/dbhost-agent.sh`; jobs under `systemd-run` and `job_status` run in the agent lab | `apps/coolify-dbhost` tests |
| Install and update of the agent with the SHA-256 checked on the server | implemented | `preflight_installs_the_agent_and_copies_the_hosts_log`, `a_damaged_upload_replaces_nothing` |
| Task records, following, resume after a restart | implemented | `crates/coolify-dbhost-control/tests/tasks.rs` |
| Eligibility, placement, proxy, delete and transfer guards | implemented | `crates/coolify-api/tests/database_hosts.rs` |
| A shared host on the server coolify-rs runs on (ADR 0021): the placement from the server, `HOST_PLACEMENT` and `SHARED_MEMORY_PERCENT`, the shorter hardening, a port guard for the agent's own ports, cleanup and health checks of its own containers, resources, proxy and Coolify's image cleanup kept on that server, recovery from a dedicated host's backup | implemented in the agent lab and in tests; not yet run on a real server | `the_coolify_rs_server_becomes_a_shared_host`, `the_coolify_rs_server_keeps_its_proxy_as_a_shared_host`, `docker_cleanup_on_a_shared_host_keeps_the_agents_images`, `the_coolify_host_takes_resources_as_a_shared_database_host`; the `shared` tests in `crates/coolify-dbhost` and `apps/coolify-dbhost` |
| Settings: the keys, their rules, the capacity plan, `my.cnf` and `postgresql.conf` | implemented | `crates/coolify-dbhost` tests; `tests/golden.rs` against the reference outputs in `compat/dbhost/golden/` |
| Enrollment: `host.env`, server check with the settings, server hardening, lockout guard, port guard; refused on a server with engine directories, while an interrupted setup runs again | implemented; not yet run on a lab host (the lab is a container, so it skips the hardening) | `apps/coolify-dbhost` tests; `setup_and_recovery_only_resume_their_own_operation`; `enrollment_hardens_the_server_and_makes_the_host_ready` and the other `tasks.rs` tests |
| Settings, firewall rules and components run again, as tasks | implemented | `tasks.rs`; `a_server_is_checked_enrolled_and_configured` |
| Profiles from `deploy/` (Zenyx Cloud 8), also matched by a disk sold in decimal GB; the runbook's read-only host check (`verify-host.sh`) | implemented; the host check is not yet run on a real server | `tests/profiles.rs` checks them against each `profile.toml`; `apps/coolify-dbhost/tests/deploy.rs` checks the host check's names against the agent |
| Pages: Database Hosts, New Database Host (five steps, then the backup key with backups), the host's Overview, Settings, Firewall and Activity | implemented | `ui_database_hosts.rs` endpoints tested; pages checked in a local instance with the agent's answers stubbed |
| Managed MySQL: TLS, `my.cnf`, the container, system accounts and procedures, exposure check | implemented; the agent lab (`compat/dbhost/lab`, real Docker and MySQL 8.4) passed on 2026-12-03; not yet run on a real server | `apps/coolify-dbhost` `mysql` tests |
| MySQL projects: registry, create, tenant prefix, self-test, new password, connection details, all databases | implemented; the agent lab passed on 2026-12-03, with the tenant contract (`contract.sh`); not yet run on a real server | `crates/coolify-dbhost` `projects` tests; `apps/coolify-dbhost` `projects` and `rpc` tests; `projects_are_listed_checked_shown_and_changed_by_admins` |
| Managed PostgreSQL: the image with pgBackRest and pgvector, TLS, `postgresql.conf`, `pg_hba.conf`, server rights, exposure check, the WAL archive | implemented; the agent lab (real PostgreSQL 18) passed on 2026-12-03; not yet run on a real server | `apps/coolify-dbhost` `postgresql` and `pgbackrest` tests |
| PostgreSQL projects: registry, create with extensions and a connection limit, self-test, new password, all databases | implemented; the agent lab passed on 2026-12-03; not yet run on a real server | `crates/coolify-dbhost` `postgres` tests; `apps/coolify-dbhost` `pg_projects` tests |
| Redis per project: ACLs, TLS, memory limit with the 60% rule, cache only, outside access on its own port, self-test, new password | implemented; the agent lab (real Redis 8) passed on 2026-12-03; not yet run on a real server | `crates/coolify-dbhost` `redis` tests; `apps/coolify-dbhost` `redis` tests; `a_redis_opens_closes_and_changes_its_limit_through_tasks` |
| Page: the host's Databases, New Project (every engine, Advanced options), Connection, a Redis's Memory Limit and Outside Access | implemented | `ui_database_hosts/databases.rs` endpoints tested; page checked in a local instance with a stored read |
| Backups (`coolify-dbhost backup`): the key, restic repositories on the server and in S3 with the owner check, runs with manifest 3 and partial runs, the copy to S3, retention, free space, the check with a test restore and a test of a point in time, pgBackRest's physical backups, the timers | implemented; the agent lab passed on 2026-12-03 with a repository on the server (S3 by table tests only); not yet run on a real server | `crates/coolify-dbhost` `backup` tests (retention, free space, windows); `apps/coolify-dbhost` `backup`, `backups`, `restic` and `pgbackrest` tests |
| Deleting a project with its safety copy (`coolify-dbhost project delete`) | implemented; the agent lab restored a PostgreSQL safety copy on 2026-12-03 | `apps/coolify-dbhost` `backup` and `rpc` tests; `backups_are_read_and_started_and_a_project_is_deleted_with_the_password` |
| Pages: the host's Backups (recovery timeline, backups and their parts, Back Up Now, Check Backups, Copy to S3 Now, Free Up Space with a confirmation), the backup key step and notice, Delete on Databases | implemented | `ui_database_hosts/backups.rs` endpoints tested; pages checked in a local instance with stored reads |
| Restore (`coolify-dbhost restore`): a database, a Redis, every MySQL database with or without the accounts, the whole PostgreSQL server, everything; from a backup or a point in time (MySQL binary logs, PostgreSQL per database and whole server with pgBackRest); in place or beside; safety copies, the undo, the put-back after a failure | implemented; the agent lab passed every restore scenario on 2026-12-03, including one started through `rpc` as a job; not yet run on a real server | `crates/coolify-dbhost` `restore` tests (the spec rules); `apps/coolify-dbhost` `restore` tests; `a_restart_in_the_middle_of_a_restore_keeps_its_log_and_its_undo` |
| Export and import of a project's database (`coolify-dbhost project export`, `import`), the download through `export_read`, the upload into the imports directory | implemented; the agent lab passed on 2026-12-03 (MySQL and PostgreSQL, named and GTID dumps, the refusals) | `apps/coolify-dbhost` `restore` tests; `an_import_uploads_its_dump_and_an_export_streams_back` |
| Page: Restore (five steps), Restore and Restore to a Point in Time on Backups, Restore Safety Copy and Download in the task sheet, Export and Import on Databases | implemented | `restores_exports_and_imports_go_through_the_admins`; `npm run check` |
| Health checks and alerts (`coolify-dbhost watchdog`, `alert`): every check and threshold, the alert state with reminders and recovery messages, the disk actions at 80% and 92%, the payloads for Discord, Slack, Telegram and JSON, a test message for a new receiver, `OnFailure=` alerts of the backup, check and window units, the success alert of a backup | implemented; the agent lab passed on 2026-12-03 (a stopped Redis alerted at the second check and recovered, to an https receiver in the lab); not yet run on a real server | `crates/coolify-dbhost` `alert` tests; `apps/coolify-dbhost` `watchdog`, `alert` and `monitoring` tests |
| Maintenance window (`coolify-dbhost maintenance`): table checks, logs, patch images, guarded restarts, certificates, cleanup | implemented; the agent lab passed on 2026-12-03 (a waiting MySQL restart with a fresh backup, the same refused without one, the cleanup) | `apps/coolify-dbhost` `maintenance` tests |
| Page: the Overview's health notices, Health Checks with Send Test Alert, Apply Now for a waiting restart | implemented | `a_server_is_checked_enrolled_and_configured` (watchdog, alerts/test, `apply_now`); `npm run check` |
| Recovery onto a new server (`deploy.sh recover`): from S3 or a copy of the lost server's backup directory, the newest or a chosen backup, the `files` part, every engine at the same moment, a marker that lets an interrupted recovery continue, refused on a server that is a database host | implemented; the agent lab recovered a second server from a copy of the backup directory on 2026-12-03 (S3 by table tests only); not yet run on a real server | `apps/coolify-dbhost` `recover` tests; `a_recovery_starts_on_a_new_server_and_again_after_it_failed`; `a_recovery_lists_the_backups_in_s3_and_starts_with_the_password` |
| `coolify-dbhost status` (`deploy.sh status`): containers, timers, certificates, firewall, projects, the restorable period, the newest backups, waiting restarts, health checks; `deploy plan` is `capacity` | implemented; run in the agent lab on the recovered server | `apps/coolify-dbhost` `status` tests |
| Update Agent: a host whose agent is not the one this coolify-rs ships answers only reads of its tasks until the agent is updated | implemented | `an_outdated_agent_waits_for_update_agent`; `an_outdated_agent_is_updated_and_a_host_is_removed` |
| Removal: coolify-rs stops managing the host and its databases keep running; the timers and the agent stay unless chosen; the agent stays while a container publishes a port beyond the server; Forget Host drops only coolify-rs's records | implemented; the agent lab passed on 2026-12-03 (the refusal with a published port, then a removal with stopped timers, the databases still answering) | `apps/coolify-dbhost` `remove` tests; `a_removal_forgets_the_host_and_deletes_the_agent_only_when_asked`; `a_removal_keeps_the_timers_and_the_agent_by_default`; `a_host_is_forgotten_without_its_server` |
| Pages: Recover Database Host (six steps), Update Agent on the Overview, Remove Database Host and Forget Host on Settings | implemented | the endpoints above; pages checked in a local instance with the agent's answers stubbed; `npm run check` |

## Default limits for services (coolify-rs's own)

No upstream counterpart: ADR 0019. Behind `COOLIFY_RS_SERVICE_LIMITS=on`; with it off, a start sends Coolify's bytes.

| Part | Status | Evidence |
|---|---|---|
| Limits written in a Compose file reach the server as upstream writes them | implemented (upstream behaviour) | `service_parser.rs` cases `resource-limits` and `openwa-with-postgresql-and-redis`, recorded from `v4.7.10` |
| Settings from the environment; an invalid value stops startup and names the variable | implemented | `the_switch_is_off_unless_on_and_bad_values_name_their_variable` |
| Caps for containers that declare no memory, process or (opt-in) CPU limit, in `deploy.resources.limits` when the container has that section; the stored file, API and pages unchanged | implemented | `services::limits` tests; `on_the_file_gets_the_caps_and_the_log_says_so`; `off_the_file_is_the_stored_one_and_the_log_is_unchanged`; `compose_accepts_the_capped_files` (`docker compose config`); `live_the_capped_file_reaches_the_test_host` |
| Capacity line: the memory the server's running applications, databases and service containers claim, a warning above 90% | implemented | `server_claims.rs` (`coolify-db`); `the_capacity_line_warns_above_ninety_percent`; `on_a_full_server_and_a_template_for_another_architecture_warn` |
| Architecture warning for templates marked `amd_only` or `arm_only` | implemented | `architecture_warnings_only_for_a_known_mismatch`; `on_a_full_server_and_a_template_for_another_architecture_warn` |

## Deploy stream

- `GET /projects/{uuid}/{environment}` with its resources.
- Deploy job: additional servers (`parent_deployment_uuid`, `only_this_server`, combined notification), build servers,
  registry pushes, Swarm stacks for applications. Status: `ComplexStatusCheck` and Swarm service replicas.
- `/deploy` with services and databases, the public port of a service database, Flush all data, clones with volumes for
  services and across servers (`VolumeCloneJob::cloneRemoteVolume`), `trustedInternalHosts()` for the bundled MinIO.

