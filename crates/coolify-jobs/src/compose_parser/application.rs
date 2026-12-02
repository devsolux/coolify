//! `applicationParser(Application $resource, int $pull_request_id, ?int $preview_id, ?string $commit)`
//! (bootstrap/helpers/parsers.php): parses `docker_compose_raw`, writes the environment variables,
//! storages and domains it derives, saves `docker_compose` and returns the compose structure.
//!
//! Production deployments and previews.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use chrono::NaiveDateTime;
use coolify_compat::Encrypter;
use coolify_compat::yaml::{Key, PhpValue};
use coolify_db::Db;
use coolify_db::applications::{self as apps, ApplicationRow};
use coolify_db::compose::{self as store, ApplicationComposeUpdate, EnvRow, EnvUpdate, NewEnv};
use serde_json::Value;

use super::ParsedCompose;
use super::domains::{self, UrlBase};
use super::env;
use super::labels::{self, ProxyLabelArgs};
use super::php::{self, Arr, SpatieUrl};
use super::service;
use super::validate;
use super::volumes;
use crate::Jobs;

const MORPH: &str = apps::MORPH;
const RESTART_MODE: &str = "unless-stopped";

/// `ValidationPatterns::ENVIRONMENT_VARIABLE_KEY_PATTERN`.
static ENV_KEY: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"\A[A-Za-z_][A-Za-z0-9_.]*\z").unwrap_or_else(|_| unreachable!())
});
static SHARED_REFERENCE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?s)^\{\{\s*(?:team|project|environment|server)\..*\}\}$")
        .unwrap_or_else(|_| unreachable!())
});
static MAGIC_REFERENCE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"\$(\{?([a-zA-Z_\x{80}-\x{10FFFF}][a-zA-Z0-9_\x{80}-\x{10FFFF}]*)\}?)")
        .unwrap_or_else(|_| unreachable!())
});
/// `SHARED_VARIABLE_REFERENCE_PATTERN` (v4.7.9).
use crate::databases::env::REFERENCE as SHARED_PLACEHOLDER;
static LONG_BIND_DEFAULT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^\$\{([A-Za-z_][A-Za-z0-9_]*):-[^}]*\}\n?\z")
        .unwrap_or_else(|_| unreachable!())
});

/// The compose columns of the application as the model holds them in memory.
#[derive(Debug, Clone, PartialEq)]
struct Attrs {
    fqdn: Option<String>,
    domain_port_overrides: Option<PhpValue>,
    noindex_domains: Option<PhpValue>,
    docker_compose_domains: Option<String>,
    docker_compose: Option<String>,
    docker_compose_raw: Option<String>,
}

/// The server the application deploys to, as the parser reads it.
struct ServerInfo {
    id: i64,
    ip: String,
    settings: Value,
    proxy: Value,
    url_base: UrlBase,
}

impl ServerInfo {
    fn proxy_type(&self) -> Option<&str> {
        self.proxy.get("type").and_then(Value::as_str)
    }
    fn setting_bool(&self, key: &str) -> bool {
        self.settings
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
    /// `Server::traefikCertificateResolver($resourceResolver)`.
    fn certificate_resolver(&self, resource: Option<&str>) -> Option<String> {
        let resolver = match resource.filter(|r| !r.trim().is_empty()) {
            Some(r) => Some(r.to_owned()),
            None => self
                .settings
                .get("traefik_certificate_resolver")
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        resolver.filter(|r| !r.trim().is_empty() && r != "none")
    }
}

/// One run of the parser: the application model as loaded (and changed in memory), its server
/// and the database.
pub struct Run<'a> {
    db: &'a Db,
    enc: &'a Encrypter,
    now: NaiveDateTime,
    version: String,
    app: ApplicationRow,
    attrs: Attrs,
    original: Attrs,
    server: ServerInfo,
    /// `$resource->environment_variables` once loaded (the relation is cached until `data_forget`).
    env_cache: Option<Vec<EnvRow>>,
    warnings: Vec<String>,
    jobs: Jobs,
    /// `$resource->usesPullRequestComposeFile` (v4.7.9): the Compose file is the one of the pull
    /// request (`ApplicationDeploymentJob::loadPullRequestComposeFile()`).
    uses_pull_request_compose_file: bool,
}

impl std::fmt::Debug for Run<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Run")
            .field("application", &self.app.uuid)
            .finish_non_exhaustive()
    }
}

/// `$resource` as `Application::composeImageOverride()` reads it: the application with the image
/// overrides that security updates stored (`docker_compose_image_overrides`), nothing else.
fn image_override_owner(app: &ApplicationRow) -> coolify_db::image_scans::ScanOwner {
    let mut record = serde_json::Map::new();
    if let Some(overrides) = app.raw.get("docker_compose_image_overrides") {
        record.insert(
            "docker_compose_image_overrides".to_owned(),
            overrides.clone(),
        );
    }
    coolify_db::image_scans::ScanOwner {
        morph: coolify_db::image_scans::APPLICATION_MORPH,
        id: app.id,
        uuid: app.uuid.clone(),
        team_id: None,
        main_server_id: None,
        service_id: None,
        record,
        settings: None,
    }
}

fn json_value_to_php(v: Option<&Value>) -> Option<PhpValue> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => php::json_decode(s),
        Some(other) => php::json_decode(&other.to_string()),
    }
}

