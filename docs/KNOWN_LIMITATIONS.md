# Known Limitations and Divergences

coolify-rs aims to behave exactly like upstream Coolify: the same API responses, database rows, commands on servers
and UI, with only the logo changed and the differences below. It implements all of upstream's API operations and web pages. This page
lists the differences we know of that a user, operator or API client can notice, so you can decide whether coolify-rs
can replace Coolify for you. It is maintained with the code: an entry goes when its difference is fixed.

"Upstream" means Coolify at the revision in [UPSTREAM_BASELINE.md](UPSTREAM_BASELINE.md).

## Install and upgrades

- **Install and update source.** Upstream installs and updates from Coolify's CDN. coolify-rs installs and updates
  from the public GitHub releases of devsolux/coolify, read without an account, or from a mirror (`COOLIFY_RS_CDN`), and
  pulls `ghcr.io/devsolux/coolify-rs` (`COOLIFY_RS_REGISTRY`). `REGISTRY_URL` applies to Coolify's helper image only.
  The newest stable release is found through GitHub's release API (not a draft, not a prerelease, a `v` tag of a
  stable version, from this repository), and every file of it is checked against its `SHA256SUMS` before an upgrade
  changes anything; upstream reads `versions.json` from its CDN and checks nothing. GitHub's limit of 60 anonymous API
  calls an hour per address applies. Without a source, updates are off (ADR 0020).
- **Update channels.** Settings → Updates offers Stable and Custom image only. Upstream's Preview and Nightly are gone:
  an instance stored on either, or on an unknown channel, reads as Stable, and the next save stores `stable`.
  `previous_update_channel` is not used. A Custom image installs a tag of `ghcr.io/devsolux/coolify-rs` (letters,
  digits, `_`, `.`, `-`), only when an instance admin starts it, never on a schedule. With `COOLIFY_RS_PULL=false` no
  upgrade runs on a schedule. An upgrade never installs an equal or older version.
- **Existing Coolify databases.** Each release names the Coolify releases it takes over: Coolify 4.7.9 and 4.7.10 for
  1.0.0, which have the same schema (see [MIGRATING.md](MIGRATING.md)). coolify-rs does not upgrade an older Coolify
  database: it refuses to start on one from a Coolify release before 4.7.9 and leaves it unchanged until Coolify
  itself is upgraded. A database with migrations newer than the build is served read-only (writes answer `503`), unless
  `COOLIFY_RS_ALLOW_UNKNOWN_SCHEMA=true`. Migration names that upstream later renamed or deleted
  (`compat/baseline/historical-migrations.txt`) are accepted.
- **Version.** `GET /api/v1/version`, notification footers and server transfer bundles report the Coolify version a
  release implements (`4.7.10`), not the coolify-rs version: API clients and Coolify instances compare them with
  Coolify releases. The dashboard, What's New and the upgrade checks use the coolify-rs version.
