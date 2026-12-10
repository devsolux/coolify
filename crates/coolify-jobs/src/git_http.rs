//! `Http::GitSource($url)` (`AppServiceProvider`): requests to a git provider are pinned to the
//! addresses `SafeExternalUrl` allows, and follow redirects on the same origin only.

use std::time::Duration;

use coolify_db::Db;
use coolify_db::records::Record;
pub use reqwest::Method;
use reqwest::{Client, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::databases::s3::UrlPolicy;

/// Whether requests for `source` may reach private networks (`gitSourcesMayUsePrivateNetworks()`):
/// on a self-hosted instance upstream allows them for every source. Here only the sources of the
/// root team do; a source of another team reaches a private or internal address only when it is
/// one of the instance's allowed internal targets (Settings, Advanced).
pub fn may_use_private_networks(source: &Record) -> bool {
    source.get("team_id").and_then(Value::as_i64) == Some(0)
}

/// The client of `Http::GitSource($url)`. `db` is `None` only in tests: no target check.
/// `allow_private` is [`may_use_private_networks`] of the source the request is for.
pub async fn client(
    db: Option<&Db>,
    allow_private: bool,
    url: &str,
    timeout: Duration,
) -> Result<Client, String> {
    let same_origin = reqwest::redirect::Policy::custom(|attempt| {
        let same = attempt.previous().last().is_some_and(|prev| {
            prev.scheme() == attempt.url().scheme()
                && prev.host_str() == attempt.url().host_str()
                && prev.port_or_known_default() == attempt.url().port_or_known_default()
        });
        if attempt.previous().len() >= 5 {
            attempt.error("Too many redirects.")
        } else if same {
            attempt.follow()
        } else {
            let target = format!(
                "{}://{}{}",
                attempt.url().scheme(),
                attempt.url().host_str().unwrap_or_default(),
                attempt
                    .url()
                    .port()
                    .map(|p| format!(":{p}"))
                    .unwrap_or_default()
            );
            attempt.error(format!("Refused a redirect to another host ({target})."))
        }
    });
    let mut builder = Client::builder()
        .timeout(timeout)
        .redirect(same_origin)
        .user_agent("coolify-rs");
    if let Some(db) = db {
        let mut policy = UrlPolicy::load(db).await;
        policy.allow_private = allow_private;
        let (host, port, ips) = policy.request_target(url).await?;
        if !ips.is_empty() {
            let addrs: Vec<std::net::SocketAddr> = ips
                .iter()
                .map(|ip| std::net::SocketAddr::new(*ip, port))
                .collect();
            builder = builder.resolve_to_addrs(&host, &addrs);
        }
    }
    builder.build().map_err(|e| e.to_string())
}

/// `->retry(3, 200, throw: false)`: the last answer, three tries 200 ms apart; `Err` is the
/// connection error of the last try.
pub async fn retry(build: impl Fn() -> RequestBuilder) -> Result<Response, String> {
    let mut attempt = 1;
    loop {
        match build().send_retry().await {
            Ok(r) if r.status().is_success() || attempt == 3 => return Ok(r),
            Err(e) if attempt == 3 => return Err(e.to_string()),
            _ => {}
        }
        attempt += 1;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Longest provider error message shown to the user.
const MAX_ERROR_TEXT: usize = 500;

/// `data_get($response->json(), $key, ...)`: the provider's error message when the body is JSON
/// with a string at `key`, else the HTTP status. Other bodies are logged, not shown.
pub fn error_text(status: u16, body: &str, key: &str) -> String {
    let message = parse_json::<Value>(body.as_bytes())
        .ok()
        .and_then(|v| v.get(key).and_then(Value::as_str).map(str::to_owned))
        .filter(|m| !m.trim().is_empty());
    match message {
        Some(m) => m.chars().take(MAX_ERROR_TEXT).collect(),
        None => unexpected_response(status, body),
    }
}

/// The message for an answer a git provider would not give: the status only. The start of the
/// body goes to the log.
pub fn unexpected_response(status: u16, body: &str) -> String {
    let start: String = body.chars().take(2000).collect();
    tracing::warn!(status, body = %start, "unexpected answer from a git source");
    format!("unexpected response (HTTP {status})")
}

/// `data_get($item, 'a.b')` on a JSON value, as a string.
pub fn path_str<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    path_value(v, path).and_then(Value::as_str)
}

/// `data_get($item, 'a.b')` on a JSON value.
pub fn path_value<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |cur, key| cur.get(key))
}

