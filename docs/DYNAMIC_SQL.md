# Dynamic SQL

sqlx 0.9 takes a `&'static str` as SQL text. A statement built at run time has to be wrapped in
`sqlx::AssertSqlSafe(..)`, so `rg -n AssertSqlSafe crates apps` lists every such statement. This page records the
audit of all of them: where each piece of the SQL text comes from, and why no untrusted input reaches it.

Untrusted input means:

- request data;
- values that users wrote to the database;
- plugin output and the output of managed servers;
- upstream or downloaded content (service templates, server-transfer bundles);
- environment variables and files read at run time.

Values are bound with `.bind(..)` and never become SQL text.

The audit was done on 2026-12-03, on the working tree of the sqlx 0.9 upgrade, and covered the 389 sites there. The
1.0.0 schema reset then removed three, all class (a): the two of the bootstrap steps and a baseline loader of the
`testing` module. That leaves 386. Dropping support for databases older than Coolify 4.7.9 (2026-12-04) removed ten
more: four class (a) fragments chosen by schema flags and six class (a) + (b) worker-host columns, which are now
literal SQL. The same pass added three sites written since the audit, all class (a): two task-list queries of
`coolify-dbhost-control/src/records.rs` and a test helper of `ui_resource_placement.rs`. That leaves 379. Line numbers
in the table at the end are from the current tree.

## Classes

| Class | The dynamic parts of the SQL text are |
| --- | --- |
| (a) | Literals and code-owned constants only: string literals, `const` lists, `match` arms that return literals (allowlists), fixed `$1` placeholders. A request or database value may choose an arm; it never supplies text. |
| (b) | Generated placeholders only (`$3, $4, …`, counted from a list) whose values are bound. |
| (c) | Anything else. |

## Result

No site lets untrusted input into the SQL text. Every site is (a) or (a) with (b); none is (c).

| Crate | Production sites | Test sites | (a) | (a) + (b) | (c) |
| --- | --- | --- | --- | --- | --- |
| `coolify-db` | 264 | 9 | 250 | 23 | 0 |
| `coolify-api` | 67 | 5 | 71 | 1 | 0 |
| `coolify-jobs` | 10 | 10 | 20 | 0 | 0 |
| `coolify-dbhost-control` | 10 | 0 | 10 | 0 | 0 |
| `coolify-plugins` | 3 | 0 | 3 | 0 | 0 |
| `coolify-rs` | 0 | 1 | 1 | 0 | 0 |
| **Total** | **354** | **25** | **355** | **24** | **0** |

Test sites are files under `tests/` and `coolify-db`'s `testing` module. Values written in a test's own code count as
code-owned literals.

### Fixed

The audit found 10 sites in class (c). Each put an integer or a uuid into the SQL text. None of them could inject SQL,
but each put a value that was not code-owned into the text. They now bind it:

- **`coolify-db/src/shared_variables.rs`**, `list`, `find` and `key_exists` (`listEnvs`, `findEnvInScope`,
  `keyExistsInScope`):
  - Before, they formatted the scope's project, environment or server id into the text. These are primary keys looked
    up from a request uuid.
  - They are now fixed statements with the three owner ids bound, so they no longer need `AssertSqlSafe`. A NULL id
    leaves its column unfiltered (`$3::bigint IS NULL OR project_id = $3`). The exact check uses
    `IS NOT DISTINCT FROM`.
  - `crates/coolify-db/tests/shared_variables.rs` pins the rows returned for each scope, including a project variable
    that also has an environment. It also shows that hostile keys match only themselves:
    `x' OR '1'='1`, and a stored key `';DROP TABLE shared_environment_variables;--`.
- **Seven test sites** in `coolify-api/tests`. They formatted a uuid from an API response, or an id from the test
  database, into the text:
  - `servers.rs`: `scalar_i64`, the server id and its queries.
  - `ui_pages.rs`: `exec`.
  - `api_integrations.rs`: `set_member_access`.
  - `access_grants.rs`: `exec`.
  - `ui_private_keys.rs`: the key-usage seed.

  They now bind the value. Where the text no longer varies, they pass a `&'static str`.

