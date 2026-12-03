//! The DNS parts of `Project\Application\Domains` and `Project\Service\Domains`:
//! `checkAllDns`, `checkDomainDns`, `CheckDomainDnsJob`, `Concerns\InteractsWithDnsProviders` and
//! `Concerns\InteractsWithCloudflareDomainConnect`. Domain Connect exists on Coolify Cloud only, so the
//! menu has no Cloudflare entry here, as on a self-hosted upstream.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use coolify_db::managed_dns as store;
use coolify_domain::new_public_id;
use coolify_jobs::integrations::cloudflare::{self as cf, Deletion, Dns, DnsError, DnsResource};
use coolify_jobs::integrations::dns_check;
use serde_json::{Map, Value, json};
use sqlx::Row as _;

use super::{Class, Res, find};
use crate::auth::AuthCtx;
use crate::response::{ApiError, ApiResult, ok};
use crate::state::AppState;
use crate::ui_notifications::{toast_error, unauthorized};

type P = Path<(String, String)>;

pub fn routes() -> Router<AppState> {
    let b = "/ui/resources/{kind}/{uuid}/dns";
    Router::new()
        .route(b, get(show))
        .route(&format!("{b}/check"), post(check_dns))
        .route(&format!("{b}/create"), post(create_record))
        .route(&format!("{b}/replace"), post(replace_record))
        .route(&format!("{b}/finished"), get(finished))
}

/// A row of the Domains table.
#[derive(Debug, Clone)]
struct DomainRow {
    url: String,
    service: Option<String>,
    table: &'static str,
    id: i64,
    morph: &'static str,
    uuid: String,
    name: String,
    key: String,
    status: Option<String>,
}

