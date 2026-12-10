//! `StartProxy`, `StopProxy`, `RestartProxyJob`, `CheckProxy`,
//! `ProxyStatusChangedNotification` and the proxy methods of `Server`
//! (`setupDefaultRedirect`, `setupDynamicProxyConfiguration`, `changeProxy`, ...).

use base64::Engine as _;
use coolify_compat::yaml::{self, PhpValue};
use coolify_db::destinations;
use coolify_db::resource_ops::{self, MaintenanceResource};
use coolify_db::server_ops as ops;
use coolify_db::servers::ColumnValue;
use coolify_remote::{RunOptions, Stream};
use serde_json::{Value, json};

use super::proxy_config::{
    self as config, SaveError, TRAEFIK_LOGROTATE_CONTAINER, get_proxy_configuration,
    save_proxy_configuration,
};
use super::{BASE_CONFIG_DIR, Srv, shell_arg};
use crate::Jobs;
use crate::databases::common::{docker_stop_command, server_docker_config_prefix};

/// `Server::PROXY_ERROR_PAGE_CONTAINER`.
pub const PROXY_ERROR_PAGE_CONTAINER: &str = "coolify-proxy-error-pages";
/// `Server::PROXY_ERROR_PAGE_IMAGE`.
const PROXY_ERROR_PAGE_IMAGE: &str = "busybox:musl";
/// `Server::PROXY_ERROR_PAGE_MAX_BYTES`.
pub const PROXY_ERROR_PAGE_MAX_BYTES: usize = 1_048_576;
/// `view('proxy.error-page')->render()`.
const DEFAULT_ERROR_PAGE: &str = include_str!("error-page.html");

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

/// `dockerNetworkEnsureCommand`.
pub fn docker_network_ensure_command(network: &str, overlay: bool, quiet_create: bool) -> String {
    let safe = shell_arg(network);
    let flags = if overlay {
        "--driver overlay --attachable"
    } else {
        "--attachable"
    };
    let quiet = if quiet_create { " >/dev/null" } else { "" };
    format!(
        "docker network inspect {safe} >/dev/null 2>&1 || docker network create {flags} {safe}{quiet}"
    )
}

