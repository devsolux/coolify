//! Requests that match no ported route.
//!
//! * `/api/*` and `/ui/api/*`: upstream's catch-all (`routes/api.php:462`,
//!   404 JSON), or 501 when upstream *does* have the route but coolify-rs has
//!   not ported it, so clients can tell "not ported" from "does not exist".
//!   A route coolify-rs retired ([`crate::routes::RETIRED`]) does not exist.
//! * Anything else: the web UI (static files from `ui_dir`, with
//!   `index.html` as the single-page-app fallback). An HTML document is
//!   rendered with the instance's display name ([`crate::shell`]) and
//!   validated by an `ETag` of what was rendered, so a rename is never hidden
//!   by a cached title. Other files keep `ServeDir`'s conditional requests.

use std::sync::LazyLock;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

use crate::response::ApiError;
use crate::state::AppState;

const INVENTORY: &str = include_str!("../../../compat/api/upstream-routes.json");

#[derive(Deserialize)]
struct Inventory {
    routes: Vec<InvRoute>,
}

#[derive(Deserialize)]
struct InvRoute {
    methods: Vec<String>,
    uri: String,
    action: String,
}

struct Pattern {
    methods: Vec<String>,
    segments: Vec<String>,
}

static UPSTREAM: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    let inv: Inventory = serde_json::from_str(INVENTORY).unwrap_or(Inventory { routes: vec![] });
    inv.routes
        .into_iter()
        // The catch-all itself is the 404 handler, not a route to port.
        .filter(|r| !(r.action == "Closure" && r.uri.ends_with("{any}")))
        .map(|r| Pattern {
            methods: r.methods,
            segments: r.uri.split('/').map(str::to_string).collect(),
        })
        .collect()
});

/// Whether `path` is one of [`crate::routes::RETIRED`], also under `/ui/`.
pub fn is_retired_route(method: &str, path: &str) -> bool {
    let path = path.trim_matches('/');
    let path = path.strip_prefix("ui/").unwrap_or(path);
    let method = if method == "HEAD" { "GET" } else { method };
    crate::routes::RETIRED
        .iter()
        .any(|(m, uri)| *m == method && *uri == path)
}

pub fn upstream_has_route(method: &str, path: &str) -> bool {
    if is_retired_route(method, path) {
        return false;
    }
    let path = path.trim_matches('/');
    let path = path.strip_prefix("ui/").unwrap_or(path);
    let segs: Vec<&str> = path.split('/').collect();
    let method = if method == "HEAD" { "GET" } else { method };
    UPSTREAM.iter().any(|p| {
        p.methods.iter().any(|m| m == method)
            && p.segments.len() == segs.len()
            && p.segments
                .iter()
                .zip(&segs)
                .all(|(pat, seg)| (pat.starts_with('{') && !seg.is_empty()) || pat == seg)
    })
}

fn is_api_path(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/") || path.starts_with("/ui/")
}

/// Content Security Policy for the UI: same-origin only, no inline scripts. Monaco
/// (components/forms/monaco-editor.blade.php) starts its web worker from a blob URL. Forms may
/// post elsewhere for the GitHub App manifest flow, which posts to the provider's site (any
/// GitHub Enterprise host); the page gets there by client-side navigation, so this holds for all.
/// The new server page (livewire/server/create.blade.php) shows Vultr's logo from vultr.com. The
/// analytics views show `countryFlagUrl()` from flagcdn.com and `refererFaviconUrl()` from DuckDuckGo.
const CSP: &str = "default-src 'self'; script-src 'self'; worker-src 'self' blob:; style-src 'self' 'unsafe-inline'; \
                   img-src 'self' data: https://www.vultr.com https://flagcdn.com https://icons.duckduckgo.com; connect-src 'self'; font-src 'self' data:; \
                   frame-ancestors 'none'; base-uri 'self'; form-action 'self' https: http:";

/// What upstream answers for the document of a page that is refused before it renders. The page is
/// still the app shell, which shows the same error page from its own request.
enum PageAnswer {
    Status(StatusCode),
    Login,
}