fn split(v: Option<&str>) -> Vec<String> {
    v.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The domain rows of the application or the service.
async fn domain_rows(state: &AppState, res: &Res) -> Result<Vec<DomainRow>, ApiError> {
    let mut out = Vec::new();
    match res.class {
        Class::Application => {
            let statuses = res
                .raw
                .get("domain_dns_statuses")
                .cloned()
                .unwrap_or(Value::Null);
            let statuses = match statuses {
                Value::String(s) => serde_json::from_str(&s).unwrap_or(Value::Null),
                v => v,
            };
            let mut push = |url: String, service: Option<String>| {
                let key = service
                    .as_ref()
                    .map_or_else(|| url.clone(), |s| format!("{s}|{url}"));
                out.push(DomainRow {
                    status: statuses
                        .get(&key)
                        .and_then(|e| e.get("status"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    url,
                    service,
                    table: "applications",
                    id: res.id,
                    morph: "App\\Models\\Application",
                    uuid: res.uuid.clone(),
                    name: res.name.clone(),
                    key,
                });
            };
            if res.str("build_pack") == Some("dockercompose") {
                let domains = res
                    .str("docker_compose_domains")
                    .and_then(|d| serde_json::from_str::<Value>(d).ok())
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                for (service, entry) in domains {
                    for u in split(entry.get("domain").and_then(Value::as_str)) {
                        push(u, Some(service.clone()));
                    }
                }
            } else {
                for u in split(res.str("fqdn")) {
                    push(u, None);
                }
            }
        }
        Class::Service => {
            let rows = sqlx::query(
                "SELECT id, uuid, name, fqdn, domain_dns_statuses::text AS statuses FROM service_applications WHERE service_id = $1 AND deleted_at IS NULL ORDER BY id",
            )
            .bind(res.id)
            .fetch_all(state.db.pool())
            .await
            .map_err(|_| ApiError::Internal)?;
            for r in rows {
                let fqdn: Option<String> = r.try_get("fqdn").unwrap_or_default();
                let statuses: Option<String> = r.try_get("statuses").unwrap_or_default();
                let statuses: Value = statuses
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or(Value::Null);
                for url in split(fqdn.as_deref()) {
                    out.push(DomainRow {
                        status: statuses
                            .get(&url)
                            .and_then(|e| e.get("status"))
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        key: url.clone(),
                        url,
                        service: None,
                        table: "service_applications",
                        id: r.try_get("id").unwrap_or_default(),
                        morph: "App\\Models\\ServiceApplication",
                        uuid: r.try_get("uuid").unwrap_or_default(),
                        name: r.try_get("name").unwrap_or_default(),
                    });
                }
            }
        }
        _ => return Err(ApiError::Message(StatusCode::NOT_FOUND, "Not found.")),
    }
    Ok(out)
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let host = authority.split(':').next()?;
    (!host.is_empty()).then(|| host.to_lowercase())
}

/// `allDomainHostnames`, sorted and unique.
fn hostnames(rows: &[DomainRow], only_needing_dns: bool) -> Vec<String> {
    let mut hosts: Vec<String> = rows.iter().filter_map(|r| host_of(&r.url)).collect();
    if only_needing_dns {
        let working: Vec<String> = rows
            .iter()
            .filter(|r| r.status.as_deref() == Some("ok"))
            .filter_map(|r| host_of(&r.url))
            .collect();
        hosts.retain(|h| !working.contains(h));
    }
    hosts.sort();
    hosts.dedup();
    hosts
}

/// The server's `ip`, `id`, and the instance's public addresses and DNS settings.
struct Facts {
    configured: Option<String>,
    server_ip: Option<String>,
    /// `$server->team_id`.
    server_team_id: Option<i64>,
    has_server: bool,
    ipv4: Option<String>,
    ipv6: Option<String>,
    validation_enabled: bool,
    dns_servers: Vec<String>,
}

async fn facts(state: &AppState, res: &Res) -> Result<Facts, ApiError> {
    let settings = sqlx::query(
        "SELECT is_dns_validation_enabled, custom_dns_servers, public_ipv4, public_ipv6 FROM instance_settings WHERE id = 0",
    )
    .fetch_optional(state.db.pool())
    .await
    .map_err(|_| ApiError::Internal)?;
    let text = |k: &str| {
        settings
            .as_ref()
            .and_then(|r| r.try_get::<Option<String>, _>(k).ok())
            .flatten()
    };
    let server = match res.server_id {
        Some(id) => coolify_db::servers::find_by_id(&state.db, id).await?,
        None => None,
    };
    let server_ip = server
        .as_ref()
        .and_then(|s| s.record.get("ip").and_then(Value::as_str))
        .map(str::to_owned);
    // `ServerDnsAddresses::forServer($server)`: the public IPs of the server (the instance
    // settings for localhost) win over its SSH address.
    let addresses = coolify_jobs::integrations::server_dns::ServerDnsAddresses::for_server(
        &state.db,
        server.as_ref().map(|s| s.id),
    )
    .await;
    let (ipv4, ipv6) = addresses.addresses();
    let validation_enabled = settings
        .as_ref()
        .and_then(|r| {
            r.try_get::<Option<bool>, _>("is_dns_validation_enabled")
                .ok()
        })
        .flatten()
        .unwrap_or(false);
    let dns_servers = text("custom_dns_servers")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(Facts {
        configured: addresses.address,
        server_ip,
        server_team_id: server
            .as_ref()
            .and_then(|s| s.record.get("team_id").and_then(Value::as_i64)),
        has_server: server.is_some(),
        ipv4,
        ipv6,
        validation_enabled,
        dns_servers,
    })
}

/// `publicServerIpsForDnsProvider`.
fn public_ips(f: &Facts) -> Vec<String> {
    [f.ipv4.clone(), f.ipv6.clone()]
        .into_iter()
        .flatten()
        .filter(|a| cf::is_public_address(a))
        .collect()
}

/// `loadDnsProviderProposals`.
async fn proposals(
    state: &AppState,
    res: &Res,
    hosts: &[String],
    target: Option<&str>,
) -> Result<Vec<Value>, ApiError> {
    let managed = store::managed_names(&state.db, res.team_id, hosts).await?;
    let mut out = Vec::new();
    for hostname in hosts {
        let zones = cf::find_zones(&state.db, res.team_id, hostname)
            .await
            .map_err(|_| ApiError::Internal)?;
        for z in zones {
            out.push(json!({
                "hostname": hostname,
                "zone_id": z.id,
                "zone": z.name,
                "credential": z.token_name,
                "target": target,
                "managed": managed.contains(hostname),
            }));
        }
    }
    Ok(out)
}

/// `dnsRecordHints`, `dnsRecordsCopyText` and the providers modal.
async fn show(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((kind, uuid)): P,
) -> ApiResult {
    let res = find(&state, &ctx, &kind, &uuid).await?;
    let rows = domain_rows(&state, &res).await?;
    let f = facts(&state, &res).await?;
    let hosts = hostnames(&rows, false);
    let needing = hostnames(&rows, true);
    let hints = dns_check::hints(&needing, f.ipv4.as_deref(), f.ipv6.as_deref());
    let list: Vec<Value> = hints
        .iter()
        .map(|h| json!({"type": h.kind, "name": h.name, "value": h.value}))
        .collect();
    let public = public_ips(&f);
    Ok(ok(json!({
        "can_update": ctx.is_team_admin(),
        "domain_connect_available": false,
        "hints": list,
        "no_public_address_message": cf::NO_PUBLIC_ADDRESS_MESSAGE,
        "server_ip": f.configured,
        "proposals": proposals(&state, &res, &hosts, public.first().map(String::as_str)).await?,
    }))
    .into_response())
}

/// `queueUrlsDns` and `CheckDomainDnsJob`.
async fn check_dns(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((kind, uuid)): P,
    Json(body): Json<Value>,
) -> ApiResult {
    let res = find(&state, &ctx, &kind, &uuid).await?;
    if !ctx.is_team_admin() {
        return Ok(unauthorized());
    }
    let rows = domain_rows(&state, &res).await?;
    let wanted_url = body.get("url").and_then(Value::as_str);
    let wanted_service = body.get("service").and_then(Value::as_str);
    let f = facts(&state, &res).await?;
    let selected: Vec<&DomainRow> = rows
        .iter()
        .filter(|r| {
            wanted_url.is_none_or(|u| u == r.url)
                && (wanted_url.is_none() || wanted_service == r.service.as_deref())
        })
        .collect();
    queue_checks(&state, &res, &selected, &f).await?;
    Ok(ok(json!({})).into_response())
}

/// `markUrlsAsChecking` and `CheckDomainDnsJob` for these rows.
async fn queue_checks(
    state: &AppState,
    res: &Res,
    selected: &[&DomainRow],
    f: &Facts,
) -> Result<(), ApiError> {
    // `$application->additional_servers->count() > 0`.
    let multi = res.class == Class::Application && {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM additional_destinations WHERE application_id = $1",
        )
        .bind(res.id)
        .fetch_one(state.db.pool())
        .await
        .unwrap_or(0);
        n > 0
    };
    let expected = f.configured.clone();
    for r in selected {
        let check_id = new_public_id();
        let checking = json!({
            "status": "checking",
            "message": "",
            "expected_ip": expected,
            "checked_at": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
            "check_id": check_id,
        });
        set_status(state, r, &checking).await?;
        let ctx_check = dns_check::CheckContext {
            validation_enabled: f.validation_enabled,
            dns_servers: f.dns_servers.clone(),
            has_server: f.has_server,
            server_ip: f.server_ip.clone(),
            skip_multiple_servers: multi,
        };
        let (st, row, exp, id) = (state.clone(), (*r).clone(), expected.clone(), check_id);
        // `ServerDnsAddresses::forServer($server)->addresses()` and the team whose Cloudflare
        // zones tell where a proxied hostname goes.
        let server_addresses: Vec<String> = [f.ipv4.clone(), f.ipv6.clone()]
            .into_iter()
            .flatten()
            .collect();
        let server_team_id = f.server_team_id;
        tokio::spawn(async move {
            let now = st.now();
            let dns = st.encrypter.as_ref().map(|enc| Dns {
                db: &st.db,
                enc,
                now,
                source: "system",
            });
            let origin = dns.as_ref().map(|dns| dns_check::OriginCheck {
                dns,
                team_id: server_team_id,
                addresses: server_addresses,
            });
            let out = dns_check::check_with_origin(
                &row.url,
                &ctx_check,
                exp.as_deref(),
                crate::ip::is_cloudflare_ip,
                origin.as_ref(),
            )
            .await;
            let stored: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT domain_dns_statuses::jsonb -> $2 ->> 'check_id' FROM {} WHERE id = $1",
                row.table
            )))
            .bind(row.id)
            .bind(&row.key)
            .fetch_optional(st.db.pool())
            .await
            .ok()
            .flatten();
            if stored.as_deref() == Some(id.as_str()) {
                let _ = set_status(&st, &row, &out.stored()).await;
            }
        });
    }
    Ok(())
}