- **Install layout.** No SSH key files or multiplexing sockets on disk (at start coolify-rs deletes the files in
  `/data/coolify/ssh/keys`, which upstream writes again from the database before it uses a key), ports 6001 and 6002
  are not published, and there are no `applications`, `databases`, `services` or `backups` mounts. The terminal websocket is served at
  `/terminal/ws` on the UI's port, and on port 6002 inside the `coolify` network, where the proxy configuration of an
  instance with a domain sends it (`COOLIFY_RS_TERMINAL_LISTEN`, `off` to turn it off). `TERMINAL_PROTOCOL`,
  `TERMINAL_HOST` and `TERMINAL_PORT` do not apply. Nothing listens on port 6001: live updates use the UI's port.
  The `coolify` container has the fixed host name `coolify` (upstream's is the container ID, new with every upgrade),
  so the deployments, backups and scheduled tasks an upgrade interrupts are failed when the new container starts. It
  keeps what coolify-rs writes at run time in the `coolify-rs-data` volume, runs as uid 9999 with no capabilities and
  `no-new-privileges`, and has `tini` as process 1. The `coolify-redis` container still runs, unused, so that its
  volume and a `docker-compose.custom.yml` written for Coolify stay valid. See
  [INSTALL.md](INSTALL.md#what-runs-on-the-server).
- **Startup tasks.** Of upstream's `app:init`, coolify-rs does not run `cleanup:names`, the environment-name slash
  fix, the Coolify database backup restore, the user email update or the cleanup of unused proxy networks.
  `cleanup:stucked-resources` runs on its schedule only. The alive signal to upstream's telemetry address is left out on
  purpose.
- **Interrupted deployments at startup.** Upstream marks every in-progress and queued deployment as failed. coolify-rs
  marks only the in-progress deployments its own host was running, and leaves queued ones queued. Two coolify-rs
  instances on one host would therefore fail each other's running deployments.
- **Root user from the environment.** `ROOT_USER_EMAIL` is checked for format only; upstream's `email:rfc,dns` rule
  also requires the domain to resolve. `ROOT_USER_PASSWORD` is not checked against the breached-password list, on
  purpose: coolify-rs contacts no third party while it starts.
- **Sessions are held in memory**, not in the `sessions` table, so a restart or an upgrade signs everyone out (the
  upgrade's progress view ends on the login page). So does sign-in state in progress (two-factor challenge, OAuth
  state, passkey challenge, flash messages), and rate-limit counters reset. Limits: 10,000 sessions, 7 days idle
  (`SESSION_LIFETIME`), 30 days absolute.
- **Background work runs in the coolify-rs process**, not on a Redis queue. A restart drops running deployments,
  server validations, database jobs, imports, backups, DNS jobs and queued notification retries. Running scheduled task
  executions are marked failed at startup ("The worker stopped..."), and a running server transfer shows "running" for
  up to 30 minutes. Locks and marks upstream keeps in Redis or its cache (backup and task overlap, the DNS hostname lock,
  pending backup downloads and their delayed S3 delete, GitHub App setup state, webhook failure counters, the combined
  multi-server deployment notification) are in memory and do not survive a restart.

## API

- **`POST /api/feedback` is gone.** Upstream forwards feedback to Coolify Cloud, a Discord webhook or by mail, with its
  own throttle. coolify-rs answers it, whatever the body, as a route that does not exist (`404`), and sends nothing
  (ADR 0020).
- **No MCP server.** Upstream serves an MCP endpoint at `/mcp` (`routes/ai.php`, `App\Mcp\Servers\CoolifyServer` and
  its tools). coolify-rs does not: `/mcp` and the MCP tools are not ported. Only the `POST /api/v1/mcp/enable` and
  `/mcp/disable` switch exists, which stores the setting and changes nothing else.
- **No API rate limiting.** Upstream applies `throttle:api` (200 requests a minute, `X-RateLimit-*` headers).
  coolify-rs has none; only sign-in is throttled.
- **Errors for clients that do not ask for JSON** get the JSON body upstream sends to JSON clients, instead of
  Laravel's HTML error page. Likewise an invalid `private_key` on `PATCH /security/keys/{uuid}` answers `422` JSON where
  upstream redirects (`302`).
- **Non-string values for string fields** report only "must be a string"; upstream also reports its min, max and regex
  messages.
- **Concurrent duplicate environment names** answer `409`; upstream fails with `500` on the unique index.
- **Failed creates leave nothing behind.** When a create fails halfway on a value PostgreSQL rejects (for example
  `gpu_driver: null`), both answer `500`, but upstream keeps the application row it had already saved.
- **`PATCH /databases/{uuid}/envs/bulk`** applies `key`, `value`, `is_literal`, `is_multiline`, `is_shown_once` and
  `comment`. Upstream's mass assignment also takes other fillable columns of an item, including `resourceable_*`.
- **`DELETE /applications/{uuid}/envs/bulk`** answers `405`; upstream answers `404` (it treats `bulk` as an env uuid).
- **Unknown columns** that a newer upstream release adds are left out of API output and logged until reviewed;
  upstream serializes every column that is not hidden.
- **Audit events.** `api.server.validated` and remote commands go to the log (`audit` target), not to `audit_events`.
  Failed API sign-ins are deduplicated per source in memory, not per source, reason, server and email in the cache.
- **Webhook failure pages** answer JSON with the same status where upstream renders its HTML 500 page. A missing
  `/project/{uuid}/icon` or unknown `/files/download/{token}` answers JSON `404` instead of the HTML error page.

## UI

- **The product name and the instance's name.** The UI calls the product "Coolify" and shows the instance's name
  (`instance_name`, or "Coolify" when it is blank) as the wordmark next to coolify-rs's own logo, on the sign-in pages
  and in every title ("Update Settings | My Instance"; upstream's `layouts/base.blade.php` writes "[My Instance] Update
  Settings | Coolify"). A page without a title of its own, such as an error page, reads the name alone ("My Instance";
  upstream: "[My Instance] Coolify"). A name of only spaces or zero-width characters counts as blank. The first HTML
  of every page carries it in `<title>`,
  `application-name`, `apple-mobile-web-app-title`, `og:site_name`, `og:title` and `twitter:title`, also for signed-out
  visitors. That HTML is validated by an `ETag` and has no `Last-Modified`.
- **What's New** shows the releases of coolify-rs's own `CHANGELOG.md`, shipped with the build, and links them to
  devsolux/coolify; upstream shows Coolify's changelog from its CDN. Read marks of Coolify's releases stay in
  `user_changelog_reads` and count for nothing.
- **No Feedback and no sponsorship.** The user menu has no Feedback form and no "Sponsor us" link, onboarding has no
  "Contact support" button, and the monthly sponsorship popup and its Advanced Settings switch are gone. The
  `is_sponsorship_popup_enabled` column keeps its value and is ignored. The notifications reminder stays.
- **Member access grants on resource pages.** The API checks the grants of members and tokens on every project,
  environment and resource endpoint, and the UI hides what a member cannot see and blocks team-level pages. Resource
  pages of applications and databases follow the grants; the pages of services, environment variables, storages,
  scheduled tasks, backups, previews and shared variables still need an owner or admin to change anything (a member
  with write, deploy or delete grants there uses the API instead). Navigation entries for project
  and environment shared variables stay visible to a restricted member.
- **No real-time connection.** Upstream pushes updates over Laravel Echo; coolify-rs pages poll instead. Proxy status
  toasts, scheduled task results and server transfer progress appear on the next poll (the transfer list every 15
  seconds). Canvases show a status change after Refresh, or on the dashboard canvas within five seconds. The "real-time
  service unavailable" popup never appears, and `/realtime` answers "Look at your other tab." without sending a test
  event.
- **Signed-out visitors** on signed-in pages (except `/admin` and `/invitations/{uuid}`), and anyone on an unknown
  path, get `200` with the app shell where upstream answers `302`. The browser ends up on the same page.
- **Servers list** has no Patches column (for example "5 security updates").
- **Server page after linking a cloud provider** shows no provider status badge, refresh or power controls.
- **Connection retries**: upstream sends every idempotent outgoing HTTP request once more after a connection failure
  (`RetryHttpConnectionFailures`, global 10 s connect and 30 s timeouts). coolify-rs does this for Cloudflare only.
- **Metrics live refresh** is throttled in the browser (one refresh per poll period, none while paused); upstream also
  enforces it on the server. Loading a range is not limited on either side.
- **"Configuration changed" warning** on application, database and service pages has no list of the changes.
- **Remembered list or canvas view** is read in the browser, so a list page shows for an instant before it switches to
  the canvas.
- **SQLite on the deploy canvas** is offered but its create call fails, as upstream: the canvas route group has
  no `databases/sqlite` route.
- **Table column sorts** that upstream runs on the server (dashboard, server images and resources, tag deployments) run
  in the browser on the loaded rows; the order is the same, the header spinner only shows where the page reloads.
- **Cloud tokens, cloud-init scripts and integration tokens** pages stay empty for a member, where upstream shows its
  403 page.
- **Application General page instant saves** (site type, labels) store only that setting; upstream also saves unsaved
  edits of the form when it regenerates the Nginx configuration.
- **Saving Compose domains on the General page** does not run upstream's DNS and domain-usage checks; the Domains page
  does.
- **Command palette.** "new storage" and "new private key" go to their page and open the modal there, "new github"
  goes to `/sources`, and the "This page" scope searches sections only.
- **Instance backup page** selects storages with checkboxes instead of a multi-select list, and its executions have no
  Delete, Download, Clean failed or Clean deleted actions.
- **Deleting a user from `/team/admin`** is refused with a message when a team only that user belongs to still owns
  servers or projects; upstream deletes them.
- **DNS entries modal.** A conflict from "Add with" opens the Configure DNS modal so the record can be replaced;
  upstream stores the conflict and shows it only if that modal is open.
- **Smaller UI differences.** A failing dynamic proxy configuration with a missing private key shows a toast instead
  of a 404 dialog. A non-numeric Preview ID shows a message under the field instead of an error page. Resending a reset
  link within a minute shows the error in the form instead of a plain text page. A failed OIDC discovery answers a bare
  500 instead of the styled error page. A failed secret manager key fetch in the `{{ vault.` autocomplete of an
  environment variable shows the server's message as a toast ("Unable to fetch secret manager keys." or the rate limit
  message), once while that reference is typed, and the open dropdown says there are no keys, where upstream's failed
  Livewire call shows its error page; as upstream, the next keystroke fetches the keys again.
- **Contrast of four upstream styles in the light theme.** The body text of a warning callout measures about 4.2:1,
  the password error of the confirmation dialog (`text-red-500`) about 3.7:1, the loading and empty text of the
  `{{ vault.` autocomplete (`text-neutral-500` on the listbox panel) about 4.2:1, and the border of an unchecked
  checkbox, toggle or radio about 1.5:1, under the WCAG minimums of 4.5:1 and 3:1. All are upstream's classes
  (`callout.blade.php`, `modal-confirmation.blade.php`, `forms/env-var-input.blade.php`, `forms/checkbox.blade.php`),
  which the UI ports unchanged (ADR 0008); the pages of database hosts, coolify-rs's own, use them as they are too.
- **"Coolify" in messages.** The UI's text and the messages coolify-rs writes itself (for example "This endpoint is
  not implemented in Coolify yet.") name the product Coolify (ADR 0020). Stored strings and messages ported from
  upstream keep upstream's wording (for example "Created by Coolify"), and lines that name upstream itself (Coolify
  Cloud, Coolify v5, affiliate links) are kept. Text that sends users to the PHP application says "upstream
  Coolify".