/// `routes/web.php`: `/admin` and `/invitations/{uuid}` are behind `auth`, then `Admin\\Index::mount`
/// and `Controller::showInvitation` decide.
async fn page_answer(state: &AppState, headers: &HeaderMap, path: &str) -> Option<PageAnswer> {
    let invitation = path
        .strip_prefix("/invitations/")
        .filter(|u| !u.is_empty() && !u.contains('/'));
    if path != "/admin" && invitation.is_none() {
        return None;
    }
    let Ok(live) = crate::session::live_session(state, headers).await else {
        return Some(PageAnswer::Login);
    };
    let status = match invitation {
        Some(uuid) => crate::ui_teams::invitation_page_status(state, live.user.id, uuid)
            .await
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        None if crate::ui_subscription::admin_allowed(state, live.user.id, headers) => {
            StatusCode::OK
        }
        None => StatusCode::FORBIDDEN,
    };
    Some(PageAnswer::Status(status))
}

pub async fn fallback(State(state): State<AppState>, mut req: Request) -> Response {
    let path = req.uri().path().to_string();
    if is_api_path(&path) {
        return if upstream_has_route(req.method().as_str(), &path) {
            ApiError::NotPorted.into_response()
        } else {
            ApiError::RouteNotFound.into_response()
        };
    }
    let Some(dir) = state.ui_dir.clone() else {
        return ApiError::RouteNotFound.into_response();
    };
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return (StatusCode::METHOD_NOT_ALLOWED, "").into_response();
    }
    // `SwitchToResourceTeam`: a direct link to a record of another team of the user.
    if *req.method() == Method::GET {
        crate::resource_team::switch_for_page(&state, req.headers(), &path).await;
    }
    let answer = page_answer(&state, &req.headers().clone(), &path).await;
    if matches!(answer, Some(PageAnswer::Login)) {
        return (StatusCode::FOUND, [(header::LOCATION, "/login")]).into_response();
    }
    let refused = match answer {
        Some(PageAnswer::Status(status)) => Some(status),
        _ => None,
    };
    if refused.is_some() {
        // A 304 would hide the status.
        req.headers_mut().remove(header::IF_MODIFIED_SINCE);
        req.headers_mut().remove(header::IF_NONE_MATCH);
    }
    let index = dir.join("index.html");
    let svc = ServeDir::new(&dir)
        .append_index_html_on_directories(true)
        .fallback(ServeFile::new(&index));
    // What the path serves, read without the request's conditions and ranges: an HTML document
    // is rendered, so `ServeDir`'s 304s and partial answers (from the file's date) cannot apply.
    let Ok(probe) = Request::builder()
        .method(Method::GET)
        .uri(req.uri().clone())
        .body(Body::empty())
    else {
        return ApiError::Internal.into_response();
    };
    let probed = match svc.clone().oneshot(probe).await {
        Ok(r) => r.into_response(),
        Err(_) => return ApiError::Internal.into_response(),
    };
    let html = probed.status() == StatusCode::OK && is_html(probed.headers());
    let mut res = if html {
        match shell_response(&state, probed, req.method(), req.headers(), refused).await {
            Ok(r) => r,
            Err(e) => return e.into_response(),
        }
    } else {
        drop(probed);
        let mut res = match svc.oneshot(req).await {
            Ok(r) => r.into_response(),
            Err(_) => return ApiError::Internal.into_response(),
        };
        if let Some(status) = refused {
            *res.status_mut() = status;
        }
        res
    };
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    let html = html || is_html(h);
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control(&path, html)),
    );
    res
}

fn is_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("text/html"))
}

/// The largest HTML document the shell renders; the built `index.html` is a few hundred bytes.
const SHELL_LIMIT: usize = 4 * 1024 * 1024;