/// What `addDomain()` does after the save: `configureDnsAfterDomainAdd`, otherwise a DNS check of
/// each added URL. Answers with the toasts and what the page does next.
#[allow(clippy::too_many_arguments)]
pub async fn after_domain_add(
    state: &AppState,
    ctx: &AuthCtx,
    kind: &str,
    uuid: &str,
    urls: &[String],
    service: Option<&str>,
    sub_id: Option<i64>,
    warnings: Vec<&str>,
) -> ApiResult {
    let mut warnings: Vec<String> = warnings.into_iter().map(str::to_owned).collect();
    let res = find(state, ctx, kind, uuid).await?;
    let rows = domain_rows(state, &res).await?;
    let f = facts(state, &res).await?;
    let mut added: Vec<&str> = Vec::new();
    for u in urls {
        if !added.contains(&u.as_str()) {
            added.push(u);
        }
    }
    if let Some(dns) = configure_after_add(state, &res, &rows, &f, &added, &mut warnings).await? {
        return Ok(
            ok(json!({"message": "Domain added.", "warnings": warnings, "dns": dns}))
                .into_response(),
        );
    }
    let selected: Vec<&DomainRow> = rows
        .iter()
        .filter(|r| {
            added.contains(&r.url.as_str())
                && service == r.service.as_deref()
                && sub_id.is_none_or(|id| id == r.id)
        })
        .collect();
    queue_checks(state, &res, &selected, &f).await?;
    let message = if selected.is_empty() {
        "Domain added."
    } else {
        "Domain added. DNS check started."
    };
    Ok(ok(json!({"message": message, "warnings": warnings})).into_response())
}

