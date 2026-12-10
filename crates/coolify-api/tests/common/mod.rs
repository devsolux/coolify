//! Shared harness for API contract tests: a fresh database with the upstream
//! baseline schema (Coolify v4.7.9), a small fixture, and helpers to call the router in-process.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use coolify_api::AppState;
use coolify_api::ip::TrustedProxies;
use coolify_api::state::Options;
use coolify_compat::Encrypter;
use coolify_compat::hash_token;
use coolify_db::testing::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;

pub const ACME: i64 = 1;
/// Throwaway test key (same as the encrypter fixture).
pub const APP_KEY: &str = "base64:hPAFGDXpvHW0ZnwoP/YKkC1WJ+9Bv2jZCwc1hGGaI3s=";
/// Password of every fixture user (bcrypt cost 4 hash in SEED).
pub const PASSWORD: &str = "secret-password";
pub const VERSION: &str = coolify_domain::version::COOLIFY_VERSION;
pub const OTHER: i64 = 2;

/// Fixture mirroring compat/reference/seed-fixtures.php.
const SEED: &str = r#"
INSERT INTO instance_settings (id, is_api_enabled) VALUES (0, true);
INSERT INTO teams (id, name, description, personal_team, show_boarding, created_at, updated_at) VALUES
  (0, 'Root Team', 'The root team', true, true, '2026-01-01 00:00:00', '2026-01-01 00:00:00'),
  (1, 'Acme', 'Fixture team', false, false, '2026-01-02 00:00:00', '2026-01-02 00:00:00'),
  (2, 'Other', NULL, true, false, '2026-01-03 00:00:00', '2026-01-03 00:00:00');
INSERT INTO users (id, name, email, password, created_at, updated_at) VALUES
  (0, 'Root', 'root@example.test', '$2y$04$3EUJ/TMAepQkPElj6gMovusWMWBd2XclldAGdQYIBGuB7QCBai9jK', '2026-01-01 00:00:00', '2026-01-01 00:00:00'),
  (1, 'Alice Owner', 'alice@example.test', '$2y$04$3EUJ/TMAepQkPElj6gMovusWMWBd2XclldAGdQYIBGuB7QCBai9jK', '2026-01-02 00:00:00', '2026-01-02 00:00:00'),
  (2, 'Bob Member', 'bob@example.test', '$2y$04$3EUJ/TMAepQkPElj6gMovusWMWBd2XclldAGdQYIBGuB7QCBai9jK', '2026-01-02 00:00:00', '2026-01-02 00:00:00'),
  (3, 'Carol Other', 'carol@example.test', '$2y$04$3EUJ/TMAepQkPElj6gMovusWMWBd2XclldAGdQYIBGuB7QCBai9jK', '2026-01-03 00:00:00', '2026-01-03 00:00:00');
INSERT INTO team_user (team_id, user_id, role) VALUES (0, 0, 'owner'), (1, 1, 'owner'), (1, 2, 'member'), (2, 3, 'owner');
"#;