## Deployments

- **Compose files with a parsing version below 3** (resources created by old Coolify releases) cannot be parsed or
  deployed.
- **Preview domains have no DNS check.** "Check DNS" and "Check all DNS" say checks are not available, and a new
  preview domain stays "Not checked".
- **Creating a Compose preview** through the API does not yet add its bind mounts or store the rendered Compose file;
  its deployment does. A clone of a Compose application with a named volume and a preview answers `500` like upstream
  but writes nothing, where upstream leaves a half-made clone.
- **Cloning an application from the UI** copies its previews without domains; the API clone regenerates them like
  upstream.
- **Compose `include:` with merge tags.** Files are read without YAML custom tags: a file that only parses with
  `!reset` or `!override` is read once more without those two tags to find its `include` and `extends` entries.
  Docker Compose still gets the files with their tags.
- **Clone volume data** (`CloneVolumeDataWithSourceStopped`) runs its stop, copies and start in the process, not on a
  queue: a restart of coolify-rs during the copy leaves the source stopped. Checked against a scripted `ssh` only.
- **TCP proxies of service databases** are not started, recreated or removed by the status checks (standalone
  databases are).
- **Deployment rows.** `current_process_id` stays empty, and commands upstream feeds on stdin carry their input inside
  the script.
- **A registry image name or tag that does not validate** (saved before the forms checked it) fails the deployment
  when its worker starts, with upstream's "Deployment could not be started" lines. Upstream already refuses it when the
  job is queued, so its Deploy button or API call answers with an error; coolify-rs answers "Deployment queued.".