/// The URLs of a domain edit whose hostname the resource did not have before the edit.
fn urls_added_by_edit(urls: &[String], previous_hostnames: &[String]) -> Vec<String> {
    let mut added: Vec<String> = Vec::new();
    for url in urls {
        let Some(host) = host_of(url) else {
            continue;
        };
        if !previous_hostnames.iter().any(|p| p.to_lowercase() == host) && !added.contains(url) {
            added.push(url.clone());
        }
    }
    added
}

/// `configureDnsAfterDomainEdit($urls, $previousHostnames)`: configures DNS for the hostnames that
/// a domain edit added, like `configureDnsAfterDomainAdd()` does for a new domain. Answers with
/// what the page does next (`dns` of the answer), or `None` when nothing was added or no DNS
/// provider can create the records.
pub async fn after_domain_edit(
    state: &AppState,
    ctx: &AuthCtx,
    kind: &str,
    uuid: &str,
    urls: &[String],
    previous_hostnames: &[String],
    warnings: &mut Vec<String>,
) -> Result<Option<Value>, ApiError> {
    let added = urls_added_by_edit(urls, previous_hostnames);
    if added.is_empty() {
        return Ok(None);
    }
    let res = find(state, ctx, kind, uuid).await?;
    let rows = domain_rows(state, &res).await?;
    let f = facts(state, &res).await?;
    let added: Vec<&str> = added.iter().map(String::as_str).collect();
    configure_after_add(state, &res, &rows, &f, &added, warnings).await
}