/// `$url['scheme']`, `urlHostWithPort($url)` and `rtrim($url['path'] ?? '', '/')`.
/// `Application::gitTokenUrlRewriteOptions()` (v4.7.9, 01b965c9c): `git -c` options that send the
/// token of the source with the git commands, also to submodules on the same host. Submodule URLs
/// in SSH form (`git@host:org/repo.git`, `ssh://git@host/org/repo.git`) are changed to HTTPS too,
/// because the token works only over HTTPS. Git does not save `-c` options in .git/config.
pub fn git_token_url_rewrite_options(
    token_base_url: &str,
    https_base_url: &str,
    ssh_host: &str,
    ssh_user: Option<&str>,
) -> String {
    let user = ssh_user.filter(|u| !u.trim().is_empty()).unwrap_or("git");
    [
        https_base_url.to_owned(),
        format!("{user}@{ssh_host}:"),
        format!("ssh://{user}@{ssh_host}/"),
    ]
    .iter()
    .map(|prefix| {
        format!(
            "-c {}",
            crate::compose_parser::php::escapeshellarg(&format!(
                "url.{token_base_url}.insteadOf={prefix}"
            ))
        )
    })
    .collect::<Vec<_>>()
    .join(" ")
}

/// The host of `parse_url($html, PHP_URL_HOST)` from the authority of [`oauth_url_parts`].
pub fn host_without_port(authority: &str) -> &str {
    if authority.starts_with('[') {
        return authority.find(']').map_or(authority, |i| &authority[..=i]);
    }
    authority.split(':').next().unwrap_or(authority)
}

pub fn oauth_url_parts(html: &str) -> (String, String, String) {
    let (scheme, rest) = html.split_once("://").unwrap_or(("https", html));
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let prefix = if path.is_empty() {
        String::new()
    } else {
        format!("/{}", path.trim_end_matches('/'))
    };
    let prefix = if prefix == "/" { String::new() } else { prefix };
    (scheme.to_owned(), authority.to_owned(), prefix)
}

/// The methods `RetryHttpConnectionFailures` sends again: a POST or PATCH can reach the server
/// before the failure.
const RETRIED_METHODS: [reqwest::Method; 5] = [
    reqwest::Method::GET,
    reqwest::Method::HEAD,
    reqwest::Method::OPTIONS,
    reqwest::Method::PUT,
    reqwest::Method::DELETE,
];

/// `RetryHttpConnectionFailures`, the middleware upstream puts on every HTTP call: an idempotent
/// request is sent once more, half a second later, after a connection failure (DNS included). A
/// request that timed out after it was sent is not a connection failure and is not sent again.
pub trait SendRetry {
    fn send_retry(self) -> impl std::future::Future<Output = reqwest::Result<Response>> + Send;
}

impl SendRetry for RequestBuilder {
    fn send_retry(self) -> impl std::future::Future<Output = reqwest::Result<Response>> + Send {
        send_with_connect_retry(self)
    }
}

async fn send_with_connect_retry(request: RequestBuilder) -> reqwest::Result<Response> {
    let again = request.try_clone();
    let method = again
        .as_ref()
        .and_then(RequestBuilder::try_clone)
        .and_then(|r| r.build().ok())
        .map(|r| r.method().clone());
    match request.send().await {
        Err(e) if e.is_connect() && method.is_some_and(|m| RETRIED_METHODS.contains(&m)) => {
            match again {
                Some(again) => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    again.send().await
                }
                None => Err(e),
            }
        }
        other => other,
    }
}