## Servers

- **SSH connections are not reused.** coolify-rs opens a new SSH connection for each command (`ControlMaster=no`,
  `crates/coolify-remote/src/exec.rs`); upstream multiplexes them.
- **Validating a server from the UI** (server page and onboarding) does not install missing prerequisites or Docker;
  it stops with upstream's "install them manually" message. The API's `install=true` does install.
- **Container status polling** runs every minute on every server, also when the scheduler is off and when Sentinel is
  pushing updates, where upstream skips it.
- **Sentinel pushes** go through the same code as polling, so `additional_servers_status` is not updated from a push
  and containers on a Swarm are not told apart.
- **Traffic analytics on Caddy.** Turning analytics on or off does not regenerate stored read-only application labels;
  the next deployment does.
- **CA certificate.** The subject key identifier is SHA-256 based.
- **Server transfer finish checklist.** The S3 step is never tested (it stays "action"), the GitHub App webhook step
  does not ask GitHub for the App's webhook URL (only a received webhook counts), and the GitHub fix action is not
  available.
- **Database hosts** are coolify-rs's own ([DATABASE_HOSTS.md](DATABASE_HOSTS.md), ADR 0016), and off unless
  `COOLIFY_RS_DATABASE_HOSTS=on`. With them on, the main menu has Database Hosts and the server menu has Database
  Host. Coolify has neither. Once their schema exists, a server that is a database host refuses new resources (403;
  the repository and Docker Compose forms of the web UI show it as a message, as they show their other errors),
  a proxy start or restart, deletion (422) and transfer (422). Validating it does not install or configure Docker,
  and the Docker cleanup keeps its volumes, its networks and every image a tag names. The refusal names the reason, and it holds even after the
  feature is switched off. Coolify allows all of these.