/// `dockerProxyNetworkEnsureCommand` (v4.7.9): creates a bridge network that the proxy receives
/// traffic from, with IPv6 when Docker can allocate it. On an IPv4-only network, Docker forwards
/// IPv6 clients through docker-proxy, so the proxy sees the bridge gateway instead of the client
/// address. Falls back to IPv4 only when IPv6 is not available, or when Docker reports the IPv6
/// gateway with a prefix length (Docker 27.0 to 28.0.0), which the Docker CLI and Compose in the
/// helper image cannot read. An existing network is not changed.
///
/// It is one `sh -c` script that always exits 0, so the sudo parser only puts sudo in front. Do
/// not add a suffix such as `|| true`: then the parser adds sudo inside the script.
pub fn docker_proxy_network_ensure_command(network: &str) -> String {
    let script = format!(
        "net={}\n{}",
        shell_arg(network),
        r#"docker network inspect "$net" >/dev/null 2>&1 && exit 0
if docker network create --attachable --ipv6 "$net" >/dev/null 2>&1; then
    case "$(docker network inspect --format '{{range .IPAM.Config}}{{.Gateway}} {{end}}' "$net" 2>/dev/null)" in
        */*) docker network rm "$net" >/dev/null 2>&1 && docker network create --attachable "$net" >/dev/null ;;
    esac
else
    docker network create --attachable "$net" >/dev/null
fi
exit 0"#
    );
    // `escapeShellValue()`.
    format!("sh -c {}", shell_arg(&script))
}

/// `dockerCommandIgnoringError`.
fn docker_command_ignoring_error(command: &str, ignored: &str) -> String {
    let script = format!(
        "output=$({command} 2>&1); exit_code=$?; if [ \"$exit_code\" -ne 0 ] && printf '%s' \"$output\" | grep -Eq {}; then exit 0; fi; if [ \"$exit_code\" -ne 0 ]; then printf '%s\\n' \"$output\" >&2; else printf '%s\\n' \"$output\"; fi; exit $exit_code",
        shell_arg(ignored)
    );
    format!("bash -c {}", shell_arg(&script))
}

/// `dockerNetworkRemoveCommand`.
pub fn docker_network_remove_command(network: &str) -> String {
    docker_command_ignoring_error(
        &format!("docker network rm {}", shell_arg(network)),
        "network .* not found",
    )
}

/// `dockerRemoveCommand`.
pub fn docker_remove_command(container: &str) -> String {
    docker_command_ignoring_error(
        &format!("docker rm -f {}", shell_arg(container)),
        "No such container:",
    )
}

/// `getContainerStatus($server, $container)`.
pub async fn container_status(srv: &Srv, container: &str) -> String {
    let swarm = srv.info.is_swarm();
    // v4.7.9 `buildContainerStatusCommand()`: bounded on the server, 30s local wait.
    let command = coolify_remote::shell::with_timeout(
        &if swarm {
            format!(
                "docker service ls --filter {} --format '{{{{json .}}}}' ",
                shell_arg(&format!("name={container}"))
            )
        } else {
            format!(
                "docker inspect --format '{{{{json .}}}}' {}",
                shell_arg(container)
            )
        },
        20,
    );
    let Some(output) = srv
        .run_timeout(
            &[command],
            "proxy.container_status",
            std::time::Duration::from_secs(30),
        )
        .await
    else {
        return "exited".into();
    };
    let first: Option<Value> = output
        .lines()
        .find(|l| !l.is_empty())
        .and_then(|l| serde_json::from_str(l).ok());
    let Some(first) = first else {
        return "exited".into();
    };
    if swarm {
        let replicas = first.get("Replicas").and_then(Value::as_str).unwrap_or("");
        let mut parts = replicas.split('/');
        let active: i64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let total: i64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        if active == total {
            "running".into()
        } else {
            "starting".into()
        }
    } else {
        first
            .pointer("/State/Status")
            .and_then(Value::as_str)
            .unwrap_or("exited")
            .to_string()
    }
}

/// `collectDockerNetworksByServer()['allNetworks']`.
async fn all_networks(srv: &Srv) -> Result<Vec<String>, String> {
    let mut all = srv.destination_networks().await?;
    // Service and Compose application networks.
    let services = ops::services_on_server(srv.db(), srv.id())
        .await
        .map_err(|e| e.to_string())?;
    for s in &services {
        if let Some(uuid) = s.get("uuid").and_then(Value::as_str) {
            // v4.7.10 `$service->proxyNetworks()`: also the external networks of its Compose file.
            all.extend(crate::services::proxy_networks(
                uuid,
                s.get("docker_compose_raw").and_then(Value::as_str),
            ));
        }
    }
    let apps = ops::applications_for_cleanup(srv.db(), srv.id())
        .await
        .map_err(|e| e.to_string())?;
    for (_, uuid, _, _, build_pack) in &apps {
        if build_pack.as_deref() == Some("dockercompose") {
            all.push(uuid.clone());
        }
    }
    let valid = |n: &String| {
        !n.is_empty()
            && n != "default"
            && n != "host"
            && n.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    let mut out: Vec<String> = Vec::new();
    for n in all.into_iter().filter(valid) {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    if out.is_empty() {
        out.push(
            if srv.info.is_swarm() {
                "coolify-overlay"
            } else {
                "coolify"
            }
            .to_string(),
        );
    }
    Ok(out)
}

/// `ensureProxyNetworksExist`.
async fn ensure_proxy_networks_exist(srv: &Srv) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for n in all_networks(srv).await? {
        let safe = shell_arg(&n);
        out.push(format!("echo 'Ensuring network {safe} exists...'"));
        // v4.7.9: a bridge network gets IPv6 when Docker can allocate it.
        out.push(if srv.info.is_swarm() {
            docker_network_ensure_command(&n, true, false)
        } else {
            docker_proxy_network_ensure_command(&n)
        });
    }
    Ok(out)
}

/// `ensureProxyNetworksExist` for callers outside this module.
pub async fn ensure_proxy_networks_exist_public(srv: &Srv) -> Result<Vec<String>, String> {
    ensure_proxy_networks_exist(srv).await
}

/// `connectProxyToNetworks`.
async fn connect_proxy_to_networks(srv: &Srv) -> Result<Vec<String>, String> {
    if srv.info.is_swarm() {
        let mut out = Vec::new();
        for n in all_networks(srv).await? {
            let safe = shell_arg(&n);
            out.push(docker_network_ensure_command(&n, true, true));
            out.push(format!(
                "docker network connect {safe} coolify-proxy >/dev/null 2>&1 || true"
            ));
            out.push(format!(
                "echo 'Successfully connected coolify-proxy to {safe} network.'"
            ));
        }
        return Ok(out);
    }
    Ok([
        r#"for network in $(docker inspect $(docker ps -a --filter label=coolify.managed=true --format "{{.ID}}") --format='{{range $network, $_ := .NetworkSettings.Networks}}{{println $network}}{{end}}' 2>/dev/null | sort -u); do"#,
        r#"    if [ -z "$network" ] || [ "$network" = "bridge" ] || [ "$network" = "host" ] || [ "$network" = "none" ] || [ "$network" = "default" ]; then"#,
        "        continue",
        "    fi",
        r#"    if docker network inspect "$network" >/dev/null 2>&1; then"#,
        r#"        docker network connect "$network" coolify-proxy >/dev/null 2>&1 || true"#,
        "    fi",
        "done",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect())
}

/// `Server::caddyBaseCaddyfile()` before the proxy runs; `setupMaintenancePages` adds the blocks.
fn caddy_base_caddyfile() -> String {
    "import /dynamic/*.caddy\n".to_string()
}

/// `StartProxy::startCommands`.
pub async fn start_commands(srv: &Srv) -> Result<Vec<String>, String> {
    let proxy_path = srv.proxy_path();
    let compose_file = format!("{}/docker-compose.yml", proxy_path.trim_end_matches('/'));
    let mut c: Vec<String> = Vec::new();
    if srv.is_swarm_manager() {
        c.extend([
            format!("mkdir -p {proxy_path}/dynamic"),
            "echo 'Creating required Docker Compose file.'".to_string(),
            "echo 'Starting coolify-proxy.'".to_string(),
            format!("docker stack deploy --detach=true -c {compose_file} coolify-proxy"),
            "echo 'Successfully started coolify-proxy.'".to_string(),
        ]);
        return Ok(c);
    }
    let caddyfile = b64(&caddy_base_caddyfile());
    c.extend([
        format!("mkdir -p {proxy_path}/dynamic"),
        format!("echo '{caddyfile}' | base64 -d | tee {proxy_path}/dynamic/Caddyfile > /dev/null"),
        "echo 'Creating required Docker Compose file.'".to_string(),
        "echo 'Pulling docker image.'".to_string(),
        format!(
            "{}docker compose -f {compose_file} pull",
            server_docker_config_prefix(&srv.info)
        ),
        r#"if docker ps -a --format "{{.Names}}" | grep -q "^coolify-proxy$"; then"#.to_string(),
        "    echo 'Stopping and removing existing coolify-proxy.'".to_string(),
        format!(
            "    {} 2>/dev/null || true",
            docker_stop_command(30, "coolify-proxy", srv.info.docker_version())
        ),
        "    docker rm -f coolify-proxy 2>/dev/null || true".to_string(),
        "    # Wait for container to be fully removed".to_string(),
        "    for i in {1..10}; do".to_string(),
        r#"        if ! docker ps -a --format "{{.Names}}" | grep -q "^coolify-proxy$"; then"#
            .to_string(),
        "            break".to_string(),
        "        fi".to_string(),
        r#"        echo "Waiting for coolify-proxy to be removed... ($i/10)""#.to_string(),
        "        sleep 1".to_string(),
        "    done".to_string(),
        "    echo 'Successfully stopped and removed existing coolify-proxy.'".to_string(),
        "fi".to_string(),
    ]);
    if srv.proxy_type() != Some("TRAEFIK") {
        c.push(format!(
            "docker rm -f {TRAEFIK_LOGROTATE_CONTAINER} 2>/dev/null || true"
        ));
    }
    c.extend(ensure_proxy_networks_exist(srv).await?);
    c.extend([
        "echo 'Starting coolify-proxy.'".to_string(),
        format!("docker compose -f {compose_file} up -d --wait --remove-orphans"),
        "echo 'Successfully started coolify-proxy.'".to_string(),
    ]);
    c.extend(connect_proxy_to_networks(srv).await?);
    Ok(c)
}

/// `markProxyConfigurationApplied`.
async fn mark_configuration_applied(srv: &mut Srv, configuration: &str) -> Result<(), String> {
    srv.proxy_set(
        "last_applied_settings",
        json!(config::config_hash(configuration)),
    );
    srv.proxy_set("certificates_restart_required", json!(false));
    srv.save_proxy().await
}

/// `remote_process(...)`: runs the commands as an `activity_log` entry and streams the output.
async fn remote_process(srv: &Srv, commands: &[String], op: &'static str) -> Result<(), String> {
    let activity = queue_activity(srv, op, None).await?;
    run_activity(srv, activity, commands, op).await
}

/// The queued `activity_log` entry of `remote_process(...)`, which the page's activity monitor follows.
pub(crate) async fn queue_activity(
    srv: &Srv,
    op: &'static str,
    type_uuid: Option<&str>,
) -> Result<i64, String> {
    let mut props = json!({
        "server_uuid": srv.row.uuid,
        "type": "inline",
        "status": "queued",
        "team_id": srv.info.team_id,
        "operation": op,
    });
    if let Some(uuid) = type_uuid {
        props["type_uuid"] = json!(uuid);
    }
    coolify_db::server_ops::insert_server_activity(srv.db(), srv.id(), &props, Jobs::now())
        .await
        .map_err(|e| e.to_string())
}

/// `CoolifyTask`: runs the commands of a queued activity and streams the output into it.
pub(crate) async fn run_activity(
    srv: &Srv,
    activity: i64,
    commands: &[String],
    op: &'static str,
) -> Result<(), String> {
    let db = srv.db().clone();
    let target = match srv.target().await {
        Ok(t) => t,
        Err(e) => {
            let merge = json!({"status": "error", "exitCode": 1, "error": e});
            let _ =
                coolify_db::databases::update_activity(&db, activity, &merge, None, Jobs::now())
                    .await;
            return Err(e);
        }
    };
    let _ = coolify_db::databases::update_activity(
        &db,
        activity,
        &json!({"status": "in_progress"}),
        None,
        Jobs::now(),
    )
    .await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(Stream, String)>();
    let writer_db = db.clone();
    let writer = tokio::spawn(async move {
        let mut entries: Vec<Value> = Vec::new();
        while let Some((stream, chunk)) = rx.recv().await {
            let output = coolify_compat::redact::redact_text(&chunk, &[], &[]);
            if output.is_empty() {
                continue;
            }
            entries.push(json!({"type": stream.as_str(), "output": output, "batch": 1, "order": entries.len() + 1}));
            let _ = coolify_db::databases::update_activity(
                &writer_db,
                activity,
                &json!({}),
                Some(&serde_json::to_string(&entries).unwrap_or_default()),
                Jobs::now(),
            )
            .await;
        }
    });
    let result = srv
        .jobs
        .remote()
        .run_streaming(&target, commands, RunOptions::op(op), tx)
        .await;
    let _ = writer.await;
    let merge = match &result {
        Ok(_) => json!({"status": "finished", "exitCode": 0}),
        Err(e) => json!({"status": "error", "exitCode": e.code.unwrap_or(1), "error": e.message}),
    };
    let _ = coolify_db::databases::update_activity(&db, activity, &merge, None, Jobs::now()).await;
    result.map(|_| ()).map_err(|e| e.message)
}

/// `StartProxy::handle`. With `run_async` the commands run after this returns,
/// followed by the `ProxyStatusChanged` handling.
pub async fn start_proxy(
    srv: &mut Srv,
    run_async: bool,
    force: bool,
    restarting: bool,
) -> Result<(), String> {
    let _ = restarting;
    let proxy_type = srv.proxy_type().map(str::to_string);
    if (proxy_type.is_none()
        || proxy_type.as_deref() == Some("NONE")
        || srv.force_stop()
        || srv.info.is_build_server())
        && !force
    {
        return Ok(());
    }
    refuse_on_database_host(srv).await?;
    let configuration = get_proxy_configuration(srv, false).await?;
    if configuration.is_empty() {
        return Err("Configuration is not synced".to_string());
    }
    config::ports_from_configuration(&configuration).map_err(|e| e.0)?;
    srv.proxy_set("status", json!("starting"));
    srv.save_proxy().await?;
    srv.refresh().await?;
    save_proxy_configuration(srv, &configuration)
        .await
        .map_err(|e| e.to_string())?;
    mark_configuration_applied(srv, &configuration).await?;
    let commands = start_commands(srv).await?;
    if run_async {
        srv.mark_proxy_transition_started();
        let id = srv.id();
        let jobs = srv.jobs.clone();
        tokio::spawn(async move {
            let Ok(s) = Srv::load(&jobs, id).await else {
                return;
            };
            if let Err(e) = remote_process(&s, &commands, "proxy.start").await {
                tracing::warn!(server_id = id, error = %e, "proxy start failed");
            }
            let _ = proxy_status_changed(&jobs, id).await;
        });
    } else {
        srv.run(&commands, "proxy.start").await?;
        if let Some(t) = &proxy_type {
            srv.proxy_set("type", json!(t));
            srv.save_proxy().await?;
        }
        proxy_status_changed(&srv.jobs.clone(), srv.id()).await?;
        srv.refresh().await?;
    }
    Ok(())
}

/// `StopProxy::handle`.
pub async fn stop_proxy(
    srv: &mut Srv,
    force_stop: bool,
    timeout: u32,
    restarting: bool,
) -> Result<(), String> {
    let container = if srv.info.is_swarm() {
        "coolify-proxy_traefik"
    } else {
        "coolify-proxy"
    };
    srv.proxy_set("status", json!("stopping"));
    srv.save_proxy().await?;
    let mut commands = vec![
        format!(
            "{} 2>/dev/null || true",
            docker_stop_command(timeout, container, srv.info.docker_version())
        ),
        format!("docker rm -f {container} 2>/dev/null || true"),
        format!("docker rm -f {TRAEFIK_LOGROTATE_CONTAINER} 2>/dev/null || true"),
    ];
    if !srv.info.is_swarm() {
        commands.push(format!(
            "docker rm -f {PROXY_ERROR_PAGE_CONTAINER} 2>/dev/null || true"
        ));
    }
    commands.extend([
        "# Wait for container to be fully removed".to_string(),
        "for i in {1..10}; do".to_string(),
        format!(
            "    if ! docker ps -a --format \"{{{{.Names}}}}\" | grep -q \"^{container}$\"; then"
        ),
        "        break".to_string(),
        "    fi".to_string(),
        "    sleep 1".to_string(),
        "done".to_string(),
    ]);
    let _ = srv.run_quiet(&commands, "proxy.stop").await;
    srv.proxy_set("force_stop", json!(force_stop));
    srv.proxy_set("status", json!("exited"));
    srv.save_proxy().await?;
    if !restarting {
        proxy_status_changed(&srv.jobs.clone(), srv.id()).await?;
    }
    Ok(())
}

/// coolify-rs's own rule (ADR 0016): no Coolify proxy on a dedicated database host, with the feature on or off. The
/// coolify-rs server keeps its proxy when it is a shared host (ADR 0021).
async fn refuse_on_database_host(srv: &Srv) -> Result<(), String> {
    if srv.is_localhost() {
        return Ok(());
    }
    match coolify_dbhost_control::guard::is_database_host(srv.db(), srv.id()).await {
        Ok(false) => Ok(()),
        Ok(true) => Err(coolify_dbhost_control::guard::PROXY_REFUSED.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// `RestartProxyJob::handle` and `buildRestartCommands`.
pub async fn restart_proxy(jobs: &Jobs, server_id: i64) -> Result<(), String> {
    let mut srv = Srv::load(jobs, server_id).await?;
    refuse_on_database_host(&srv).await?;
    let lock = format!("restart-proxy-{}", srv.row.uuid);
    if !super::MARKS.add(lock.clone(), std::time::Duration::from_secs(120)) {
        return Ok(());
    }
    let result = restart_inner(&mut srv).await;
    if let Err(e) = &result {
        srv.mark_proxy_transition_finished();
        // An invalid configuration leaves the status as it is (`InvalidArgumentException`).
        if !matches!(e, RestartError::InvalidPorts(_))
            && let Ok(mut s) = Srv::load(jobs, server_id).await
        {
            s.proxy_set("status", json!("error"));
            let _ = s.save_proxy().await;
        }
    }
    super::MARKS.forget(&lock);
    result.map_err(|e| match e {
        RestartError::InvalidPorts(m) | RestartError::Other(m) => m,
    })
}

#[derive(Debug)]
enum RestartError {
    InvalidPorts(String),
    Other(String),
}

impl From<String> for RestartError {
    fn from(e: String) -> Self {
        Self::Other(e)
    }
}

async fn restart_inner(srv: &mut Srv) -> Result<(), RestartError> {
    let configuration = get_proxy_configuration(srv, false).await?;
    if configuration.is_empty() {
        return Err(RestartError::Other(
            "Configuration is not synced".to_string(),
        ));
    }
    config::ports_from_configuration(&configuration)
        .map_err(|e| RestartError::InvalidPorts(e.0))?;
    srv.mark_proxy_transition_started();
    srv.proxy_set("status", json!("restarting"));
    srv.proxy_set("force_stop", json!(false));
    srv.save_proxy().await?;
    save_proxy_configuration(srv, &configuration)
        .await
        .map_err(|e: SaveError| RestartError::Other(e.to_string()))?;
    mark_configuration_applied(srv, &configuration).await?;
    // v4.7.9 `buildRestartCommands()`: the start commands replace the running proxy only after
    // the image pull, so a failed pull keeps it running.
    let commands = start_commands(srv).await?;
    let id = srv.id();
    let jobs = srv.jobs.clone();
    tokio::spawn(async move {
        let Ok(s) = Srv::load(&jobs, id).await else {
            return;
        };
        if let Err(e) = remote_process(&s, &commands, "proxy.restart").await {
            tracing::warn!(server_id = id, error = %e, "proxy restart failed");
        }
        let _ = proxy_status_changed(&jobs, id).await;
    });
    Ok(())
}

/// `ProxyStatusChangedNotification::handle`.
pub async fn proxy_status_changed(jobs: &Jobs, server_id: i64) -> Result<(), String> {
    let mut srv = Srv::load(jobs, server_id).await?;
    srv.mark_proxy_transition_finished();
    let status = container_status(&srv, "coolify-proxy").await;
    srv.proxy_set("status", json!(status));
    srv.save_proxy().await?;
    if status == "running" {
        setup_default_redirect(&srv).await?;
        setup_maintenance_pages(&srv).await?;
        setup_dynamic_proxy_configuration(&srv).await?;
        srv.proxy_set("force_stop", json!(false));
        srv.save_proxy().await?;
        if srv.proxy_type() == Some("TRAEFIK") {
            let j = jobs.clone();
            tokio::spawn(async move {
                if let Err(e) = super::checks::check_traefik_version(&j, server_id).await {
                    tracing::warn!(server_id, error = %e, "traefik version check failed");
                }
            });
        }
    }
    if status == "created" {
        srv.run(
            &[docker_remove_command("coolify-proxy")],
            "proxy.remove_created",
        )
        .await?;
    }
    Ok(())
}

/// `Server::usesProxyErrorPage`.
fn uses_proxy_error_page(srv: &Srv) -> bool {
    !srv.info.is_swarm()
        && matches!(srv.proxy_type(), Some("TRAEFIK" | "CADDY"))
        && srv.proxy.get("redirect_enabled") != Some(&Value::Bool(false))
        && srv
            .proxy
            .get("redirect_url")
            .and_then(Value::as_str)
            .is_none_or(|u| u.trim().is_empty())
}

/// `Server::uploadProxyFile`. Upstream copies with scp; here the content goes
/// through the script in pieces, with the same result on the server.
async fn upload_proxy_file(srv: &Srv, path: &str, contents: &str) -> Result<(), String> {
    let mut upload = String::from("/tmp/coolify-upload-");
    for _ in 0..16 {
        upload.push(char::from_digit(rand::random::<u32>() % 16, 16).unwrap_or('0'));
    }
    let encoded = b64(contents);
    let mut commands = vec![format!(": > {upload}")];
    for piece in encoded.as_bytes().chunks(65_536) {
        commands.push(format!(
            "echo '{}' | base64 -d >> {upload}",
            String::from_utf8_lossy(piece)
        ));
    }
    commands.push(format!("mv -f {upload} {path}"));
    commands.push(format!("chmod 644 {path}"));
    srv.run(&commands, "proxy.upload_file").await.map(|_| ())
}

/// `Server::setupProxyErrorPageContainer`.
async fn setup_proxy_error_page_container(srv: &Srv) -> Result<(), String> {
    if srv.info.is_swarm() {
        return Ok(());
    }
    let container = PROXY_ERROR_PAGE_CONTAINER;
    let in_maintenance = !resource_ops::maintenance_resources(&srv.jobs.0.db, srv.row.id)
        .await
        .map_err(|e| e.to_string())?
        .is_empty();
    if !uses_proxy_error_page(srv) && !in_maintenance {
        srv.run(
            &[format!("docker rm -f {container} >/dev/null 2>&1 || true")],
            "proxy.error_page",
        )
        .await?;
        return Ok(());
    }
    let path = format!("{BASE_CONFIG_DIR}/proxy/error-pages");
    srv.run(&[format!("mkdir -p {path}")], "proxy.error_page")
        .await?;
    let html = srv
        .str_column("proxy_error_page")
        .filter(|p| !p.trim().is_empty())
        .unwrap_or(DEFAULT_ERROR_PAGE);
    upload_proxy_file(srv, &format!("{path}/503.html"), html).await?;
    srv.run(
        &[
            docker_proxy_network_ensure_command("coolify"),
            format!(
                "docker start {container} >/dev/null 2>&1 || docker run -d --name {container} --network coolify --restart unless-stopped --label coolify.managed=true -v {path}:/www:ro {PROXY_ERROR_PAGE_IMAGE} httpd -f -p 80 -h /www"
            ),
            "docker network connect coolify coolify-proxy >/dev/null 2>&1 || true".to_string(),
        ],
        "proxy.error_page",
    )
    .await?;
    Ok(())
}

/// `view('proxy.maintenance-page')->render()`.
const DEFAULT_MAINTENANCE_PAGE: &str = include_str!("maintenance-page.html");

/// `maintenanceRoutes()` of one resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceRoute {
    pub scheme: String,
    pub host: String,
    pub path: String,
    pub force_https: bool,
}

/// `Url::fromString($url)` for what `maintenanceRoutes()` reads, and its checks: `None` skips it.
fn maintenance_route(url: &str, force_https: bool) -> Option<MaintenanceRoute> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let host = authority.split(':').next().unwrap_or_default();
    let path = if path.is_empty() { "/" } else { path };
    let host_ok = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && host
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && host
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    let path_ok = path.starts_with('/')
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._~%-".contains(c));
    (host_ok && path_ok).then(|| MaintenanceRoute {
        scheme: scheme.to_owned(),
        host: host.to_owned(),
        path: path.to_owned(),
        force_https,
    })
}

/// `maintenanceRoutes()`: valid and unique.
fn maintenance_routes(domains: &[(String, bool)]) -> Vec<MaintenanceRoute> {
    let mut routes: Vec<MaintenanceRoute> = Vec::new();
    for (url, force) in domains {
        if let Some(r) = maintenance_route(url, *force)
            && !routes
                .iter()
                .any(|o| o.scheme == r.scheme && o.host == r.host && o.path == r.path)
        {
            routes.push(r);
        }
    }
    routes
}

/// One of `maintenanceTraefikRouters()`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MaintenanceRouter {
    name: String,
    rule: String,
    entry_points: Option<Vec<String>>,
    /// `('certResolver' | 'options', value)`.
    tls: Option<(&'static str, String)>,
    priority: i64,
}

/// `maintenanceProxyLabels()`: the container labels the proxy routes the resource with, when
/// the user edits them.
fn maintenance_proxy_labels(resource: &MaintenanceResource) -> Option<Vec<String>> {
    let custom = resource.custom_labels.as_deref()?;
    let labels = crate::applications::compose::decode_base64_labels(custom)
        .unwrap_or_else(|| custom.to_owned());
    // `preg_split("/\r\n|\n|\r/", $labels)`.
    Some(
        labels
            .replace("\r\n", "\n")
            .split(['\n', '\r'])
            .map(str::to_owned)
            .collect(),
    )
}

/// `maintenanceLabelValues()`: `key=value` labels in order; a later label replaces an earlier one.
fn maintenance_label_values(labels: &[String]) -> Vec<(String, String)> {
    let mut values: Vec<(String, String)> = Vec::new();
    for label in labels {
        let label = label.trim();
        if label.starts_with('#') {
            continue;
        }
        let Some((key, value)) = label.split_once('=') else {
            continue;
        };
        let key = key.trim().to_owned();
        match values.iter_mut().find(|(k, _)| *k == key) {
            Some(entry) => entry.1 = value.to_owned(),
            None => values.push((key, value.to_owned())),
        }
    }
    values
}

/// PHP `is_numeric()` then `(int)`, for a router priority.
fn numeric_priority(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    trimmed.parse::<i64>().ok().or_else(|| {
        trimmed
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(|f| f as i64)
    })
}

/// `maintenanceTraefikRoutersFromLabels()`: each label router gets a maintenance router with the
/// same rule, so wildcard and custom rules also match.
fn maintenance_traefik_routers_from_labels(labels: &[String]) -> Vec<MaintenanceRouter> {
    let values = maintenance_label_values(labels);
    let enabled = values
        .iter()
        .find(|(k, _)| k == "traefik.enable")
        .is_none_or(|(_, v)| v.to_lowercase() != "false");
    if !enabled {
        return Vec::new();
    }
    // Router name -> its options, in the order of the labels.
    let mut routers: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for (key, value) in &values {
        let Some(rest) = key.strip_prefix("traefik.http.routers.") else {
            continue;
        };
        let Some((name, option)) = rest.split_once('.') else {
            continue;
        };
        let valid_name = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid_name || option.is_empty() {
            continue;
        }
        let entry = (option.to_owned(), value.clone());
        match routers.iter_mut().find(|(n, _)| n == name) {
            Some((_, options)) => options.push(entry),
            None => routers.push((name.to_owned(), vec![entry])),
        }
    }
    routers
        .into_iter()
        .filter_map(|(name, options)| {
            let rule = options
                .iter()
                .rev()
                .find(|(k, _)| k == "rule")
                .map(|(_, v)| v.clone())
                .filter(|r| !r.trim().is_empty())?;
            // `array_change_key_case($router)`.
            let option = |wanted: &str| {
                options
                    .iter()
                    .rev()
                    .find(|(k, _)| k.to_lowercase() == wanted)
                    .map(|(_, v)| v.as_str())
            };
            fn filled(v: Option<&str>) -> Option<&str> {
                v.filter(|v| !v.trim().is_empty())
            }
            let has_tls = options
                .iter()
                .any(|(k, _)| k.to_lowercase().starts_with("tls."))
                || option("tls").is_some_and(|v| v.to_lowercase() == "true");
            let tls = has_tls.then(|| match filled(option("tls.certresolver")) {
                Some(resolver) => ("certResolver", resolver.to_owned()),
                None => (
                    "options",
                    option("tls.options").unwrap_or("default").to_owned(),
                ),
            });
            let entry_points = filled(option("entrypoints")).map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|e| !e.is_empty() && *e != "0")
                    .map(str::to_owned)
                    .collect()
            });
            let priority = option("priority")
                .and_then(numeric_priority)
                .unwrap_or_else(|| i64::try_from(rule.len()).unwrap_or(0));
            Some(MaintenanceRouter {
                name,
                rule,
                entry_points,
                tls,
                priority: priority + 1,
            })
        })
        .collect()
}

/// `maintenanceTraefikRouters()`: the Traefik routers that show the maintenance page.
fn maintenance_traefik_routers(resource: &MaintenanceResource) -> Vec<MaintenanceRouter> {
    if let Some(labels) = maintenance_proxy_labels(resource) {
        return maintenance_traefik_routers_from_labels(&labels);
    }
    let mut routers = Vec::new();
    for (index, route) in maintenance_routes(&resource.domains).iter().enumerate() {
        let rule = format!("Host(`{}`) && PathPrefix(`{}`)", route.host, route.path);
        let priority = i64::try_from(rule.len()).unwrap_or(0) + 1;
        routers.push(MaintenanceRouter {
            name: format!("{index}-http"),
            rule: rule.clone(),
            entry_points: Some(vec!["http".to_owned()]),
            tls: None,
            priority,
        });
        if route.scheme == "https" {
            routers.push(MaintenanceRouter {
                name: format!("{index}-https"),
                rule,
                entry_points: Some(vec!["https".to_owned()]),
                tls: Some(("certResolver", "letsencrypt".to_owned())),
                priority,
            });
        }
    }
    routers
}

/// `maintenanceCaddySites()`: Caddy site addresses and path matchers that show the maintenance
/// page. A site address must be the same as in the labels, so caddy-docker-proxy merges both
/// into one site block.
fn maintenance_caddy_sites(resource: &MaintenanceResource) -> Vec<(String, String)> {
    let Some(labels) = maintenance_proxy_labels(resource) else {
        return maintenance_routes(&resource.domains)
            .iter()
            .map(|route| {
                // `caddySiteAddress()`.
                let address = if route.scheme == "https" && !route.force_https {
                    format!("http://{0}, https://{0}", route.host)
                } else {
                    format!("{}://{}", route.scheme, route.host)
                };
                (address, format!("{}*", route.path))
            })
            .collect();
    };
    // `maintenanceCaddySitesFromLabels()`.
    let values = maintenance_label_values(&labels);
    let value = |key: &str| {
        values
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    values
        .iter()
        .filter(|(key, _)| {
            key == "caddy"
                || key
                    .strip_prefix("caddy_")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .filter_map(|(key, address)| {
            let address = address.trim();
            let path = value(&format!("{key}.handle_path"))
                .or_else(|| value(&format!("{key}.handle")))
                .map(str::trim)
                .filter(|p| !p.is_empty() && *p != "0")
                .unwrap_or("/*");
            // The values go into the Caddyfile as plain text.
            let address_ok = !address.is_empty()
                && address
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".*:/_[], -".contains(c));
            let path_ok = path.starts_with('/')
                && path
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/._~%*-".contains(c));
            (address_ok && path_ok).then(|| (address.to_owned(), path.to_owned()))
        })
        .collect()
}

/// `Server::maintenanceTraefikConfiguration`: routers that use the same rule as the resource
/// routers (from the domains, or from custom labels), with a priority one higher.
fn maintenance_traefik_configuration(resources: &[MaintenanceResource]) -> Option<String> {
    let mut routers: Vec<(String, PhpValue)> = Vec::new();
    let mut middlewares: Vec<(String, PhpValue)> = Vec::new();
    for resource in resources {
        let routes = maintenance_traefik_routers(resource);
        if routes.is_empty() {
            continue;
        }
        let middleware = format!("coolify-maintenance-{}", resource.uuid);
        middlewares.push((
            middleware.clone(),
            PhpValue::map([(
                "errors",
                PhpValue::map([
                    ("status", PhpValue::strings(["503"])),
                    ("service", PhpValue::Str("coolify-maintenance-pages".into())),
                    (
                        "query",
                        PhpValue::Str(format!("/maintenance-{}.html", resource.uuid)),
                    ),
                ]),
            )]),
        ));
        for route in &routes {
            // `array_filter([...], fn ($value) => $value !== null)`.
            let mut fields: Vec<(&str, PhpValue)> = Vec::new();
            if let Some(entry_points) = &route.entry_points {
                fields.push((
                    "entryPoints",
                    PhpValue::strings(entry_points.iter().map(String::as_str)),
                ));
            }
            fields.push(("rule", PhpValue::Str(route.rule.clone())));
            fields.push(("service", PhpValue::Str("coolify-maintenance-noop".into())));
            fields.push((
                "middlewares",
                PhpValue::strings(["coolify-maintenance-headers", middleware.as_str()]),
            ));
            fields.push(("priority", PhpValue::Int(route.priority)));
            if let Some((key, value)) = &route.tls {
                fields.push(("tls", PhpValue::map([(*key, PhpValue::Str(value.clone()))])));
            }
            routers.push((
                format!("coolify-maintenance-{}-{}", resource.uuid, route.name),
                PhpValue::map(fields),
            ));
        }
    }
    if routers.is_empty() {
        return None;
    }
    middlewares.push((
        "coolify-maintenance-headers".to_owned(),
        PhpValue::map([(
            "headers",
            PhpValue::map([(
                "customResponseHeaders",
                PhpValue::map([("Retry-After", PhpValue::Str("300".into()))]),
            )]),
        )]),
    ));
    let services = PhpValue::map([
        (
            "coolify-maintenance-noop",
            PhpValue::map([(
                "loadBalancer",
                PhpValue::map([("servers", PhpValue::Array(Vec::new()))]),
            )]),
        ),
        (
            "coolify-maintenance-pages",
            PhpValue::map([(
                "loadBalancer",
                PhpValue::map([(
                    "servers",
                    PhpValue::list([PhpValue::map([(
                        "url",
                        PhpValue::Str(format!("http://{PROXY_ERROR_PAGE_CONTAINER}:80")),
                    )])]),
                )]),
            )]),
        ),
    ]);
    let http = PhpValue::map([
        ("routers", PhpValue::map(routers)),
        ("middlewares", PhpValue::map(middlewares)),
        ("services", services),
    ]);
    Some(format!(
        "# This file is generated by Coolify, do not edit it manually.\n\n{}",
        yaml::dump_with_indent(&PhpValue::map([("http", http)]), 12, 2)
    ))
}

/// `Server::caddyBaseCaddyfile`.
fn maintenance_caddyfile(resources: &[MaintenanceResource]) -> String {
    let mut sites: Vec<(String, Vec<String>)> = Vec::new();
    for resource in resources {
        for (index, (address, path)) in maintenance_caddy_sites(resource).into_iter().enumerate() {
            let matcher = format!("@coolify-maintenance-{}-{index}", resource.uuid);
            let block = [
                format!("\t{matcher} path {path}"),
                format!("\thandle {matcher} {{"),
                format!("\t\treverse_proxy {PROXY_ERROR_PAGE_CONTAINER}:80 {{"),
                format!("\t\t\trewrite /maintenance-{}.html", resource.uuid),
                "\t\t\theader_down Retry-After 300".to_owned(),
                "\t\t\thandle_response {".to_owned(),
                "\t\t\t\tcopy_response 503".to_owned(),
                "\t\t\t}".to_owned(),
                "\t\t}".to_owned(),
                "\t}".to_owned(),
            ]
            .join("\n");
            match sites.iter_mut().find(|(a, _)| *a == address) {
                Some((_, blocks)) => blocks.push(block),
                None => sites.push((address, vec![block])),
            }
        }
    }
    let mut caddyfile = "import /dynamic/*.caddy".to_owned();
    for (address, blocks) in sites {
        caddyfile.push_str(&format!("\n\n{address} {{\n{}\n}}", blocks.join("\n")));
    }
    caddyfile.push('\n');
    caddyfile
}

/// `Server::setupMaintenancePages`.
pub async fn setup_maintenance_pages(srv: &Srv) -> Result<(), String> {
    let proxy_type = srv.proxy_type();
    if srv.info.is_swarm() || !matches!(proxy_type, Some("TRAEFIK" | "CADDY")) {
        return Ok(());
    }
    let resources = resource_ops::maintenance_resources(&srv.jobs.0.db, srv.row.id)
        .await
        .map_err(|e| e.to_string())?;
    let path = format!("{BASE_CONFIG_DIR}/proxy/error-pages");
    let keep: String = resources
        .iter()
        .map(|r| format!("! -name 'maintenance-{}.html' ", r.uuid))
        .collect();
    srv.run(
        &[
            format!("mkdir -p {path}"),
            format!("find {path} -maxdepth 1 -name 'maintenance-*.html' {keep}-delete"),
        ],
        "proxy.maintenance",
    )
    .await?;
    setup_proxy_error_page_container(srv).await?;
    for r in &resources {
        let html = r
            .page
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or(DEFAULT_MAINTENANCE_PAGE);
        upload_proxy_file(srv, &format!("{path}/maintenance-{}.html", r.uuid), html).await?;
    }
    let dynamic = format!("{}/dynamic", srv.proxy_path());
    srv.run(&[format!("mkdir -p {dynamic}")], "proxy.maintenance")
        .await?;
    if proxy_type == Some("TRAEFIK") {
        let file = format!("{dynamic}/coolify-maintenance.yaml");
        match maintenance_traefik_configuration(&resources) {
            None => {
                srv.run(&[format!("rm -f {file}")], "proxy.maintenance")
                    .await?;
            }
            Some(configuration) => upload_proxy_file(srv, &file, &configuration).await?,
        }
    } else {
        upload_proxy_file(
            srv,
            &format!("{dynamic}/Caddyfile"),
            &maintenance_caddyfile(&resources),
        )
        .await?;
    }
    Ok(())
}

/// `syncMaintenancePage($servers)`: every functional server of the resource.
pub async fn sync_maintenance_pages(jobs: &Jobs, server_ids: &[i64]) -> Result<(), String> {
    for id in server_ids {
        let srv = Srv::load(jobs, *id).await?;
        if srv.info.is_functional() {
            setup_maintenance_pages(&srv).await?;
        }
    }
    Ok(())
}

/// `Server::defaultRedirectConfiguration`.
fn default_redirect_configuration(srv: &Srv) -> String {
    let redirect_url = srv
        .proxy
        .get("redirect_url")
        .and_then(Value::as_str)
        .filter(|u| !u.trim().is_empty())
        .map(str::to_string);
    let uses_error_page = uses_proxy_error_page(srv);
    if srv.proxy_type() == Some("CADDY") {
        if let Some(url) = &redirect_url {
            return format!(":80, :443 {{\n   redir {url}\n}}");
        }
        if uses_error_page {
            return format!(
                ":80, :443 {{\n    reverse_proxy {PROXY_ERROR_PAGE_CONTAINER}:80 {{\n        rewrite /503.html\n        handle_response {{\n            copy_response 503\n        }}\n    }}\n}}"
            );
        }
        return ":80, :443 {\n    respond 503\n}".to_string();
    }
    let tls = match srv.traefik_certificate_resolver() {
        Some(r) => PhpValue::map([("certResolver", PhpValue::Str(r))]),
        None => PhpValue::Array(Vec::new()),
    };
    let mut catchall: Vec<(String, PhpValue)> = vec![
        ("entryPoints".into(), PhpValue::strings(["http", "https"])),
        ("service".into(), PhpValue::Str("noop".into())),
        ("rule".into(), PhpValue::Str("PathPrefix(`/`)".into())),
        ("tls".into(), tls),
        ("priority".into(), PhpValue::Int(-1000)),
    ];
    let mut noop_servers = PhpValue::Array(Vec::new());
    let mut middlewares: Option<PhpValue> = None;
    let mut error_service: Option<PhpValue> = None;
    if let Some(url) = &redirect_url {
        catchall.push(("middlewares".into(), PhpValue::strings(["redirect-regexp"])));
        noop_servers = PhpValue::list([PhpValue::map([("url", PhpValue::Str(String::new()))])]);
        middlewares = Some(PhpValue::map([(
            "redirect-regexp",
            PhpValue::map([(
                "redirectRegex",
                PhpValue::map([
                    ("regex", PhpValue::Str("(.*)".into())),
                    ("replacement", PhpValue::Str(url.clone())),
                    ("permanent", PhpValue::Bool(false)),
                ]),
            )]),
        )]));
    } else if uses_error_page {
        catchall.push(("middlewares".into(), PhpValue::strings(["error-pages"])));
        middlewares = Some(PhpValue::map([(
            "error-pages",
            PhpValue::map([(
                "errors",
                PhpValue::map([
                    ("status", PhpValue::strings(["503"])),
                    ("service", PhpValue::Str("error-pages".into())),
                    ("query", PhpValue::Str("/503.html".into())),
                ]),
            )]),
        )]));
        error_service = Some(PhpValue::map([(
            "loadBalancer",
            PhpValue::map([(
                "servers",
                PhpValue::list([PhpValue::map([(
                    "url",
                    PhpValue::Str(format!("http://{PROXY_ERROR_PAGE_CONTAINER}:80")),
                )])]),
            )]),
        )]));
    }
    let mut routers: Vec<(String, PhpValue)> = Vec::new();
    if srv.info.is_swarm() {
        routers.push(("catchall".into(), PhpValue::map(catchall)));
    } else {
        // A router with `tls` matches only HTTPS, so plain HTTP needs its own catch-all router.
        let mut https = catchall.clone();
        if let Some(e) = https.iter_mut().find(|(k, _)| k == "entryPoints") {
            e.1 = PhpValue::strings(["https"]);
        }
        routers.push(("catchall".into(), PhpValue::map(https)));
        let mut http = catchall;
        http.retain(|(k, _)| k != "tls");
        if let Some(e) = http.iter_mut().find(|(k, _)| k == "entryPoints") {
            e.1 = PhpValue::strings(["http"]);
        }
        routers.push(("catchall-http".into(), PhpValue::map(http)));
    }
    let mut services: Vec<(String, PhpValue)> = vec![(
        "noop".into(),
        PhpValue::map([("loadBalancer", PhpValue::map([("servers", noop_servers)]))]),
    )];
    if let Some(s) = error_service {
        services.push(("error-pages".into(), s));
    }
    let mut http: Vec<(String, PhpValue)> = vec![
        ("routers".into(), PhpValue::map(routers)),
        ("services".into(), PhpValue::map(services)),
    ];
    if let Some(m) = middlewares {
        http.push(("middlewares".into(), m));
    }
    yaml::dump_with_indent(&PhpValue::map([("http", PhpValue::map(http))]), 12, 2)
}

/// `Server::setupDefaultRedirect`.
pub async fn setup_default_redirect(srv: &Srv) -> Result<(), String> {
    let banner = "# This file is generated by Coolify, do not edit it manually.\n# Disable the default redirect to customize (only if you know what are you doing).\n\n";
    let dynamic = format!("{}/dynamic", srv.proxy_path());
    let proxy_type = srv.proxy_type();
    let file = match proxy_type {
        Some("TRAEFIK") => Some(format!("{dynamic}/default_redirect_503.yaml")),
        Some("CADDY") => Some(format!("{dynamic}/default_redirect_503.caddy")),
        _ => None,
    };
    srv.run(
        &[
            format!("mkdir -p {dynamic}"),
            format!("rm -f {dynamic}/default_redirect_404.yaml"),
            format!("rm -f {dynamic}/default_redirect_404.caddy"),
        ],
        "proxy.redirect",
    )
    .await?;
    setup_proxy_error_page_container(srv).await?;
    let file = file.unwrap_or_default();
    if srv.proxy.get("redirect_enabled") == Some(&Value::Bool(false)) {
        srv.run(&[format!("rm -f {file}")], "proxy.redirect")
            .await?;
    } else {
        let conf = format!("{banner}{}", default_redirect_configuration(srv));
        srv.run(
            &[format!(
                "echo '{}' | base64 -d | tee {file} > /dev/null",
                b64(&conf)
            )],
            "proxy.redirect",
        )
        .await?;
    }
    if proxy_type == Some("CADDY") {
        reload_caddy(srv).await?;
    }
    Ok(())
}

/// `Server::reloadCaddy`.
async fn reload_caddy(srv: &Srv) -> Result<(), String> {
    srv.run(
        &[
            "docker exec coolify-proxy caddy reload --config /config/caddy/Caddyfile.autosave"
                .to_string(),
        ],
        "proxy.reload_caddy",
    )
    .await
    .map(|_| ())
}

/// The scheme and host of `Url::fromString($settings->fqdn)`.
fn url_parts(fqdn: &str) -> (String, String) {
    let (scheme, rest) = fqdn.split_once("://").unwrap_or(("", fqdn));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = if authority.starts_with('[') {
        authority
            .split_once(']')
            .map(|(h, _)| format!("{h}]"))
            .unwrap_or_else(|| authority.to_string())
    } else {
        authority.split(':').next().unwrap_or_default().to_string()
    };
    (scheme.to_string(), host)
}

/// `Server::setupDynamicProxyConfiguration`.
pub async fn setup_dynamic_proxy_configuration(srv: &Srv) -> Result<(), String> {
    let settings = ops::instance_server_settings(srv.db())
        .await
        .map_err(|e| e.to_string())?;
    let dynamic = format!("{}/dynamic", srv.proxy_path());
    let fqdn = settings
        .fqdn
        .as_deref()
        .filter(|f| !f.is_empty() && *f != "0");
    let unused = fqdn.is_none() || !srv.is_localhost();
    match srv.proxy_type() {
        Some("TRAEFIK") => {
            let file = format!("{dynamic}/coolify.yaml");
            if unused {
                srv.run(&[format!("rm -f {file}")], "proxy.dynamic").await?;
                return Ok(());
            }
            let (schema, host_raw) = url_parts(fqdn.unwrap_or_default());
            let host = host_raw.trim_matches(['[', ']']).to_string();
            let force_https = settings.is_dashboard_force_https_enabled == Some(true);
            let router = |entry: &str, service: &str, rule: String| {
                PhpValue::map([
                    ("entryPoints", PhpValue::strings([entry])),
                    ("service", PhpValue::Str(service.to_string())),
                    ("rule", PhpValue::Str(rule)),
                ])
            };
            let http_middlewares = if schema == "https" && force_https {
                "redirect-to-https"
            } else {
                "gzip"
            };
            let host_rule = format!("Host(`{host}`)");
            let mut routers: Vec<(String, PhpValue)> = vec![
                (
                    "coolify-http".into(),
                    PhpValue::map([
                        ("middlewares", PhpValue::strings([http_middlewares])),
                        ("entryPoints", PhpValue::strings(["http"])),
                        ("service", PhpValue::Str("coolify".into())),
                        ("rule", PhpValue::Str(host_rule.clone())),
                    ]),
                ),
                // Only the `/app/{key}` WebSocket: the Reverb HTTP API is not routed (#12390).
                (
                    "coolify-reverb-ws".into(),
                    router(
                        "http",
                        "coolify-reverb",
                        format!("{host_rule} && PathPrefix(`/app/`)"),
                    ),
                ),
                (
                    "coolify-terminal-ws".into(),
                    router(
                        "http",
                        "coolify-terminal",
                        format!("{host_rule} && PathPrefix(`/terminal/ws`)"),
                    ),
                ),
            ];
            if schema == "https" {
                let tls = match srv.traefik_certificate_resolver() {
                    Some(r) => PhpValue::map([("certresolver", PhpValue::Str(r))]),
                    None => PhpValue::Array(Vec::new()),
                };
                routers.push((
                    "coolify-https".into(),
                    PhpValue::map([
                        ("middlewares", PhpValue::strings(["gzip"])),
                        ("entryPoints", PhpValue::strings(["https"])),
                        ("service", PhpValue::Str("coolify".into())),
                        ("rule", PhpValue::Str(host_rule.clone())),
                        ("tls", tls.clone()),
                    ]),
                ));
                for (name, service, rule) in [
                    (
                        "coolify-reverb-wss",
                        "coolify-reverb",
                        format!("{host_rule} && PathPrefix(`/app/`)"),
                    ),
                    (
                        "coolify-terminal-wss",
                        "coolify-terminal",
                        format!("{host_rule} && PathPrefix(`/terminal/ws`)"),
                    ),
                ] {
                    routers.push((
                        name.into(),
                        PhpValue::map([
                            ("entryPoints", PhpValue::strings(["https"])),
                            ("service", PhpValue::Str(service.into())),
                            ("rule", PhpValue::Str(rule)),
                            ("tls", tls.clone()),
                        ]),
                    ));
                }
            }
            let lb = |url: &str| {
                PhpValue::map([(
                    "loadBalancer",
                    PhpValue::map([(
                        "servers",
                        PhpValue::list([PhpValue::map([("url", PhpValue::Str(url.into()))])]),
                    )]),
                )])
            };
            let conf = PhpValue::map([(
                "http",
                PhpValue::map([
                    (
                        "middlewares",
                        PhpValue::map([
                            (
                                "redirect-to-https",
                                PhpValue::map([(
                                    "redirectscheme",
                                    PhpValue::map([("scheme", PhpValue::Str("https".into()))]),
                                )]),
                            ),
                            ("gzip", PhpValue::map([("compress", PhpValue::Bool(true))])),
                        ]),
                    ),
                    ("routers", PhpValue::map(routers)),
                    (
                        "services",
                        PhpValue::map([
                            ("coolify", lb("http://coolify:8080")),
                            ("coolify-reverb", lb("http://coolify:6001")),
                            ("coolify-terminal", lb("http://coolify:6002")),
                        ]),
                    ),
                ]),
            )]);
            let text = format!(
                "# This file is automatically generated by Coolify.\n# Do not edit it manually (only if you know what are you doing).\n\n{}",
                yaml::dump_with_indent(&conf, 12, 2)
            );
            srv.run(
                &[
                    format!("mkdir -p {dynamic}"),
                    format!("echo '{}' | base64 -d | tee {file} > /dev/null", b64(&text)),
                ],
                "proxy.dynamic",
            )
            .await?;
        }
        Some("CADDY") => {
            let file = format!("{dynamic}/coolify.caddy");
            if unused {
                srv.run(&[format!("rm -f {file}")], "proxy.dynamic").await?;
                reload_caddy(srv).await?;
                return Ok(());
            }
            let (schema, host) = url_parts(fqdn.unwrap_or_default());
            let force_https = settings.is_dashboard_force_https_enabled == Some(true);
            let site = if schema == "https" && !force_https {
                format!("http://{host}, https://{host}")
            } else {
                format!("{schema}://{host}")
            };
            let text = format!(
                "\n{site} {{\n    encode zstd gzip\n    handle /app/* {{\n        reverse_proxy coolify:6001 {{\n            stream_close_delay {CADDY_STREAM_CLOSE_DELAY}\n        }}\n    }}\n    handle /terminal/ws {{\n        reverse_proxy coolify:6002 {{\n            stream_close_delay {CADDY_STREAM_CLOSE_DELAY}\n        }}\n    }}\n    reverse_proxy coolify:8080\n}}"
            );
            srv.run(
                &[format!(
                    "echo '{}' | base64 -d | tee {file} > /dev/null",
                    b64(&text)
                )],
                "proxy.dynamic",
            )
            .await?;
            reload_caddy(srv).await?;
        }
        _ => {}
    }
    Ok(())
}

/// `Server::changeProxy`.
pub async fn change_proxy(jobs: &Jobs, server_id: i64, proxy_type: &str) -> Result<(), String> {
    let mut srv = Srv::load(jobs, server_id).await?;
    let previous = srv.proxy_type().map(str::to_string);
    srv.proxy_set("type", json!(proxy_type.to_uppercase()));
    srv.proxy_set("status", json!("exited"));
    srv.proxy_set("last_saved_proxy_configuration", Value::Null);
    srv.proxy_set("last_saved_settings", Value::Null);
    srv.proxy_set("last_applied_settings", Value::Null);
    srv.proxy_set("certificates_restart_required", json!(false));
    srv.save_proxy().await?;
    srv.server_update(&[("detected_traefik_version", ColumnValue::Text(None))])
        .await?;
    ops::save_json_column(
        srv.db(),
        srv.id(),
        "traefik_outdated_info",
        None,
        Jobs::now(),
    )
    .await
    .map_err(|e| e.to_string())?;
    if srv.proxy_is_set() {
        let j = jobs.clone();
        tokio::spawn(async move {
            let Ok(mut s) = Srv::load(&j, server_id).await else {
                return;
            };
            if let Err(e) = start_proxy(&mut s, true, false, false).await {
                tracing::warn!(server_id, error = %e, "proxy start failed");
            }
        });
    }
    if previous.as_deref() != srv.proxy_type()
        && srv.info.setting_bool("is_sentinel_enabled") == Some(true)
        && !srv.info.is_build_server()
        && !srv.info.is_swarm()
        && srv.info.setting_bool("force_disabled") != Some(true)
        && !srv.info.transferred
        && srv.info.setting_bool("is_traffic_analytics_enabled") == Some(true)
    {
        jobs.spawn_restart_sentinel(server_id);
    }
    Ok(())
}

/// `CheckProxy::blockingListenerPattern` (v4.7.9): Docker can bind a port on its host addresses
/// when other listeners use other specific addresses. An extended regular expression (for
/// `grep -E` and `preg_match`) that matches only the listeners that block the bind, or `None`
/// when the proxy binds all addresses: then every listener blocks it. `host_addresses` are the
/// normalized IPs of `ProxyPortParser::hostAddressesByPort()`.
fn blocking_listener_pattern(port: i64, host_addresses: Option<&[String]>) -> Option<String> {
    let host_addresses = host_addresses?;
    let mut addresses: Vec<String> = ["0\\.0\\.0\\.0", "\\*", "\\[::\\]", "::"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    for host_address in host_addresses {
        let address = host_address.replace('.', "\\.");
        addresses.push(address.clone());
        addresses.push(format!("\\[{address}\\]"));
    }
    // ss: 100.64.0.1:443, [::]:443, *:443; netstat: :::443; lsof: TCP *:443 (LISTEN). %eth0 is an interface.
    Some(format!(
        "(^|[[:space:]])({})(%[^[:space:]]+)?:{port}([[:space:]]|$)",
        addresses.join("|")
    ))
}

/// `CheckProxy::listenerInProcNetCommand` (v4.7.9): a shell condition that is true when a TCP
/// socket listens on the port on any address. It reads the kernel socket table, which lists the
/// sockets of all users and needs no tool or root.
fn listener_in_proc_net_command(port: i64) -> String {
    let listen_pattern = shell_arg(&format!(
        "^ *[0-9]+: [0-9A-F]+:{port:04X} [0-9A-F]+:[0-9A-F]+ 0A "
    ));
    format!("cat /proc/net/tcp /proc/net/tcp6 2>/dev/null | grep -qE {listen_pattern}")
}

/// `CheckProxy::buildPortCheckScript`.
fn port_check_script(port: i64, container: &str, host_addresses: Option<&[String]>) -> String {
    let blocking_listener_filter = blocking_listener_pattern(port, host_addresses)
        .map(|p| format!(" | grep -E {}", shell_arg(&p)))
        .unwrap_or_default();
    let docker_pattern = shell_arg(&format!("\"{port}/tcp\""));
    let socket_port = shell_arg(&format!(":{port}"));
    let suffix = shell_arg(&format!(":{port} "));
    let listener_in_proc_net = listener_in_proc_net_command(port);
    let get_id = format!("docker ps -a --filter name={container} --format '{{{{.ID}}}}'");
    format!(
        r#"

            CONTAINER_ID=$({get_id});
            if [ ! -z "$CONTAINER_ID" ]; then
                if docker inspect $CONTAINER_ID --format '{{{{json .NetworkSettings.Ports}}}}' | grep -q {docker_pattern}; then
                    echo 'proxy_using_port';
                    exit 0;
                fi;
            fi;


            # Try ss command first
            if command -v ss >/dev/null 2>&1; then
                ss_output=$(ss -Htuln state listening sport = {socket_port} 2>/dev/null{blocking_listener_filter});
                if [ -z "$ss_output" ]; then
                    echo 'port_free';
                    exit 0;
                fi;
                count=$(echo "$ss_output" | grep -c {suffix});
                if [ $count -eq 0 ]; then
                    echo 'port_free';
                    exit 0;
                fi;
                echo "port_conflict|$ss_output";
                exit 0;
            fi;

            # Try netstat as fallback
            if command -v netstat >/dev/null 2>&1; then
                netstat_output=$(netstat -tuln 2>/dev/null | grep {suffix}{blocking_listener_filter});
                if [ -z "$netstat_output" ]; then
                    echo 'port_free';
                    exit 0;
                fi;
                count=$(echo "$netstat_output" | grep -c 'LISTEN');
                if [ $count -eq 0 ]; then
                    echo 'port_free';
                    exit 0;
                fi;
                echo "port_conflict|$netstat_output";
                exit 0;
            fi;

            # Final fallback without tools: the kernel socket table
            if {listener_in_proc_net}; then
                echo 'port_conflict|proc_net_tcp';
            else
                echo 'port_free';
            fi;
        "#
    )
}

/// `CheckProxy::parsePortCheckResult` (v4.7.9): any listener the script reports blocks the
/// proxy. A failed check (`None`) is no conflict, to avoid false positives.
fn port_conflict(output: Option<&str>) -> bool {
    output.is_some_and(|o| o.trim().starts_with("port_conflict|"))
}

/// `CheckProxy::handle`: whether the proxy should be started.
pub async fn check_proxy(srv: &mut Srv, from_ui: bool) -> Result<bool, String> {
    if !srv.info.is_functional() {
        return Ok(false);
    }
    if srv.info.is_build_server() {
        let raw = srv.row.record.get("proxy");
        if raw.is_some_and(|p| !p.is_null()) {
            ops::save_proxy(srv.db(), srv.id(), None, Jobs::now())
                .await
                .map_err(|e| e.to_string())?;
        }
        return Ok(false);
    }
    let proxy_type = srv.proxy_type().map(str::to_string);
    if (proxy_type.is_none() || proxy_type.as_deref() == Some("NONE") || srv.force_stop())
        && !from_ui
    {
        return Ok(false);
    }
    if !srv.is_proxy_should_run() {
        if from_ui {
            return Err("Proxy should not run. You selected the Custom Proxy.".to_string());
        }
        return Ok(false);
    }
    let container = if srv.info.is_swarm() {
        "coolify-proxy_traefik"
    } else {
        "coolify-proxy"
    };
    let status = container_status(srv, container).await;
    if srv.info.is_swarm() {
        srv.proxy_set("status", json!(status));
        srv.save_proxy().await?;
        return Ok(status != "running");
    }
    if status == "running" {
        srv.proxy_set("status", json!("running"));
        srv.save_proxy().await?;
        return Ok(false);
    }
    if srv.info.setting_bool("is_cloudflare_tunnel") == Some(true) {
        return Ok(false);
    }
    let mut unchecked_only = false;
    let ports = match get_proxy_configuration(srv, false).await {
        // v4.7.9 `ProxyPortParser::hostAddressesByPort()`: the ports and their host addresses.
        Ok(compose) => match config::host_addresses_by_port(&compose) {
            Ok(p) => {
                if p.is_empty() {
                    unchecked_only =
                        config::publishes_only_unchecked_ports(&compose).unwrap_or(false);
                }
                p
            }
            Err(e) => {
                tracing::error!(error = %e.0, "Error checking proxy");
                return Ok(false);
            }
        },
        Err(e) => {
            tracing::error!(error = %e, "Error checking proxy");
            return Ok(false);
        }
    };
    if ports.is_empty() {
        return Ok(unchecked_only);
    }
    for (port, host_addresses) in ports {
        let script = port_check_script(port, container, host_addresses.as_deref());
        let output = srv
            .run_timeout(
                &[script],
                "proxy.port_check",
                std::time::Duration::from_secs(10),
            )
            .await;
        if port_conflict(output.as_deref()) {
            if from_ui {
                return Err(format!(
                    "Port {port} is in use.<br>You must stop the process using this port.<br><br>Docs: <a target='_blank' class='dark:text-white hover:underline' href='https://coolify.io/docs'>https://coolify.io/docs</a><br>Discord: <a target='_blank' class='dark:text-white hover:underline' href='https://coolify.io/discord'>https://coolify.io/discord</a>"
                ));
            }
            return Ok(false);
        }
    }
    Ok(true)
}

/// `StandaloneDocker::created` hook commands; v4.7.9 `networkCreateCommand()` is
/// `dockerProxyNetworkEnsureCommand($this->network)`.
pub fn destination_created_commands(network: &str) -> Vec<String> {
    let safe = shell_arg(network);
    vec![
        docker_proxy_network_ensure_command(network),
        format!("docker network connect {safe} coolify-proxy >/dev/null 2>&1 || true"),
    ]
}

/// `RemoveStandaloneDockerNetwork::handle`.
pub async fn remove_standalone_network(
    srv: &Srv,
    d: &destinations::Destination,
) -> Result<(), String> {
    let safe = shell_arg(&d.network);
    let _ = srv
        .run_quiet(
            &[format!("docker network disconnect {safe} coolify-proxy")],
            "destination.remove",
        )
        .await;
    srv.run(
        &[docker_network_remove_command(&d.network)],
        "destination.remove",
    )
    .await
    .map(|_| ())
}

/// `CADDY_STREAM_CLOSE_DELAY`: Caddy keeps WebSocket and other streamed connections
/// open across reloads for this time, so a configuration reload does not close them.
pub const CADDY_STREAM_CLOSE_DELAY: &str = "24h";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_commands() {
        assert_eq!(
            docker_network_ensure_command("coolify", false, false),
            "docker network inspect 'coolify' >/dev/null 2>&1 || docker network create --attachable 'coolify'"
        );
        assert!(
            docker_network_remove_command("n")
                .starts_with("bash -c 'output=$(docker network rm '\\''n'\\'' 2>&1)")
        );
    }

    #[test]
    fn proxy_network_gets_ipv6_when_docker_can() {
        let c = docker_proxy_network_ensure_command("coolify");
        assert!(c.starts_with("sh -c 'net='\\''coolify'\\''\ndocker network inspect \"$net\" >/dev/null 2>&1 && exit 0\nif docker network create --attachable --ipv6 \"$net\""));
        assert!(c.ends_with("\nfi\nexit 0'"));
        assert!(c.contains("*/*) docker network rm \"$net\" >/dev/null 2>&1 && docker network create --attachable \"$net\" >/dev/null ;;"));
    }

    /// v4.7.9: every listener the script reports is a conflict; a failed check is none.
    #[test]
    fn any_reported_listener_is_a_conflict() {
        assert!(!port_conflict(Some("port_free")));
        assert!(!port_conflict(Some("proxy_using_port")));
        assert!(!port_conflict(None));
        assert!(port_conflict(Some("port_conflict|proc_net_tcp")));
        assert!(port_conflict(Some(
            "port_conflict|tcp 0.0.0.0:80\ntcp :::80"
        )));
    }

    /// Upstream `CheckProxyListenerConflictTest`: the listeners that block a bind.
    #[test]
    fn blocking_listeners() {
        assert_eq!(blocking_listener_pattern(443, None), None);
        let matches = |hosts: &[&str], listener: &str| {
            let hosts: Vec<String> = hosts.iter().map(|h| (*h).to_owned()).collect();
            let pattern = blocking_listener_pattern(443, Some(&hosts)).unwrap();
            regex::Regex::new(&pattern).unwrap().is_match(listener)
        };
        let ss = |address: &str| format!("tcp   0      4096   {address}   0.0.0.0:*");
        assert!(!matches(&["203.0.113.5"], &ss("100.64.0.1:443")));
        assert!(matches(&["203.0.113.5"], &ss("203.0.113.5:443")));
        assert!(matches(&["203.0.113.5"], &ss("0.0.0.0:443")));
        assert!(matches(&["203.0.113.5"], &ss("*:443")));
        assert!(matches(&["203.0.113.5"], &ss("0.0.0.0%eth0:443")));
        assert!(!matches(&["203.0.113.5"], &ss("0.0.0.0:4430")));
        assert!(matches(&["2001:db8::1"], &ss("[2001:db8::1]:443")));
        assert!(matches(&["2001:db8::1"], &ss("[::]:443")));
        assert!(!matches(&["2001:db8::1"], &ss("[2001:db8::2]:443")));
        let both = ["203.0.113.5", "2001:db8::1"];
        for (listener, conflict) in [
            (
                "tcp6       0      0 :::443                  :::*                    LISTEN",
                true,
            ),
            (
                "tcp6       0      0 2001:db8::1:443         :::*                    LISTEN",
                true,
            ),
            (
                "tcp6       0      0 2001:db8::2:443         :::*                    LISTEN",
                false,
            ),
            (
                "tcp        0      0 100.64.0.1:443          0.0.0.0:*               LISTEN",
                false,
            ),
            ("nginx 1 root 6u IPv4 1 0t0 TCP *:443 (LISTEN)", true),
            (
                "nginx 1 root 6u IPv4 1 0t0 TCP 100.64.0.1:443 (LISTEN)",
                false,
            ),
        ] {
            assert_eq!(matches(&both, listener), conflict, "{listener}");
        }
    }

    #[test]
    fn port_check_script_filters_only_for_specific_addresses() {
        let all = port_check_script(443, "coolify-proxy", None);
        assert!(all.contains("sport = ':443' 2>/dev/null);"));
        assert!(all.contains("grep -qE '^ *[0-9]+: [0-9A-F]+:01BB [0-9A-F]+:[0-9A-F]+ 0A '"));
        assert!(!all.contains("nc -z"));
        let hosts = vec!["203.0.113.5".to_owned()];
        let one = port_check_script(443, "coolify-proxy", Some(&hosts));
        assert!(one.contains("2>/dev/null | grep -E '(^|[[:space:]])(0\\.0\\.0\\.0|\\*|\\[::\\]|::|203\\.0\\.113\\.5|\\[203\\.0\\.113\\.5\\])(%[^[:space:]]+)?:443([[:space:]]|$)');"));
    }
}