/// The most bytes read of an answer from a git provider's API (GitHub, GitLab and Gitea, and the
/// OAuth token endpoints of a source). A page of 100 repositories is well under 1 MiB, but a
/// compare or the file list of a pull request carries the patches and can reach several MiB;
/// 32 MiB leaves room for the largest of them. [`MAX_JSON_NODES`] bounds what parsing costs.
pub const GIT_API_BODY_LIMIT: usize = 32 << 20;

/// The most nodes ([`json_nodes`]) a JSON body read from an endpoint a team chooses may have before
/// it is parsed. A dense body such as `[0,0,0,...]` takes 72 bytes per element as a
/// `serde_json::Value` (with `preserve_order`), 36 times its size or more, so 32 MiB of it would
/// take over 2 GiB; a million nodes take about 150 MiB at most. Real answers have far fewer: a
/// GitHub compare of 250 commits and 300 files has under 100,000.
pub const MAX_JSON_NODES: usize = 1 << 20;

/// Up to this much of a declared `Content-Length` is reserved before the body arrives.
const PREALLOCATE: usize = 1 << 20;

/// Why a body read with [`LimitedBody`] or parsed with [`parse_json`] was refused.
#[derive(Debug)]
pub enum BodyError {
    /// More bytes than the cap: by `Content-Length`, or by what arrived.
    TooLarge(usize),
    /// JSON with more than [`MAX_JSON_NODES`] nodes.
    TooManyNodes,
    /// The connection failed or timed out while the body was read.
    Read(reqwest::Error),
    /// Not the JSON that was asked for.
    Json(serde_json::Error),
}

impl std::fmt::Display for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(limit) => write!(f, "response body larger than {}", size_text(*limit)),
            Self::TooManyNodes => {
                write!(
                    f,
                    "response body with more than {MAX_JSON_NODES} JSON values"
                )
            }
            Self::Read(e) => e.fmt(f),
            // What `Response::json()` says about a body that is not the JSON asked for.
            Self::Json(_) => f.write_str("error decoding response body"),
        }
    }
}

impl std::error::Error for BodyError {}

fn size_text(bytes: usize) -> String {
    if bytes >= 1 << 20 && bytes.is_multiple_of(1 << 20) {
        format!("{} MiB", bytes >> 20)
    } else {
        format!("{bytes} bytes")
    }
}

/// Reading the body of an answer with a cap on its size. Every answer from an endpoint a team
/// chooses (a notification webhook, a git source, a secret manager, a storage, a server transfer
/// target) is read this way: `text()`, `bytes()` and `json()` keep whatever arrives until the
/// client's timeout, so a host that streams an endless body would grow the memory of the process
/// every team shares. The cap is checked against `Content-Length` before anything is read, and
/// against what arrives.
pub trait LimitedBody {
    /// The body, at most `limit` bytes.
    fn bytes_limited(
        self,
        limit: usize,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, BodyError>> + Send;

    /// The body as text, invalid UTF-8 replaced (what `text()` does without reqwest's `charset`
    /// feature, which this workspace leaves off).
    fn text_limited(
        self,
        limit: usize,
    ) -> impl std::future::Future<Output = Result<String, BodyError>> + Send;

    /// The body as JSON, parsed with [`parse_json`].
    fn json_limited<T: DeserializeOwned>(
        self,
        limit: usize,
    ) -> impl std::future::Future<Output = Result<T, BodyError>> + Send;
}

impl LimitedBody for Response {
    async fn bytes_limited(self, limit: usize) -> Result<Vec<u8>, BodyError> {
        read_limited(self, limit).await
    }

