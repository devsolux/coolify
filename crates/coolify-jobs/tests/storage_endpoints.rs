//! Backup storage requests from the control plane go only to checked addresses: the S3 host of
//! each request (`bucket.host` with virtual-hosted-style URLs) is checked and pinned, and an
//! endpoint whose host the HTTP client reads differently (`\` ends the host there) is refused.
//! The storages point at a local server, allowed through the instance's internal targets.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use coolify_compat::Encrypter;
use coolify_db::records::Record;
use coolify_db::testing::TestDb;
use coolify_jobs::Jobs;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const KEY: &str = "base64:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

/// `localhost` is an allowed internal target; its subdomains are not.
const SEED: &str = r#"
INSERT INTO instance_settings (id, webhook_allowed_internal_hosts, webhook_allow_localhost)
  VALUES (0, '["localhost"]', true);
INSERT INTO teams (id, name, personal_team) VALUES (1, 'acme', false);
"#;

/// A local HTTP server that answers every request with `status` and `body`, and counts the
/// connections it accepts.
async fn serve(status: &'static str, body: &'static str) -> (u16, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let seen = connections.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            seen.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 8192];
            let _ = socket.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    (port, connections)
}

async fn setup() -> (TestDb, Jobs, Encrypter, tempfile::TempDir) {
    let tdb = TestDb::new(SEED).await;
    let enc = Encrypter::new(KEY).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let remote =
        coolify_remote::Remote::new(coolify_remote::RemoteConfig::new(dir.path())).unwrap();
    let jobs = Jobs::new(tdb.db.clone(), remote, Some(enc.clone()));
    (tdb, jobs, enc, dir)
}

fn storage(enc: &Encrypter, kind: &str, endpoint: &str, path_style: bool) -> Record {
    let mut row = Record::new();
    for (k, v) in [
        ("id", json!(1)),
        ("uuid", json!("storage-1")),
        ("team_id", json!(1)),
        ("type", json!(kind)),
        ("endpoint", json!(endpoint)),
        ("bucket", json!("backups")),
        ("region", json!("us-east-1")),
        ("key", json!(enc.encrypt_string("access"))),
        ("secret", json!(enc.encrypt_string("secret"))),
        ("use_path_style_endpoint", json!(path_style)),
    ] {
        row.insert(k.into(), v);
    }
    row
}

/// A provider that rejects path-style URLs makes the connection test try `bucket.host`. That host
/// is not the checked endpoint, so it is checked itself: here it is not an allowed target, and
/// no request reaches it.
#[tokio::test]
async fn the_virtual_hosted_fallback_checks_the_bucket_host() {
    let (tdb, jobs, enc, _dir) = setup().await;
    let (port, connections) = serve(
        "403 Forbidden",
        "<?xml version=\"1.0\"?><Error><Code>PathStyleDomainForbidden</Code><Message>Please use virtual hosted style to access.</Message></Error>",
    )
    .await;
    let row = storage(&enc, "s3", &format!("http://localhost:{port}"), true);
    let (result, path_style) = jobs.check_s3_connection_style(&row).await;
    let error = result.unwrap_err();
    assert!(error.contains("PathStyleDomainForbidden"), "{error}");
    assert!(path_style);
    // Only the path-style request to the allowed endpoint host.
    assert_eq!(connections.load(Ordering::SeqCst), 1);

    // Backup deletes and size checks of a virtual-hosted storage are refused the same way.
    let virtual_hosted = storage(&enc, "s3", &format!("http://localhost:{port}"), false);
    assert_eq!(
        jobs.delete_backups_from_storage(&virtual_hosted, &["a.dmp".to_owned()])
            .await,
        Err("One or more S3 backup files could not be deleted.".to_owned())
    );
    assert!(
        jobs.storage_file_size(&virtual_hosted, "a.dmp")
            .await
            .unwrap_err()
            .starts_with("Webhook URL ")
    );
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    tdb.drop_db().await;
}

/// The storages of an allowed internal host work, through the pinned address.
#[tokio::test]
async fn an_allowed_endpoint_host_is_reached() {
    let (tdb, jobs, enc, _dir) = setup().await;
    let (port, connections) = serve("204 No Content", "").await;
    let row = storage(&enc, "s3", &format!("http://localhost:{port}"), true);
    assert_eq!(jobs.check_s3_connection(&row).await, Ok(()));
    assert_eq!(
        jobs.delete_backups_from_storage(&row, &["a.dmp".to_owned()])
            .await,
        Ok(())
    );
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    tdb.drop_db().await;
}

/// `\` ends the host for the HTTP client: `http://127.0.0.1\x.example.com` would be checked as a
/// name and connect to 127.0.0.1. Such an endpoint is not a valid URL.
#[tokio::test]
async fn endpoints_whose_host_the_client_reads_differently_are_refused() {
    let (tdb, jobs, enc, _dir) = setup().await;
    let endpoint = "http://127.0.0.1\\x.example.com/dav";
    assert_eq!(
        jobs.file_storage(&storage(&enc, "webdav", endpoint, true))
            .await
            .unwrap_err(),
        "Webhook URL is invalid."
    );
    assert_eq!(
        jobs.check_s3_connection(&storage(
            &enc,
            "s3",
            "http://169.254.169.254\\x.example.com",
            true
        ))
        .await,
        Err("S3 endpoint is not allowed: The endpoint must be a valid URL.".to_owned())
    );

    // A WebDAV storage is pinned for the host its requests use.
    let (port, connections) = serve("404 Not Found", "").await;
    let endpoint = format!("http://localhost:{port}/dav");
    let webdav = jobs
        .file_storage(&storage(&enc, "webdav", &endpoint, true))
        .await
        .unwrap();
    assert_eq!(webdav.host, "localhost");
    assert!(!webdav.ips.is_empty());
    assert_eq!(
        reqwest::Url::parse(&endpoint).unwrap().host_str(),
        Some(webdav.host.as_str())
    );
    let mut disk = webdav.disk().unwrap();
    assert_eq!(disk.entry(&jobs, "a.dmp").await, Ok(None));
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    tdb.drop_db().await;
}