/// `configureDnsAfterDomainAdd`: `None` when it returns false.
async fn configure_after_add(
    state: &AppState,
    res: &Res,
    rows: &[DomainRow],
    f: &Facts,
    urls: &[&str],
    warnings: &mut Vec<String>,
) -> Result<Option<Value>, ApiError> {
    let mut hosts: Vec<String> = Vec::new();
    for h in urls.iter().filter_map(|u| host_of(u)) {
        if !hosts.contains(&h) {
            hosts.push(h);
        }
    }
    let public = public_ips(f);
    let target = public.first().cloned();
    let list = proposals(state, res, &hosts, target.as_deref()).await?;
    if list.is_empty() {
        return Ok(None);
    }
    if f.configured
        .as_deref()
        .is_none_or(|c| c.parse::<std::net::IpAddr>().is_err())
    {
        return Ok(None);
    }
    let Some(content) = target else {
        warnings.push(cf::NO_PUBLIC_ADDRESS_MESSAGE.to_owned());
        return Ok(None);
    };
    // `markDnsPending` keeps its message on the page only: a pending status is not stored.
    let mut dns = json!({
        "pending": hosts,
        "pending_message": "A connected DNS provider can create this record.",
    });
    let mut automatic = true;
    for host in &hosts {
        let of_host: Vec<&Value> = list.iter().filter(|p| p["hostname"] == **host).collect();
        let [only] = of_host.as_slice() else {
            automatic = false;
            break;
        };
        let zone = store::zone_in_team(
            &state.db,
            res.team_id,
            only["zone_id"].as_i64().unwrap_or(-1),
        )
        .await?;
        // `automaticDnsEnabled()`
        let enabled = zone.is_some_and(|z| {
            z.metadata
                .as_deref()
                .and_then(|m| serde_json::from_str::<Value>(m).ok())
                .and_then(|m| m.get("automatic_dns").cloned())
                != Some(Value::Bool(false))
        });
        if !enabled {
            automatic = false;
            break;
        }
    }
    if !automatic {
        dns["open_modal"] = json!(true);
        return Ok(Some(dns));
    }
    let (mut jobs, mut info) = (Vec::new(), Vec::new());
    for proposal in &list {
        let hostname = proposal["hostname"].as_str().unwrap_or_default().to_owned();
        let job = new_public_id();
        info.push(format!("Adding DNS record for {hostname}."));
        jobs.push(job.clone());
        spawn_configure_record(
            state,
            res.team_id,
            proposal["zone_id"].as_i64().unwrap_or(-1),
            rows,
            hostname,
            content.clone(),
            f.configured.clone(),
            job,
        );
    }
    dns["jobs"] = json!(jobs);
    dns["info"] = json!(info);
    Ok(Some(dns))
}

/// `DnsRecordConfigurationFinished` for the page that waits: there is no broadcast here, so the page
/// asks for the end of the jobs its request started.
static FINISHED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, (i64, Value)>>,
> = std::sync::LazyLock::new(Default::default);

/// `ConfigureDnsRecordJob`, and what the page's `dnsRecordConfigurationFinished` does.
#[allow(clippy::too_many_arguments)]
fn spawn_configure_record(
    state: &AppState,
    team_id: i64,
    zone_id: i64,
    rows: &[DomainRow],
    hostname: String,
    content: String,
    expected: Option<String>,
    job: String,
) {
    let Some(enc) = state.encrypter.clone() else {
        return;
    };
    let state = state.clone();
    let rows: Vec<DomainRow> = rows
        .iter()
        .filter(|r| host_of(&r.url).as_deref() == Some(hostname.as_str()))
        .cloned()
        .collect();
    tokio::spawn(async move {
        let dns = Dns {
            db: &state.db,
            enc: &enc,
            now: state.now(),
            source: "system",
        };
        let resource = rows.first().map(dns_resource);
        let done = cf::configure_dns_record_job(
            &dns,
            team_id,
            zone_id,
            resource.as_ref(),
            &hostname,
            &content,
        )
        .await;
        if done.successful {
            // `markDnsManaged`
            let status = json!({
                "status": "ok",
                "message": format!("DNS record created through {}.", done.credential),
                "expected_ip": expected,
                "checked_at": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
                "check_id": Value::Null,
            });
            for r in &rows {
                let _ = set_status(&state, r, &status).await;
            }
        } else {
            // `markDnsStatus($hostname, 'failed', $message)`.
            let status = json!({
                "status": "failed",
                "message": done.message,
                "expected_ip": expected,
                "checked_at": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
                "check_id": Value::Null,
            });
            for r in &rows {
                let _ = set_status(&state, r, &status).await;
            }
        }
        // `$conflict`: the record that blocked the create, which the page offers to replace.
        let conflict = done.conflict.as_ref().map(|c| {
            json!({
                "zone_id": c.zone_id,
                "record_id": c.record_id,
                "current": c.current,
                "proposed": c.proposed,
            })
        });
        if let Ok(mut map) = FINISHED.lock() {
            if map.len() > 500 {
                map.clear();
            }
            map.insert(
                job,
                (
                    team_id,
                    json!({"successful": done.successful, "message": done.message, "hostname": hostname, "conflict": conflict}),
                ),
            );
        }
    });
}