    async fn text_limited(self, limit: usize) -> Result<String, BodyError> {
        let bytes = read_limited(self, limit).await?;
        Ok(String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }

    async fn json_limited<T: DeserializeOwned>(self, limit: usize) -> Result<T, BodyError> {
        parse_json(&read_limited(self, limit).await?)
    }
}

async fn read_limited(mut response: Response, limit: usize) -> Result<Vec<u8>, BodyError> {
    let declared = response.content_length();
    if declared.is_some_and(|n| n > limit as u64) {
        return Err(BodyError::TooLarge(limit));
    }
    let reserve = declared
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0)
        .min(PREALLOCATE);
    let mut body: Vec<u8> = Vec::with_capacity(reserve);
    while let Some(chunk) = response.chunk().await.map_err(BodyError::Read)? {
        let len = body.len() + chunk.len();
        if len > limit {
            return Err(BodyError::TooLarge(limit));
        }
        if len > body.capacity() {
            // Grow as `Vec` does, but never past the cap.
            let target = len.max(body.capacity().saturating_mul(2)).min(limit);
            body.reserve_exact(target - body.len());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// `serde_json::from_slice` of a body from an endpoint a team chooses, refused without parsing
/// when it has more than [`MAX_JSON_NODES`] nodes.
pub fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, BodyError> {
    if json_nodes(body) > MAX_JSON_NODES {
        return Err(BodyError::TooManyNodes);
    }
    serde_json::from_slice(body).map_err(BodyError::Json)
}

/// An upper bound on the values and object members that JSON text parses into: one, plus each
/// `[`, `{`, `,` and `:` outside strings. Text that is not JSON gets a number too, and then fails
/// to parse.
pub fn json_nodes(body: &[u8]) -> usize {
    let mut nodes = 1;
    let mut in_string = false;
    let mut escaped = false;
    for &b in body {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'[' | b'{' | b',' | b':' => nodes += 1,
                _ => {}
            }
        }
    }
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A URL whose connections always fail: nothing can listen on port 0, since binding port 0
    /// asks for any free port. Connecting to it fails at once (`ECONNREFUSED` on Linux,
    /// `EADDRNOTAVAIL` on macOS). A port taken from a listener that is then dropped is not safe:
    /// another test in this binary that binds port 0 can get it before the request connects, and
    /// the request then reaches that test's listener instead of failing to connect. Holding the
    /// port with a socket that is bound but not listening does not help either: macOS drops
    /// connections to such a port without an answer, so they time out instead of failing.
    const UNCONNECTABLE_URL: &str = "http://127.0.0.1:0/";

    #[test]
    fn failed_answers_show_the_provider_message_or_the_status_only() {
        assert_eq!(
            error_text(401, r#"{"message":"401 Unauthorized"}"#, "message"),
            "401 Unauthorized"
        );
        // Anything else is not shown: an HTML page, other JSON, a non-string field.
        for body in [
            "<html>internal admin page</html>",
            r#"{"secret":"internal"}"#,
            r#"{"message":{"internal":"data"}}"#,
        ] {
            let text = error_text(404, body, "message");
            assert_eq!(text, "unexpected response (HTTP 404)");
        }
        assert_eq!(
            error_text(
                500,
                &format!(r#"{{"message":"{}"}}"#, "x".repeat(5000)),
                "message"
            )
            .len(),
            MAX_ERROR_TEXT
        );
    }

    #[test]
    fn only_root_team_sources_use_private_networks() {
        let source = |team: Value| {
            let mut r = Record::new();
            r.insert("team_id".into(), team);
            r
        };
        assert!(may_use_private_networks(&source(serde_json::json!(0))));
        assert!(!may_use_private_networks(&source(serde_json::json!(1))));
        assert!(!may_use_private_networks(&Record::new()));
    }

    #[tokio::test]
    async fn connection_failures_of_idempotent_requests_are_sent_again() {
        let client = Client::new();
        let started = std::time::Instant::now();
        let get = client.get(UNCONNECTABLE_URL).send_retry().await;
        assert!(get.is_err_and(|e| e.is_connect()));
        assert!(started.elapsed() >= Duration::from_millis(500));
        let started = std::time::Instant::now();
        let post = client.post(UNCONNECTABLE_URL).send_retry().await;
        assert!(post.is_err_and(|e| e.is_connect()));
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn requests_that_timed_out_after_sending_are_not_sent_again() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|_| unreachable!());
        let port = listener.local_addr().map(|a| a.port()).unwrap_or_default();
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                held.push(stream);
            }
        });
        let client = Client::builder()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap_or_else(|_| unreachable!());
        let result = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send_retry()
            .await;
        assert!(result.is_err_and(|e| e.is_timeout()));
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// What [`answer_with`] sends after the head.
    enum Body {
        Bytes(Vec<u8>),
        /// 16 KiB chunks in chunked framing until the client goes away.
        Endless,
        /// Nothing, with the connection held open for 10 seconds.
        Silent,
    }