impl<'a> Run<'a> {
    /// Loads the application, its server and the instance settings.
    pub async fn load(jobs: &'a Jobs, app_id: i64, now: NaiveDateTime) -> Result<Run<'a>, String> {
        let db = &jobs.0.db;
        let enc = jobs
            .0
            .encrypter
            .as_ref()
            .ok_or("APP_KEY is not configured.")?;
        let app = apps::find_by_id(db, app_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Application {app_id} not found."))?;
        let server_id = app
            .server_id()
            .ok_or("The application has no standalone Docker destination.")?;
        let server_row = coolify_db::servers::find_by_id(db, server_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Server not found.")?;
        let settings = server_row
            .settings
            .clone()
            .map(Value::Object)
            .unwrap_or(Value::Null);
        let ip = server_row
            .record
            .get("ip")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let proxy = match server_row.record.get("proxy") {
            Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
            Some(v) => v.clone(),
            None => Value::Null,
        };
        let instance = coolify_db::instance::deployment_settings(db)
            .await
            .map_err(|e| e.to_string())?;
        let public = instance.public_ipv4.or(instance.public_ipv6);
        let url_base = UrlBase::for_server(
            settings.get("wildcard_domain").and_then(Value::as_str),
            &ip,
            public.as_deref(),
        )
        .await;
        let attrs = Attrs {
            fqdn: app.str("fqdn").map(str::to_owned),
            domain_port_overrides: json_value_to_php(app.raw.get("domain_port_overrides")),
            noindex_domains: json_value_to_php(app.raw.get("noindex_domains")),
            docker_compose_domains: app.str("docker_compose_domains").map(str::to_owned),
            docker_compose: app.str("docker_compose").map(str::to_owned),
            docker_compose_raw: app.str("docker_compose_raw").map(str::to_owned),
        };
        Ok(Run {
            db,
            enc,
            now,
            version: jobs.version(),
            original: attrs.clone(),
            attrs,
            app,
            server: ServerInfo {
                id: server_row.id,
                ip,
                settings,
                proxy,
                url_base,
            },
            env_cache: None,
            warnings: Vec::new(),
            jobs: jobs.clone(),
            uses_pull_request_compose_file: false,
        })
    }

    /// The application row as loaded.
    pub(crate) fn app(&self) -> &ApplicationRow {
        &self.app
    }

    pub(crate) fn db(&self) -> &Db {
        self.db
    }

    pub(crate) fn encrypter(&self) -> &Encrypter {
        self.enc
    }

    pub(crate) fn docker_compose_raw(&self) -> Option<&str> {
        self.attrs.docker_compose_raw.as_deref()
    }

    pub(crate) fn set_docker_compose_raw(&mut self, raw: Option<String>) {
        self.attrs.docker_compose_raw = raw;
    }

    /// `ApplicationDeploymentJob::loadPullRequestComposeFile()` on the model of the job:
    /// `$application->docker_compose_raw = $compose; syncOriginalAttribute('docker_compose_raw');
    /// $application->usesPullRequestComposeFile = true`. A save keeps the file of the base branch.
    pub(crate) fn use_pull_request_compose_file(&mut self, compose: String) {
        self.attrs.docker_compose_raw = Some(compose.clone());
        self.original.docker_compose_raw = Some(compose);
        self.uses_pull_request_compose_file = true;
    }

    /// `$applicationVariable($attributes, $values)` of `applicationParser()` (v4.7.9): finds or
    /// adds a variable of the application. With the Compose file of a pull request (`keeps`) it
    /// only finds one.
    async fn env_application_variable(
        &mut self,
        keeps: bool,
        key: &str,
        value: Option<Option<&str>>,
        is_required: Option<bool>,
    ) -> Result<Option<EnvRow>, String> {
        if keeps {
            return store::env_first(self.db, MORPH, self.app.id, key, false)
                .await
                .map_err(Self::db_err);
        }
        self.env_first_or_create(key, value, is_required)
            .await
            .map(Some)
    }

    pub(crate) fn docker_compose_domains(&self) -> Option<&str> {
        self.attrs.docker_compose_domains.as_deref()
    }

    pub(crate) fn set_docker_compose_domains(&mut self, domains: Option<String>) {
        self.attrs.docker_compose_domains = domains;
    }

    fn uuid(&self) -> String {
        self.app.uuid.clone()
    }

    fn build_pack_is_compose(&self) -> bool {
        self.app.str("build_pack") == Some("dockercompose")
    }

    pub(crate) fn parsing_version(&self) -> i64 {
        self.app
            .str("compose_parsing_version")
            .and_then(|v| v.trim().parse().ok())
            .or_else(|| self.app.int("compose_parsing_version"))
            .unwrap_or(5)
    }

    fn setting_default(&self, key: &str, default: bool) -> bool {
        self.app
            .settings
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    fn db_err(e: coolify_db::DbError) -> String {
        e.to_string()
    }

    // --- the Application model -------------------------------------------------------------

    /// `$resource->save()`: the `saving` hook (fqdn normalization and noindex sync), then the
    /// dirty columns.
    pub(crate) async fn save(&mut self) -> Result<(), String> {
        if self.attrs.fqdn != self.original.fqdn {
            if self.attrs.fqdn.as_deref() == Some("") {
                self.attrs.fqdn = None;
            }
            if !self.build_pack_is_compose() || php::filled_str(self.attrs.fqdn.as_deref()) {
                let existing = overrides_map(self.attrs.domain_port_overrides.as_ref());
                let (fqdn, overrides) = crate::applications::domains::normalize_port_overrides(
                    self.attrs.fqdn.as_deref(),
                    &existing,
                );
                self.attrs.domain_port_overrides = overrides.map(|o| {
                    php::json_decode(&crate::applications::domains::overrides_json(
                        fqdn.as_deref(),
                        &o,
                    ))
                    .unwrap_or(PhpValue::Null)
                });
                self.attrs.fqdn = fqdn;
            }
            self.sync_noindex_domains();
        }
        let mut u = ApplicationComposeUpdate::default();
        let a = &self.attrs;
        let o = &self.original;
        if a.fqdn != o.fqdn {
            u.fqdn = Some(a.fqdn.clone());
        }
        if a.domain_port_overrides != o.domain_port_overrides {
            u.domain_port_overrides = Some(a.domain_port_overrides.as_ref().map(php::json_encode));
        }
        if a.noindex_domains != o.noindex_domains {
            u.noindex_domains = Some(a.noindex_domains.as_ref().map(php::json_encode));
        }
        if a.docker_compose_domains != o.docker_compose_domains {
            u.docker_compose_domains = Some(a.docker_compose_domains.clone());
        }
        if a.docker_compose != o.docker_compose {
            u.docker_compose = Some(a.docker_compose.clone());
        }
        if a.docker_compose_raw != o.docker_compose_raw {
            u.docker_compose_raw = Some(a.docker_compose_raw.clone());
        }
        store::application_update(self.db, self.app.id, &u, self.now)
            .await
            .map_err(Self::db_err)?;
        self.original = self.attrs.clone();
        Ok(())
    }

    /// `HasNoindexDomains::syncNoindexDomains()`.
    fn sync_noindex_domains(&mut self) {
        let Some(PhpValue::Array(current)) = self.attrs.noindex_domains.clone() else {
            return;
        };
        if current.is_empty() {
            return;
        }
        let normalize = |d: &str| {
            crate::applications::domains::without_port(
                &crate::applications::domains::normalize_url(d),
            )
        };
        let mut domains: Vec<String> =
            crate::applications::domains::domain_list(self.attrs.fqdn.as_deref());
        for (_, entry) in php::json_array(self.attrs.docker_compose_domains.as_deref()) {
            domains.extend(crate::applications::domains::domain_list(
                domains::compose_domain_entry_string(&entry).as_deref(),
            ));
        }
        let domains: Vec<String> = domains.iter().map(|d| normalize(d)).collect();
        let mut out: Vec<String> = Vec::new();
        for (_, d) in current {
            let PhpValue::Str(s) = d else { continue };
            if s.trim().is_empty() {
                continue;
            }
            let n = normalize(&s);
            if domains.contains(&n) && !out.contains(&n) {
                out.push(n);
            }
        }
        self.attrs.noindex_domains = Some(PhpValue::strings(out));
    }

    /// `$resource->noindexDomains()`.
    fn noindex_domains(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some(PhpValue::Array(items)) = &self.attrs.noindex_domains {
            for (_, d) in items {
                if let PhpValue::Str(s) = d
                    && !s.trim().is_empty()
                {
                    let n = crate::applications::domains::without_port(
                        &crate::applications::domains::normalize_url(s),
                    );
                    if !out.contains(&n) {
                        out.push(n);
                    }
                }
            }
        }
        out
    }

    // --- environment variables -------------------------------------------------------------

    fn decrypt(&self, raw: Option<&str>) -> Option<String> {
        let raw = raw.filter(|r| !r.is_empty() && *r != "0")?;
        self.enc
            .decrypt_maybe_serialized(raw)
            .ok()
            .map(|v| crate::databases::env::without_edge_whitespace(&v).to_owned())
    }

    fn encrypt(&self, value: &str) -> String {
        self.enc.encrypt_serialized(value)
    }

    fn is_shared_reference(value: Option<&str>) -> bool {
        value.is_some_and(|v| {
            !v.trim().is_empty()
                && SHARED_REFERENCE.is_match(v.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B']))
        })
    }

    /// `$resource->environment_variables()->firstOrCreate(['key' => ...], $values)` with the
    /// model's `created` hook (the preview copy). `value`: `None` when not given, `Some(None)`
    /// for null.
    async fn env_first_or_create(
        &mut self,
        key: &str,
        value: Option<Option<&str>>,
        is_required: Option<bool>,
    ) -> Result<EnvRow, String> {
        if let Some(row) = store::env_first(self.db, MORPH, self.app.id, key, false)
            .await
            .map_err(Self::db_err)?
        {
            return Ok(row);
        }
        self.env_create(key, value.flatten(), is_required).await
    }

    async fn env_create(
        &mut self,
        key: &str,
        value: Option<&str>,
        is_required: Option<bool>,
    ) -> Result<EnvRow, String> {
        self.env_create_as(key, value, is_required, false).await
    }

    /// `EnvironmentVariable::create([...])` of a production (`is_preview` false) or preview
    /// variable, with the model's `created` hook.
    async fn env_create_as(
        &mut self,
        key: &str,
        value: Option<&str>,
        is_required: Option<bool>,
        is_preview: bool,
    ) -> Result<EnvRow, String> {
        let key = key.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B']);
        if !ENV_KEY.is_match(key) {
            return Err("The key must start with a letter or underscore and may only contain letters, numbers, underscores, and dots.".into());
        }
        let trimmed = value.map(|v| {
            v.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
                .to_owned()
        });
        let new = NewEnv {
            key: key.to_owned(),
            value_encrypted: trimmed.as_deref().map(|v| self.encrypt(v)),
            is_preview,
            is_required: is_required.unwrap_or(false),
            is_multiline: false,
            is_literal: false,
            is_shown_once: false,
            is_shared: Self::is_shared_reference(trimmed.as_deref()),
            comment: None,
        };
        let id = store::env_insert(self.db, MORPH, self.app.id, &new, &self.version, self.now)
            .await
            .map_err(Self::db_err)?;
        // The `created` hook: a production variable gets a preview copy unless one exists. A
        // compose preview generates its own magic secrets on the first pull request parse.
        if !is_preview
            && store::env_first(self.db, MORPH, self.app.id, key, true)
                .await
                .map_err(Self::db_err)?
                .is_none()
            && !(self.build_pack_is_compose()
                && coolify_db::environment_variables::is_generated_magic_variable(key))
        {
            let copy = NewEnv {
                is_preview: true,
                value_encrypted: trimmed.as_deref().map(|v| self.encrypt(v)),
                ..new.clone()
            };
            store::env_insert(self.db, MORPH, self.app.id, &copy, &self.version, self.now)
                .await
                .map_err(Self::db_err)?;
        }
        Ok(EnvRow {
            id,
            key: key.to_owned(),
            value_encrypted: new.value_encrypted,
            is_required: new.is_required,
            preserve_compose_null: false,
            is_preview,
            is_shared: new.is_shared,
        })
    }

    /// `$resource->environment_variables_preview()->firstOrCreate(['key' => ...], ['value' => ...,
    /// 'is_preview' => true])`: the row and its `wasRecentlyCreated`.
    async fn env_preview_first_or_create(
        &mut self,
        key: &str,
        value: Option<&str>,
    ) -> Result<(EnvRow, bool), String> {
        if let Some(row) = store::env_first(self.db, MORPH, self.app.id, key, true)
            .await
            .map_err(Self::db_err)?
        {
            return Ok((row, false));
        }
        Ok((self.env_create_as(key, value, None, true).await?, true))
    }

    /// `$resource->environment_variables()->where('key', $key)->first()?->value`.
    async fn env_production_value(&self, key: &str) -> Result<Option<String>, String> {
        Ok(store::env_first(self.db, MORPH, self.app.id, key, false)
            .await
            .map_err(Self::db_err)?
            .and_then(|r| self.decrypt(r.value_encrypted.as_deref())))
    }

    /// `$previewVariable->hasSameValueAs($resource->environment_variables()->where('key', $key)->first())`
    /// (v4.7.9): the stored values are equal, or the resolved values are, so `{{team.KEY}}` and
    /// `{{ team.KEY }}` are the same value (#12644). `preview`: the value of the preview variable.
    async fn env_has_production_value(
        &self,
        key: &str,
        preview: Option<&str>,
    ) -> Result<bool, String> {
        let Some(row) = store::env_first(self.db, MORPH, self.app.id, key, false)
            .await
            .map_err(Self::db_err)?
        else {
            return Ok(false);
        };
        let production = self.decrypt(row.value_encrypted.as_deref());
        if production.as_deref() == preview {
            return Ok(true);
        }
        // `resolveRealValue(escapeLegacyValue: false)`.
        let production = match production {
            Some(v) => Some(self.resolve_shared(&v, true).await?),
            None => None,
        };
        let preview = match preview {
            Some(v) => Some(self.resolve_shared(v, true).await?),
            None => None,
        };
        Ok(production == preview)
    }

    /// `$resource->environment_variables()->updateOrCreate(['key' => ...], ['value' => ..., 'is_preview' => false])`.
    async fn env_update_or_create(&mut self, key: &str, value: Option<&str>) -> Result<(), String> {
        let Some(row) = store::env_first(self.db, MORPH, self.app.id, key, false)
            .await
            .map_err(Self::db_err)?
        else {
            self.env_create(key, value, None).await?;
            return Ok(());
        };
        self.env_set_value(&row, value).await
    }

    /// `$variable->update(['value' => $value])`.
    async fn env_set_value(&mut self, row: &EnvRow, value: Option<&str>) -> Result<(), String> {
        let new = value.map(|v| {
            v.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
                .to_owned()
        });
        let old = self.decrypt_raw_exact(row.value_encrypted.as_deref());
        let mut u = EnvUpdate::default();
        if old != new {
            u.value_encrypted = Some(new.as_deref().map(|v| self.encrypt(v)));
            // `saving`: a legacy null marker ends when the value is set
            if row.preserve_compose_null && new.is_some() {
                u.preserve_compose_null = Some(false);
            }
        }
        let shared = Self::is_shared_reference(new.as_deref());
        if shared != row.is_shared {
            u.is_shared = Some(shared);
        }
        store::env_update(self.db, row.id, &u, self.now)
            .await
            .map_err(Self::db_err)
    }

    /// `syncComposeServiceUrlVariables($application, $serviceEnvKey, $url, $host)`: the stored
    /// `SERVICE_URL_`/`SERVICE_FQDN_` variables of a compose service follow its domain; port
    /// variables (`SERVICE_URL_API_8000`) get the URL or host with their port. `None` clears them.
    async fn sync_compose_service_url_variables(
        &mut self,
        service_env_key: &str,
        url: Option<&str>,
        host: Option<&str>,
    ) -> Result<(), String> {
        if let Some(url) = url {
            self.env_update_or_create(&format!("SERVICE_URL_{service_env_key}"), Some(url))
                .await?;
            self.env_update_or_create(&format!("SERVICE_FQDN_{service_env_key}"), host)
                .await?;
        }
        let pattern = regex::Regex::new(&format!(
            r"^SERVICE_(URL|FQDN)_{}(?:_(\d+))?$",
            regex::escape(service_env_key)
        ))
        .map_err(|e| e.to_string())?;
        let rows = store::env_list(self.db, MORPH, self.app.id, false)
            .await
            .map_err(Self::db_err)?;
        for row in rows {
            // `where('key', 'LIKE', "SERVICE_URL_{$key}%")->orWhere(... "SERVICE_FQDN_{$key}%")`, then the pattern.
            let Some(c) = pattern.captures(&row.key) else {
                continue;
            };
            let base = if &c[1] == "URL" { url } else { host };
            let value = match (base, c.get(2)) {
                (Some(v), Some(port)) => Some(format!("{v}:{}", port.as_str())),
                (v, _) => v.map(str::to_owned),
            };
            self.env_set_value(&row, value.as_deref()).await?;
        }
        Ok(())
    }

    /// The stored plaintext for the dirty check (`null` stays null, untrimmed casts compare
    /// the trimmed value the mutator stored).
    fn decrypt_raw_exact(&self, raw: Option<&str>) -> Option<String> {
        let raw = raw?;
        self.enc.decrypt_maybe_serialized(raw).ok()
    }

    /// `$variable->update(['is_required' => $required])`.
    async fn env_set_required(&mut self, row: &EnvRow, required: bool) -> Result<(), String> {
        let value = self.decrypt(row.value_encrypted.as_deref());
        let shared = Self::is_shared_reference(value.as_deref());
        let u = EnvUpdate {
            is_required: (row.is_required != required).then_some(required),
            is_shared: (shared != row.is_shared).then_some(shared),
            ..EnvUpdate::default()
        };
        store::env_update(self.db, row.id, &u, self.now)
            .await
            .map_err(Self::db_err)
    }

    /// `$resource->environment_variables` (loaded once, then cached).
    async fn env_relation(&mut self) -> Result<Vec<EnvRow>, String> {
        if self.env_cache.is_none() {
            self.env_cache = Some(
                store::env_list(self.db, MORPH, self.app.id, false)
                    .await
                    .map_err(Self::db_err)?,
            );
        }
        Ok(self.env_cache.clone().unwrap_or_default())
    }

    /// `resolveSharedEnvironmentVariables($value, $resource)` (`server` resolves too for
    /// `real_value`).
    async fn resolve_shared(&self, value: &str, with_server: bool) -> Result<String, String> {
        let mut value = value
            .trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
            .to_owned();
        let found: Vec<(String, String, String)> = SHARED_PLACEHOLDER
            .captures_iter(&value)
            .map(|c| (c[0].to_owned(), c[1].to_owned(), c[2].to_owned()))
            .collect();
        for (reference, kind, variable) in found {
            let id = match kind.as_str() {
                "environment" => self.app.environment.get("id").and_then(Value::as_i64),
                "project" => self.app.project.get("id").and_then(Value::as_i64),
                "team" => Some(self.app.team_id),
                "server" if with_server => Some(self.server.id),
                _ => None,
            };
            let Some(id) = id else { continue };
            let row = if kind == "server" {
                coolify_db::environment_variables::shared(
                    self.db,
                    self.app.team_id,
                    &kind,
                    &variable,
                    id,
                )
                .await
                .map_err(Self::db_err)?
                .map(|(v, _)| v)
            } else {
                store::shared_variable_value(self.db, self.app.team_id, &kind, &variable, id)
                    .await
                    .map_err(Self::db_err)?
            };
            if let Some(raw) = row {
                let plain = raw
                    .as_deref()
                    .and_then(|r| self.enc.decrypt_string(r).ok())
                    .unwrap_or_default();
                value = value.replace(&reference, &plain);
            }
        }
        Ok(value)
    }

    /// `composeVolumeSourceVariables($resource, $isPreview)` (v4.7.9): the plain values of the
    /// runtime variables, for `resolveComposeVolumeSourceVariables()`. A value with a variable or
    /// vault reference is left out, because only Docker Compose can resolve it.
    pub(crate) async fn compose_volume_source_variables(
        &self,
        is_preview: bool,
    ) -> Result<validate::VolumeVariables, String> {
        let rows =
            store::compose_volume_variable_rows(self.db, MORPH, self.app.id, is_preview, true)
                .await
                .map_err(Self::db_err)?;
        let mut out = validate::VolumeVariables::new();
        for (key, cipher) in rows {
            // `runtime_environment_variables()`: without the build-only buildpack control variables.
            let is_control = key.starts_with("NIXPACKS_") || key.starts_with("RAILPACK_");
            if is_control
                && ![
                    "NIXPACKS_PHP_ROOT_DIR",
                    "NIXPACKS_PHP_FALLBACK_PATH",
                    "NIXPACKS_SPA_OUTPUT_DIR",
                    "RAILPACK_SKIP_MIGRATIONS",
                ]
                .contains(&key.as_str())
            {
                continue;
            }
            // `real_value`.
            let value = match self.decrypt(cipher.as_deref()) {
                Some(v) => self.resolve_shared(&v, true).await?,
                None => String::new(),
            };
            if value.is_empty()
                || value.contains('$')
                || crate::integrations::secret_managers::contains_reference(Some(&value))
            {
                out.remove(&key);
                continue;
            }
            out.insert(key, value);
        }
        Ok(out)
    }

    /// `keepSavedComposeNamedVolume($volume, $uuid, $variables, $originalResource, $resource)`
    /// (v4.7.9): a short-syntax volume that v4.7.6 and older saved as a Docker volume stays that
    /// volume while its storage entry exists, also when its variable now gives a host path. So
    /// the data does not move after the upgrade.
    async fn keep_saved_compose_named_volume(
        &mut self,
        volume: &str,
        uuid: &str,
        variables: &validate::VolumeVariables,
    ) -> Result<bool, String> {
        let Some(name) = volumes::compose_short_volume_saved_name(volume, uuid) else {
            return Ok(false);
        };
        if !store::persistent_volume_exists(self.db, MORPH, self.app.id, &name)
            .await
            .map_err(Self::db_err)?
        {
            return Ok(false);
        }
        if let Some(host_path) = volumes::compose_short_volume_variable_host_path(volume, variables)
        {
            let warning = volumes::kept_named_volume_warning(&name, &host_path);
            if !self.warnings.contains(&warning) {
                self.warnings.push(warning);
            }
        }
        Ok(true)
    }

    /// `resolveComposeLongBindSource($source, $resource, $isPreview)`.
    async fn resolve_compose_long_bind_source(
        &self,
        source: &str,
        is_preview: bool,
    ) -> Result<String, String> {
        let Some(c) = LONG_BIND_DEFAULT.captures(source) else {
            return Ok(validate::resolve_compose_volume_source_default(source));
        };
        let key = c[1].to_owned();
        let row = store::env_first(self.db, MORPH, self.app.id, &key, is_preview)
            .await
            .map_err(Self::db_err)?;
        let runtime_ok = match &row {
            Some(_) => {
                let is_control = key.starts_with("NIXPACKS_") || key.starts_with("RAILPACK_");
                !is_control
                    || [
                        "NIXPACKS_PHP_ROOT_DIR",
                        "NIXPACKS_PHP_FALLBACK_PATH",
                        "NIXPACKS_SPA_OUTPUT_DIR",
                        "RAILPACK_SKIP_MIGRATIONS",
                    ]
                    .contains(&key.as_str())
            }
            None => false,
        };
        let value = match row.filter(|_| runtime_ok) {
            Some(r) => match self.decrypt(r.value_encrypted.as_deref()) {
                Some(v) => Some(self.resolve_shared(&v, true).await?),
                None => None,
            },
            None => None,
        };
        let Some(value) = value.filter(|v| !v.trim().is_empty()) else {
            return Ok(validate::resolve_compose_volume_source_default(source));
        };
        if value.contains('$') || value.contains("{{secret:") {
            return Ok(source.to_owned());
        }
        validate::validate_shell_safe_path(&value, "volume source").map_err(|e| {
            format!("Invalid Docker volume definition (array syntax): the value of {key} is not a safe path. {e}")
        })?;
        Ok(value)
    }
}

fn overrides_map(v: Option<&PhpValue>) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    if let Some(PhpValue::Array(items)) = v {
        for (k, val) in items {
            let port = match val {
                PhpValue::Int(i) => Some(*i),
                PhpValue::Str(s) => s.parse().ok(),
                _ => None,
            };
            if let Some(p) = port {
                out.insert(k.as_string(), p);
            }
        }
    }
    out
}

/// `applicationParser($resource, $pull_request_id, $preview_id, $commit)`.
#[allow(clippy::too_many_lines)]
pub(crate) async fn application_parser(
    run: &mut Run<'_>,
    pull_request_id: i64,
    commit: Option<&str>,
) -> Result<ParsedCompose, String> {
    let is_pull_request = pull_request_id != 0;
    // `$pullRequestPreview`: `$resource->previews()->find($preview_id)`, else the preview of the pull request.
    let preview = if is_pull_request {
        coolify_db::application_ops::preview(run.db, run.app.id, pull_request_id)
            .await
            .map_err(Run::db_err)?
    } else {
        None
    };
    // A public preview can run the compose file of a fork pull request. A preview from before
    // v4.5.1 keeps the production values (`keeps_production_values`, a v4.5.3 column: read from
    // the row, so it is false on an older schema).
    let keeps_production_values = preview
        .as_ref()
        .and_then(|p| p.get("keeps_production_values"))
        .is_some_and(|v| v.as_bool() == Some(true));
    let is_public_pull_request = is_pull_request
        // `$resource->settings?->hasPublicPrDeployments()` (v4.7.9): public PR deployments apply
        // only while preview deployments are on.
        && run.setting_default("is_preview_deployments_enabled", false)
        && run.setting_default("is_pr_deployments_public_enabled", false)
        && !keeps_production_values;
    // The Compose file of a pull request deploys only that preview: it reads the rows of the
    // application, but does not add or change them.
    let keeps_application_rows = is_pull_request && run.uses_pull_request_compose_file;
    run.warnings.clear();
    let uuid = run.uuid();
    let Some(compose) = run
        .attrs
        .docker_compose_raw
        .clone()
        .filter(|c| php::truthy(&PhpValue::Str(c.clone())))
    else {
        return Ok(ParsedCompose::empty());
    };
    let original_compose = compose.clone();
    let Ok(yaml) = validate::parse_docker_compose_yaml(&compose) else {
        return Ok(ParsedCompose::empty());
    };
    let services: Arr = match php::get(&yaml, "services") {
        Some(PhpValue::Array(items)) => items.clone(),
        // `services` that is not a map (for example a string): nothing to parse.
        Some(_) => return Ok(ParsedCompose::empty()),
        None => Vec::new(),
    };
    let service_names: Vec<String> = services.iter().map(|(k, _)| k.as_string()).collect();
    let mut top_volumes: Arr = php::collect(php::get(&yaml, "volumes"));
    let mut top_networks: Arr = php::collect(php::get(&yaml, "networks"));
    // `$isPullRequest && $resource->renamesPreviewComposeServices()` (v4.7.9, 4d47f03a1).
    let renames_services = is_pull_request
        && super::env::renames_preview_compose_services(
            run.parsing_version(),
            run.setting_default("connect_to_docker_network", false),
            &top_networks,
        );
    let top_configs: Arr = php::collect(php::get(&yaml, "configs"));
    let top_secrets: Arr = php::collect(php::get(&yaml, "secrets"));

    // ensureComposeNetworkNameVariables()
    let network_name_variables = if keeps_application_rows {
        Vec::new()
    } else {
        top_networks.clone()
    };
    for (_, network) in network_name_variables {
        let Some(PhpValue::Str(name)) = php::get(&network, "name") else {
            continue;
        };
        let Some((variable, default)) = validate::compose_network_name_variable(name) else {
            continue;
        };
        if super::env::is_coolify_provided_compose_variable(&variable) {
            continue;
        }
        if let Some(d) = &default
            && !validate::is_valid_docker_network(d)
        {
            continue;
        }
        run.env_first_or_create(
            &variable,
            Some(Some(default.as_deref().unwrap_or(""))),
            None,
        )
        .await?;
    }
    // v4.7.9 (a966b61c4): a volume without options ("data:") stays declared: a service from
    // `extends` can mount it as written.
    for (_, volume) in top_volumes.iter_mut() {
        if *volume == PhpValue::Null {
            *volume = PhpValue::Array(Vec::new());
        }
    }
    let base_network = if is_pull_request {
        format!("{uuid}-{pull_request_id}")
    } else {
        uuid.clone()
    };

    let mut legacy_null_variables = store::env_list(run.db, MORPH, run.app.id, false)
        .await
        .map_err(Run::db_err)?;
    if is_pull_request {
        // ->concat($legacyNullEnvironmentVariables)->unique('key'): the preview's come first.
        let mut merged = store::env_list(run.db, MORPH, run.app.id, true)
            .await
            .map_err(Run::db_err)?;
        for row in legacy_null_variables {
            if !merged.iter().any(|m| m.key == row.key) {
                merged.push(row);
            }
        }
        legacy_null_variables = merged;
    }
    let mut preview_own_volumes: Vec<String> = Vec::new();

    let mut all_magic: Arr = Vec::new();
    for (name_key, service) in &services {
        let service_name = name_key.as_string();
        validate::validate_shell_safe_path(&service_name, "service name").map_err(|e| {
            format!("Invalid Docker Compose service name: {e} Service names must not contain shell metacharacters.")
        })?;
        validate::validate_compose_service_name(&service_name)?;
        validate::validate_compose_service_scale(&service_name, service)?;

        let environment = env::convert_to_key_value_collection(&php::merge(
            &php::collect(php::get(service, "environment")),
            &php::collect(php::data_get(service, "build.args")),
        ));
        let mut magic: Vec<String> = Vec::new();
        for (key, value) in &environment {
            let key = key.as_string();
            let value = php::to_string(value);
            for c in MAGIC_REFERENCE.captures_iter(&value) {
                let m = c[2].to_owned();
                if m.starts_with("SERVICE_") && !magic.contains(&m) {
                    magic.push(m);
                }
            }
            if key.starts_with("SERVICE_FQDN_") {
                let parsed = env::parse_service_environment_variable(&key);
                let mut fqdn = run.attrs.fqdn.clone().unwrap_or_default();
                if !php::filled_str(run.attrs.fqdn.as_deref()) {
                    fqdn = run.server.url_base.generate_fqdn(
                        &uuid,
                        run.parsing_version(),
                        &run.version,
                    );
                }
                if value.starts_with('/') && value != "/" {
                    fqdn = format!("{fqdn}{value}");
                }
                let fqdn_with_port = match &parsed.port {
                    Some(p) => format!("{fqdn}:{p}"),
                    None => fqdn.clone(),
                };
                if run.attrs.fqdn.is_none() && !keeps_application_rows {
                    run.env_cache = None;
                    run.attrs.fqdn = Some(fqdn_with_port);
                    run.save().await?;
                }
                // The stored variables belong to the main application; a preview deployment gets
                // its own domains.
                if !is_pull_request {
                    let env_key = if parsed.has_port {
                        php::before_last(&key, "_")
                    } else {
                        key.clone()
                    };
                    run.env_update_or_create(&env_key, Some(&fqdn)).await?;
                }
            }
            if run.build_pack_is_compose()
                && (key.starts_with("SERVICE_FQDN_") || key.starts_with("SERVICE_URL_"))
            {
                let parsed = env::parse_service_environment_variable(&key);
                let normalized = domains::normalize_compose_service_name(&parsed.service_name);
                if let Some(original) =
                    domains::find_compose_service_name(&normalized, &service_names)
                {
                    let current = php::json_array(run.attrs.docker_compose_domains.as_deref());
                    if !keeps_application_rows
                        && !domains::has_compose_service_domain_entry(&current, &original)
                    {
                        let for_domain = parsed.service_name.replace('_', "-");
                        let mut domain_value = run
                            .server
                            .url_base
                            .generate_url(&format!("{for_domain}-{uuid}"));
                        if value.starts_with('/') && value != "/" {
                            domain_value = format!("{domain_value}{value}");
                        }
                        if let Some(p) = parsed
                            .port
                            .as_deref()
                            .filter(|p| coolify_compat::yaml::php_is_numeric(p))
                        {
                            domain_value = format!("{domain_value}:{p}");
                        }
                        let updated = domains::put_compose_service_domain(
                            &current,
                            &original,
                            Some(&domain_value),
                            &service_names,
                        );
                        run.attrs.docker_compose_domains =
                            Some(php::json_encode(&PhpValue::Array(updated)));
                        run.save().await?;
                    }
                }
            }
        }
        for m in &magic {
            php::put_str(&mut all_magic, m, PhpValue::Str(String::new()));
        }
        for key in magic {
            let command = env::parse_command_from_magic_env_variable(&key);
            if command == "FQDN" || command == "URL" {
                let parsed = env::parse_service_environment_variable(&key);
                let preserved = match (parsed.has_port, key.starts_with("SERVICE_URL_")) {
                    (true, true) => php::before_last(&php::after(&key, "SERVICE_URL_"), "_"),
                    (true, false) => php::before_last(&php::after(&key, "SERVICE_FQDN_"), "_"),
                    (false, true) => php::after(&key, "SERVICE_URL_"),
                    (false, false) => php::after(&key, "SERVICE_FQDN_"),
                };
                let original_name = parsed.service_name.replace('_', "-");
                let normalized = domains::normalize_compose_service_name(&parsed.service_name);
                let fqdn = run.server.url_base.generate_fqdn(
                    &format!("{original_name}-{uuid}"),
                    run.parsing_version(),
                    &run.version,
                );
                let url = run
                    .server
                    .url_base
                    .generate_url(&format!("{original_name}-{uuid}"));
                let fqdn_env = php::after(&fqdn, "://");
                let port = parsed
                    .port
                    .clone()
                    .filter(|p| coolify_compat::yaml::php_is_numeric(p));
                let (url_with_port, fqdn_env_with_port) = match &port {
                    Some(p) => (format!("{url}:{p}"), format!("{fqdn_env}:{p}")),
                    None => (url.clone(), fqdn_env.clone()),
                };
                // The stored variables belong to the main application; a preview deployment gets
                // its own domains.
                if !is_pull_request {
                    run.env_first_or_create(
                        &format!("SERVICE_FQDN_{preserved}"),
                        Some(Some(&fqdn_env)),
                        None,
                    )
                    .await?;
                    run.env_first_or_create(
                        &format!("SERVICE_URL_{preserved}"),
                        Some(Some(&url)),
                        None,
                    )
                    .await?;
                }
                if let (false, true, Some(p)) = (
                    is_pull_request,
                    parsed.has_port,
                    parsed
                        .port
                        .as_deref()
                        .filter(|p| php::truthy(&PhpValue::Str((*p).to_owned()))),
                ) {
                    run.env_first_or_create(
                        &format!("SERVICE_FQDN_{preserved}_{p}"),
                        Some(Some(&fqdn_env_with_port)),
                        None,
                    )
                    .await?;
                    run.env_first_or_create(
                        &format!("SERVICE_URL_{preserved}_{p}"),
                        Some(Some(&url_with_port)),
                        None,
                    )
                    .await?;
                }
                if run.build_pack_is_compose()
                    && let Some(compose_service) =
                        domains::find_compose_service_name(&normalized, &service_names)
                {
                    let current = php::json_array(run.attrs.docker_compose_domains.as_deref());
                    let domain_value = if parsed
                        .port
                        .as_deref()
                        .is_some_and(|p| php::truthy(&PhpValue::Str(p.to_owned())))
                    {
                        url_with_port.clone()
                    } else {
                        url.clone()
                    };
                    if !domains::has_compose_service_domain_entry(&current, &compose_service) {
                        let updated = domains::put_compose_service_domain(
                            &current,
                            &compose_service,
                            Some(&domain_value),
                            &service_names,
                        );
                        run.attrs.docker_compose_domains =
                            Some(php::json_encode(&PhpValue::Array(updated)));
                        run.save().await?;
                    }
                }
            } else {
                let secret = if command.starts_with("SUPABASE") {
                    match store::env_first(run.db, MORPH, run.app.id, "SERVICE_PASSWORD_JWT", false)
                        .await
                        .map_err(Run::db_err)?
                    {
                        Some(r) => run.decrypt(r.value_encrypted.as_deref()),
                        None => None,
                    }
                } else {
                    None
                };
                let value = env::generate_env_value(
                    &command,
                    secret.as_deref(),
                    run.now.and_utc().timestamp(),
                );
                if is_pull_request {
                    // A preview deployment reads its preview variables, so a pull request parse
                    // generates the value there.
                    let (preview_variable, was_recently_created) = run
                        .env_preview_first_or_create(&key, value.as_deref())
                        .await?;
                    // A public preview does not get the production secret; it gets its own value.
                    if is_public_pull_request
                        && !was_recently_created
                        && run.decrypt(preview_variable.value_encrypted.as_deref())
                            == run.env_production_value(&key).await?
                    {
                        let regenerated = env::generate_env_value(
                            &command,
                            secret.as_deref(),
                            run.now.and_utc().timestamp(),
                        );
                        run.env_set_value(&preview_variable, regenerated.as_deref())
                            .await?;
                    }
                } else {
                    run.env_first_or_create(&key, Some(value.as_deref()), None)
                        .await?;
                }
            }
        }
    }

    // `$isPullRequestMagicVariable`: a pull request parse keeps its magic variables in the preview
    // variables (see above), not in the production variables.
    let is_pull_request_magic_variable =
        |key: &str| is_pull_request && all_magic.iter().any(|(k, _)| k.as_string() == key);

    let service_name_environments = if run.build_pack_is_compose() {
        env::generate_docker_compose_service_name(
            &services,
            if renames_services { pull_request_id } else { 0 },
        )
    } else {
        Vec::new()
    };

    let image_owner = image_override_owner(&run.app);
    let mut parsed_services: Arr = Vec::new();
    // `$volumeSourceVariables ??= composeVolumeSourceVariables($resource, $isPullRequest)`.
    let mut volume_source_variables: Option<validate::VolumeVariables> = None;
    for (name_key, service_value) in &services {
        let service_name = name_key.as_string();
        let mut service = service_value.clone();
        let image = php::data_get_str(&service, "image", "");
        let restart = php::data_get_str(&service, "restart", RESTART_MODE);
        let mut logging = php::get(&service, "logging")
            .cloned()
            .unwrap_or(PhpValue::Null);
        if service::is_log_drain_enabled(&run.server.settings)
            && run.setting_default("is_log_drain_enabled", false)
        {
            logging = service::generate_log_drain_configuration(&run.server.settings);
        }
        let volumes = php::collect(php::get(&service, "volumes"));
        let networks = php::collect(php::get(&service, "networks"));
        let use_network_mode =
            php::get(&service, "network_mode").is_some_and(|v| *v != PhpValue::Null);
        let depends_on = php::collect(php::get(&service, "depends_on"));
        let mut labels: Vec<PhpValue> = php::collect(php::get(&service, "labels"))
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        let raw_labels = php::collect(php::get(&service, "labels"));
        if !raw_labels.is_empty() && php::is_associative(&raw_labels) {
            labels = raw_labels
                .iter()
                .map(|(k, v)| PhpValue::Str(format!("{}={}", k.as_string(), php::to_string(v))))
                .collect();
        }
        let ports = php::collect(php::get(&service, "ports"));
        let mut environment = env::convert_to_key_value_collection(&php::merge(
            &php::collect(php::get(&service, "environment")),
            &php::collect(php::data_get(&service, "build.args")),
        ));
        let mut coolify_environments: Arr = Vec::new();

        let base_name = container_base_name(run, pull_request_id);
        let container_name = format!("{service_name}-{base_name}");

        let mut volumes_parsed: Arr = Vec::new();
        for (index, volume) in &volumes {
            let mut volume = volume.clone();
            let kind: String;
            let mut source: String;
            let target: String;
            let mut content: Option<String> = None;
            let is_directory: bool;
            let mut mode: Option<String> = None;
            let found;
            match &volume {
                PhpValue::Str(s) => {
                    // v4.7.9: a short-syntax source resolves the variables that the application
                    // sets, unless the volume that older versions saved stays in use.
                    let volume_variables = if s.contains("${") {
                        if volume_source_variables.is_none() {
                            volume_source_variables =
                                Some(run.compose_volume_source_variables(is_pull_request).await?);
                        }
                        volume_source_variables.clone()
                    } else {
                        None
                    };
                    let keeps_saved_volume = match &volume_variables {
                        Some(v) => run.keep_saved_compose_named_volume(s, &uuid, v).await?,
                        None => false,
                    };
                    let parsed = validate::parse_docker_volume_string_with(
                        s,
                        if keeps_saved_volume {
                            None
                        } else {
                            volume_variables.as_ref()
                        },
                    )?;
                    source = parsed.source.unwrap_or_default();
                    target = parsed.target.unwrap_or_default();
                    mode = parsed.mode;
                    if keeps_saved_volume && !is_pull_request {
                        // An earlier parse of this version mounted the host path. That bind is not
                        // mounted anymore.
                        store::forget_file_volumes(run.db, MORPH, run.app.id, &target)
                            .await
                            .map_err(Run::db_err)?;
                    }
                    found = store::file_volume_by_mount(run.db, MORPH, run.app.id, &target)
                        .await
                        .map_err(Run::db_err)?;
                    if volumes::source_is_local(&source) {
                        kind = "bind".into();
                        if let Some(f) = &found {
                            content = f
                                .content_encrypted
                                .as_deref()
                                .and_then(|c| run.enc.decrypt_string(c).ok());
                            is_directory = f.is_directory;
                        } else {
                            is_directory = true;
                        }
                    } else {
                        kind = "volume".into();
                        is_directory = false;
                    }
                }
                PhpValue::Array(_) => {
                    kind = php::data_get_str(&volume, "type", "");
                    source = php::data_get_str(&volume, "source", "");
                    target = php::data_get_str(&volume, "target", "");
                    content = match php::get(&volume, "content") {
                        None | Some(PhpValue::Null) => None,
                        Some(c) => Some(php::to_string(c)),
                    };
                    // `data_get($volume, 'is_directory') ?? data_get($volume, 'isDirectory')` (v4.7.9).
                    let explicit_directory = php::get(&volume, "is_directory")
                        .filter(|v| **v != PhpValue::Null)
                        .or_else(|| php::get(&volume, "isDirectory"))
                        .filter(|v| **v != PhpValue::Null)
                        .map(php::truthy);
                    if !php::empty_str(&source) {
                        validate::validate_compose_array_volume_source(&source)?;
                        if kind == "bind" {
                            source = run
                                .resolve_compose_long_bind_source(&source, is_pull_request)
                                .await?;
                        }
                    }
                    validate::validate_compose_content_volume_source(&volume)?;
                    if !php::empty_str(&target) {
                        validate::validate_shell_safe_path(&target, "volume target").map_err(|e| {
                            format!("Invalid Docker volume definition (array syntax): {e} Please use safe path names without shell metacharacters.")
                        })?;
                    }
                    found = store::file_volume_by_mount(run.db, MORPH, run.app.id, &target)
                        .await
                        .map_err(Run::db_err)?;
                    if let Some(f) = &found {
                        content = f
                            .content_encrypted
                            .as_deref()
                            .and_then(|c| run.enc.decrypt_string(c).ok());
                        is_directory = f.is_directory;
                    } else {
                        // Without is_directory, a bind without content is a directory. An explicit
                        // `is_directory: false` stays a file (v4.7.9, 7ee0a6b22).
                        is_directory = explicit_directory.unwrap_or(content.is_none());
                    }
                }
                _ => return Err("Call to a member function value() on null".into()),
            }
            if kind == "bind" {
                if ["/var/run/docker.sock", "/tmp", "/tmp/"].contains(&source.as_str()) {
                    volume = match &volume {
                        PhpValue::Str(_) => {
                            let mut s = format!("{source}:{target}");
                            if let Some(m) = mode
                                .as_deref()
                                .filter(|m| php::truthy(&PhpValue::Str((*m).to_owned())))
                            {
                                s.push(':');
                                s.push_str(m);
                            }
                            PhpValue::Str(s)
                        }
                        PhpValue::Array(items) => {
                            PhpValue::Array(volumes::compose_long_bind_volume(items, &source))
                        }
                        other => other.clone(),
                    };
                } else {
                    let main_directory =
                        format!("{}/applications/{uuid}", volumes::BASE_CONFIGURATION_DIR);
                    source = volumes::resolve_compose_bind_source(
                        &source,
                        &main_directory,
                        found.as_ref().map(|f| f.fs_path.as_str()),
                    )?;
                    let (kept_source, variable_source, warning) =
                        volumes::keep_saved_compose_bind_source(
                            &source,
                            match &volume {
                                PhpValue::Str(v) => Some(v.as_str()),
                                _ => None,
                            },
                            &main_directory,
                            found.as_ref().map(|f| {
                                (
                                    f.fs_path.as_str(),
                                    f.mount_path.as_deref().unwrap_or_default(),
                                )
                            }),
                        );
                    source = kept_source;
                    if let Some(w) = warning
                        && !run.warnings.contains(&w)
                    {
                        run.warnings.push(w);
                    }
                    // The file storage keeps the path of the application; a preview deployment adds
                    // the suffix (`LocalFileVolume::forPullRequest()`).
                    let stored_source = source.clone();
                    if is_pull_request && found.as_ref().is_none_or(|f| f.is_preview_suffix_enabled)
                    {
                        source = volumes::add_preview_deployment_suffix(&source, pull_request_id);
                    }
                    // A preview with the Compose file of its pull request does not change the file
                    // storages of the application.
                    if !keeps_application_rows
                        && !volumes::compose_bind_keeps_missing_host_path(&volume)
                    {
                        let content_enc = content.as_deref().map(|c| run.enc.encrypt_string(c));
                        match &found {
                            Some(f) => {
                                let old_plain = f
                                    .content_encrypted
                                    .as_deref()
                                    .and_then(|c| run.enc.decrypt_string(c).ok());
                                let content_change =
                                    (old_plain != content).then_some(content_enc.as_deref());
                                store::file_volume_update(
                                    run.db,
                                    f.id,
                                    &stored_source,
                                    variable_source.as_deref(),
                                    &target,
                                    content_change,
                                    is_directory,
                                    run.now,
                                )
                                .await
                                .map_err(Run::db_err)?;
                            }
                            None => {
                                let id = store::file_volume_insert(
                                    run.db,
                                    MORPH,
                                    run.app.id,
                                    &stored_source,
                                    variable_source.as_deref(),
                                    &target,
                                    content_enc.as_deref(),
                                    is_directory,
                                    run.now,
                                )
                                .await
                                .map_err(Run::db_err)?;
                                // `LocalFileVolume::created`: ServerStorageSaveJob.
                                run.jobs.spawn_created_application_file(run.app.id, id);
                            }
                        }
                    } else if !keeps_application_rows {
                        store::forget_file_volumes(run.db, MORPH, run.app.id, &target)
                            .await
                            .map_err(Run::db_err)?;
                    }
                    volume = match &volume {
                        PhpValue::Array(items) => {
                            PhpValue::Array(volumes::compose_long_bind_volume(items, &source))
                        }
                        _ => {
                            let mut s = format!("{source}:{target}");
                            if let Some(m) = mode
                                .as_deref()
                                .filter(|m| php::truthy(&PhpValue::Str((*m).to_owned())))
                            {
                                s.push(':');
                                s.push_str(m);
                            }
                            PhpValue::Str(s)
                        }
                    };
                }
            } else if kind == "volume" {
                let declaration =
                    php::get_key(&top_volumes, &Key::from_php_string(&source)).cloned();
                let is_network_volume = matches!(
                    declaration.as_ref().and_then(|d| php::data_get(d, "driver_opts.type")),
                    Some(PhpValue::Str(t)) if t == "cifs" || t == "nfs"
                );
                // A preview never mounts an external or network volume: it gets its own volume.
                let is_preview_own_volume = is_pull_request
                    && (is_network_volume
                        || volumes::compose_external_volume_declaration(&top_volumes, &source)?
                            .is_some());
                let legacy_name = format!("{uuid}_{}", php::slug(&source));
                if !is_pull_request
                    && use_external_as_written(run, &top_volumes, &source, &legacy_name).await?
                {
                    php::put(&mut volumes_parsed, index.clone(), volume);
                    continue;
                }
                if !is_pull_request && is_network_volume {
                    php::put(&mut volumes_parsed, index.clone(), volume);
                    continue;
                }
                if is_preview_own_volume {
                    preview_own_volumes.push(source.clone());
                }
                let mut name = format!("{uuid}_{}", php::slug(&source));
                if is_pull_request {
                    name = volumes::add_preview_deployment_suffix(&name, pull_request_id);
                }
                volume = match &volume {
                    PhpValue::Str(s) => {
                        let parsed = validate::parse_docker_volume_string(s)?;
                        let mut v = format!("{name}:{}", parsed.target.unwrap_or_default());
                        if let Some(m) = parsed
                            .mode
                            .filter(|m| php::truthy(&PhpValue::Str(m.clone())))
                        {
                            v.push(':');
                            v.push_str(&m);
                        }
                        PhpValue::Str(v)
                    }
                    PhpValue::Array(items) => {
                        let mut items = items.clone();
                        php::put_str(&mut items, "source", PhpValue::Str(name.clone()));
                        PhpValue::Array(items)
                    }
                    other => other.clone(),
                };
                let ignores = store::persistent_volume_upsert(
                    run.db, MORPH, run.app.id, &name, &target, run.now,
                )
                .await
                .map_err(Run::db_err)?;
                php::put_str(
                    &mut top_volumes,
                    &name,
                    if is_preview_own_volume {
                        PhpValue::map([("name", PhpValue::Str(name.clone()))])
                    } else {
                        PhpValue::Array(volumes::compose_renamed_volume_declaration_for(
                            declaration.as_ref(),
                            &name,
                            ignores,
                            is_pull_request,
                        ))
                    },
                );
            }
            php::put(&mut volumes_parsed, index.clone(), volume);
        }

        let depends_on: Arr = if renames_services {
            depends_on
                .into_iter()
                .map(|(condition, dependency)| match condition {
                    Key::Int(_) => (
                        condition,
                        PhpValue::Str(volumes::add_preview_deployment_suffix(
                            &php::to_string(&dependency),
                            pull_request_id,
                        )),
                    ),
                    Key::Str(name) => (
                        Key::from_php_string(&volumes::add_preview_deployment_suffix(
                            &name,
                            pull_request_id,
                        )),
                        dependency,
                    ),
                })
                .collect()
        } else {
            depends_on
        };

        let mut networks_temp: Arr = Vec::new();
        if !use_network_mode {
            // v4.7.9 (e7454c0fa): services attach only to the networks they declare.
            // `$value == $baseNetwork` compares with a collection: never equal.
            php::put_str(
                &mut top_networks,
                &base_network,
                PhpValue::map([
                    ("name", PhpValue::Str(base_network.clone())),
                    ("external", PhpValue::Bool(true)),
                ]),
            );
            for (key, network) in &networks {
                match network {
                    PhpValue::Str(s) => php::put_str(&mut networks_temp, s, PhpValue::Null),
                    // v4.7.9 (0f473e8f6): `internal: null` stays too.
                    PhpValue::Array(_) | PhpValue::Null => {
                        php::put(&mut networks_temp, key.clone(), network.clone())
                    }
                    _ => {}
                }
            }
            // On the preview network, a preview service also answers to its other name: the
            // Compose name when the preview renames its services, otherwise the
            // "<name>-pr-<id>" name of older versions.
            let preview_alias = if renames_services {
                service_name.clone()
            } else {
                volumes::add_preview_deployment_suffix(&service_name, pull_request_id)
            };
            php::put_str(
                &mut networks_temp,
                &base_network,
                if is_pull_request {
                    PhpValue::map([(
                        "aliases",
                        PhpValue::list([PhpValue::Str(preview_alias.clone())]),
                    )])
                } else {
                    PhpValue::Null
                },
            );
            if run.setting_default("connect_to_docker_network", false) {
                let network = run.app.network().to_owned();
                php::put_str(&mut networks_temp, &network, PhpValue::Null);
                php::put_str(
                    &mut top_networks,
                    &network,
                    PhpValue::map([
                        ("name", PhpValue::Str(network.clone())),
                        ("external", PhpValue::Bool(true)),
                    ]),
                );
            }
        }

        let passthrough =
            env::extract_docker_compose_passthrough_keys(php::get(&service, "environment"));
        let magic_keys: Vec<Key> = all_magic.iter().map(|(k, _)| k.clone()).collect();
        let normal: Arr = environment
            .iter()
            .filter(|(k, _)| !magic_keys.iter().any(|m| m.as_string() == k.as_string()))
            .filter(|(_, v)| !php::to_string(v).starts_with("SERVICE_"))
            .cloned()
            .collect();
        for (key, value) in normal {
            let key = key.as_string();
            let value = php::to_string(&value);
            let parsed_value = env::replace_variables(&value);
            // v4.7.9 (cabf01cc2): a variable that Coolify sets creates no resource variable.
            if value.is_empty()
                && passthrough.contains(&key)
                && !env::is_coolify_provided_compose_variable(&key)
            {
                run.env_application_variable(keeps_application_rows, &key, None, None)
                    .await?;
                continue;
            }
            for reference in env::extract_docker_compose_environment_variable_references(&value) {
                if reference.starts_with("SERVICE_")
                    || env::is_coolify_provided_compose_variable(&reference)
                {
                    continue;
                }
                let row = run
                    .env_application_variable(keeps_application_rows, &reference, None, None)
                    .await?;
                let compose_text = run
                    .attrs
                    .docker_compose_raw
                    .clone()
                    .or_else(|| run.attrs.docker_compose.clone());
                let required = env::docker_compose_environment_variable_is_required(
                    compose_text.as_deref(),
                    &reference,
                );
                if let Some(row) = row.filter(|_| !keeps_application_rows)
                    && row.is_required != required
                {
                    run.env_set_required(&row, required).await?;
                }
            }
            if value.starts_with("$SERVICE_") {
                run.env_application_variable(
                    keeps_application_rows,
                    &key,
                    Some(Some(&value)),
                    None,
                )
                .await?;
                continue;
            }
            if !value.starts_with('$')
                || env::compose_value_references_coolify_provided_variable(&value)
            {
                continue;
            }
            if key == parsed_value {
                run.env_application_variable(keeps_application_rows, &key, None, None)
                    .await?;
                continue;
            }
            match env::extract_balanced_brace_content(&value, 0) {
                Some((content, _, _)) => match env::split_on_operator_outside_nested(&content) {
                    Some((var, op, default)) => {
                        let required = op.contains('?');
                        let value_for_create = if required {
                            None
                        } else {
                            Some(default.as_str())
                        };
                        if !is_pull_request_magic_variable(&var) {
                            run.env_application_variable(
                                keeps_application_rows,
                                &var,
                                Some(value_for_create),
                                Some(required),
                            )
                            .await?;
                        }
                        if default.contains("${") {
                            let mut search = 0usize;
                            let mut nested = env::extract_balanced_brace_content(&default, search);
                            while let Some((nested_content, _, end)) = nested {
                                let nested_split =
                                    env::split_on_operator_outside_nested(&nested_content);
                                let nested_name = nested_split
                                    .as_ref()
                                    .map_or(nested_content.clone(), |s| s.0.clone());
                                let magic_var = nested_name.starts_with("SERVICE_URL_")
                                    || nested_name.starts_with("SERVICE_FQDN_");
                                if !magic_var && !is_pull_request_magic_variable(&nested_name) {
                                    match &nested_split {
                                        Some((v, _, d)) => {
                                            run.env_application_variable(
                                                keeps_application_rows,
                                                v,
                                                Some(Some(d)),
                                                None,
                                            )
                                            .await?;
                                        }
                                        None => {
                                            run.env_application_variable(
                                                keeps_application_rows,
                                                &nested_content,
                                                None,
                                                None,
                                            )
                                            .await?;
                                        }
                                    }
                                }
                                search = end + 1;
                                if search >= default.len() {
                                    break;
                                }
                                nested = env::extract_balanced_brace_content(&default, search);
                            }
                        }
                    }
                    None => {
                        if !is_pull_request_magic_variable(&content) {
                            run.env_application_variable(
                                keeps_application_rows,
                                &content,
                                None,
                                Some(false),
                            )
                            .await?;
                        }
                    }
                },
                None => {
                    // Fallback to old behavior for malformed input
                    let mut is_required = false;
                    let (mut k2, mut v2) = (key.clone(), value.clone());
                    if value.contains(":-") {
                        let r = env::replace_variables(&value);
                        k2 = php::before(&r, ":");
                        v2 = php::after(&r, ":-");
                    } else if value.contains('-') {
                        let r = env::replace_variables(&value);
                        k2 = php::before(&r, "-");
                        v2 = php::after(&r, "-");
                    } else if value.contains(":?") {
                        let r = env::replace_variables(&value);
                        k2 = php::before(&r, ":");
                        v2 = php::after(&r, ":?");
                        is_required = true;
                    } else if value.contains('?') {
                        let r = env::replace_variables(&value);
                        k2 = php::before(&r, "?");
                        v2 = php::after(&r, "?");
                        is_required = true;
                    }
                    if value == v2 {
                        let parsed_key = env::replace_variables(&v2);
                        let row = run
                            .env_application_variable(
                                keeps_application_rows,
                                &parsed_key,
                                None,
                                Some(is_required),
                            )
                            .await?;
                        let stored = row.and_then(|r| run.decrypt(r.value_encrypted.as_deref()));
                        php::put_str(
                            &mut environment,
                            &parsed_key,
                            stored.map_or(PhpValue::Null, PhpValue::Str),
                        );
                        continue;
                    }
                    run.env_application_variable(
                        keeps_application_rows,
                        &k2,
                        Some(Some(&v2)),
                        Some(is_required),
                    )
                    .await?;
                }
            }
        }

        let branch = if is_pull_request {
            format!("pull/{pull_request_id}/head")
        } else {
            run.app.str("git_branch").unwrap_or_default().to_owned()
        };
        let relation = run.env_relation().await?;
        let has = |k: &str| relation.iter().any(|r| r.key == k);
        if !has("COOLIFY_BRANCH") {
            php::put_str(
                &mut coolify_environments,
                "COOLIFY_BRANCH",
                PhpValue::Str(format!("\"{branch}\"")),
            );
        }
        if !has("COOLIFY_RESOURCE_UUID") {
            php::put_str(
                &mut coolify_environments,
                "COOLIFY_RESOURCE_UUID",
                PhpValue::Str(uuid.clone()),
            );
        }
        if !has("COOLIFY_CONTAINER_NAME") {
            php::put_str(
                &mut coolify_environments,
                "COOLIFY_CONTAINER_NAME",
                PhpValue::Str(container_name.clone()),
            );
        }

        let domains_map: Arr = if !run.build_pack_is_compose() {
            Vec::new()
        } else if is_pull_request {
            php::json_array(
                preview
                    .as_ref()
                    .and_then(|p| p.get("docker_compose_domains"))
                    .and_then(Value::as_str),
            )
        } else if run.build_pack_is_compose() {
            php::json_array(run.attrs.docker_compose_domains.as_deref())
        } else {
            Vec::new()
        };
        let fqdns_string = domains::get_compose_service_domain_string(&domains_map, &service_name);
        if run.build_pack_is_compose() {
            for (for_service, domain) in &domains_map {
                let parsed_domain = domains::compose_domain_entry_string(domain);
                let env_key = php::upper(&domains::normalize_compose_service_name(
                    &for_service.as_string(),
                ));
                if php::filled_str(parsed_domain.as_deref()) {
                    let first = parsed_domain
                        .unwrap_or_default()
                        .split(',')
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    let url = SpatieUrl::from_string(&first)?;
                    let host = url.host.clone();
                    let mut without_port = url.clone();
                    without_port.port = None;
                    let url_text = without_port.to_string();
                    php::put_str(
                        &mut coolify_environments,
                        &format!("SERVICE_URL_{env_key}"),
                        PhpValue::Str(url_text.clone()),
                    );
                    php::put_str(
                        &mut coolify_environments,
                        &format!("SERVICE_FQDN_{env_key}"),
                        PhpValue::Str(host.clone()),
                    );
                    // A preview uses its own domains; the stored variables belong to the main application.
                    if is_pull_request {
                        continue;
                    }
                    run.sync_compose_service_url_variables(&env_key, Some(&url_text), Some(&host))
                        .await?;
                } else if !is_pull_request {
                    run.sync_compose_service_url_variables(&env_key, None, None)
                        .await?;
                }
            }
        }
        let fqdns: Option<Vec<String>> = fqdns_string.filter(|f| !f.trim().is_empty()).map(|f| {
            if is_pull_request {
                f.split(',')
                    .map(|d| d.trim().to_owned())
                    .filter(|d| !d.is_empty())
                    .collect()
            } else {
                f.split(',').map(str::to_owned).collect()
            }
        });

        let project_name = run
            .app
            .project
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let environment_name = run
            .app
            .environment
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let resource_name = run.app.str("name").unwrap_or_default().to_owned();
        let default_labels = labels::default_labels(
            &uuid,
            &container_name,
            &project_name,
            &resource_name,
            &environment_name,
            pull_request_id,
            "application",
            &run.version,
        );
        let is_database = service::is_database_image(&image, &service);
        if let Some(f) = fqdns.as_ref().filter(|f| !is_database && !f.is_empty()) {
            php::put_str(
                &mut coolify_environments,
                "COOLIFY_URL",
                PhpValue::Str(
                    f.iter()
                        .map(|d| domains::get_fqdn_without_port(d))
                        .collect::<Vec<_>>()
                        .join(","),
                ),
            );
            php::put_str(
                &mut coolify_environments,
                "COOLIFY_FQDN",
                PhpValue::Str(
                    f.iter()
                        .map(|d| domains::get_host_without_port(d))
                        .collect::<Vec<_>>()
                        .join(","),
                ),
            );
        }
        let mut user_defined: Vec<String> = relation.iter().map(|r| r.key.clone()).collect();
        user_defined.extend(environment.iter().map(|(k, _)| k.as_string()));
        if run
            .app
            .settings
            .get("include_coolify_default_variables")
            .and_then(Value::as_bool)
            != Some(false)
        {
            let defaults = [
                ("COOLIFY_APP_NAME", Some(resource_name.clone())),
                (
                    "COOLIFY_PROJECT_NAME",
                    run.app
                        .project
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                ),
                (
                    "COOLIFY_ENVIRONMENT_NAME",
                    run.app
                        .environment
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                ),
                ("COOLIFY_SERVER_IP", Some(run.server.ip.clone())),
            ];
            for (k, v) in defaults {
                if let Some(v) = v
                    && !user_defined.iter().any(|u| u == k)
                {
                    php::put_str(
                        &mut coolify_environments,
                        k,
                        PhpValue::Str(v.replace('$', "$$")),
                    );
                }
            }
        }
        if !environment.is_empty() {
            let mut mapped: Arr = Vec::new();
            for (k, v) in environment.clone() {
                if k.as_string().starts_with("SERVICE_FQDN_") {
                    continue;
                }
                let mut value = v;
                let mut is_value_from_database = false;
                if value == PhpValue::Str(String::new())
                    && !(is_pull_request && k.as_string().starts_with("SERVICE_URL_"))
                {
                    // A preview uses its preview variables, like ApplicationDeploymentJob does.
                    let mut db_env = store::env_first(
                        run.db,
                        MORPH,
                        run.app.id,
                        &k.as_string(),
                        is_pull_request,
                    )
                    .await
                    .map_err(Run::db_err)?;
                    // A public preview does not get preview variables that have the same value
                    // as in production.
                    if let Some(row) = &db_env
                        && is_public_pull_request
                        && run
                            .env_has_production_value(
                                &k.as_string(),
                                run.decrypt(row.value_encrypted.as_deref()).as_deref(),
                            )
                            .await?
                    {
                        db_env = None;
                    }
                    if let Some(row) = db_env
                        && let Some(stored) = run
                            .decrypt(row.value_encrypted.as_deref())
                            .filter(|s| !s.is_empty())
                    {
                        value = PhpValue::Str(stored);
                        is_value_from_database = true;
                    }
                }
                // A public preview resolves shared variables only in its own variables, not in
                // the compose file of the pull request.
                if let PhpValue::Str(s) = &value
                    && s.contains("{{")
                    && (is_value_from_database || !is_public_pull_request)
                {
                    // v4.7: `{{server.VAR}}` resolves in the compose parsers too.
                    value = PhpValue::Str(run.resolve_shared(s, true).await?);
                }
                mapped.push((k, value));
            }
            environment = mapped;
        }
        let mut service_labels: Vec<PhpValue> = labels;
        service_labels.extend(default_labels.into_iter().map(PhpValue::Str));
        if !service_labels.is_empty()
            && run.setting_default("is_container_label_escape_enabled", true)
        {
            service_labels = service_labels
                .iter()
                .map(labels::escape_dollar_sign)
                .collect();
        }
        if let Some(fqdn_list) = fqdns.as_ref().filter(|f| !is_database && !f.is_empty()) {
            let exact = run.server.setting_bool("generate_exact_labels");
            let redirect = php::get_key(
                &domains_map,
                &Key::from_php_string(
                    &domains::find_compose_service_name(
                        &service_name,
                        &domains_map
                            .iter()
                            .map(|(k, _)| k.as_string())
                            .collect::<Vec<_>>(),
                    )
                    .unwrap_or_default(),
                ),
            )
            .and_then(|e| php::get(e, "redirect"))
            .and_then(|r| match r {
                PhpValue::Str(s) if ["www", "non-www", "both"].contains(&s.as_str()) => {
                    Some(s.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| "both".into());
            let overrides = if is_pull_request {
                overrides_map(
                    json_value_to_php(
                        preview
                            .as_ref()
                            .and_then(|p| p.get("domain_port_overrides")),
                    )
                    .as_ref(),
                )
            } else {
                overrides_map(run.attrs.domain_port_overrides.as_ref())
            };
            let noindex = if is_pull_request {
                fqdn_list.clone()
            } else {
                run.noindex_domains()
            };
            let label_uuid = if is_pull_request {
                format!("{uuid}-{pull_request_id}")
            } else {
                uuid.clone()
            };
            let only_port = service::first_docker_compose_service_port(&service);
            let traffic = run.server.setting_bool("is_traffic_analytics_enabled");
            let log_append = labels::caddy_supports_log_append(&run.server.proxy);
            let proxy_type = run.server.proxy_type().map(str::to_owned);
            if !use_network_mode && (!exact || proxy_type.as_deref() == Some("TRAEFIK")) {
                labels::add_traefik_docker_network_label(&mut service_labels, &base_network);
            }
            let resolver = run
                .server
                .certificate_resolver(run.app.setting_str("traefik_certificate_resolver"));
            let network = if is_pull_request {
                format!("{}-{pull_request_id}", run.app.network())
            } else {
                run.app.network().to_owned()
            };
            let force_https = run.setting_default("is_force_https_enabled", false);
            let permanent = run.setting_default("is_permanent_redirect_enabled", false);
            let gzip = run.setting_default("is_gzip_enabled", true);
            let stripprefix = run.setting_default("is_stripprefix_enabled", true);
            let traefik = |current: &[PhpValue]| {
                labels::fqdn_labels_for_traefik(&ProxyLabelArgs {
                    uuid: &label_uuid,
                    network: &network,
                    domains: fqdn_list,
                    force_https,
                    permanent_redirect: permanent,
                    service_labels: Some(current),
                    gzip,
                    stripprefix,
                    service_name: Some(&service_name),
                    image: &image,
                    only_port,
                    noindex_domains: &noindex,
                    redirect_direction: &redirect,
                    port_overrides: &overrides,
                    certificate_resolver: resolver.as_deref(),
                    traffic_analytics: traffic,
                    supports_log_append: log_append,
                })
            };
            let caddy = |current: &[PhpValue]| {
                labels::fqdn_labels_for_caddy(&ProxyLabelArgs {
                    uuid: &label_uuid,
                    network: &network,
                    domains: fqdn_list,
                    force_https,
                    permanent_redirect: permanent,
                    service_labels: Some(current),
                    gzip,
                    stripprefix,
                    service_name: Some(&service_name),
                    image: &image,
                    only_port,
                    noindex_domains: &noindex,
                    redirect_direction: &redirect,
                    port_overrides: &overrides,
                    certificate_resolver: resolver.as_deref(),
                    traffic_analytics: traffic,
                    supports_log_append: log_append,
                })
            };
            if exact {
                match proxy_type.as_deref() {
                    Some("TRAEFIK") => {
                        let l = traefik(&service_labels);
                        service_labels.extend(l.into_iter().map(PhpValue::Str));
                    }
                    Some("CADDY") => {
                        let l = caddy(&service_labels);
                        service_labels.extend(l.into_iter().map(PhpValue::Str));
                    }
                    _ => {}
                }
            } else {
                let l = traefik(&service_labels);
                service_labels.extend(l.into_iter().map(PhpValue::Str));
                let l = caddy(&service_labels);
                service_labels.extend(l.into_iter().map(PhpValue::Str));
            }
        }

        // data_forget($service, 'volumes.*.content' ...) and 'exclude_from_hc'
        if let PhpValue::Array(items) = &mut service {
            php::forget(items, "exclude_from_hc");
        }
        for (_, v) in &mut volumes_parsed {
            if let PhpValue::Array(items) = v {
                php::forget(items, "content");
                php::forget(items, "is_directory");
                php::forget(items, "isDirectory");
            }
        }

        let base: Arr = php::collect(Some(&service));
        let mut payload = php::merge(
            &base,
            &[
                (
                    Key::Str("container_name".into()),
                    PhpValue::Str(container_name.clone()),
                ),
                (Key::Str("restart".into()), PhpValue::Str(restart.clone())),
                (Key::Str("labels".into()), PhpValue::list(service_labels)),
            ],
        );
        // A security update of this service, while the compose file still names the image it
        // replaced.
        if let Some(image_override) = crate::image_scan::update::compose_image_override(
            &image_owner,
            &service_name,
            (!image.is_empty()).then_some(image.as_str()),
        ) {
            php::put_str(&mut payload, "image", PhpValue::Str(image_override));
        }
        if !use_network_mode {
            php::put_str(&mut payload, "networks", PhpValue::Array(networks_temp));
        }
        // Yaml::dump writes an empty list as a mapping ({}), which docker compose rejects.
        if !ports.is_empty() {
            php::put_str(&mut payload, "ports", PhpValue::Array(ports.clone()));
        } else {
            php::forget(&mut payload, "ports");
        }
        if !volumes_parsed.is_empty() {
            php::put_str(&mut payload, "volumes", PhpValue::Array(volumes_parsed));
        } else {
            php::forget(&mut payload, "volumes");
        }
        if !environment.is_empty() || !coolify_environments.is_empty() {
            let environment =
                preserve_legacy_null_assignments(run, environment, &legacy_null_variables);
            let merged = php::merge(
                &php::merge(&environment, &coolify_environments),
                &service_name_environments,
            );
            php::put_str(&mut payload, "environment", PhpValue::Array(merged));
        }
        if php::truthy(&logging) {
            php::put_str(&mut payload, "logging", logging);
        }
        if !depends_on.is_empty() {
            php::put_str(
                &mut payload,
                "depends_on",
                PhpValue::Array(depends_on.clone()),
            );
        }
        php::put_str(
            &mut payload,
            "env_file",
            PhpValue::list(super::env::compose_env_files_with_coolify_env(php::get(
                &service, "env_file",
            ))),
        );
        let has_build = php::get(&service, "build").is_some_and(|b| *b != PhpValue::Null);
        let has_image = php::get(&service, "image").is_some_and(|b| *b != PhpValue::Null);
        if has_build
            && !has_image
            && let Some(c) = commit.filter(|c| php::truthy(&PhpValue::Str((*c).to_owned())))
        {
            let tag: String = if is_pull_request {
                format!("pr-{pull_request_id}")
            } else {
                c.chars().take(128).collect()
            };
            php::put_str(
                &mut payload,
                "image",
                PhpValue::Str(format!("{uuid}_{service_name}:{tag}")),
            );
        }
        // A preview keeps the Compose service names, which other Compose files and start commands
        // use: its own project and network isolate it (`renamesPreviewComposeServices()`).
        let service_key = if renames_services {
            volumes::add_preview_deployment_suffix(&service_name, pull_request_id)
        } else {
            service_name.clone()
        };
        php::put_str(&mut parsed_services, &service_key, PhpValue::Array(payload));
    }
    // The preview mounts its own volumes instead of these external and network volumes.
    top_volumes.retain(|(k, _)| !preview_own_volumes.contains(&k.as_string()));

    let mut top: Arr = vec![(
        Key::Str("services".into()),
        PhpValue::Array(parsed_services),
    )];
    for (name, section) in [
        ("volumes", top_volumes),
        ("networks", top_networks),
        ("configs", top_configs),
        ("secrets", top_secrets),
    ] {
        if !section.is_empty() {
            top.push((Key::Str(name.into()), PhpValue::Array(section)));
        }
    }
    let top = PhpValue::Array(top);
    // v4.7.9: a preview parse keeps the Compose fields of the application.
    if !is_pull_request {
        run.attrs.docker_compose = Some(coolify_compat::yaml::dump_with_indent(&top, 10, 2));
    }

    // docker_compose_raw without the one-time volume fields
    if let Ok(original_yaml) = validate::parse_docker_compose_yaml(&original_compose) {
        let mut cleaned = original_yaml.clone();
        if let Some(PhpValue::Array(svcs)) = cleaned.get_mut("services") {
            for (_, svc) in svcs.iter_mut() {
                if let Some(PhpValue::Array(vols)) = svc.get_mut("volumes") {
                    for (_, vol) in vols.iter_mut() {
                        if let PhpValue::Array(items) = vol {
                            php::forget(items, "content");
                            php::forget(items, "isDirectory");
                            php::forget(items, "is_directory");
                        }
                    }
                }
            }
        }
        if !is_pull_request && cleaned != original_yaml {
            run.attrs.docker_compose_raw =
                Some(volumes::remove_compose_volume_fields_preserving_comments(
                    &original_compose,
                    &cleaned,
                    &["content", "isDirectory", "is_directory"],
                ));
        }
    }
    run.env_cache = None;
    run.save().await?;
    if !keeps_application_rows {
        sync_required_state(run).await?;
    }

    Ok(ParsedCompose {
        top_level: top,
        warnings: run.warnings.clone(),
    })
}

/// `generateApplicationContainerName($application, $pull_request_id)`.
fn container_base_name(run: &Run<'_>, pull_request_id: i64) -> String {
    let consistent = run.setting_default("is_consistent_container_name_enabled", false);
    let internal = run
        .app
        .setting_str("custom_internal_name")
        .filter(|n| php::truthy(&PhpValue::Str((*n).to_owned())));
    let name = if consistent {
        internal.unwrap_or(&run.app.uuid).to_owned()
    } else {
        run.app.uuid.clone()
    };
    if pull_request_id != 0 {
        return format!("{name}-pr-{pull_request_id}");
    }
    if consistent {
        return name;
    }
    let prefix = run
        .app
        .setting_str("custom_container_name_prefix")
        .filter(|n| php::truthy(&PhpValue::Str((*n).to_owned())))
        .unwrap_or(&run.app.uuid);
    format!("{prefix}-{}", run.now.format("%Y%m%dT%H%M%S"))
}

/// `useComposeExternalVolumeAsWritten($resource, $owner, $topLevelVolumes, $source, $legacyName)`.
async fn use_external_as_written(
    run: &mut Run<'_>,
    top_volumes: &[(Key, PhpValue)],
    source: &str,
    legacy_name: &str,
) -> Result<bool, String> {
    let Some(declaration) = volumes::compose_external_volume_declaration(top_volumes, source)?
    else {
        return Ok(false);
    };
    if legacy_name == source {
        return Ok(true);
    }
    let has_legacy = store::persistent_volume_exists(run.db, MORPH, run.app.id, legacy_name)
        .await
        .map_err(Run::db_err)?;
    if !has_legacy {
        return Ok(true);
    }
    let warning =
        volumes::compose_legacy_external_volume_warning(source, &declaration, legacy_name);
    if !run.warnings.contains(&warning) {
        run.warnings.push(warning);
    }
    Ok(false)
}

/// `preserveLegacyDockerComposeNullAssignments($environment, $environmentVariables)`.
fn preserve_legacy_null_assignments(
    run: &Run<'_>,
    mut environment: Arr,
    variables: &[EnvRow],
) -> Arr {
    for v in variables {
        let preserves =
            v.preserve_compose_null && run.decrypt(v.value_encrypted.as_deref()).is_none();
        let k = Key::from_php_string(&v.key);
        let Some(value) = php::get_key(&environment, &k).cloned() else {
            continue;
        };
        if !preserves {
            continue;
        }
        if value == PhpValue::Null || value == PhpValue::Str(format!("${}", v.key)) {
            php::put(&mut environment, k, PhpValue::Str(String::new()));
            continue;
        }
        let PhpValue::Str(s) = &value else { continue };
        if !s.starts_with("${") {
            continue;
        }
        let Some((content, _, end)) = env::extract_balanced_brace_content(s, 0) else {
            continue;
        };
        if end != s.len() - 1 {
            continue;
        }
        let name =
            env::split_on_operator_outside_nested(&content).map_or(content, |(var, _, _)| var);
        if name == v.key {
            php::put(&mut environment, k, PhpValue::Str(String::new()));
        }
    }
    environment
}

/// `syncDockerComposeEnvironmentVariableRequiredState($resource)`.
async fn sync_required_state(run: &mut Run<'_>) -> Result<(), String> {
    let compose = run
        .attrs
        .docker_compose_raw
        .clone()
        .or_else(|| run.attrs.docker_compose.clone());
    let mut rows = store::env_list(run.db, MORPH, run.app.id, false)
        .await
        .map_err(Run::db_err)?;
    rows.extend(
        store::env_list(run.db, MORPH, run.app.id, true)
            .await
            .map_err(Run::db_err)?,
    );
    for row in rows {
        let preserves =
            row.preserve_compose_null && run.decrypt(row.value_encrypted.as_deref()).is_none();
        let required = !preserves
            && env::docker_compose_environment_variable_is_required(compose.as_deref(), &row.key);
        if row.is_required != required {
            run.env_set_required(&row, required).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod image_override_tests {
    use super::*;

    fn app(overrides: Option<Value>) -> ApplicationRow {
        let mut raw = serde_json::Map::new();
        if let Some(o) = overrides {
            raw.insert("docker_compose_image_overrides".into(), o);
        }
        ApplicationRow {
            id: 7,
            uuid: "app-uuid".into(),
            team_id: 1,
            raw,
            settings: serde_json::Map::new(),
            environment: serde_json::Map::new(),
            project: serde_json::Map::new(),
            team: serde_json::Map::new(),
            destination: None,
        }
    }

    #[test]
    fn the_owner_carries_only_the_stored_image_overrides() {
        let owner = image_override_owner(&app(Some(Value::String(
            r#"{"web":{"from":"nginx:1.25","to":"nginx:1.27"}}"#.into(),
        ))));
        assert_eq!(owner.id, 7);
        assert_eq!(owner.morph, coolify_db::image_scans::APPLICATION_MORPH);
        assert_eq!(owner.record.len(), 1);
        assert_eq!(
            crate::image_scan::update::compose_image_override(&owner, "web", Some("nginx:1.25")),
            Some("nginx:1.27".to_owned())
        );
        // The compose file names another image now: it wins again.
        assert_eq!(
            crate::image_scan::update::compose_image_override(&owner, "web", Some("nginx:1.26")),
            None
        );
        assert_eq!(
            crate::image_scan::update::compose_image_override(&owner, "web", None),
            None
        );
    }

    #[test]
    fn an_application_without_overrides_keeps_its_images() {
        let owner = image_override_owner(&app(None));
        assert!(owner.record.is_empty());
        assert_eq!(
            crate::image_scan::update::compose_image_override(&owner, "web", Some("nginx:1.25")),
            None
        );
    }
}
