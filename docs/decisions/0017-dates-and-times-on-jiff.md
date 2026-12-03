# ADR 0017: Dates and times on jiff

Status: proposed (2026-12-03). A draft. No code has moved yet.

## Context

`cargo audit` warns that both date crates coolify-rs uses are unmaintained:

| Advisory | Crate | Issued | Patched | Suggested alternatives |
| --- | --- | --- | --- | --- |
| RUSTSEC-2026-0543 | `chrono` | 2026-11-17 | none ("all versions are affected") | `jiff`, `time` |
| RUSTSEC-2026-0555 | `chrono-tz` | 2026-11-17 | none | none listed |

Both point to chronotope/chrono#1768. An unmaintained crate gets no fixes, and dates reach almost everything
coolify-rs emits: API bodies, the web UI's data, rows in upstream's database, signed S3 requests, X.509 certificates,
file names on servers, and the cron schedules that decide when backups and tasks run. coolify-rs must emit upstream's
bytes (AGENTS.md), so replacing the date crate is a compatibility change, not a dependency bump.

### What chrono does in coolify-rs today

The inventory was taken on the working tree with chrono 0.4.45, chrono-tz 0.10.4 and sqlx 0.9.1, with
`rg -n 'chrono' crates apps Cargo.toml`. 188 source files and 18 test files use chrono:

| Crate | Source files | Test files |
| --- | ---: | ---: |
| `coolify-jobs` | 71 | 4 |
| `coolify-db` | 52 | 4 |
| `coolify-api` | 30 | 7 |
| `apps/coolify-dbhost` (the agent) | 18 | 0 |
| `coolify-plugins` | 5 | 1 |
| `coolify-dbhost`, `coolify-port` | 3 each | 0 |
| `coolify-compat`, `coolify-dbhost-control`, `apps/coolify-rs` | 2 each | 1, 1, 0 |

`chrono-tz` is used by `coolify-compat` (`cron_expression.rs`, the port of dragonmantank/cron-expression with PHP's
daylight saving rules) and `coolify-jobs` (`scheduler.rs`, `updates.rs`). The plugins workspace (`plugins/`) has no
chrono.

The uses fall into these groups. Only some of them produce bytes that upstream or another program compares.

1. **PostgreSQL.** The workspace enables sqlx's `chrono` feature. `NaiveDateTime` maps to `timestamp`, `DateTime<Utc>`
   to `timestamptz`, `NaiveDate` to `date`. Upstream 4.7.9's schema has 244 `timestamp(0) without time zone` columns,
   6 `timestamp(0) with time zone` columns (`notification_throttles.sent_at`, `scheduled_job_deliveries.scheduled_for`,
   `.enqueued_at`, `.started_at`, `scheduled_job_states.last_scheduled_for`,
   `scheduled_volume_backup_executions.recovery_last_attempt_at`) and one `date` column
   (`image_candidate_scans_date`). coolify-rs's own schemas (`coolify_rs_plugins`, the database host tables) use
   `timestamptz`. About 363 `.bind(now)`-style calls bind chrono values, and 20 `FromRow` structs decode them.
   **The API's model records do not go through chrono:** `coolify-db/src/records.rs` reads rows with `row_to_json` and
   formats the text PostgreSQL returns (`laravel_datetime` appends `.000000Z`).
