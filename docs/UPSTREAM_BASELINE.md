# Upstream Baseline

## Repository

| Item | Value | How verified |
|---|---|---|
| Upstream | https://github.com/coollabsio/coolify | `gh api repos/coollabsio/coolify` (2026-10-27) |
| Default branch | `main` (also `next`) | `git ls-remote --heads` |
| License | Apache-2.0 | `LICENSE`, `composer.json` |
| **Compatibility baseline** | tag `v4.7.10` @ `f55221789d0f39a1157de2e4728b5538cb916d33`, implemented by coolify-rs 1.0.0 (`coolify_domain::version::COOLIFY_VERSION`, what `/api/v1/version` reports) | port of `v4.7.6..v4.7.9` (2026-11-28) and of `v4.7.9..v4.7.10` (2026-12-03, run `run-fb4bf6a36-f55221789`); `migration/state.json` (`last_analyzed`; `last_integrated` moves with `coolify-port mark-integrated`) |
| Also taken over | tag `v4.7.9` @ `fb4bf6a3671e423e02e93591cd339b80f008d4f3`: the same 531 migrations and schema (`coolify_domain::version::TAKES_OVER`), so a 4.7.9 database is taken over as it is, as Coolify 4.7.10 takes it over | `git diff v4.7.9 v4.7.10 -- database/migrations routes` is empty; a real `coollabsio/coolify:4.7.10` database dumped on 2026-12-03 matches the v4.7.9 dump apart from install-time timestamp defaults |
| Schema baseline | Coolify v4.7.9 (531 migrations), loaded as dumped from a real `coollabsio/coolify:4.7.9` database (`php artisan migrate` on Postgres 15); v4.7.10 creates the same schema. `bootstrap::MIGRATIONS` is empty: coolify-rs refuses an older Coolify database and does not upgrade it | `compat/baseline/upstream-4.7.9-*.sql` |
| Runtime reference | image `coollabsio/coolify:4.7.10` (`COOLIFY_REFERENCE_VERSION` picks another tag) | `compat/reference` |
| Commits `v4.7.9..v4.7.10` | 31 (27 first-parent), no migrations, no route changes. Ported: the API, deployment, clone, image scan, proxy, environment variable and minimum version fixes, and the template bundle of the release. Not applicable: the dependency updates of the PHP image, the CI and release scripts, the changelog, and `3f9f5d0f4` (upstream's tests and a renamed PHP method) | `migration/ledger/run-fb4bf6a36-f55221789.md`; `crates/coolify-api/tests/api_deployments_and_storages.rs` and the unit tests named in FEATURE_INVENTORY.md |

How the port reached v4.7.10 is recorded in `migration/ledger/` and [MIGRATION_STRATEGY.md](MIGRATION_STRATEGY.md).

## Local layout (not committed)

- `.upstream/coolify.git`: bare mirror without blobs until they are read (`git clone --bare --filter=blob:none
  --no-single-branch`), which `coolify-port` reads (`git show <rev>:<path>`).

## Upstream stack (from source)

PHP ^8.4, Laravel ^12.70.1, Livewire ^3.8, Fortify, Sanctum ^4.3.3, Horizon, Reverb, Socialite, PostgreSQL 15,
Redis 7, Node terminal server, Tailwind 4, Vite, Svelte 5 (canvases). See ARCHITECTURE_ASSESSMENT.md.

## Build and test commands (upstream)

- Dev: `docker compose -f docker-compose.dev.yml up` (builds `docker/development/Dockerfile`).
- Tests: Pest (`./vendor/bin/pest`), default test DB is SQLite in memory (`phpunit.xml`, `DB_CONNECTION=testing`).
- **Not run here.** The local PHP is 8.2 (upstream requires 8.4) and no upstream CI job runs the test suite, so there
  is no known-green upstream test baseline. Upstream tests are used as behavioural specifications, not as an oracle.

## Runtime reference environment (verified)

`scripts/reference-up.sh` starts `compat/reference/compose.yaml`: the official image (`4.7.10`, the release coolify-rs
implements, by default; override with `COOLIFY_REFERENCE_VERSION`) + `postgres:15-alpine` + `redis:7-alpine`, bound
to 127.0.0.1 (app on :18000, Postgres on :15432), with freshly generated throwaway secrets in
`compat/reference/secrets/` (git-ignored). A fresh stack is ready when:

- the container is healthy; `/api/health` → `200 OK` (`text/html`); `/api/v1/version` without token → 401 JSON;
- the database is seeded: team 0 "Root Team", instance settings 0 (`is_api_enabled=false`), server 0 `localhost` →
  `host.docker.internal`;
- there are no users until the first registration (root setup window) or `scripts/reference-seed.sh`.

`scripts/reference-seed.sh` creates fixture users, teams and tokens through upstream's own models (tinker), enables
the API, and writes the tokens to `compat/reference/secrets/tokens.json`.

## Captured artifacts

| File | Content |
|---|---|
| `compat/baseline/upstream-4.7.9-schema.sql` | `pg_dump --schema-only` of a fresh `coollabsio/coolify:4.7.9` database: what `create-schema`, a new installation and every test database load |
| `compat/baseline/upstream-4.7.9-migrations.sql` | its 531 `migrations` rows, batch 1 |
| `compat/baseline/supported-migrations.txt` | migration names from source at `v4.7.10` (531, the same as `v4.7.9`) |
| `compat/baseline/historical-migrations.txt` | the 65 migration names upstream history had on the v4 line and the v4.7.9 tree no longer has (accepted by the schema guard) |
| `compat/api/reference-route-list-4.5.0.json` | `php artisan route:list --json --path=api` of the `coollabsio/coolify:4.5.0` image: the 321 routes the route parser was checked against, all equal |
| `compat/api/upstream-routes.json` | static route inventory from `routes/api.php` at `v4.7.10` (349 routes, the same as `v4.7.9`) |
| `crates/coolify-compat/tests/fixtures/laravel_encrypter.json` | payloads produced by the Laravel Encrypter of the `coollabsio/coolify:4.5.0` image |

## Required environment variables (upstream production)

From `scripts/install.sh` / `docker-compose.prod.yml`: `APP_ID`, `APP_KEY` (`base64:` 32 bytes), `DB_USERNAME`,
`DB_PASSWORD`, `DB_DATABASE`, `REDIS_PASSWORD`, `PUSHER_APP_ID`, `PUSHER_APP_KEY`, `PUSHER_APP_SECRET`,
`PUSHER_BACKEND_PORT`, optional `ROOT_USERNAME`, `ROOT_USER_EMAIL`, `ROOT_USER_PASSWORD`, `REGISTRY_URL`, `AUTOUPDATE`,
`API_RATE_LIMIT`, `SSH_COMMAND_TIMEOUT`, `SELF_HOSTED`.

## Reproducing the baseline

```bash
git clone --bare --filter=blob:none --no-single-branch https://github.com/coollabsio/coolify .upstream/coolify.git
cargo run -p coolify-port-cli --bin coolify-port -- inventory --rev v4.7.10 --write   # 349 routes, 531 migrations
```

The schema dump is captured without the reference stack, on a scratch network and Postgres that are removed
afterwards (any throwaway password and `base64:` key will do):

```bash
docker network create crs-capture-net
docker run -d --name crs-capture-pg --network crs-capture-net -e POSTGRES_USER=coolify \
  -e POSTGRES_PASSWORD=<throwaway> -e POSTGRES_DB=coolify postgres:15-alpine
docker run --rm --network crs-capture-net --entrypoint "" -w /var/www/html \
  -e APP_ENV=production -e APP_KEY=base64:<throwaway> -e DB_CONNECTION=pgsql -e DB_HOST=crs-capture-pg \
  -e DB_DATABASE=coolify -e DB_USERNAME=coolify -e DB_PASSWORD=<throwaway> \
  -e CACHE_STORE=array -e QUEUE_CONNECTION=sync -e SESSION_DRIVER=array \
  coollabsio/coolify:4.7.9 php artisan migrate --force
docker exec crs-capture-pg pg_dump -U coolify -d coolify -s --no-owner --no-privileges \
  | grep -v '^\\' > compat/baseline/upstream-4.7.9-schema.sql
docker exec crs-capture-pg pg_dump -U coolify -d coolify --data-only --inserts --no-owner --no-privileges \
  -t migrations | grep -v '^\\' > compat/baseline/upstream-4.7.9-migrations.sql
docker rm -f crs-capture-pg && docker network rm crs-capture-net
```

The same commands with `coollabsio/coolify:4.7.10`, written elsewhere, give a dump that differs only in install-time
timestamp defaults (`last_online_at`, `sentinel_updated_at`). `crates/coolify-db/tests/bootstrap.rs` checks what
`create-schema` makes of the dump: 531 migrations, accepted by the schema guard, nothing to apply.
`historical-migrations.txt` names its own recipe in its header.