- **Database hosts, this release:** the agent sets up the server, its firewall, the managed MySQL and PostgreSQL, a
  Redis per project, the backups, the health checks with their alerts, and the maintenance window; a lost host is
  recovered onto a new server, the agent is updated from the host's Overview, and a host is removed with its databases
  left running. A removed host is not added to coolify-rs again: its backups are recovered onto a new server instead.
  The server name typed to confirm a removal is checked by coolify-rs, not by the agent, which does not know it. A
  database host is always set up by coolify-rs on a fresh server: a server whose databases were set up another way is
  not taken over. The New Database Host and Recover Database Host pages have no way yet to fill the S3 settings from
  one of the team's S3 storages.
- **Database hosts, by design and not yet done:** the backup key is never shown in the web UI; it is copied over SSH,
  and **I Have Saved It** ends the reminder. The test restore signs in to its scratch PostgreSQL and MySQL containers
  without a password, as they have no network. A PostgreSQL database whose name `pg_dump` could read as a connection
  string is refused as a failed part instead of being dumped. The recovery timeline does not yet mark gaps in the WAL
  archive or the binary logs. Nothing in the web UI lets go of a Redis a stopped backup left paused
  (`POST .../backups/unpause` and `coolify-dbhost backup unpause` do; the backup unit runs it after every run). A
  restore of the whole PostgreSQL server keeps the earlier data directory as `data.before-<time>` on the server instead
  of a safety copy, so it has no **Restore Safety Copy**: putting it back is done over SSH. An export is downloaded
  through coolify-rs, and an import's dump is uploaded through coolify-rs into `/var/lib/coolify-dbhost/imports`. Alerts
  go to the webhook only; the Overview shows the open problems, but coolify-rs sends no notification of its own for
  them.
- **Database hosts, security choices** (deliberate):
  - Every superuser session the agent opens in PostgreSQL pins `search_path` to `pg_catalog, pg_temp`, and extensions
    are created in schema `public` by name. A project owns its databases and may set their `search_path`; without
    the pin, a function or view of the project named like a catalog object would run with the superuser's rights when
    the agent works in that database.
  - A MySQL import loads as the project's own account over verified TLS, not as `dbhost_restore`. The routines,
    views, triggers and events of the dump belong to that account (`DEFINER=CURRENT_USER`), and a dump that names
    another definer the filter does not rewrite, replays a binary log (`BINLOG`) or writes into another project's
    database is refused by the server. A dump can therefore reach the project's other databases, as the project
    itself can. With **Require a Primary Key** on (the default), a table without one is refused, as it is for the
    application.

## Databases and services

