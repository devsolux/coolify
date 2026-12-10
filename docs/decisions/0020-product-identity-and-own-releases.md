# ADR 0020: The product's name, its release notes and its updates come from this repository

Status: accepted (2026-12-10); amends the branding part of ADR 0008

## Context

The repository github.com/devsolux/coolify becomes public. Installations must then install and upgrade from its
published releases and from `ghcr.io/devsolux/coolify-rs` without an account, and nothing a user sees may depend on
Coolify's own services.

Up to 1.0.1, several features still reached Coolify's services or described Coolify's releases instead of this
project's:

- What's New showed Coolify's changelog, from monthly JSON files that the `PullChangelog` job downloaded from Coolify's
  CDN, and linked to coollabsio/coolify.
- Feedback (the user menu's form and `POST /api/feedback`) sent to Coolify Cloud, to a Discord webhook or by mail to
  Coolify's team. "Sponsor us", the monthly sponsorship popup and its Advanced Settings switch asked users to fund
  Coolify.
- Settings → Updates offered Stable, Preview, Nightly and Custom image. The version came from a `versions.json` fetched
  through `…/releases/latest/download`, an address that moves to a newer release at any time, and nothing checked the
  files that the upgrade then downloaded and ran.
- The web UI called itself "coolify-rs" (ADR 0008), while upstream shows `instance_settings.instance_name` in its
  titles.

ADR 0004 still holds: the database is upstream's, and nothing here changes the schema.

## Decision

### 1. The name

The web UI names the product **Coolify**. Where it shows a brand (the title, the sidebar and mobile wordmark, the
heading of the sign-in pages, the logo's text alternative, tooltips and accessible names), it shows the instance's
**display name**: `instance_name` trimmed, or "Coolify" when that is missing or blank
(`coolify_domain::product::display_name`; zero-width characters at either end are trimmed too, so a name that shows
nothing is blank). Text that sends users to the PHP application says "upstream Coolify".

The artwork stays coolify-rs's own (`coolify-rs-logo.svg`); Coolify's logo is not used, and upstream attribution
stays. The repository, the binary, the Cargo packages, the image `ghcr.io/devsolux/coolify-rs`, the `COOLIFY_RS_*`
settings, container and volume names, paths on the server, plugin identifiers and API routes keep their names. Only
the two feedback routes (section 4) go.

### 2. The display name in the HTML shell and the UI

The server renders `index.html` with the display name (`crates/coolify-api/src/shell.rs`): the `<title>` and the
metadata `application-name`, `apple-mobile-web-app-title`, `og:site_name`, `og:title` and `twitter:title`, all
HTML-escaped. Guest pages get the same shell, so the name is public; nothing else of the instance settings is put in
it. The rendered shell carries an `ETag` of its bytes and no `Last-Modified`: a rename changes the tag, so no cached
copy keeps the old title. Status codes (a guest's 302 to `/login`, a session's 403 on `/admin`), security headers,
`HEAD` and the caching of static assets stay as they were.

In the browser, `frontend/src/lib/branding.svelte.ts` is the one owner of `document.title` and of these metadata. It
starts from `application-name`, takes the name again from every session answer (`display_name` in `GET /ui/session`)
and from a saved General settings form, and titles each page "Page | Name", for example "Update Settings | My
Instance". Pages call `setTitle('Update Settings')`; no other code writes the title. Upstream prefixes the name in
brackets instead ("[My Instance] Update Settings | Coolify", `InstanceSettings::getTitleDisplayName()`); the page
first, then the instance, is this decision's choice and a recorded difference.

### 3. What's New shows this project's releases

The panel shows the dated releases of the repository's `CHANGELOG.md` (Keep a Changelog), compiled into the binary
and copied into the image's build context. It works offline and always describes the build that runs; Settings →
Updates finds newer releases.

- `[Unreleased]` and link reference definitions are not shown. Releases are ordered by date, newest first, and
  releases of the same date by descending SemVer precedence. Tags are `v<version>`; the running release is
  `v<RELEASE>`.
- A title links to the release's page on devsolux/coolify. Relative links resolve in the repository at that
  release's tag (`…/blob/v<version>/…`), and reference links through the file's definitions. HTML written in the
  Markdown shows as text; a link whose scheme is not `http`, `https` or `mailto` points to `#`.
- Search, pagination, unread counts and per-user read marks stay. Marks go to `user_changelog_reads` with
  `ON CONFLICT (user_id, release_tag)`, so concurrent requests are idempotent. A tag that is not in the shipped
  changelog is refused with 422 "The selected tag is invalid.".
- `PullChangelog` is not scheduled, and the `changelogs/*.json` files are not read. Existing files, and read marks of
  Coolify's tags, are left in place.

### 4. Feedback and sponsorship are removed

`POST /api/feedback` and `POST /ui/help` are gone, with the form, the Cloud forwarding, the Discord delivery, the mail,
their settings and the throttle. `routes::RETIRED` lists `POST api/feedback` (also under `/ui/`): the generated route
inventory still has it because upstream does, and without the list the fallback would answer 501 "not implemented".
Both routes answer 404 with the API's route-not-found body, process nothing and send nothing.

"Sponsor us", the sponsorship popup, its local storage key and its Advanced Settings switch are gone. The column
`is_sponsorship_popup_enabled` stays and keeps its value; it is neither read nor written, and it is not part of a
settings answer. The notification reminder, the documentation and support links, and the feedback field of Stripe's
cancellation flow stay.

### 5. Updates: Stable and Custom image, from checked releases

**Source.** `COOLIFY_RS_CDN` (or `COOLIFY_RS_VERSIONS_URL`, which installs from 1.0.x wrote) decides where releases
come from. An address under `https://github.com/devsolux/coolify/releases` means GitHub; any other `http` or `https`
address is a **mirror**: a folder holding one release's files and their `SHA256SUMS`, as `scripts/release-assets.sh`
writes it. With neither, updates are off: nothing is checked on a schedule, and Check now and Upgrade say how to set
`COOLIFY_RS_CDN`.

**Stable** is resolved once, and every later step uses that release's exact tag:

- On GitHub: `GET https://api.github.com/repos/devsolux/coolify/releases?per_page=100`, anonymously. A release counts
  when it is not a draft, not a prerelease, its tag is `v` and a stable SemVer version, and its `html_url` is the
  repository's own release page; the highest precedence wins. Its assets must include every release file and
  `SHA256SUMS`, each at `…/releases/download/<tag>/<name>`. 403 and 429 are reported as GitHub's rate limit, 404 as a
  repository without public releases.
- On a mirror: its `versions.json` must name a stable version.

**Checks before anything changes.** `SHA256SUMS` comes from the same source and is read strictly (64 hexadecimal
digits, then a safe file name). It must list `upgrade.sh`, `docker-compose.yml`, `docker-compose.prod.yml`,
`env.production`, `upgrade-postgres.sh` and `versions.json`, and `versions.json` must match it and name the resolved
version. Before an upgrade, coolify-rs downloads every file and compares it with `SHA256SUMS`. On the server, it
downloads `upgrade.sh` from the release's own folder, checks it with `sha256sum`, and only then runs it with that
folder and the SHA-256 of `SHA256SUMS`. `upgrade.sh` checks `SHA256SUMS` against that hash and every file against
`SHA256SUMS` before it replaces anything. A missing file, a wrong checksum or a source that does not answer stops the
upgrade with a message that says what to do, and writes the error to the upgrade status. Nothing is replaced.

**Comparison.** A release is newer when its precedence is higher than the running `RELEASE`, so a running
`1.1.0-rc.1` is offered `1.1.0`. An equal or older release is never installed. The release found last is kept in
`release.json` in the data folder with its source; a cached version from another source, or one that is not stable,
is ignored, as are versions in files of unknown origin.

Check now, the badge, `CheckForUpdatesJob`, the automatic update and the Upgrade button all resolve through the same
code (`coolify_jobs::updates::release`).

**Local images.** With `COOLIFY_RS_PULL=false`, no upgrade runs on a schedule, and one started by hand needs the
release's image on the server already. A public repository does not turn upgrades on for a local build.

**Custom image** installs a tag of `ghcr.io/devsolux/coolify-rs` (letters, digits, `_`, `.` and `-`, at most 128,
not starting with `.` or `-`) such as `pr-1234`. Only an instance admin can start it, only by hand, and never on a
schedule. It uses the checked files of the running release. The form takes no registry, image name or address.

**Coolify's other channels.** A stored `preview`, `nightly` or unknown channel reads as Stable, and saving the form
stores `stable` or `custom`. `previous_update_channel` is neither read nor written. Both columns stay.

**Release tooling.** The release workflow publishes the image, `install.sh`, the six release files and
`SHA256SUMS` (`scripts/release-assets.sh`). `scripts/install/versions.json` names the release in `coolify.v4` and has
no other channel; `make release-check` checks that it agrees with `Cargo.toml` and `frontend/package.json`. The
installer resolves the version once, downloads the files of that release's own tag into a temporary folder, checks
them against `SHA256SUMS`, and passes the folder and the checksum file's hash to `upgrade.sh`.

**Unchanged.** The database backup before an upgrade, the upgrade lock, the status file and recovery; the helper,
Sentinel and Traefik version checks, which now read the checked release's `versions.json`; and the manual-only
workflow policy of ADR 0018.

## Consequences

- An anonymous client may call GitHub's API 60 times an hour per address. The default check runs hourly; a server
  that shares its address with many others can see the rate-limit message, and a mirror avoids GitHub entirely.
- Installations of 1.0.0 and 1.0.1 run their own upgrade code to reach the next release; the checks above apply from
  the first upgrade that a release with this ADR performs.
- Anonymous downloads of release assets, the anonymous release listing and anonymous pulls of the image can only be
  verified once the repository and the package are public. That is the owner's check after publication.
- Each difference from upstream is listed in `docs/KNOWN_LIMITATIONS.md`, and the removed API route is in the
  changelog.

## Verification

- `crates/coolify-api/src/shell.rs` and `crates/coolify-api/tests/ui_session.rs`: escaping of Unicode, quotes and
  markup, long names, reset to the default, `ETag` and `HEAD`, the status codes and headers of the shell, and the
  name in the session.
- `crates/coolify-api/src/ui_changelog.rs` and `crates/coolify-api/tests/ui_pages.rs`: parsing, ordering, links, HTML
  as text, validated tags, concurrent marks, per-user reads, the retired routes and the ignored sponsorship column.
- `crates/coolify-jobs/src/updates/release.rs` (with a local fake of GitHub and of a mirror),
  `crates/coolify-jobs/src/updates.rs`, `crates/coolify-jobs/tests/instance_jobs.rs` and
  `crates/coolify-api/tests/api_integrations.rs`: drafts, prereleases, other repositories, stale caches, a release
  that advances, missing files, checksum failures, Custom image rules and old channels.
- `compat/ui/` and `compat/diff/` flows compare the rest with the reference instance and treat the removed features
  as intended differences.