/// The jobs of [`spawn_configure_record`] that ended.
async fn finished(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((kind, uuid)): P,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> ApiResult {
    let res = find(&state, &ctx, &kind, &uuid).await?;
    let mut out = Vec::new();
    if let Ok(mut map) = FINISHED.lock() {
        for id in query
            .get("jobs")
            .map(String::as_str)
            .unwrap_or_default()
            .split(',')
        {
            if map.get(id).is_some_and(|(team, _)| *team == res.team_id)
                && let Some((_, value)) = map.remove(id)
            {
                let mut value = value;
                value["job"] = json!(id);
                out.push(value);
            }
        }
    }
    Ok(ok(json!({"finished": out})).into_response())
}

/// `$resource->domain_dns_statuses[$key] = $status`. The column is plain JSON text upstream.
async fn set_status(state: &AppState, row: &DomainRow, status: &Value) -> Result<(), ApiError> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {} SET domain_dns_statuses = (COALESCE(domain_dns_statuses::jsonb, '{{}}'::jsonb) || jsonb_build_object($2::text, $3::jsonb))::json, updated_at = $4 WHERE id = $1",
        row.table
    )))
    .bind(row.id)
    .bind(&row.key)
    .bind(status.to_string())
    .bind(state.now())
    .execute(state.db.pool())
    .await
    .map_err(|_| ApiError::Internal)?;
    Ok(())
}

fn dns_resource(r: &DomainRow) -> DnsResource {
    DnsResource {
        morph: r.morph.to_owned(),
        id: r.id,
        uuid: Some(r.uuid.clone()),
        name: Some(r.name.clone()),
        type_name: if r.table == "applications" {
            "application".into()
        } else {
            "service_application".into()
        },
    }
}

/// `dnsResourceForHostname` and `otherDnsResourcesForHostname`.
fn resources_for(rows: &[DomainRow], hostname: &str) -> (Option<DnsResource>, Vec<DnsResource>) {
    let mut found: Vec<DnsResource> = Vec::new();
    for r in rows
        .iter()
        .filter(|r| host_of(&r.url).as_deref() == Some(hostname))
    {
        if !found.iter().any(|x| x.id == r.id) {
            found.push(dns_resource(r));
        }
    }
    let first = found.first().cloned();
    (
        first,
        if rows
            .first()
            .is_some_and(|r| r.table == "service_applications")
        {
            found
        } else {
            Vec::new()
        },
    )
}

fn busy(hostname: &str) -> String {
    format!("Another DNS change for {hostname} is in progress. Try again in a few seconds.")
}

/// `createManagedDnsRecord`.
async fn create_record(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((kind, uuid)): P,
    Json(body): Json<Map<String, Value>>,
) -> ApiResult {
    let res = find(&state, &ctx, &kind, &uuid).await?;
    if !ctx.is_team_admin() {
        return Ok(unauthorized());
    }
    let hostname = body
        .get("hostname")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    let zone_id = body.get("zone_id").and_then(Value::as_i64).unwrap_or(-1);
    let rows = domain_rows(&state, &res).await?;
    let f = facts(&state, &res).await?;
    let public = public_ips(&f);
    if public.is_empty() {
        return Ok(toast_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            cf::NO_PUBLIC_ADDRESS_MESSAGE,
        ));
    }
    let zones = cf::find_zones(&state.db, res.team_id, &hostname)
        .await
        .unwrap_or_default();
    let zone = zones.into_iter().find(|z| z.id == zone_id);
    let content = public.first().cloned();
    let (resource, others) = resources_for(&rows, &hostname);
    let (Some(zone), Some(content), Some(resource)) = (zone, content, resource) else {
        return Ok(toast_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "No connected DNS provider or public server IP is available for this domain.",
        ));
    };
    let enc = state.encrypter.as_ref().ok_or(ApiError::Internal)?;
    let dns = Dns {
        db: &state.db,
        enc,
        now: state.now(),
        source: "ui",
    };
    match dns
        .create_record(&zone, &hostname, &content, Some(&resource), &others, None)
        .await
    {
        Ok(_) => {
            // `markDnsManaged`
            let status = json!({
                "status": "ok",
                "message": format!("DNS record created through {}.", zone.token_name),
                "expected_ip": f.configured,
                "checked_at": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
                "check_id": Value::Null,
            });
            for r in rows
                .iter()
                .filter(|r| host_of(&r.url).as_deref() == Some(hostname.as_str()))
            {
                set_status(&state, r, &status).await?;
            }
            Ok(
                ok(json!({"message": format!("DNS record created for {hostname}.")}))
                    .into_response(),
            )
        }
        Err(DnsError::Conflict {
            record_id,
            current,
            proposed,
            ..
        }) => Ok(ok(json!({
            "conflict": {"record_id": record_id, "current": current, "proposed": proposed},
        }))
        .into_response()),
        Err(DnsError::Busy) => Ok(toast_error(StatusCode::CONFLICT, busy(&hostname))),
        Err(DnsError::Other(m)) => Ok(toast_error(StatusCode::UNPROCESSABLE_ENTITY, m)),
    }
}