### Hardened

These sites were already (a). The changes keep them safe even if a later caller passes something unexpected:

- **`git_sources::source_row` and `store_oauth_tokens`** took the table name as `&str` and checked it only with a
  `debug_assert!`. They now map it through `source_table()`, which returns one of `github_apps`, `gitlab_apps` and
  `gitea_apps` and refuses anything else, in release builds too.
- **Column names read from the catalog** (`information_schema.columns`) are quoted with `schema::quote_ident`. It
  writes `"name"` and doubles an embedded `"`. These names are decided by the schema's DDL, not by users. For every
  real column the SQL is byte-identical. The sites:
  - the `server_settings` subquery in `servers.rs`;
  - `replicate` in `application_ops.rs`;
  - the `replicate_*` functions in `database_parts.rs`;
  - `insert` and `update` in the server-transfer importer. `insert` keeps only the bundle keys that are columns of
    its table.

## Why the pieces are safe

The rules a new `AssertSqlSafe` site must keep, and the evidence for the current ones:

- **Table and column names chosen at run time go through a `match` that returns literals.** Examples are
  `databases::Kind::table()`, `services::SubKind::table()`, `image_scans::resource_table()`, `Provider::table()` in
  `ui_sources.rs`, and `Family::table()` in `ui_storages.rs`. A morph class, source type or request parameter only
  picks the arm, and a value that matches no arm returns early or is an error.
- **Sort and filter parameters go through allowlists.** `?sort` reaches `ORDER BY` only through `execution_sort`
  (`ui_volume_backups.rs`) and `history_sort` (`ui_database_backups.rs`), which have unit tests. Filters only switch
  literal fragments on or off (`resource_envs.rs`, `team_pages.rs`, `audit.rs`).
- **Column-name lists.** Many write helpers take `&[(&'static str, ColumnValue)]`, write the names into the text
  with `servers::set_clause`, and bind the values with `bind_all`. Every caller in `coolify-api` and `coolify-jobs`
  passes literals or constant lists (`FILL_TEXT`, `SETTING_FIELDS`, `SERVER_SETTING_FILLABLE`, `BACKUP_FIELDS`, the
  notification `fillable` lists, and others). Two helpers also check the names at run time:
  - `image_scans::check_scan_columns`, against `WRITABLE_SCAN_COLUMNS`;
  - `canvas::update_subscription`, which accepts only `[a-z_]`.
- **`&'static str` alone is not proof.** Two places leak memory into `&'static` data:
  - the service-template bundle, downloaded content (`coolify-jobs/src/services/templates.rs`);
  - validation messages (`coolify-api/src/ui_databases.rs`).

  Neither reaches SQL text. The templates feed only names, logos, slogans and documentation links.
- **Helpers that take SQL text or a table name** (`impl sqlx::SqlSafeStr`, `sql: &str`, `table: &str`) have only
  callers that pass literals or SQL built from the pieces above. They include:
  - `ui_servers::json_rows`;
  - `ui_layout::rows` and `queue_rows`;
  - `canvas::rows`;
  - `instance_jobs::ids` and `delete_by_id`;
  - `checklist::query_rows`;
  - `Exporter::rows`;
  - `image_scans::owner_select`;
  - `resource_ops`, whose table comes from `ui_shared::Res.table`.

  A new caller must keep that.
- **Schema dumps.** `bootstrap.rs` and the `testing` module run the upstream schema dumps compiled in with
  `include_str!` from `compat/baseline/`. Nothing is read from disk at run time.
- **Integers in the text** are placeholder counters, and one `LIMIT` that is the constant 20 minus the number of
  rows already found (`ui_private_key.rs`).

## Sites

`(a)` and `(a) + (b)` list line numbers as of the audit.