/// `probed`, an HTML document, with the display name written in. The answer has no
/// `Last-Modified` (the name changes without the file) and a strong `ETag` of the rendered bytes;
/// a refused page keeps its status and is never a 304. HEAD gets the same headers and no body.
async fn shell_response(
    state: &AppState,
    probed: Response,
    method: &Method,
    headers: &HeaderMap,
    refused: Option<StatusCode>,
) -> Result<Response, ApiError> {
    let content_type = probed
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or(HeaderValue::from_static("text/html; charset=utf-8"));
    let template = axum::body::to_bytes(probed.into_body(), SHELL_LIMIT)
        .await
        .map_err(|_| ApiError::Internal)?;
    let name = crate::shell::display_name(state).await;
    let body = crate::shell::render(&String::from_utf8_lossy(&template), &name);
    let etag = crate::shell::etag(&body);
    let etag_value = HeaderValue::from_str(&etag).map_err(|_| ApiError::Internal)?;
    let builder = Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ETAG, etag_value);
    let response = if refused.is_none() && none_match(headers, &etag) {
        builder.status(StatusCode::NOT_MODIFIED).body(Body::empty())
    } else {
        let builder = builder
            .status(refused.unwrap_or(StatusCode::OK))
            .header(header::CONTENT_LENGTH, body.len());
        if *method == Method::HEAD {
            builder.body(Body::empty())
        } else {
            builder.body(Body::from(body))
        }
    };
    response.map_err(|_| ApiError::Internal)
}

/// `If-None-Match` against `etag`, with the weak comparison RFC 9110 asks for there.
fn none_match(headers: &HeaderMap, etag: &str) -> bool {
    let strip = |t: &str| t.trim().trim_start_matches("W/").to_owned();
    let ours = strip(etag);
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| t.trim() == "*" || strip(t) == ours)
}

/// Hashed assets can be cached forever; the HTML shell must not be. `PreventHtmlTransform`: HTML
/// also gets `no-transform` (RFC 9111), so a proxy that rewrites script tags, such as Cloudflare
/// Rocket Loader, leaves the page alone.
fn cache_control(path: &str, html: bool) -> &'static str {
    if path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else if html {
        "no-cache, no-transform"
    } else {
        "no-cache"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_upstream_routes() {
        assert!(upstream_has_route("GET", "/api/v1/servers"));
        assert!(upstream_has_route("GET", "/ui/api/v1/servers"));
        assert!(upstream_has_route("POST", "/api/v1/servers/abc/validate"));
        assert!(!upstream_has_route("DELETE", "/api/v1/nope"));
        assert!(!upstream_has_route("GET", "/api/v1/nope"));
        assert!(!upstream_has_route("PUT", "/api/v1/servers"));
    }

    /// Retired routes are in the inventory, so without the list they would answer 501.
    #[test]
    fn retired_routes_do_not_exist() {
        assert!(is_retired_route("POST", "/api/feedback"));
        assert!(is_retired_route("POST", "/ui/api/feedback/"));
        assert!(!upstream_has_route("POST", "/api/feedback"));
        assert!(!upstream_has_route("POST", "/ui/api/feedback"));
        assert!(!is_retired_route("GET", "/api/feedback"));
        let inventory = INVENTORY.contains("\"uri\": \"api/feedback\"")
            || INVENTORY.contains("\"uri\":\"api/feedback\"");
        assert!(
            inventory,
            "the upstream inventory no longer lists api/feedback"
        );
    }

    #[test]
    fn html_is_not_transformed_by_proxies() {
        assert_eq!(cache_control("/", true), "no-cache, no-transform");
        assert_eq!(cache_control("/project/x", true), "no-cache, no-transform");
        assert_eq!(cache_control("/favicon.png", false), "no-cache");
        assert_eq!(
            cache_control("/assets/index-abc.js", false),
            "public, max-age=31536000, immutable"
        );
    }

    #[test]
    fn conditional_requests_on_the_shell() {
        let mut h = HeaderMap::new();
        assert!(!none_match(&h, "\"abc\""));
        h.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("\"x\", W/\"abc\""),
        );
        assert!(none_match(&h, "\"abc\""));
        assert!(!none_match(&h, "\"abd\""));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(none_match(&h, "\"abd\""));
    }

    #[test]
    fn api_paths() {
        assert!(is_api_path("/api/v1/x"));
        assert!(is_api_path("/ui/session"));
        assert!(!is_api_path("/projects"));
        assert!(!is_api_path("/apis"));
    }
}