2. **Formatting.** 104 `.format(...)` calls (a few in tests) use 22 strftime strings, plus a few held in constants.
   Each reproduces an upstream or protocol format:

   | chrono format | Sites | What it reproduces |
   | --- | ---: | --- |
   | `%Y-%m-%d %H:%M:%S` | 22 | Laravel's database format and `toDateTimeString()` (`Y-m-d H:i:s`) |
   | `%Y-%m-%dT%H:%M:%S+00:00` | 18 | Carbon `toIso8601String()` (`Y-m-d\TH:i:sP`) |
   | `%Y-%m-%dT%H:%M:%S%.6fZ` | 13 | Carbon's JSON form of a model date (`Y-m-d\TH:i:s.u\Z`) |
   | `%Y-%m-%d` | 10 | `Y-m-d` |
   | `%Y%m%dT%H%M%SZ`, `%Y%m%d` | 9, 4 | AWS SigV4 `x-amz-date` and the credential scope date (`databases/s3.rs`); stamps in backup file names (`acme.json`, database hosts) |
   | `%y%m%d%H%M%SZ`, `%Y%m%d%H%M%SZ` | 1, 1 | X.509 UTCTime and GeneralizedTime (`server_ops/certificate.rs`) |
   | `%b %-d, %Y`, `%b %-d, %Y %H:%M` | 2, 2 | `M j, Y`, `M j, Y H:i` |
   | `%a, %b %-d, %Y %-I:%M %p` | 1 | Carbon `toDayDateTimeString()` |
   | `%d.%m.%Y %H:%M:%S`, `%H:%M`, `%Y-%m`, `%Y-%m-%d %H:%M`, others | 1 to 5 each | upstream view formats and file names |

3. **Parsing.** `DateTime::parse_from_rfc3339` (GitHub and Docker timestamps, transfer bundles, update locks),
   `NaiveDateTime::parse_from_str` with `%Y-%m-%d %H:%M:%S`, `%Y-%m-%dT%H:%M:%S%.f` and others (fallback chains in
   `server_transfer/importer.rs` and `image_scan/views/mod.rs`), `DateTime::parse_from_str` with `%z` (Docker's
   `CreatedAt`), and `DateTime::parse_from_rfc2822` (HTTP `Date` headers in `github.rs` and the S3 clock check).
4. **serde.** 14 structs serialize chrono values with chrono's default format: the database host records and agent
   files (`coolify-dbhost-control/src/records.rs` and `service.rs`, `coolify-dbhost/src/jobs.rs`,
   `apps/coolify-dbhost/src/lockout.rs`) and the plugin registry (`index.rs`, `client.rs`, `signing.rs`). These are
   coolify-rs's own formats, but the agent and the control plane can run different versions, and `index.json` is
   published.