| File | (a) | (a) + (b) | What goes into the SQL text |
| --- | --- | --- | --- |
| `apps/coolify-rs/tests/check_portable.rs` | 51 | - | Test: a constant INSERT prefix and literal rows. |
| `crates/coolify-api/src/resource_team.rs` | 68, 76 | - | Table names from `resource_of()` match arms; a literal `if` for the live-row filter. |
| `crates/coolify-api/src/routes/git_apps.rs` | 157, 183 | - | Table name parameter; every caller passes `github_apps`, `gitlab_apps` or `gitea_apps`. |
| `crates/coolify-api/src/routes/gitea_apps.rs` | 74 | - | `&'static str` table; both callers pass `gitea_apps`. |
| `crates/coolify-api/src/routes/server_transfer.rs` | 264 | - | Closure called only with `github_apps` and `gitlab_apps`. |
| `crates/coolify-api/src/server_transfer/checklist.rs` | 50 | - | `query_rows(sql)`: callers pass constants, literals, or `format!` of literals. |
| `crates/coolify-api/src/server_transfer/exporter.rs` | 218 | - | `rows`/`one(sql)`: callers build the SQL from literals and code-owned table names. |
| `crates/coolify-api/src/server_transfer/importer.rs` | 427, 524, 551, 907, 1130, 1939, 2344, 2581, 2615, 3944, 3962, 3981, 4045 | - | Tables from literals or `DATABASE_MODELS`. `insert` keeps only bundle keys that are columns of the table (catalog) and quotes them with `quote_ident`; `update` keys are literals or `SERVER_SETTING_FILLABLE`. Bundle values are bound. |
| `crates/coolify-api/src/server_transfer/migrator.rs` | 284, 295, 304, 340, 397 | - | Fixed lists of tables and morph classes; a literal server filter. |
| `crates/coolify-api/src/ui_api_tokens.rs` | 173, 190, 286, 806 | - | Column lists and fragments chosen by schema flags or a request boolean; `RESOURCE_TABLES` constant. |
| `crates/coolify-api/src/ui_applications/private_git.rs` | 85, 106 | - | `Provider::table()` / `usable()` match arms. |
| `crates/coolify-api/src/ui_applications/source.rs` | 44, 136, 498 | - | Table from a match on the morph class (literal arms) or a fixed list. |
| `crates/coolify-api/src/ui_boarding.rs` | 263 | - | Closure column: `is_reachable` or `is_usable`. |
| `crates/coolify-api/src/ui_database_backups.rs` | 667 | - | `?sort` goes through the `history_sort` allowlist; `history_order` builds from its literals. |
| `crates/coolify-api/src/ui_layout.rs` | 44, 90, 409 | - | `notification_settings::ALL` statics; `rows(sql: impl SqlSafeStr)` and `queue_rows(sql)` callers pass literals or a fixed (table, subtype) list. |
| `crates/coolify-api/src/ui_private_key.rs` | 127, 144, 165 | - | `USAGE_TYPES` constant; `LIMIT` is the constant 20 minus the rows already found. |
| `crates/coolify-api/src/ui_settings.rs` | 930, 1038 | - | `s3_only_sql`: a literal chosen by a schema flag. |
| `crates/coolify-api/src/ui_shared/dns.rs` | 396, 709 | - | `DomainRow.table`, set only to `applications` or `service_applications`. |
| `crates/coolify-api/src/ui_sources.rs` | 221, 395, 618, 1161 | - | `Provider::table()` and the organization and secret columns: match arms. |
| `crates/coolify-api/src/ui_storages.rs` | 1159, 1229, 1259, 1278, 1382, 1420, 1429, 1443, 1460, 1550 | - | `Family::table()` / `pivot()` and `class_table()`: match arms; a database type that matches no arm returns early. |
| `crates/coolify-api/src/ui_team_access.rs` | 180 | - | `RESOURCE_TABLES` constant. |
| `crates/coolify-api/src/ui_volume_backups.rs` | 271, 1493, 1527, 1571 | - | `?sort` goes through the `execution_sort` allowlist; pivot names from literal callers; literal `if`s. |
| `crates/coolify-api/src/webhooks/mod.rs` | - | 196 | Literal clauses with generated `$n` placeholders, bound in order. |
| `crates/coolify-api/tests/api_integrations.rs` | 873 | - | Test: closure called with `users` or `teams`. |
| `crates/coolify-api/tests/database_hosts.rs` | 55 | - | Test: `exec(sql)` callers pass literals. |
| `crates/coolify-api/tests/servers.rs` | 409 | - | Test: a literal list of `table WHERE column` fragments; the server id is bound. |
| `crates/coolify-api/tests/ui_resource_placement.rs` | 72 | - | Test: `exec(sql)` callers pass literals. |
| `crates/coolify-api/tests/ui_stars.rs` | 98 | - | Test: `exec(sql)` callers pass literals. |
| `crates/coolify-db/src/access.rs` | 168, 298 | - | `RESOURCE_TABLES` constant. |
| `crates/coolify-db/src/application_ops.rs` | 309, 325, 347, 368, 849 | 180, 535 | `update_preview` column names from literal callers (`$n` generated); `replicate` copies catalog columns via `quote_ident`; destination tables from match arms. |
| `crates/coolify-db/src/applications.rs` | 135, 153, 161, 218, 247, 259, 513, 570, 592, 655, 1158 | 346, 378, 420, 456, 1122 | `select(filter)` with literal filters; morph constants; `create` / `update_*` column names from literal callers and constant lists through `set_clause` (`$n` generated). |
| `crates/coolify-db/src/audit.rs` | 582, 598, 631 | - | Team and sensitivity fragments from literal `if`s; sort pair and column from literal callers. |
| `crates/coolify-db/src/auth.rs` | 59, 68 | - | `token_columns`: literals chosen by schema flags. |
| `crates/coolify-db/src/auth_pages.rs` | 323, 331 | - | `OAUTH_COLUMNS` constant. |
| `crates/coolify-db/src/bootstrap.rs` | 84 | - | The upstream schema dump, compiled in with `include_str!` from `compat/baseline/`. |
| `crates/coolify-db/src/canvas.rs` | 121, 133, 233, 350, 421, 546, 573, 599, 681 | - | Fixed lists and `DATABASE_TABLES`; `rows(sql: impl SqlSafeStr)` callers pass literals; `update_subscription` refuses a name outside `[a-z_]`. |
| `crates/coolify-db/src/compose.rs` | 48, 69, 500 | 476 | `ENV_COLUMNS` constant; owner column from a match; literal column names with generated `$n`. |
| `crates/coolify-db/src/dashboard.rs` | 100 | - | `projects::RESOURCE_TABLES`; a literal filter. |
| `crates/coolify-db/src/database_pages.rs` | 64, 77 | - | `CONNECTION_SELECT` constant. |
| `crates/coolify-db/src/database_parts.rs` | 336, 420, 431, 797, 1071, 1274, 1314, 1347, 1391 | 198, 766 | Table names from literal callers, constants or `Kind::table()`; `update_row` / `create_backup` column names from literal callers (`$n` generated); `replicate_*` copy catalog columns via `quote_ident`. |
| `crates/coolify-db/src/databases.rs` | 218, 262, 385, 395, 404, 432, 449, 469, 487, 906, 920, 972, 1010, 1018, 1111, 1121 | 797, 893 | `Kind::table()` match; morph constants; literal filters; `create` / `update_if_changed` column names from code-owned lists (`$n` generated). |
| `crates/coolify-db/src/destinations.rs` | 116, 132, 147, 163, 184, 212, 226, 253, 263 | - | `Kind::table()` match; `DATABASE_TABLES` constant. |
| `crates/coolify-db/src/environment_variables.rs` | 327 | 621 | Owner column from a match; `save_dirty` column names from literal callers (`$n` generated). |
| `crates/coolify-db/src/git_sources.rs` | 101, 123, 157 | - | `source_table()` refuses any table but `github_apps`, `gitlab_apps` and `gitea_apps`; `ORDER BY key` or `id` from a boolean. |
| `crates/coolify-db/src/github_runners.rs` | 124, 143, 263, 458, 535, 545, 554, 595 | - | `EXECUTION_SCOPE` and `OCCUPYING` constants. |
| `crates/coolify-db/src/image_scans/gate.rs` | 92, 109, 147, 175, 185, 232 | - | Column and status constants. |
| `crates/coolify-db/src/image_scans/host.rs` | 44, 72 | - | `COLUMNS` constant. |
| `crates/coolify-db/src/image_scans/jobs.rs` | 93, 204 | - | `owner_select` over literal tables or `Kind::table()`; constant conditions. |
| `crates/coolify-db/src/image_scans/mod.rs` | 263, 279, 322, 366, 639, 648, 663, 679, 690, 821, 834, 853, 889, 903, 1023, 1033, 1070, 1090, 1151, 1164, 1183, 1210, 1223, 1275, 1294, 1306, 1319, 1348 | 731, 769 | Column constants; `owner_select(table)` with tables from `resource_table()` or fixed lists; written columns checked against `WRITABLE_SCAN_COLUMNS` before the SQL is built. |
| `crates/coolify-db/src/image_scans/notifications.rs` | 118, 170, 273 | - | Column constants. |
| `crates/coolify-db/src/image_scans/update.rs` | 71 | - | `sub_table()` match; an unknown morph is an error. |
| `crates/coolify-db/src/image_scans/views.rs` | 26, 54, 164 | - | `owner_select` over fixed lists or `resource_table()`; column constants. |
| `crates/coolify-db/src/instance_jobs.rs` | 244, 266, 551, 559 | - | `THROTTLE_MODELS` constant; table and column from literal callers; `ids` / `delete_by_id(sql)` callers pass literals or `Kind::table()`. |
| `crates/coolify-db/src/instance_settings.rs` | - | 60 | `set_clause` with column names from literal callers (`$n` generated). |
| `crates/coolify-db/src/managed_dns.rs` | 56, 67, 78, 192, 215, 225, 335, 442, 453, 480 | - | `ZONE_SELECT` / `RECORD_COLUMNS` constants; tables from match arms. |
| `crates/coolify-db/src/notification_settings.rs` | 252, 269, 352, 372, 389 | 310 | `Channel.table` of the six static channels; `set_clause` columns from the static `fillable` lists. |
| `crates/coolify-db/src/projects.rs` | 179, 214 | - | Literal column list; `RESOURCE_TABLES`; a literal scope filter. |
| `crates/coolify-db/src/resource_envs.rs` | 76, 99, 305, 340 | - | Literal filter fragments switched by request flags; sort from a match; owner column and table from literal callers or `SubKind::table()`. |
| `crates/coolify-db/src/resource_ops.rs` | 227, 248, 267, 460, 470, 488 | - | Table from `ui_shared::Res.table` (literals or `Kind::table()`), or literal callers. |
| `crates/coolify-db/src/scheduled_jobs.rs` | 91, 204, 220 | - | `COLUMNS` constant. |
| `crates/coolify-db/src/scheduled_tasks.rs` | 34, 46, 79, 368, 378 | - | Owner column from a match; `CONTEXT` constant. |
| `crates/coolify-db/src/server_ops.rs` | 37, 57 | 454 | Column from literal callers; `set_clause` columns from literal callers (`$n` generated). |
| `crates/coolify-db/src/servers.rs` | 53, 88, 109, 121, 132, 143, 154, 165, 185, 391, 422, 443 | 671, 725, 753 | `SETTINGS`, `DESTINATION_MATCH`, `DATABASE_TABLES` constants; catalog columns of `server_settings` via `quote_ident`; `set_clause` column names from literal callers (`$n` generated). |
| `crates/coolify-db/src/service_parts.rs` | 25, 35, 65, 75, 109 | - | `PART_TABLES` constant. |
| `crates/coolify-db/src/services.rs` | 210, 231, 246, 262, 419, 427, 445, 562, 579, 598, 619, 654, 676, 715, 763, 781, 801, 934, 946, 1503, 1539, 1566, 1574 | 375 | `select(filter)` with literal filters; `SubKind::table()`; fixed lists; `update_row` and `sub_set_json` columns from literal callers (`$n` generated). |
| `crates/coolify-db/src/stars.rs` | 88, 287 | - | `StarKind::models()` and `Kind::table()`. |
| `crates/coolify-db/src/storages.rs` | 39, 139, 152 | 131 | `StorageKind::table()`; `save_dirty` column names from literal callers (`$n` generated). |
| `crates/coolify-db/src/tag_pages.rs` | 121, 209 | - | Literal SELECTs over a fixed (table, class) list. |
| `crates/coolify-db/src/team_pages.rs` | 251, 257, 269, 405, 414, 428, 438, 447, 664, 673, 854 | - | Fixed table lists; `invitation_columns` by schema flag; team filter and sort from match arms. |
| `crates/coolify-db/src/testing.rs` | 67, 77, 92, 113 | - | Test-only (`testing` feature): random database name, `include_str!` schema dumps, seed SQL written in the tests. |
| `crates/coolify-db/src/traffic.rs` | 114, 123, 132 | - | Literal SELECTs over a fixed table list; destination constants. |
| `crates/coolify-db/src/ui_servers.rs` | 24 | - | Table parameter; the only caller iterates a literal list. |
| `crates/coolify-db/src/users.rs` | 56, 65 | - | `COLUMNS` constant. |
| `crates/coolify-db/src/volume_backups.rs` | 169, 193, 237, 285 | - | Table from a match on the morph class (unknown returns early). |
| `crates/coolify-db/tests/bootstrap.rs` | 28, 41, 51 | - | Test: random database name; literal SQL. |
| `crates/coolify-db/tests/deployments.rs` | 68 | - | Test: literal values from the test's own calls. |
| `crates/coolify-db/tests/invitation_accounts.rs` | 30 | - | Test: literal SQL. |
| `crates/coolify-dbhost-control/src/records.rs` | 90, 106, 147, 158, 181, 545, 559, 572, 611, 655 | - | `COLUMNS` / `HOST_COLUMNS` constants; the `WHERE` constant of the task list. |
| `crates/coolify-jobs/src/first_run.rs` | 53, 92 | - | Literal tables; `NOTIFICATION_TABLES` constant. |
| `crates/coolify-jobs/src/notifications/lookup.rs` | 162 | - | Callers pass `github_apps` or `gitlab_apps`. |
| `crates/coolify-jobs/src/notifications/resource_stopped.rs` | 158, 191, 223 | - | `shape(morph)` match arms; literal parent tables. |
| `crates/coolify-jobs/src/server_ops/acme.rs` | 199 | - | A literal server filter. |
| `crates/coolify-jobs/src/server_transfer.rs` | 207, 216, 245 | - | `REFERENCE_MATCH` constant. |
| `crates/coolify-jobs/tests/compose_parser.rs` | 75, 81 | - | Test: literal tables; column names from checked-in fixtures, kept only if they are catalog columns. |
| `crates/coolify-jobs/tests/instance_jobs.rs` | 160, 276, 315 | - | Test: literal SQL and literal integers. |
| `crates/coolify-jobs/tests/scheduler.rs` | 65 | - | Test: constants and literals. |
| `crates/coolify-jobs/tests/service_parser.rs` | 57, 65, 95, 180 | - | Test: literal tables; column names from checked-in fixtures. |
| `crates/coolify-plugins/src/portable.rs` | 57 | - | `CLOSED_COLUMNS` constant (`applications.build_pack`); not plugin data. |
| `crates/coolify-plugins/src/store.rs` | 125, 134 | - | `COLUMNS` constant. |