#[cfg(test)]
mod maintenance_label_tests {
    use super::*;

    fn resource(domains: &[(&str, bool)], custom_labels: Option<&str>) -> MaintenanceResource {
        MaintenanceResource {
            uuid: "app1".into(),
            page: None,
            domains: domains.iter().map(|(d, f)| ((*d).to_owned(), *f)).collect(),
            custom_labels: custom_labels.map(str::to_owned),
        }
    }

    // `maintenanceTraefikRouters()` from the domains (upstream tests/Feature/MaintenanceModeTest).
    #[test]
    fn domain_routes_get_http_and_https_routers() {
        let routers =
            maintenance_traefik_routers(&resource(&[("https://app.example.com", false)], None));
        assert_eq!(routers.len(), 2);
        assert_eq!(routers[0].name, "0-http");
        assert_eq!(
            routers[0].rule,
            "Host(`app.example.com`) && PathPrefix(`/`)"
        );
        assert_eq!(routers[0].entry_points, Some(vec!["http".to_owned()]));
        assert_eq!(routers[0].tls, None);
        assert_eq!(
            routers[0].priority,
            i64::try_from(routers[0].rule.len()).unwrap_or(0) + 1
        );
        assert_eq!(routers[1].name, "0-https");
        assert_eq!(
            routers[1].tls,
            Some(("certResolver", "letsencrypt".to_owned()))
        );
    }