- **Connection URLs** (`internal_db_url`, `external_db_url` and the URLs on the database page) leave out the SSL
  parameters (for example `?sslmode=`) when SSL is enabled.
- **`config_hash`** is stored after every database start; upstream stores it only when the database page is open after
  a start.
- **Service databases whose image names no known engine** have no backup or import pages (`404`), and their backup
  schedules end without a run.
- **Service Domains page** does not suggest the `www` or apex counterpart of a domain.
- **Storage pages of Compose resources** have no actions for stale Compose volumes or notes about replaced external
  volumes and driver options.
- **File downloads through S3.** The instance setting cannot be switched to an S3 storage other than the stored one,
  and the file browser always streams files from the server.
- **Database imports.** The cleanup upstream runs after a transport failure is not ported.
- **Default limits for services** are coolify-rs's own (ADR 0019) and off unless `COOLIFY_RS_SERVICE_LIMITS=on`. With
  them on, the `docker-compose.yml` written to a service's server gives every container that declares no memory or
  process limit a cap (75% of the server's memory, 4096 processes, and a CPU cap only when
  `COOLIFY_RS_SERVICE_CPU_CAP` is set), inside `deploy.resources.limits` when the container has that section. The start
  log gets a line for each capped container, a line with the memory the server's running resources claim (a warning
  above 90%), and a warning when a template marked for x86-64 or ARM64 starts on a server of the other architecture.
  The stored Compose file, the API and the pages keep Coolify's bytes, so the file on the server then differs from the
  one the Compose editor shows. Coolify writes the stored file and prints none of these lines.

## Integrations

- **URL safety checks** for webhooks, S3 endpoints and other outbound URLs resolve hostnames with the system resolver,
  not the instance's custom DNS servers.
- **OIDC** reads the discovery document and the JWKS on every sign-in; upstream caches them for one and six hours.
- **SFTP, FTPS and WebDAV backup storages.** Upstream reads them with phpseclib, the curl extension and Guzzle
  inside PHP. coolify-rs uses the system `ssh` (the `sftp` subsystem, with the saved host key as the only known host),
  the system `curl` for FTPS and reqwest for WebDAV, so error texts of a failed connection differ, FTPS has no separate
  timeout for a server that stops answering during a transfer, and nothing of it was run against a real server yet.
- **Error texts from other libraries.** A failing SMTP test email shows lettre's text for errors other than "connection
  refused", and a failing S3 connection test is shaped like Flysystem's message but not identical to the AWS SDK's text.
- **Managed DNS records.** `ConfigureDnsRecordJob` marks the row as managed itself; upstream does that from a broadcast
  to an open page, so without one its row stays unchecked.
- **Avatars and project icons** are stored on the local disk (`{COOLIFY_RS_DATA_DIR}/images`). A row with an S3 avatar
  or icon answers `404`, files stored by upstream's container are not visible unless the disks are shared, and deleting a
  project leaves its icon file.
- **Deleting a team or account** removes its keys, tags, shared variables, S3 storages and sources without writing
  audit events for them.
- **Coolify Cloud features are not included**: Stripe billing and subscriptions, subscription and email-verification
  gates, Cloud-only throttles and jobs, and `CF-Connecting-IP` from any peer. coolify-rs is self-hosted only.

## Security

These differences are deliberate.

- **SSH host keys** follow upstream: the first key of a server is saved in `server_settings.ssh_host_key`, and
  a different key is refused (`SSH_HOST_KEY_CHECKING=enforce`), reported (`warn`) or not checked (`off`). The default
  differs: upstream's is `warn`, coolify-rs's is `enforce`, so a changed key is refused until someone accepts it; set
  `SSH_HOST_KEY_CHECKING=warn` in the environment file for upstream's behaviour. Accept a new key on the server's
  Security page. coolify-rs does not multiplex SSH connections.
- **Private key rotation** keeps its result and the delayed removal of the old key in the process, not in a queue.
  A restart of coolify-rs before the removal (one hour, or the deployment timeout of the server) leaves the old public
  key in `~/.ssh/authorized_keys`; rotate again or remove it by hand.
- **SSH key files** are written `0600` for the length of a command and then removed, instead of kept in
  `storage/app/ssh/keys`. Errors still name the key `ssh_key@<uuid>`.