/// `replaceManagedDnsRecord`.
async fn replace_record(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthCtx>,
    Path((kind, uuid)): P,
    Json(body): Json<Map<String, Value>>,
) -> ApiResult {
    let res = find(&state, &ctx, &kind, &uuid).await?;
    if !ctx.is_team_admin() {
        return Ok(unauthorized());
    }
    let text = |k: &str| {
        body.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let hostname = text("hostname").to_lowercase();
    let zone_id = body.get("zone_id").and_then(Value::as_i64).unwrap_or(-1);
    let rows = domain_rows(&state, &res).await?;
    let f = facts(&state, &res).await?;
    let public = public_ips(&f);
    if public.is_empty() {
        return Ok(toast_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            cf::NO_PUBLIC_ADDRESS_MESSAGE,
        ));
    }
    let zones = cf::find_zones(&state.db, res.team_id, &hostname)
        .await
        .unwrap_or_default();
    let zone = zones.into_iter().find(|z| z.id == zone_id);
    let proposed = text("proposed");
    let content = public
        .iter()
        .find(|a| cf::same_address(Some(a), Some(&proposed)))
        .cloned();
    let (resource, others) = resources_for(&rows, &hostname);
    let (Some(zone), Some(content), Some(resource)) = (zone, content, resource) else {
        return Ok(toast_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The DNS conflict is no longer available. Check the record again.",
        ));
    };
    let enc = state.encrypter.as_ref().ok_or(ApiError::Internal)?;
    let dns = Dns {
        db: &state.db,
        enc,
        now: state.now(),
        source: "ui",
    };
    let current = text("current");
    match dns
        .replace_record(
            &zone,
            &text("record_id"),
            &hostname,
            &content,
            Some(&resource),
            Some(&current),
            &others,
            false,
        )
        .await
    {
        Ok(_) => Ok(
            ok(json!({"message": format!("DNS record replaced for {hostname}.")})).into_response(),
        ),
        Err(DnsError::Busy) => Ok(toast_error(StatusCode::CONFLICT, busy(&hostname))),
        Err(e) => Ok(toast_error(StatusCode::UNPROCESSABLE_ENTITY, e.to_string())),
    }
}

/// Who a domain change belongs to, for releasing managed records.
#[derive(Debug, Clone, Copy)]
pub struct Owner<'a> {
    pub morph: &'a str,
    pub id: i64,
    pub uuid: &'a str,
    pub name: &'a str,
    pub type_name: &'a str,
    pub team_id: i64,
}

impl Owner<'_> {
    fn resource(&self) -> DnsResource {
        DnsResource {
            morph: self.morph.to_owned(),
            id: self.id,
            uuid: Some(self.uuid.to_owned()),
            name: Some(self.name.to_owned()),
            type_name: self.type_name.to_owned(),
        }
    }
}

/// `managedDnsHostnamesOf`.
pub async fn hostnames_before(state: &AppState, owner: &Owner<'_>) -> Vec<String> {
    cf::hostnames_of_resource(&state.db, owner.morph, owner.id)
        .await
        .unwrap_or_default()
}

/// `releaseManagedDnsForEditedDomains`: the warning for the user.
pub async fn release_after_edit(
    state: &AppState,
    owner: &Owner<'_>,
    previous: &[String],
) -> Option<String> {
    let enc = state.encrypter.as_ref()?;
    let dns = Dns {
        db: &state.db,
        enc,
        now: state.now(),
        source: "ui",
    };
    let result = dns
        .release_removed_hostnames(&owner.resource(), previous, owner.team_id)
        .await
        .ok()?;
    release_warning(result, "updated")
}