/// (fixture name, user id, team id as stored, abilities JSON, expires_at)
const TOKENS: &[(&str, i64, &str, &str, Option<&str>)] = &[
    ("root_root", 0, "0", r#"["root"]"#, None),
    ("root_read", 0, "0", r#"["read"]"#, None),
    ("acme_owner_root", 1, "1", r#"["root"]"#, None),
    ("acme_owner_read", 1, "1", r#"["read"]"#, None),
    ("acme_owner_write", 1, "1", r#"["write"]"#, None),
    (
        "acme_owner_sensitive",
        1,
        "1",
        r#"["read","read:sensitive"]"#,
        None,
    ),
    ("acme_member_read", 2, "1", r#"["read"]"#, None),
    ("acme_member_write_legacy", 2, "1", r#"["write"]"#, None),
    (
        "acme_owner_expired",
        1,
        "1",
        r#"["root"]"#,
        Some("2020-01-01 00:00:00"),
    ),
    ("carol_root", 3, "2", r#"["root"]"#, None),
    // Token for a team the user is not a member of.
    ("alice_foreign_team", 1, "2", r#"["read"]"#, None),
    // A write token after `add_access_grants_to_team_members_and_tokens` gave it `delete`.
    ("acme_owner_delete", 1, "1", r#"["write","delete"]"#, None),
];

/// A transport for database hosts that reaches no server.
struct NoServers;

impl coolify_dbhost_control::transport::Transport for NoServers {
    fn run<'a>(
        &'a self,
        _: &'a coolify_remote::Target,
        _: &'a str,
        _: &'static str,
        _: std::time::Duration,
    ) -> coolify_dbhost_control::transport::BoxFuture<
        'a,
        Result<String, coolify_dbhost_control::transport::TransportError>,
    > {
        Box::pin(async {
            Err(coolify_dbhost_control::transport::TransportError(
                "no servers in tests".into(),
            ))
        })
    }

    fn upload<'a>(
        &'a self,
        _: &'a coolify_remote::Target,
        _: &'a std::path::Path,
        _: &'a str,
    ) -> coolify_dbhost_control::transport::BoxFuture<
        'a,
        Result<(), coolify_dbhost_control::transport::TransportError>,
    > {
        Box::pin(async {
            Err(coolify_dbhost_control::transport::TransportError(
                "no servers in tests".into(),
            ))
        })
    }

    fn stream<'a>(
        &'a self,
        _: &'a coolify_remote::Target,
        _: &'a str,
    ) -> coolify_dbhost_control::transport::BoxFuture<
        'a,
        Result<
            coolify_dbhost_control::transport::Output,
            coolify_dbhost_control::transport::TransportError,
        >,
    > {
        Box::pin(async {
            Err(coolify_dbhost_control::transport::TransportError(
                "no servers in tests".into(),
            ))
        })
    }
}

/// The data folder of this test process (`Options::data_dir`): files the API keeps, such as unfinished uploads,
/// stay out of the machine's `/data/coolify-rs`.
pub fn data_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("coolify-rs-test-data-{}", std::process::id()))
}

pub struct Harness {
    pub tdb: TestDb,
    pub app: Router,
    pub state: AppState,
    tokens: Vec<(String, String)>,
}

impl Harness {
    pub async fn new() -> Self {
        Self::with_extra_sql("").await
    }

    pub async fn with_extra_sql(extra: &str) -> Self {
        Self::build(TestDb::new(&format!("{SEED}\n{extra}")).await).await
    }

    async fn build(tdb: TestDb) -> Self {
        Self::build_with(tdb, None, None, None).await
    }

    /// A harness with the plugin host running; `allow_unverified` is `COOLIFY_RS_ALLOW_UNVERIFIED_PLUGINS`.
    pub async fn with_plugins(allow_unverified: bool) -> Self {
        let tdb = TestDb::new(SEED).await;
        let host =
            coolify_plugins::Host::start(tdb.db.clone(), coolify_plugins::Settings::default())
                .await
                .unwrap();
        Self::build_with(tdb, None, None, Some((host, allow_unverified))).await
    }

    /// A harness with the plugin host and the plugin registry at `url`. It trusts the development registry
    /// key and lets downloads reach local addresses, which only tests may do.
    pub async fn with_plugin_registry(allow_unverified: bool, url: String) -> Self {
        let tdb = TestDb::new(SEED).await;
        let settings = coolify_plugins::Settings {
            egress: coolify_plugins::egress::Egress {
                allow_local: true,
                ..Default::default()
            },
            registry: coolify_plugins::registry::Config {
                url,
                keys: vec![coolify_plugins::registry::signing::development_key()],
            },
            ..Default::default()
        };
        let host = coolify_plugins::Host::start(tdb.db.clone(), settings)
            .await
            .unwrap();
        Self::build_with(tdb, None, None, Some((host, allow_unverified))).await
    }

    /// A harness with the plugin host in development mode (uploads and test events allowed) and these
    /// settings. With `egress.allow_local` and `egress.test_routes`, plugins reach local stand-ins for the
    /// services in their manifests, which only tests can arrange.
    pub async fn with_plugin_settings(settings: coolify_plugins::Settings) -> Self {
        let tdb = TestDb::new(SEED).await;
        let host = coolify_plugins::Host::start(tdb.db.clone(), settings)
            .await
            .unwrap();
        Self::build_with(tdb, None, None, Some((host, true))).await
    }

    /// A harness with the plugin host (unverified installs allowed) and remote execution (background jobs).
    #[allow(dead_code)]
    pub async fn with_plugins_and_remote(remote: coolify_remote::Remote) -> Self {
        let tdb = TestDb::new(SEED).await;
        let host =
            coolify_plugins::Host::start(tdb.db.clone(), coolify_plugins::Settings::default())
                .await
                .unwrap();
        Self::build_with(tdb, None, Some(remote), Some((host, true))).await
    }

    /// A harness that also serves the web UI from `dir`.
    pub async fn with_ui(dir: std::path::PathBuf) -> Self {
        Self::build_with(TestDb::new(SEED).await, Some(dir), None, None).await
    }

    /// A harness with remote execution (background jobs) enabled.
    #[allow(dead_code)]
    pub async fn with_remote(remote: coolify_remote::Remote) -> Self {
        Self::build_with(TestDb::new(SEED).await, None, Some(remote), None).await
    }

    /// A harness with database hosts switched on (ADR 0016), their schema created, `extra` applied, and the
    /// given agent builds. Commands are not configured, so tasks never reach a server.
    #[allow(dead_code)]
    pub async fn with_database_hosts(
        extra: &str,
        builds: Result<coolify_dbhost_control::bundle::Bundle, String>,
    ) -> Self {
        let tdb = TestDb::new(&format!("{SEED}\n{extra}")).await;
        coolify_dbhost_control::schema::migrate(&tdb.db)
            .await
            .unwrap();
        let hosts = coolify_dbhost_control::DbHosts::new(
            tdb.db.clone(),
            std::sync::Arc::new(NoServers),
            builds,
        );
        Self::build_full(tdb, None, None, None, Some(hosts)).await
    }

    /// A harness with database hosts switched on and every server reached through the lab of
    /// `coolify_dbhost_control::testing`: the real agent on a fresh Zenyx Cloud 8, rooted in `root`.
    #[allow(dead_code)]
    pub async fn with_database_host_lab(
        extra: &str,
        root: &std::path::Path,
    ) -> (
        Self,
        std::sync::Arc<coolify_dbhost_control::testing::FakeServer>,
    ) {
        let tdb = TestDb::new(&format!("{SEED}\n{extra}")).await;
        coolify_dbhost_control::schema::migrate(&tdb.db)
            .await
            .unwrap();
        let builds = root.join("builds");
        std::fs::create_dir_all(&builds).unwrap();
        let server_root = root.join("server");
        std::fs::create_dir_all(&server_root).unwrap();
        let server = coolify_dbhost_control::testing::FakeServer::new(&server_root);
        let hosts = coolify_dbhost_control::DbHosts::with_timing(
            tdb.db.clone(),
            server.clone(),
            Ok(coolify_dbhost_control::testing::bundle(&builds)),
            coolify_dbhost_control::Timing {
                read_timeout: std::time::Duration::from_secs(5),
                backoff: std::time::Duration::from_millis(10),
                max_backoff: std::time::Duration::from_millis(50),
                max_failures: 3,
                ping: std::time::Duration::from_millis(50),
                poll: std::time::Duration::from_millis(50),
            },
        );
        hosts.set_targets(std::sync::Arc::new(coolify_dbhost_control::testing::Pinned));
        (
            Self::build_full(tdb, None, None, None, Some(hosts)).await,
            server,
        )
    }

    /// A harness with database hosts switched on and reached through `transport` with the agents in `builds`, as
    /// coolify-rs runs them: remote execution on, each server's own SSH target (ADR 0016). For the SSH lab
    /// (`tests/database_hosts_ssh.rs`).
    #[allow(dead_code)]
    pub async fn with_database_hosts_over(
        remote: coolify_remote::Remote,
        transport: std::sync::Arc<dyn coolify_dbhost_control::transport::Transport>,
        builds: Result<coolify_dbhost_control::bundle::Bundle, String>,
        timing: coolify_dbhost_control::Timing,
    ) -> Self {
        let tdb = TestDb::new(SEED).await;
        coolify_dbhost_control::schema::migrate(&tdb.db)
            .await
            .unwrap();
        let hosts =
            coolify_dbhost_control::DbHosts::with_timing(tdb.db.clone(), transport, builds, timing);
        Self::build_full(tdb, None, Some(remote), None, Some(hosts)).await
    }

    /// coolify-rs started again on the same database, as after a restart: a new state and router with `remote` and
    /// `dbhosts`. The old ones are left behind; logins are needed again.
    #[allow(dead_code)]
    pub fn restart(
        &mut self,
        remote: coolify_remote::Remote,
        dbhosts: coolify_dbhost_control::DbHosts,
    ) {
        self.state = state_for(&self.tdb, None, Some(remote), None, Some(dbhosts));
        self.app = coolify_api::router(self.state.clone());
    }

    async fn build_with(
        tdb: TestDb,
        ui_dir: Option<std::path::PathBuf>,
        remote: Option<coolify_remote::Remote>,
        plugins: Option<(coolify_plugins::Host, bool)>,
    ) -> Self {
        Self::build_full(tdb, ui_dir, remote, plugins, None).await
    }

    async fn build_full(
        tdb: TestDb,
        ui_dir: Option<std::path::PathBuf>,
        remote: Option<coolify_remote::Remote>,
        plugins: Option<(coolify_plugins::Host, bool)>,
        dbhosts: Option<coolify_dbhost_control::DbHosts>,
    ) -> Self {
        let mut tokens = Vec::new();
        for (i, (name, user, team, abilities, expires)) in TOKENS.iter().enumerate() {
            let plain = format!("{name}-secret-{i:02}");
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO personal_access_tokens (tokenable_type, tokenable_id, name, token, team_id, abilities, expires_at, created_at, updated_at) \
                 VALUES ('App\\Models\\User', $1, $2, $3, $4, $5, $6::timestamp, now(), now()) RETURNING id",
            )
            .bind(user)
            .bind(name)
            .bind(hash_token(&plain))
            .bind(team)
            .bind(abilities)
            .bind(expires)
            .fetch_one(tdb.db.pool())
            .await
            .unwrap();
            tokens.push((name.to_string(), format!("{id}|{plain}")));
        }
        let state = state_for(&tdb, ui_dir, remote, plugins, dbhosts);
        let app = coolify_api::router(state.clone());
        Self {
            tdb,
            app,
            state,
            tokens,
        }
    }

    pub fn token(&self, name: &str) -> &str {
        &self.tokens.iter().find(|(n, _)| n == name).unwrap().1
    }

    pub async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> Resp {
        let mut b = Request::builder().method(method).uri(path);
        if let Some(t) = token {
            b = b.header("Authorization", format!("Bearer {}", self.token(t)));
        }
        let req = match body {
            Some(v) => b
                .header("Content-Type", "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let ctype = res
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        let allow = res
            .headers()
            .get("allow")
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Resp {
            status,
            ctype,
            allow,
            set_cookie: None,
            csp: None,
            cache_control: None,
            body: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    pub async fn call_bearer(&self, method: &str, path: &str, bearer: &str) -> Resp {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {bearer}"))
            .body(Body::empty())
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Resp {
            status,
            ctype: String::new(),
            allow: None,
            set_cookie: None,
            csp: None,
            cache_control: None,
            body: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    /// Raw request with arbitrary headers; captures `Set-Cookie`.
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> Resp {
        let mut b = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let req = match body {
            Some(v) => b
                .header("Content-Type", "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let set_cookie = res
            .headers()
            .get("set-cookie")
            .map(|v| v.to_str().unwrap().to_string());
        let csp = res
            .headers()
            .get("content-security-policy")
            .map(|v| v.to_str().unwrap().to_string());
        let cache_control = res
            .headers()
            .get("cache-control")
            .map(|v| v.to_str().unwrap().to_string());
        let ctype = res
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Resp {
            status,
            ctype,
            allow: None,
            set_cookie,
            csp,
            cache_control,
            body: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    /// A request with arbitrary headers, answered with every response header.
    #[allow(dead_code)]
    pub async fn raw(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, axum::http::HeaderMap, String) {
        let mut b = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let res = self
            .app
            .clone()
            .oneshot(b.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
    }

    /// Logs in through `/ui/session`; returns (cookie header, csrf token).
    pub async fn ui_login(&self, email: &str) -> (String, String) {
        let r = self
            .request(
                "POST",
                "/ui/session",
                &[],
                Some(serde_json::json!({"email": email, "password": PASSWORD})),
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
        let cookie = r
            .set_cookie
            .clone()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let csrf = r.json()["csrf_token"].as_str().unwrap().to_string();
        (cookie, csrf)
    }

    pub async fn get(&self, path: &str, token: &str) -> Resp {
        self.call("GET", path, Some(token), None).await
    }

    pub async fn finish(self) {
        self.tdb.drop_db().await;
    }
}

/// The state every harness runs with.
fn state_for(
    tdb: &TestDb,
    ui_dir: Option<std::path::PathBuf>,
    remote: Option<coolify_remote::Remote>,
    plugins: Option<(coolify_plugins::Host, bool)>,
    dbhosts: Option<coolify_dbhost_control::DbHosts>,
) -> AppState {
    AppState::with_options(
        tdb.db.clone(),
        VERSION.into(),
        TrustedProxies::default(),
        Options {
            encrypter: Some(Encrypter::new(APP_KEY).unwrap()),
            ui_dir,
            remote,
            allow_unverified_plugins: plugins.as_ref().is_some_and(|(_, a)| *a),
            plugins: plugins.map(|(h, _)| h),
            dbhosts,
            // The suites send many requests that must fail; `ThrottleFailedApiRequests`
            // has its own tests.
            failed_api_request_limit: Some(0),
            data_dir: data_dir(),
            ..Options::default()
        },
    )
}

#[derive(Debug)]
pub struct Resp {
    pub status: StatusCode,
    pub ctype: String,
    pub allow: Option<String>,
    pub set_cookie: Option<String>,
    pub csp: Option<String>,
    pub cache_control: Option<String>,
    pub body: String,
}

impl Resp {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }

    #[track_caller]
    pub fn assert(&self, status: u16, body: &str) {
        assert_eq!(self.status.as_u16(), status, "body: {}", self.body);
        assert_eq!(self.body, body);
    }
}