    // `maintenanceTraefikRoutersFromLabels()`: custom labels route the maintenance page.
    #[test]
    fn custom_labels_get_a_router_with_the_same_rule_and_a_higher_priority() {
        let labels = "traefik.enable=true\n# a comment\ntraefik.http.routers.wild.rule=HostRegexp(`^.+\\.example\\.com$`)\ntraefik.http.routers.wild.entryPoints=http, https\ntraefik.http.routers.wild.tls.certresolver=dns\ntraefik.http.routers.wild.priority=40\ntraefik.http.routers.plain.rule=Host(`a.example.com`)\ntraefik.http.routers.norule.entrypoints=http\ntraefik.http.services.x.loadbalancer.server.port=80";
        let routers = maintenance_traefik_routers(&resource(
            &[("https://ignored.example.com", false)],
            Some(labels),
        ));
        assert_eq!(routers.len(), 2);
        assert_eq!(routers[0].name, "wild");
        assert_eq!(routers[0].rule, "HostRegexp(`^.+\\.example\\.com$`)");
        assert_eq!(
            routers[0].entry_points,
            Some(vec!["http".to_owned(), "https".to_owned()])
        );
        assert_eq!(routers[0].tls, Some(("certResolver", "dns".to_owned())));
        assert_eq!(routers[0].priority, 41);
        assert_eq!(routers[1].name, "plain");
        assert_eq!(routers[1].entry_points, None);
        assert_eq!(routers[1].tls, None);
        assert_eq!(
            routers[1].priority,
            i64::try_from("Host(`a.example.com`)".len()).unwrap_or(0) + 1
        );
        // `tls=true` without a resolver uses the default TLS options.
        let tls = maintenance_traefik_routers(&resource(
            &[],
            Some(
                "traefik.http.routers.r.rule=Host(`b.example.com`)\r\ntraefik.http.routers.r.tls=true",
            ),
        ));
        assert_eq!(tls[0].tls, Some(("options", "default".to_owned())));
        // Labels that turn Traefik off give no routers.
        assert!(
            maintenance_traefik_routers(&resource(
                &[],
                Some("traefik.enable=false\ntraefik.http.routers.r.rule=Host(`b.example.com`)")
            ))
            .is_empty()
        );
    }