/// `releaseManagedDnsForUrl`: the warning for the user.
pub async fn release_after_remove(
    state: &AppState,
    owner: &Owner<'_>,
    url: &str,
    delete_record: bool,
) -> Option<String> {
    let enc = state.encrypter.as_ref()?;
    let hostname = host_of(url)?;
    let dns = Dns {
        db: &state.db,
        enc,
        now: state.now(),
        source: "ui",
    };
    let result = dns
        .release_hostname(&owner.resource(), &hostname, owner.team_id, delete_record)
        .await
        .ok()?;
    release_warning(result, "removed")
}

/// `queueReleaseOfRemovedHostnames` after a resource's domains were saved by the API, General or
/// a preview. `previous` comes from [`previous_hostnames`], read before the save.
pub fn queue_release_of_removed_hostnames(
    state: &AppState,
    morph: &str,
    id: i64,
    previous: Vec<String>,
    team_id: i64,
) {
    let Some(enc) = state.encrypter.as_ref() else {
        return;
    };
    cf::queue_release_of_removed_hostnames(
        &state.db,
        enc,
        DnsResource {
            morph: morph.to_owned(),
            id,
            uuid: None,
            name: None,
            type_name: String::new(),
        },
        previous,
        team_id,
    );
}

/// `$dnsCleanup->hostnamesOf($resource)` before a save.
pub async fn previous_hostnames(state: &AppState, morph: &str, id: i64) -> Vec<String> {
    cf::hostnames_of_resource(&state.db, morph, id)
        .await
        .unwrap_or_default()
}

/// `ReleaseManagedDnsRecordsJob` after a resource is deleted; a failed provider is retried three times.
pub fn spawn_release_resource(state: &AppState, resource_type: &'static str, id: i64) {
    let state = state.clone();
    tokio::spawn(async move {
        let Some(enc) = state.encrypter.clone() else {
            return;
        };
        for attempt in 0..3u64 {
            let dns = Dns {
                db: &state.db,
                enc: &enc,
                now: state.now(),
                source: "system",
            };
            if dns.release_resource(resource_type, id).await {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_secs(60 * (attempt + 1))).await;
        }
    });
}

/// `reportManagedDnsRelease`: the warning of a release.
pub fn release_warning(result: Option<Deletion>, change: &str) -> Option<String> {
    match result {
        Some(Deletion::ChangedExternally) => Some(format!(
            "The domain was {change}, but its DNS record changed externally and was left untouched."
        )),
        Some(Deletion::Failed) => Some(format!(
            "The domain was {change}, but its DNS record could not be deleted because Cloudflare did not respond. It was left untouched."
        )),
        Some(Deletion::Busy) => Some(format!(
            "The domain was {change}, but another DNS change for the same hostname was in progress. Its DNS record was left untouched."
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_configures_dns_only_for_hostnames_it_added() {
        let urls = vec![
            "https://app.example.com".to_owned(),
            "https://New.example.com:8443/path".to_owned(),
            "https://new.example.com:8443/path".to_owned(),
            "https://New.example.com:8443/path".to_owned(),
        ];
        let previous = vec!["app.example.com".to_owned()];
        // Only the path or port of app.example.com changed: no new record.
        assert_eq!(
            urls_added_by_edit(&urls, &previous),
            vec![
                "https://New.example.com:8443/path".to_owned(),
                "https://new.example.com:8443/path".to_owned()
            ]
        );
        assert!(urls_added_by_edit(&urls[..1], &previous).is_empty());
        assert!(urls_added_by_edit(&[], &previous).is_empty());
        assert_eq!(urls_added_by_edit(&urls[..1], &[]), vec![urls[0].clone()]);
    }

    #[test]
    fn hosts_are_lowercase_without_port() {
        assert_eq!(
            host_of("https://A.Example.com:8080/x").as_deref(),
            Some("a.example.com")
        );
        assert_eq!(host_of("b.test").as_deref(), Some("b.test"));
    }

    #[test]
    fn warnings() {
        assert!(release_warning(None, "removed").is_none());
        assert!(release_warning(Some(Deletion::Deleted), "removed").is_none());
        assert!(
            release_warning(Some(Deletion::Busy), "updated")
                .unwrap()
                .contains("updated")
        );
    }
}