5. **Time zones.** `cron_expression.rs` resolves local times the way PHP does (a gap moves forward; a repeated hour
   keeps the side of the DST flag the date already has). It needs offsets, DST flags, and gap and fold detection.
   Valid names come from `coolify_compat::timezones` (PHP 8.4.27's 419 identifiers), not from chrono-tz.
6. **Arithmetic and clocks.** `Utc::now()`, `Duration::{days, hours, minutes, seconds}`, `num_seconds`/`num_days`,
   one `Months::new(12)`, component access for hand-ported Carbon logic (`diff_for_humans`), and `trunc_subsecs(0)`.
   Nothing uses `chrono::Local`.

This ADR keeps the counts. The `rg` command above gives the full list with file and line numbers.

### What the candidate crates support

Each claim was checked against the crate's source in the local Cargo registry or its docs.rs source and pages.

- **sqlx 0.9.1** has date features `chrono` and `time` only (`sqlx-postgres-0.9.1/Cargo.toml`; docs.rs
  `sqlx::types`). Its FAQ says jiff support is left to the wrapper crate `jiff-sqlx`, because each supported crate
  becomes part of sqlx's public API.
- **jiff 1.1.0** (2026-12-02; 1.0.0 was 2026-11-15) has MSRV 1.85. It has IANA time zones, gap and fold resolution
  (`TimeZone::to_ambiguous_timestamp` returns `AmbiguousOffset::{Unambiguous, Gap, Fold}`), DST flags
  (`to_offset_info(..).dst()`), strftime and strptime (`jiff::fmt::strtime`, with `%-d`, `%p`, `%b`, `%a`, `%.6f`,
  `%:z`), RFC 2822, and serde (`serde` feature). On Unix it reads `/usr/share/zoneinfo` (or `TZDIR`) by default.
  The `tzdb-bundle-always` feature embeds `jiff-tzdb`, which `TimeZoneDatabase::bundled()` returns. jiff-tzdb 1.0.0
  holds tzdata 2026f and is built from the "rearguard" data (jiff's docs explain this choice with `Europe/Dublin`'s
  negative DST).
- **jiff-sqlx 1.0.0** (2026-11-15, by jiff's author) depends on `sqlx ^0.9.0` and `jiff ^1.0.0`, with MSRV 1.94 and a
  `postgres` feature. Its wrappers map `Timestamp` to TIMESTAMPTZ, `DateTime` to TIMESTAMP, `Date` to DATE, `Time` to
  TIME, and `Span` to INTERVAL (decode only). Encoding writes microseconds since 2000-01-01 as an `i64` (days as `i32`
  for DATE) using `SignedDuration::as_micros`, which truncates toward zero (`jiff-1.1.0/src/signed_duration.rs`).
  Decoding handles the binary and the text format and has no special case for `infinity`. Each wrapper converts to and
  from its jiff type with `From` in both directions, and jiff types convert with `ToSqlx::to_sqlx()`. sqlx's
  `#[sqlx(try_from = "...")]` decodes the named type and then calls `TryFrom` (`sqlx-macros-core-0.9.1`,
  `derives/row.rs`).
- **time 0.3.55** (2026-08-01) has MSRV 1.88 and is supported by sqlx directly. It has no IANA time zone database:
  its source has no zoneinfo or tzdb code; it knows only fixed offsets and the local offset. Its strftime parser
  (`format_description/parse/strftime.rs`) has no `%f` or `%.f`, so no fractional seconds, and no `%:z`.
- **The PostgreSQL wire format is the same for all three.** sqlx's chrono encoding uses
  `TimeDelta::num_microseconds()` and its time encoding uses `whole_microseconds()`. Both truncate toward zero, as
  jiff-sqlx does.
- **Removing chrono removes it from `Cargo.lock`.** `cargo tree -i chrono --target all` shows that besides our own
  crates, only chrono-tz, sqlx-core and sqlx-postgres (through sqlx's `chrono` feature) depend on it. In a copy of the
  workspace manifests, removing the two direct dependencies and sqlx's `chrono` feature took chrono, chrono-tz,
  iana-time-zone, iana-time-zone-haiku, android_system_properties, phf, phf_shared, siphasher and five windows-*
  crates out of `Cargo.lock`. `cargo audit` reads `Cargo.lock`, so both warnings would go away.

### What a spike showed

A spike outside the repository ran every production format string, the parsers' inputs, the serde types and the
time zone cases through chrono 0.4.45 and chrono-tz 0.10.4 on one side and jiff 1.1.0 with bundled tzdata on the other.
It also encoded and round-tripped values through sqlx 0.9.1 on the dev PostgreSQL (15.20). It ran 328 cases.

Identical bytes:

- All 21 production format strings, at 7 instants each (including fractions of 0, 5 µs, 123.4 ms, 999 999 999 ns and
  a leap day), and `%Y-%m-%dT%H:%M:%S%:z` in three zones.
- sqlx's binary encoding of `timestamp` and `timestamptz` from chrono and from time, and jiff-sqlx's algorithm as read
  from its source. In the round trip, chrono and time binds were stored and decoded identically.
- Month arithmetic: chrono and jiff both clamp to the month's end (2024-02-29 + 12 months is 2025-02-28).
- Truncation of negative and fractional durations to seconds, minutes and days.
- jiff deserializes every string chrono's serde wrote.
- All 419 PHP time zone names resolve in both databases. Gap and fold resolution is identical for America/New_York,
  Europe/Berlin and Australia/Lord_Howe (a 30-minute shift).

Different, and each must be handled (see decision 6):

| Area | chrono | jiff |
| --- | --- | --- |
| `Display` of `NaiveDateTime` / `civil::DateTime` | `2026-12-03 09:05:07` | `2026-12-03T09:05:07` |
| `Display` of `DateTime<Utc>` / `Timestamp` | `2026-12-03 09:05:07 UTC` | `2026-12-03T09:05:07Z` |
| serde and `to_rfc3339()` with a fraction | 3, 6 or 9 digits: `.123400Z`, `.120Z` | trailing zeros cut: `.1234Z`, `.12Z` |
| `%.f` when formatting (not used for output today) | 3, 6 or 9 digits | trailing zeros cut |
| Rounding to seconds | `trunc_subsecs(0)` truncates | `round(Unit::Second)` rounds to nearest (`HalfExpand`); `RoundMode::Trunc` truncates |
| RFC 3339 parse | rejects `T10:07Z`, `+0000`, `+00`, `20261203T100700Z`, `...[Asia/Kolkata]` | accepts them |
| RFC 3339 parse, 10+ fraction digits | accepts and truncates | error |
| RFC 3339 parse, second 60 | keeps a leap second | clamps to :59 |
| `%z` when parsing `+01:00` | accepts | error (needs `%:z`) |
| RFC 2822 with zone `UTC` | error | accepts |
| tzdata | 2025b | 2026f |
| 2026 offsets | | differ in Africa/Casablanca, Africa/El_Aaiun, America/Edmonton, America/Havana, America/Inuvik, America/Vancouver, America/Winnipeg |
| DST flag | | differs in Africa/Casablanca, Africa/El_Aaiun, America/Havana, Europe/Dublin; the Dublin fold of 2026-10-25 01:30 has the same two instants with the flags swapped |

The round trip also showed that PostgreSQL rounds a sub-second value bound to a `timestamp(0)` column to the nearest
second (`00:00:00.999999999` is stored as `00:00:01`) for chrono and time alike. Laravel writes `Y-m-d H:i:s`, which
truncates. Three helpers truncate before binding (`AppState::now`, `coolify_jobs::now`, `applications/snapshot.rs`).
36 other `Utc::now().naive_utc()` calls in source code (and 9 in tests) do not, so where such a value reaches a
`timestamp(0)` column it is rounded. This is existing behaviour. The migration keeps it, and a separate change fixes it
(step 5).

## Decision

### 1. jiff, not time

coolify-rs moves to **jiff 1.x**. Reasons, in order of weight:

1. **Time zones.** The cron port needs IANA zones, offsets, DST flags and gap and fold detection. jiff has all of
   them. time has no zone database, so choosing it would still need a second crate in chrono-tz's place, and that
   crate would need the same review.
2. **Formats.** jiff's strtime reproduced all 21 production format strings byte for byte. time's strftime cannot
   express the 13 Carbon JSON sites (`%.6f`) or `%:z`. Those would need hand-built format descriptions, each a new
   chance to change bytes.
3. **One crate.** jiff covers instants, civil times, zones, formats, RFC 2822 and serde, as chrono and chrono-tz did
   together.
4. **Maintenance and MSRV.** jiff reached 1.0 on 2026-11-15, and jiff-tzdb follows tzdata releases. jiff (1.85) and
   jiff-sqlx (1.94) are well below MSRV 1.100.

time's one advantage is native sqlx support. jiff-sqlx covers that gap, and decision 2 keeps that dependency in a
single module.

### 2. PostgreSQL through jiff-sqlx, behind our own types

sqlx does not support jiff. coolify-rs uses **jiff-sqlx 1.x** with its `postgres` feature, but only inside the date
crate of decision 3. The types there implement sqlx's `Type`, `Encode`, `Decode` and `PgHasArrayType` by delegating to
jiff-sqlx's wrappers. The 363 bind sites and the `FromRow` structs therefore keep binding and decoding our types
directly, with no `.to_sqlx()` at each call.

If jiff-sqlx falls behind a future sqlx major, the same four impls can be written in the date crate. The format is
fixed: `i64` microseconds since 2000-01-01, truncated toward zero, and `i32` days for DATE. The byte tests of the
migration plan already pin it.

### 3. One crate owns dates: `coolify-datetime`

A new crate, `crates/coolify-datetime`, depends on jiff (`default-features = false`, features `std`, `serde`,
`tzdb-bundle-always`) and optionally on jiff-sqlx and sqlx (feature `postgres`). It depends on nothing else in the
workspace, so `coolify-port` and the database host agent can use it without pulling in application crates (ADR 0001).
Every other crate uses dates only through it. Its contents (names are provisional):

- **Types.** `DbDateTime` is a `timestamp(0) without time zone` value: a UTC wall-clock time as Laravel stores it.
  `Instant` is a point in time (`timestamptz`, Unix seconds, RFC 3339 with an offset). `DbDate` is a `date`. `Zone`
  is a time zone from the bundled database. They wrap jiff types and expose a small method set taken from the
  inventory: clock, Unix seconds, components, integer arithmetic (`add_days`, `add_minutes`, `seconds_since`, months
  with chrono's clamping), comparisons, and truncation to whole seconds.
- **No implicit text.** The types implement neither `Display` nor `Deref`, and serde only where a format is chosen on
  purpose: `Instant` serializes in chrono's form (RFC 3339, `Z`, and 0, 3, 6 or 9 fraction digits), and `DbDate`
  as `Y-m-d`. Text comes only from named functions, one per upstream or protocol format, named after the PHP format
  it reproduces (for example `laravel_db` for `Y-m-d H:i:s`, `carbon_json` for `Y-m-d\TH:i:s.u\Z`, `iso8601` for
  `Y-m-d\TH:i:sP`, `amz_date`, `x509_time`). A call site that relied on `Display` or default serde no longer
  compiles until someone picks the format that reproduces today's bytes.
- **Parsers** keep chrono's acceptance: a strict RFC 3339 shape check in front of jiff's parser, `%z` that also takes
  `+hh:mm`, RFC 2822 that rejects the `UTC` zone name, and the `%.f` fallback chains as named functions.
- **Zones.** `Zone::get` reads the crate's own `TimeZoneDatabase::bundled()`, never `jiff::tz::db()`. Feature
  unification can turn on `tzdb-zoneinfo` (it is in jiff's defaults), and then the global database would read the
  host's `/usr/share/zoneinfo`. The runtime image (`debian:bookworm-slim`) does not install `tzdata` itself, and
  results must not depend on the host. `Zone` exposes the offset and DST flag at an instant and the
  single, fold or gap reading of a local time. The PHP rules stay in `coolify_compat::cron_expression`.
- **Enforcement.** `clippy.toml` gets `disallowed-types` for the jiff and chrono types with `allow-invalid = true`,
  because not every crate depends on them. `coolify-datetime` allows them.

### 4. The migration changes no bytes, except time zone data

The only intended visible change is the tzdata version (decision 5). Every other difference in the spike's table is
neutralized by decision 3's types, formats and parsers, and pinned by tests.

### 5. Time zone data: bundled, versioned, compared with PHP

The tz database ships inside the binary as jiff-tzdb. Updating tzdata is a `Cargo.lock` change that a reviewer sees,
and release notes name the tzdata version. `docs/KNOWN_LIMITATIONS.md` already says "Time zones use chrono-tz data,
not PHP's"; it will name jiff-tzdb's version instead.

Step 0 of the migration records PHP's `timezone_version_get()` and its offsets and DST flags for the zones the spike
found different. The DST flag matters because the cron port picks a side of a repeated hour by it. Europe/Dublin and
the Morocco zones are where the IANA main data and the rearguard data that jiff-tzdb uses disagree. If PHP's flags
differ from jiff-tzdb's there, `Zone` reports PHP's flag for those zones from a small table built from step 0's
fixtures, so the cron port's fold resolution matches PHP. New York, Berlin and Lord Howe already resolved identically.

### 6. How each chrono and jiff difference is handled

| Difference | Handling |
| --- | --- |
| `Display` of civil times and instants | Types have no `Display`; named formats only |
| serde and `to_rfc3339` fraction digits | `Instant`'s serde and the replacement for `to_rfc3339()` write 0, 3, 6 or 9 digits, as chrono does |
| `%.f` output | not offered; the formats in use have fixed widths (`%.6f`) |
| Rounding | `truncate_to_second` uses `RoundMode::Trunc`; default rounding is not offered |
| RFC 3339 leniency, 10+ digits, second 60 | strict parser with chrono's acceptance matrix as tests |
| `%z` with a colon | parser tries `%z`, then `%:z` |
| RFC 2822 `UTC` | parser rejects it, as chrono does |
| tzdata and DST flag flavour | decision 5 |

## Migration plan

Each step is one or more reviewable commits. `./scripts/test.sh` passes after every commit. A step that needs to change
an existing test's expectation has found a behaviour change and stops.

**Step 0: observe upstream (no code).** On the reference instance (`scripts/reference-up.sh`), record PHP's
`timezone_version_get()`. Record offsets and `date('I')` for every zone the spike found different, at the spike's
2026 instants. Record PHP's choice at the Dublin and New York folds and gaps, and Carbon's output for each named
format at fixed instants, including fractions. Save them as fixtures under `compat/` with the script that produced
them, and fix decision 5's DST rule.

**Step 1: `coolify-datetime` on chrono, with contract tests.** Add the crate with the types, formats, parsers and
sqlx impls of decision 3, still implemented with chrono and chrono-tz. No call site changes. Add the tests listed below.
They describe today's behaviour and must pass now.

**Step 2: move call sites, one crate per commit**, in dependency order:

1. `coolify-compat` (cron port, `Zone`)
2. `coolify-db`
3. `coolify-plugins` and `coolify-dbhost-control`
4. `coolify-dbhost` and `apps/coolify-dbhost`
5. `coolify-jobs`, in two or three commits (image scanning, server operations, the rest)
6. `coolify-api`, in two commits
7. `apps/coolify-rs` and `coolify-port`

Each commit removes `chrono` and `chrono-tz` from that crate's `Cargo.toml`, so the compiler proves the crate is done.
Existing tests stay unchanged. Where a call site used `Display` or default serde, it now uses the named format that
reproduces today's bytes. The `clippy.toml` entries arrive with the first commit.

**Step 3: swap the inside to jiff.** One commit touching only `crates/coolify-datetime`, `Cargo.toml` and `Cargo.lock`:
jiff 1.x and jiff-sqlx 1.x replace chrono, chrono-tz and sqlx's `chrono` feature inside the crate. Every step 1 test
passes unchanged, except the tzdata fixtures that step 0 decided. Committed fixtures and expected files must show no
diff: `git diff --stat -- '*fixtures*' '*expected*'` is empty.

**Step 4: remove chrono.** Drop `chrono` and `chrono-tz` from `[workspace.dependencies]` and `"chrono"` from sqlx's
features. Then check:

- `cargo tree -i chrono --target all --all-features` finds no package;
- `Cargo.lock` has no `chrono` or `chrono-tz` entry;
- `cargo audit` no longer reports RUSTSEC-2026-0543 or RUSTSEC-2026-0555.

Update ADR 0001's dependency list, the time zone line of `docs/KNOWN_LIMITATIONS.md`, `docs/PROJECT_STATE.md`, and
the release notes (with the tzdata version).

**Step 5: follow-ups, separate from the migration.** Each needs upstream evidence before it changes behaviour.

- Untruncated `Utc::now().naive_utc()` values bound to `timestamp(0)` columns are rounded by PostgreSQL, where
  Laravel truncates.
- `Months::new(12)` in `server_transfer/importer.rs` clamps 29 February. Carbon's add methods overflow by default.
  Whether upstream's code path does needs checking.
- A policy for following tzdata releases.

### Tests that prove formats did not change

Written in step 1 against chrono, run unchanged after step 3 against jiff:

1. **Format contract tests** (`coolify-datetime/tests/formats.rs`): each named format at fixed instants with fractions
   of 0, 5 µs, 120 ms, 123.4 ms and 999 999 999 ns, on a leap day and before 2000. Expected values are upstream's
   exact bytes from step 0 (Carbon or PHP `date()` output), and the protocol's bytes for SigV4 and X.509.
2. **Parser acceptance matrix**: the spike's 19 RFC 3339 inputs, the strptime inputs per format (including
   `.1234567891`, `+01:00`, a missing seconds field, trailing text) and the RFC 2822 inputs (`GMT`, `+0000`, a wrong
   weekday, `UTC`), each pinned to chrono's result.
3. **serde**: `Instant` and `DbDate` output bytes, and reading of every form chrono wrote. These protect the database
   host agent's files and RPC across versions, and `index.json`.
4. **PostgreSQL bytes**: `Encode` into a `PgArgumentBuffer`, compared with fixed byte arrays for TIMESTAMP,
   TIMESTAMPTZ and DATE. Plus a round trip on the dev database (`COOLIFY_RS_TEST_DATABASE_URL`) that pins
   `timestamp(0)` rounding, `timestamptz` microseconds, and decoding of both formats.
5. **Time zones**: offsets and DST flags of all 419 PHP zones at fixed instants against step 0's fixtures, the gap and
   fold cases (New York, Berlin, Dublin, Lord Howe), and the existing `cron_expression` and `scheduler` tests.
6. **Existing suites**: the crates' contract tests with upstream bytes, and `compat/diff/differential.py` against the
   reference instance for the endpoints and pages that show dates. Run them after steps 2 and 3.

## Consequences

- One crate owns every date type and format. A reviewer of a date change reads one module and its tests.
- Formats become names in code review: `laravel_db(now)` instead of `now.format("%Y-%m-%d %H:%M:%S")`.
- The migration is large but mostly mechanical. The large commits (step 2) still run on chrono, so a byte change
  there is a wrong format choice at a call site, which the existing tests and the step 1 tests catch. The commit that
  changes the library (step 3) is small and covered by the step 1 tests.
- A tzdata update changes cron behaviour for users in the affected zones. It is visible in `Cargo.lock` and named in
  release notes.
- coolify-rs depends on jiff-sqlx following sqlx majors. Decision 2 keeps the fallback small.

## Rejected

- **time.** No time zone database, so a second crate would replace chrono-tz. Its strftime has no fractional seconds
  or `%:z`. Native sqlx support does not outweigh these.
- **Staying on chrono and ignoring the advisories.** Neither crate has a patched version, and no one maintains them.
  Every timestamp coolify-rs writes would depend on code nobody fixes.
- **Replacing chrono types with jiff types at each call site.** It compiles where bytes change silently (`Display`,
  serde fraction digits, default rounding), and the 363 bind sites would each need `.to_sqlx()`.
- **The system time zone database** (jiff's default on Unix). Results would depend on the host and image, and the
  runtime image does not install `tzdata` itself.

## Open questions

1. PHP's tzdata version and DST flag rule in the reference image (step 0).
2. Whether coolify-rs's own JSON (database hosts, plugin registry) should keep chrono's fraction digits forever, or
   change once, deliberately, in a later release. This draft keeps them.
3. Whether to watch sqlx's plans to support jiff directly. jiff-sqlx's docs say upstreaming it into sqlx "may be
   prudent". sqlx's FAQ prefers crates with a stable API, which jiff now has as of 1.0.