    /// A server that answers one request with `head` and `body`; the URL to ask.
    async fn answer_with(head: &str, body: Body) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let head = head.to_owned();
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut request = [0u8; 4096];
            let _ = sock.read(&mut request).await;
            if sock.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            match body {
                Body::Bytes(bytes) => {
                    let _ = sock.write_all(&bytes).await;
                    let _ = sock.shutdown().await;
                }
                Body::Endless => {
                    let chunk = format!("4000\r\n{}\r\n", "x".repeat(0x4000));
                    while sock.write_all(chunk.as_bytes()).await.is_ok() {}
                }
                Body::Silent => tokio::time::sleep(Duration::from_secs(10)).await,
            }
        });
        format!("http://{addr}/")
    }

    async fn get(url: &str) -> Response {
        Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap()
            .get(url)
            .send()
            .await
            .unwrap()
    }

    const CAP: usize = 64 * 1024;

    #[tokio::test]
    async fn an_endless_body_is_refused_at_the_cap() {
        let started = std::time::Instant::now();
        let url = answer_with(
            "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n",
            Body::Endless,
        )
        .await;
        let read = get(&url).await.bytes_limited(CAP).await;
        assert!(matches!(read, Err(BodyError::TooLarge(CAP))), "{read:?}");
        // Without a length the body ends only when the connection closes: never, here.
        let url = answer_with(
            "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n",
            Body::Endless,
        )
        .await;
        let read = get(&url).await.text_limited(CAP).await;
        assert!(matches!(read, Err(BodyError::TooLarge(CAP))), "{read:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_body_of_exactly_the_cap_is_read() {
        let full = vec![b'a'; CAP];
        let url = answer_with(
            &format!("HTTP/1.1 200 OK\r\ncontent-length: {CAP}\r\n\r\n"),
            Body::Bytes(full.clone()),
        )
        .await;
        assert_eq!(get(&url).await.bytes_limited(CAP).await.unwrap(), full);
        // Without a length: read to the end of the connection.
        let url = answer_with(
            "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n",
            Body::Bytes(full.clone()),
        )
        .await;
        assert_eq!(get(&url).await.bytes_limited(CAP).await.unwrap(), full);
        // One byte more is refused.
        let url = answer_with(
            "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n",
            Body::Bytes(vec![b'a'; CAP + 1]),
        )
        .await;
        let read = get(&url).await.bytes_limited(CAP).await;
        assert!(matches!(read, Err(BodyError::TooLarge(CAP))), "{read:?}");
    }

    #[tokio::test]
    async fn a_declared_length_over_the_cap_is_refused_before_reading() {
        let started = std::time::Instant::now();
        let url = answer_with(
            &format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", CAP + 1),
            Body::Silent,
        )
        .await;
        let read = get(&url).await.bytes_limited(CAP).await;
        assert!(matches!(read, Err(BodyError::TooLarge(CAP))), "{read:?}");
        // The server sends nothing for 10 seconds: the answer came from the header alone.
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_lying_content_length_does_not_lift_the_cap() {
        // A small length with chunked framing: the framing decides (RFC 9112, 6.3), so the length
        // must not be trusted as the size.
        let url = answer_with(
            "HTTP/1.1 200 OK\r\ncontent-length: 10\r\ntransfer-encoding: chunked\r\n\r\n",
            Body::Endless,
        )
        .await;
        let read = get(&url).await.bytes_limited(CAP).await;
        assert!(matches!(read, Err(BodyError::TooLarge(CAP))), "{read:?}");
        // A small length followed by much more: only the declared bytes are the body.
        let url = answer_with(
            "HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\n",
            Body::Bytes(vec![b'a'; CAP * 4]),
        )
        .await;
        assert_eq!(
            get(&url).await.bytes_limited(CAP).await.unwrap(),
            vec![b'a'; 10]
        );
    }

    #[tokio::test]
    async fn json_and_text_are_read_within_the_cap() {
        let json = br#"{"message":"ok","list":[1,2,3]}"#.to_vec();
        let len = json.len();
        let url = answer_with(
            &format!("HTTP/1.1 200 OK\r\ncontent-length: {len}\r\n\r\n"),
            Body::Bytes(json.clone()),
        )
        .await;
        let v: Value = get(&url).await.json_limited(len).await.unwrap();
        assert_eq!(v["list"][2], 3);
        let url = answer_with(
            &format!("HTTP/1.1 200 OK\r\ncontent-length: {len}\r\n\r\n"),
            Body::Bytes(json),
        )
        .await;
        let read = get(&url).await.json_limited::<Value>(len - 1).await;
        assert!(matches!(read, Err(BodyError::TooLarge(_))), "{read:?}");
        // Not JSON: reqwest's text for it.
        let url = answer_with(
            "HTTP/1.1 200 OK\r\ncontent-length: 4\r\n\r\n",
            Body::Bytes(b"nope".to_vec()),
        )
        .await;
        let read = get(&url).await.json_limited::<Value>(CAP).await;
        assert_eq!(
            read.unwrap_err().to_string(),
            "error decoding response body"
        );
        // Text with invalid UTF-8, replaced as `text()` does.
        let url = answer_with(
            "HTTP/1.1 200 OK\r\ncontent-length: 3\r\n\r\n",
            Body::Bytes(vec![b'a', 0xff, b'b']),
        )
        .await;
        assert_eq!(
            get(&url).await.text_limited(CAP).await.unwrap(),
            "a\u{fffd}b"
        );
    }

    #[test]
    fn json_nodes_count_structure_outside_strings() {
        assert_eq!(json_nodes(b"0"), 1);
        assert_eq!(json_nodes(b"[0,0,0]"), 4);
        assert_eq!(json_nodes(br#"{"a":1,"b":[]}"#), 6);
        // Commas, colons and brackets in strings, escaped quotes included, are not structure.
        assert_eq!(json_nodes(br#"["a,b:[{c", "\",:[{", "\\"]"#), 4);
    }

    #[test]
    fn dense_json_is_refused_before_parsing() {
        let dense = |n: usize| format!("[{}]", vec!["0"; n].join(","));
        // `[` and n - 1 commas: n + 1 nodes.
        let ok: Vec<u8> = parse_json(dense(MAX_JSON_NODES - 1).as_bytes()).unwrap();
        assert_eq!(ok.len(), MAX_JSON_NODES - 1);
        assert!(matches!(
            parse_json::<Value>(dense(MAX_JSON_NODES).as_bytes()),
            Err(BodyError::TooManyNodes)
        ));
        // Long strings are a few nodes, whatever their size.
        let long = format!(r#"{{"patch":"{}"}}"#, "x,".repeat(4 << 20));
        assert!(parse_json::<Value>(long.as_bytes()).is_ok());
        assert_eq!(size_text(GIT_API_BODY_LIMIT), "32 MiB");
        assert_eq!(size_text(CAP + 1), "65537 bytes");
    }
}