- **SSH options.** coolify-rs adds `-F /dev/null`, `BatchMode`, `IdentitiesOnly`, no agent and no forwarding, and
  clears the environment, so a hostile server or operator config cannot change behaviour.
- **Remote output is capped** at 16 MiB for stdout and 1 MiB for stderr.
- **Client IP.** Upstream's `client_ip()` uses the forwarded address whenever the TCP peer is a private,
  loopback or link-local address, so anything on the Docker network or host can set it. coolify-rs keeps its trusted-proxy
  model (ADR 0006): it uses the peer address unless `COOLIFY_RS_TRUSTED_PROXIES` is set, and then the rightmost untrusted
  hop, so a private peer is trusted only when listed. The installer and upgrader list the `coolify` Docker network,
  which Coolify's proxy uses, when the setting is missing; containers attached to that network are trusted with it.
  The same rule applies to the scheme and host used for a new server's `sentinel_custom_url`, and to marking cookies
  Secure.
- **Database storage responses.** Upstream's `POST` and `PATCH /databases/{uuid}/storages` answers include the whole
  database with its server and saved proxy configuration, also for tokens without `read:sensitive`. coolify-rs leaves
  that relation out.
- **Log drain secrets** are not sent to members' browsers; upstream's page state carries them.
- **RSA keys shorter than 1024 bits** are refused when loaded (rsa 0.10): private keys, GitHub App keys, and the RS256
  keys of passkeys and OpenID Connect providers. phpseclib loads them. OpenSSH 9.1 and newer refuse them by default
  (`RequiredRSASize`), so such a key could not log in to a current server anyway.
- **Private keys longer than 16 KiB** are refused without being parsed; phpseclib has no limit. An OpenSSH or PEM key of
  any size a server accepts (RSA 16384 bits included) is far shorter.
- **Database import uploads** refuse a form field other than the file that is longer than 4 KiB, and more than 64
  fields, with `413` "The upload request has too many or too long fields."; upstream reads them whole.