    #[test]
    fn the_traefik_file_uses_the_label_routers() {
        let labels = "traefik.http.routers.wild.rule=Host(`a.example.com`)\ntraefik.http.routers.wild.entrypoints=https\ntraefik.http.routers.wild.tls=true";
        let config =
            maintenance_traefik_configuration(&[resource(&[], Some(labels))]).unwrap_or_default();
        assert!(
            config.contains("coolify-maintenance-app1-wild:"),
            "{config}"
        );
        assert!(config.contains("Host(`a.example.com`)"), "{config}");
        assert!(config.contains("options: default"), "{config}");
        assert!(!config.contains("certResolver"), "{config}");
        // No routes at all: no file.
        assert_eq!(
            maintenance_traefik_configuration(&[resource(&[], None)]),
            None
        );
    }

    // `maintenanceCaddySites()`.
    #[test]
    fn caddy_sites_come_from_the_domains_or_the_caddy_labels() {
        assert_eq!(
            maintenance_caddy_sites(&resource(
                &[
                    ("https://app.example.com/api", false),
                    ("http://b.example.com", false)
                ],
                None
            )),
            [
                (
                    "http://app.example.com, https://app.example.com".to_owned(),
                    "/api*".to_owned()
                ),
                ("http://b.example.com".to_owned(), "/*".to_owned()),
            ]
        );
        let labels = "caddy_0=https://*.example.com\ncaddy_0.handle_path=/app/*\ncaddy_1=http://c.example.com\ncaddy_1.encode=zstd gzip\ncaddy_ingress_network=coolify\ncaddy_2=bad address {\ncaddy_3=https://d.example.com\ncaddy_3.handle=/bad path";
        assert_eq!(
            maintenance_caddy_sites(&resource(
                &[("https://ignored.example.com", false)],
                Some(labels)
            )),
            [
                ("https://*.example.com".to_owned(), "/app/*".to_owned()),
                ("http://c.example.com".to_owned(), "/*".to_owned()),
            ]
        );
    }
}