- **Password rehashing.** Passwords are hashed at `BCRYPT_ROUNDS`, as upstream does, but a login does not rehash a
  password stored at another cost (Laravel's `rehash_on_login`). The hash is replaced when the password changes.
- **YAML aliases** (Compose files, proxy configurations, cloud-init scripts and the other YAML coolify-rs parses) may
  copy at most 16 MiB of data in one document. PHP shares an aliased value, so Symfony's limit on the number of
  collection aliases is enough there; coolify-rs copies each alias, and a chain of anchors that each repeat the one
  before ("billion laughs") would otherwise exhaust its memory. A larger document is refused with "Aliases would copy
  more than 16 MiB of data.", where upstream parses it.
- **Release notes** in "What's new" show HTML written in their Markdown as text, and links whose target has a scheme
  other than `http`, `https` or `mailto` point to `#`. Upstream renders that HTML. Relative links point into the
  repository at the release's tag.
- **Endpoint hosts the HTTP client reads differently.** A backup storage endpoint (S3, SFTP, FTPS, WebDAV), a
  notification or provider URL, and the target of a server transfer are refused when the host holds `\`, or when the
  HTTP client (WHATWG URL parsing) would connect to another host than the one checked: an IPv4 address in a short,
  octal, hexadecimal or whole-number form (`127.1`, `0x7f.1`, `2130706433`) or a percent-encoded name. Storages answer
  "The endpoint must be a valid URL.", the others "Webhook URL is invalid.". `FILTER_VALIDATE_URL` refuses most of these
  for `http` and `https`; upstream accepts them for the other schemes.
- **S3 bucket hosts.** With virtual-hosted-style URLs (path-style off), each request checks and pins the bucket host
  (`<bucket>.<endpoint host>`) as well as the endpoint, so an allowed internal endpoint does not open its subdomains.
  An internal S3 storage then needs path-style URLs, or its bucket host in the allowed internal targets.
- **Curl configuration values** of SFTP, FTPS and WebDAV storages (user names, passwords, paths) with control
  characters are refused with "A curl option must not contain control characters.": curl's configuration syntax reads
  a new line as a new option.
- **Server transfer requests** check the target host again on each request and connect to the checked addresses only,
  so a DNS change after the first check cannot send the API token elsewhere. A local development target (`APP_ENV`
  local, `localhost`) is not checked, as upstream.
- **Answers from endpoints a team chooses are capped.** Upstream reads a whole answer into memory, so an endpoint that
  streams without end costs one PHP worker its `memory_limit`; in coolify-rs every team shares one process. Answers
  are read up to 1 MiB from notification services (Discord, Slack, Telegram, Pushover, webhooks, Resend), 32 MiB from
  a git source's API (GitHub, GitLab, Gitea, their OAuth token endpoints), 16 MiB from a secret manager, 16 MiB from S3,
  32 MiB for a WebDAV listing, 16 MiB of curl's FTPS output, and 4 MiB from a server transfer target. JSON with more
  than 1,048,576 values (`[`, `{`, `,` and `:` outside strings) is not parsed: as `serde_json` values it could take
  up to 70 times its size. An answer over a cap is read as an unreadable body (the status still counts, as when the
  connection drops mid-body); a WebDAV listing fails with "response body larger than 32 MiB" and an FTPS request with
  "The server sent more than 16 MiB.". The pages of a GitHub App's repositories may hold 4,194,304 values together,
  and a pull request's file names 12 MiB (3,000 names of 4 KiB); past that, the repository list answers `500` and the
  file list counts as unknown.
- **`POST /servers/import`** takes at most 64 MiB (upstream: PHP's request limits) and at most 4,194,304 JSON values,
  over which it answers `413` with "The bundle is too large." before parsing. A bundle of a server with hundreds of
  resources and ten thousand variables is about 10 MiB and 500,000 values.

## Minor

- **Row order where upstream has none.** Where upstream's query has no `ORDER BY` (resources of an environment,
  service variables, applications and databases, file storage mounts in a Compose file), coolify-rs orders by `id`;
  upstream follows the table's physical order, which changes after updates. Ties in traffic analytics lists can
  reorder after a filter change.
- **Text handling.** `Str::slug` in container labels does not transliterate non-ASCII letters. Time zones use chrono-tz
  data, not PHP's. The 1000-column limit of a commit message in notifications uses its own table of wide characters.
- **Notification requests** carry `Accept: */*`, and SMTP mail differs in MIME framing (`Message-ID`, encoding choice,
  header folding); senders, recipients, subjects and bodies are the same.
- **Image scanning state in memory.** The scan locks per server, scan progress, the last scan error, the
  image pins of "switch to a fixed version" and the scanner preparation state live in the process, where upstream
  keeps them in Redis: a restart forgets them, and a Coolify instance on the same database does not see the locks.
  coolify-rs has no realtime channel to the browser, so the vulnerability pages poll for progress instead of
  updating on `ImageScanUpdated`. Scanning was not run against a real server for this release.
- **Notification state in memory.** The counters of the failed API request throttle, the "one notification each
  day" mark of a failing API token and the "this stop is expected" marks of the resource-stopped notification live in
  the process, where upstream keeps them in Redis: a restart forgets them. A team SMTP host is resolved with the system
  resolver only, not with the instance's custom DNS servers. The email pages keep only what upstream's views use:
  `toggleSmtp`, `toggleResend`, `submitSmtp` and `submitResend` of the Livewire components have no endpoint.
- **Uploaded backups** get their `mime_type` from the file signature.
- **Scheduled tasks.** A manual execute during a run gives one execution, where upstream with one queue worker runs a
  second one afterwards. A starting service whose containers run counts as running.
- **Regenerated SSL certificates** of databases take their names from the database, not the stored `common_name`.
- **Onboarding audit events** record one `ui.server.updated` (`proxy`) of upstream's three, with only the name in
  `changes`.
- **Upstream glitches not reproduced**: the shared variables count lagging one request behind, stale rows in the S3
  resources table after a move, a same-server service clone with volumes dying with "Nesting level too deep", and the
  runtime log viewer stopping short of the newest line after Follow is clicked in text view (about 190 px in our
  tests, until new lines arrive): upstream measures the new rows only after the scroll has ended.
