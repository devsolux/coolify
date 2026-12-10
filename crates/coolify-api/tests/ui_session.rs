//! Browser sessions and the `/ui/api/v1` bridge.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Harness, PASSWORD};
use serde_json::json;

#[tokio::test]
async fn login_logout_and_bridge() {
    let h = Harness::new().await;
    // Wrong password: Fortify's message.
    h.request("POST", "/ui/session", &[], Some(json!({"email": "alice@example.test", "password": "nope"})))
        .await
        .assert(
            422,
            r#"{"message":"These credentials do not match our records.","errors":{"email":["These credentials do not match our records."]}}"#,
        );
    // Emails are case-insensitive.
    let (cookie, csrf) = h.ui_login("ALICE@example.test").await;
    let info = h
        .request("GET", "/ui/session", &[("cookie", &cookie)], None)
        .await
        .json();
    assert_eq!(info["user"]["email"], "alice@example.test");
    assert_eq!(info["current_team"]["name"], "Acme");
    assert_eq!(info["current_team"]["role"], "owner");

    // Bridge: reads with the cookie, writes need the CSRF header.
    let r = h
        .request("GET", "/ui/api/v1/projects", &[("cookie", &cookie)], None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = h
        .request(
            "POST",
            "/ui/api/v1/projects",
            &[("cookie", &cookie)],
            Some(json!({"name": "From UI"})),
        )
        .await;
    r.assert(419, r#"{"message":"CSRF token mismatch."}"#);
    let r = h
        .request(
            "POST",
            "/ui/api/v1/projects",
            &[("cookie", &cookie), ("x-csrf-token", &csrf)],
            Some(json!({"name": "From UI"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    // The bridge works even when the REST API is disabled (upstream canvas behaviour).
    sqlx::query("UPDATE instance_settings SET is_api_enabled = false")
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    assert_eq!(
        h.request("GET", "/ui/api/v1/projects", &[("cookie", &cookie)], None)
            .await
            .status,
        200
    );
    // No session, no access; unknown bridge path is the API 404.
    h.request("GET", "/ui/api/v1/projects", &[], None)
        .await
        .assert(401, r#"{"message":"Unauthenticated."}"#);
    assert_eq!(
        h.request(
            "GET",
            "/ui/api/v1/no-such-route",
            &[("cookie", &cookie)],
            None
        )
        .await
        .status,
        404
    );

    // Logout ends the session.
    let r = h
        .request(
            "DELETE",
            "/ui/session",
            &[("cookie", &cookie), ("x-csrf-token", &csrf)],
            None,
        )
        .await;
    assert_eq!(r.status, 200);
    assert!(r.set_cookie.unwrap().contains("Max-Age=0"));
    assert_eq!(
        h.request("GET", "/ui/session", &[("cookie", &cookie)], None)
            .await
            .status,
        401
    );
    h.finish().await;
}

/// Login takes JSON only, so a cross-site page cannot sign a browser in to another account
/// (login CSRF): its media type must be `application/json` itself. `text/plain` with a parameter
/// naming JSON is a CORS-safelisted type a page may send without a preflight.
#[tokio::test]
async fn login_needs_the_json_media_type_itself() {
    let h = Harness::new().await;
    let credentials = json!({"email": "alice@example.test", "password": PASSWORD});
    for content_type in [
        "text/plain; x=application/json",
        "text/plain;charset=application/json",
        "application/x-www-form-urlencoded; application/json",
        "multipart/form-data; boundary=application/json",
    ] {
        let r = h
            .request(
                "POST",
                "/ui/session",
                &[("content-type", content_type)],
                Some(credentials.clone()),
            )
            .await;
        r.assert(
            400,
            r#"{"message":"Invalid request.","error":"Content-Type must be application\/json."}"#,
        );
        assert!(r.set_cookie.is_none(), "{content_type}");
    }
    let r = h
        .request(
            "POST",
            "/ui/session",
            &[("content-type", "Application/JSON; charset=utf-8")],
            Some(credentials),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn members_are_read_only_in_the_ui() {
    let h = Harness::new().await;
    let (cookie, csrf) = h.ui_login("bob@example.test").await;
    let headers = [("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
    h.request(
        "POST",
        "/ui/api/v1/projects",
        &headers,
        Some(json!({"name": "Nope"})),
    )
    .await
    .assert(403, r#"{"message":"Missing required permissions: write"}"#);
    assert_eq!(
        h.request("GET", "/ui/api/v1/team/members", &headers, None)
            .await
            .status,
        200
    );
    h.finish().await;
}

#[tokio::test]
async fn password_change_and_membership_loss_end_access() {
    let h = Harness::with_extra_sql(
        "INSERT INTO team_user (team_id, user_id, role) VALUES (0, 1, 'member'); \
         SELECT setval('teams_id_seq', 1000);",
    )
    .await;
    let (cookie, _) = h.ui_login("alice@example.test").await;
    let team_of = |r: &serde_json::Value| r["current_team"]["id"].as_i64();
    // `DecideWhatToDoWithUser`: the session follows to the only team left.
    sqlx::query("DELETE FROM team_user WHERE user_id = 1 AND team_id <> 0")
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    let r = h
        .request("GET", "/ui/session", &[("cookie", &cookie)], None)
        .await;
    assert_eq!(team_of(&r.json()), Some(0));
    // Without any team, a personal team is created again.
    sqlx::query("DELETE FROM team_user WHERE user_id = 1")
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    let r = h
        .request("GET", "/ui/session", &[("cookie", &cookie)], None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["current_team"]["role"], "owner");
    assert!(team_of(&r.json()).is_some_and(|t| t > 1000));
    sqlx::query("UPDATE users SET password = 'changed' WHERE id = 1")
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    assert_eq!(
        h.request("GET", "/ui/session", &[("cookie", &cookie)], None)
            .await
            .status,
        401
    );
    h.finish().await;
}

#[tokio::test]
async fn team_switching_is_limited_to_memberships() {
    let h = Harness::with_extra_sql(
        "INSERT INTO team_user (team_id, user_id, role) VALUES (0, 1, 'member');",
    )
    .await;
    let (cookie, csrf) = h.ui_login("alice@example.test").await;
    let headers = [("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
    let r = h
        .request(
            "POST",
            "/ui/session/team",
            &headers,
            Some(json!({"team_id": 0})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["current_team"]["role"], "member");
    let stored: Option<i64> = sqlx::query_scalar("SELECT current_team_id FROM users WHERE id = 1")
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap();
    assert_eq!(stored, Some(0));
    h.request(
        "POST",
        "/ui/session/team",
        &headers,
        Some(json!({"team_id": 2})),
    )
    .await
    .assert(403, r#"{"message":"You are not a member of this team."}"#);
    h.finish().await;
}

#[tokio::test]
async fn two_factor_login() {
    let h = Harness::new().await;
    // Fortify stores encrypt($secret): a PHP-serialized string.
    let secret = "JBSWY3DPEHPK3PXP";
    let enc = coolify_compat::Encrypter::new(common::APP_KEY).unwrap();
    let ciphertext = enc.encrypt_string(&format!("s:{}:\"{secret}\";", secret.len()));
    sqlx::query(
        "UPDATE users SET two_factor_secret = $1, two_factor_confirmed_at = now() WHERE id = 1",
    )
    .bind(ciphertext)
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    let body = json!({"email": "alice@example.test", "password": PASSWORD});
    let r = h
        .request("POST", "/ui/session", &[], Some(body.clone()))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["two_factor"], true);
    let guest = r
        .set_cookie
        .clone()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let path = "/ui/session/two-factor";
    let cookie = [("cookie", guest.as_str())];
    // Without the password step there is nobody to challenge.
    assert_eq!(
        h.request("POST", path, &[], Some(json!({"code": "000000"})))
            .await
            .status,
        422
    );
    let r = h
        .request("POST", path, &cookie, Some(json!({"code": "000000"})))
        .await;
    assert_eq!(r.status, 422);
    assert_eq!(
        r.json()["errors"]["code"][0],
        "The provided two factor authentication code was invalid."
    );
    let r = h
        .request(
            "POST",
            path,
            &cookie,
            Some(json!({"recovery_code": "nope"})),
        )
        .await;
    assert_eq!(
        r.json()["errors"]["recovery_code"][0],
        "The provided two factor recovery code was invalid."
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let code = coolify_compat::totp::code_at(
        &coolify_compat::totp::base32_decode(secret).unwrap(),
        now / 30,
    );
    let good = json!({"code": code});
    let r = h.request("POST", path, &cookie, Some(good.clone())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.set_cookie.is_some());
    // The challenge is over, and the same code cannot be replayed.
    assert_eq!(
        h.request("POST", path, &cookie, Some(good)).await.status,
        422
    );
    h.finish().await;
}

#[tokio::test]
async fn recovery_code_is_consumed() {
    let h = Harness::new().await;
    let secret = "JBSWY3DPEHPK3PXP";
    let enc = coolify_compat::Encrypter::new(common::APP_KEY).unwrap();
    let codes = json!(["aaaaaaaaaa-bbbbbbbbbb", "cccccccccc-dddddddddd"]).to_string();
    sqlx::query(
        "UPDATE users SET two_factor_secret = $1, two_factor_recovery_codes = $2, \
         two_factor_confirmed_at = now() WHERE id = 1",
    )
    .bind(enc.encrypt_serialized(secret))
    .bind(enc.encrypt_serialized(&codes))
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    let body = json!({"email": "alice@example.test", "password": PASSWORD});
    let r = h.request("POST", "/ui/session", &[], Some(body)).await;
    let guest = r
        .set_cookie
        .clone()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let cookie = [("cookie", guest.as_str())];
    let r = h
        .request(
            "POST",
            "/ui/session/two-factor",
            &cookie,
            Some(json!({"recovery_code": "aaaaaaaaaa-bbbbbbbbbb"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let stored: String =
        sqlx::query_scalar("SELECT two_factor_recovery_codes FROM users WHERE id = 1")
            .fetch_one(h.tdb.db.pool())
            .await
            .unwrap();
    let list: Vec<String> =
        serde_json::from_str(&enc.decrypt_maybe_serialized(&stored).unwrap()).unwrap();
    assert_eq!(list.len(), 2);
    assert!(!list.iter().any(|c| c == "aaaaaaaaaa-bbbbbbbbbb"));
    assert!(list.iter().any(|c| c == "cccccccccc-dddddddddd"));
    h.finish().await;
}

#[tokio::test]
async fn forced_password_reset_blocks_everything_else() {
    let h = Harness::new().await;
    sqlx::query("UPDATE users SET force_password_reset = true WHERE id = 1")
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    let (cookie, csrf) = h.ui_login("alice@example.test").await;
    let c = [("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
    let info = h.request("GET", "/ui/session", &c, None).await.json();
    assert_eq!(info["force_password_reset"], true);
    assert_eq!(
        h.request("GET", "/ui/api/v1/projects", &c, None)
            .await
            .status,
        403
    );
    assert_eq!(h.request("GET", "/ui/profile", &c, None).await.status, 403);
    let weak =
        json!({"email": "alice@example.test", "password": "x", "password_confirmation": "y"});
    let r = h
        .request("POST", "/ui/auth/force-password-reset", &c, Some(weak))
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.json()["errors"]["password"].is_array());
    let good = json!({"email": "alice@example.test", "password": "N3w-Passw0rd!", "password_confirmation": "N3w-Passw0rd!"});
    let r = h
        .request("POST", "/ui/auth/force-password-reset", &c, Some(good))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["signed_out"], true);
    // The password change ended the session.
    assert_eq!(h.request("GET", "/ui/session", &c, None).await.status, 401);
    let flag: bool = sqlx::query_scalar("SELECT force_password_reset FROM users WHERE id = 1")
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap();
    assert!(!flag);
    h.finish().await;
}

#[tokio::test]
async fn registration_creates_user_and_personal_team() {
    let h = Harness::new().await;
    // The seed inserts explicit ids.
    for q in [
        "SELECT setval('users_id_seq', (SELECT max(id) FROM users))",
        "SELECT setval('teams_id_seq', (SELECT max(id) FROM teams))",
    ] {
        sqlx::query(q).execute(h.tdb.db.pool()).await.unwrap();
    }
    let r = h
        .request(
            "POST",
            "/ui/auth/register",
            &[],
            Some(json!({"name": "", "email": "alice@example.test", "password": "x", "password_confirmation": "y"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    let e = r.json();
    assert_eq!(e["errors"]["name"][0], "The name field is required.");
    assert_eq!(e["errors"]["email"][0], "The email has already been taken.");
    assert_eq!(
        e["errors"]["password"][0],
        "The password field must be at least 8 characters."
    );
    let r = h
        .request(
            "POST",
            "/ui/auth/register",
            &[],
            Some(json!({"name": "New One", "email": "New.One@Example.test", "password": "N3w-Passw0rd!", "password_confirmation": "N3w-Passw0rd!"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["redirect"], "/");
    assert_eq!(r.json()["current_team"]["name"], "New One's Team");
    assert_eq!(r.json()["show_boarding"], true);
    let verified: Option<chrono::NaiveDateTime> = sqlx::query_scalar(
        "SELECT email_verified_at FROM users WHERE email = 'new.one@example.test'",
    )
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    assert!(verified.is_some());
    h.finish().await;
}

#[tokio::test]
async fn reset_tokens_follow_the_laravel_broker() {
    let h = Harness::new().await;
    let hash = coolify_compat::password::hash("plain-token").unwrap();
    sqlx::query(
        "INSERT INTO password_reset_tokens (email, token, created_at) VALUES ('alice@example.test', $1, now())",
    )
    .bind(&hash)
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    let body = |token: &str, pass: &str| json!({"token": token, "email": "alice@example.test", "password": pass, "password_confirmation": pass});
    let r = h
        .request(
            "POST",
            "/ui/auth/reset-password",
            &[],
            Some(body("wrong", "N3w-Passw0rd!")),
        )
        .await;
    assert_eq!(
        r.json()["errors"]["email"][0],
        "This password reset token is invalid."
    );
    let r = h
        .request(
            "POST",
            "/ui/auth/reset-password",
            &[],
            Some(body("plain-token", "weak")),
        )
        .await;
    assert!(r.json()["errors"]["password"].is_array());
    let r = h
        .request(
            "POST",
            "/ui/auth/reset-password",
            &[],
            Some(body("plain-token", "N3w-Passw0rd!")),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM password_reset_tokens")
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap();
    assert_eq!(left, 0);
    // An expired token no longer works.
    sqlx::query(
        "INSERT INTO password_reset_tokens (email, token, created_at) VALUES ('alice@example.test', $1, now() - interval '11 minutes')",
    )
    .bind(&hash)
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    let r = h
        .request(
            "POST",
            "/ui/auth/reset-password",
            &[],
            Some(body("plain-token", "N3w-Passw0rd!")),
        )
        .await;
    assert_eq!(r.status, 422);
    h.finish().await;
}

#[tokio::test]
async fn team_two_factor_policy_blocks_bridge() {
    let h = Harness::new().await;
    sqlx::query("UPDATE teams SET is_two_factor_required = true WHERE id = 1")
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    let (cookie, _) = h.ui_login("alice@example.test").await;
    let info = h
        .request("GET", "/ui/session", &[("cookie", &cookie)], None)
        .await
        .json();
    assert_eq!(info["current_team"]["two_factor_blocked"], true);
    h.request("GET", "/ui/api/v1/projects", &[("cookie", &cookie)], None)
        .await
        .assert(
            403,
            r#"{"message":"Your team requires two-factor authentication. Configure it to continue."}"#,
        );
    h.finish().await;
}

#[tokio::test]
async fn team_two_factor_policy_blocks_the_canvas_for_that_team() {
    let h = Harness::new().await;
    // Alice's session is on team 1; team 2, where she is also a member, requires 2FA.
    for sql in [
        "INSERT INTO team_user (team_id, user_id, role) VALUES (2, 1, 'member')",
        "UPDATE teams SET is_two_factor_required = true WHERE id = 2",
    ] {
        sqlx::query(sql).execute(h.tdb.db.pool()).await.unwrap();
    }
    let (cookie, _) = h.ui_login("alice@example.test").await;
    let canvas = |team: &'static str| {
        let cookie = cookie.clone();
        let h = &h;
        async move {
            h.request(
                "GET",
                "/canvas/api/projects/canvas",
                &[("cookie", &cookie), ("x-canvas-team", team)],
                None,
            )
            .await
        }
    };
    let own = canvas("1").await;
    assert_eq!(own.status, 200, "{}", own.body);
    canvas("2").await.assert(
        403,
        r#"{"message":"Your team requires two-factor authentication. Configure it to continue."}"#,
    );
    h.finish().await;
}

#[tokio::test]
async fn root_team_two_factor_policy_covers_instance_admin_pages() {
    // Alice is an admin of the root team, which requires 2FA; her session is on team 1.
    let h = Harness::with_extra_sql(
        "INSERT INTO team_user (team_id, user_id, role) VALUES (0, 1, 'admin'); \
         UPDATE teams SET is_two_factor_required = true WHERE id = 0; \
         UPDATE users SET current_team_id = 1 WHERE id = 1;",
    )
    .await;
    let (cookie, csrf) = h.ui_login("alice@example.test").await;
    let headers = [("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
    let info = h.request("GET", "/ui/session", &headers, None).await.json();
    assert_eq!(info["current_team"]["id"], 1);
    let blocked =
        r#"{"message":"Your team requires two-factor authentication. Configure it to continue."}"#;
    for (method, path) in [
        ("GET", "/ui/settings/general"),
        ("POST", "/ui/settings/general"),
        ("GET", "/ui/settings/backup"),
        ("POST", "/ui/settings/upgrade"),
        ("GET", "/ui/settings/oauth"),
        ("GET", "/ui/plugins"),
        ("GET", "/ui/plugins/catalog"),
        ("PATCH", "/ui/plugins/acme/hello"),
        ("GET", "/ui/team/admin"),
        ("POST", "/ui/team/admin/3/delete"),
        ("GET", "/ui/image-scan/settings/instance"),
    ] {
        let body = (method != "GET").then(|| json!({}));
        let r = h.request(method, path, &headers, body).await;
        assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
        assert_eq!(r.body, blocked, "{method} {path}");
    }
    // Team pages of the session's own team are not affected (plugins are off in this harness).
    let r = h.request("GET", "/ui/team", &headers, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    for path in ["/ui/plugins/nav", "/ui/plugins/team"] {
        let r = h.request("GET", path, &headers, None).await;
        assert_ne!(r.body, blocked, "{path}");
    }
    // With 2FA confirmed, the instance pages open again.
    sqlx::query("UPDATE users SET two_factor_confirmed_at = now() WHERE id = 1")
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    let r = h
        .request("GET", "/ui/settings/general", &headers, None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    h.finish().await;
}

#[tokio::test]
async fn cookies_are_secure_behind_an_https_proxy() {
    use axum::extract::ConnectInfo;
    use tower::ServiceExt as _;
    let h = Harness::new().await;
    let state = coolify_api::state::AppState::new(
        h.tdb.db.clone(),
        h.state.version.clone(),
        coolify_api::ip::TrustedProxies::parse("10.0.0.0/8").unwrap(),
    );
    let app = coolify_api::router(state);
    let login = |peer: &str, proto: &str| {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/ui/session")
            .header("content-type", "application/json")
            .header("x-forwarded-proto", proto)
            .body(axum::body::Body::from(
                json!({"email": "alice@example.test", "password": PASSWORD}).to_string(),
            ))
            .unwrap();
        let mut req = req;
        req.extensions_mut()
            .insert(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
        app.clone().oneshot(req)
    };
    let cookie = |r: axum::response::Response| {
        assert_eq!(r.status(), 200);
        r.headers()
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    // Through the trusted proxy over https: Secure.
    let secure = cookie(login("10.0.1.5:5000", "https").await.unwrap());
    assert!(
        !secure.is_empty() && secure.iter().all(|c| c.contains("; Secure")),
        "{secure:?}"
    );
    assert!(
        secure.iter().any(|c| c.starts_with("coolify_rs_session=")),
        "{secure:?}"
    );
    // Plain http, or a forged header from an untrusted client: unchanged.
    for (peer, proto) in [("10.0.1.5:5000", "http"), ("203.0.113.9:5000", "https")] {
        let plain = cookie(login(peer, proto).await.unwrap());
        assert!(
            plain.iter().all(|c| !c.contains("Secure")),
            "{peer} {proto} {plain:?}"
        );
        // `TrustProxies`: plain HTTP has its own session cookie name.
        assert!(
            plain
                .iter()
                .any(|c| c.starts_with("coolify_rs_session_http=")),
            "{peer} {proto} {plain:?}"
        );
    }
    // The plain HTTP session is read from its own cookie; the HTTPS name is ignored there.
    let plain = cookie(login("10.0.1.5:5000", "http").await.unwrap());
    let pair = plain
        .iter()
        .find(|c| c.starts_with("coolify_rs_session_http="))
        .and_then(|c| c.split(';').next())
        .unwrap()
        .to_owned();
    let current = |peer: &str, proto: &str, cookie: String| {
        let mut req = axum::http::Request::builder()
            .method("GET")
            .uri("/ui/session")
            .header("x-forwarded-proto", proto)
            .header("cookie", cookie)
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
        app.clone().oneshot(req)
    };
    assert_eq!(
        current("10.0.1.5:5000", "http", pair.clone())
            .await
            .unwrap()
            .status(),
        200
    );
    let https_name = pair.replacen("coolify_rs_session_http=", "coolify_rs_session=", 1);
    assert_eq!(
        current("10.0.1.5:5000", "http", https_name)
            .await
            .unwrap()
            .status(),
        401
    );
    h.finish().await;
}

#[tokio::test]
async fn an_overlong_login_email_is_refused_before_any_work() {
    let h = Harness::new().await;
    let long = format!("{}@example.test", "a".repeat(60_000));
    for _ in 0..8 {
        h.request(
            "POST",
            "/ui/session",
            &[],
            Some(json!({"email": long, "password": "nope"})),
        )
        .await
        .assert(
            422,
            r#"{"message":"These credentials do not match our records.","errors":{"email":["These credentials do not match our records."]}}"#,
        );
    }
    // Nothing was audited for it; an ordinary failure is.
    let audited = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_events WHERE event = 'auth.user.login_failed'",
        )
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap()
    };
    assert_eq!(audited().await, 0);
    h.request(
        "POST",
        "/ui/session",
        &[],
        Some(json!({"email": "nobody@example.test", "password": "nope"})),
    )
    .await
    .assert(
        422,
        r#"{"message":"These credentials do not match our records.","errors":{"email":["These credentials do not match our records."]}}"#,
    );
    assert_eq!(audited().await, 1);
    h.finish().await;
}

#[tokio::test]
async fn login_is_throttled() {
    let h = Harness::new().await;
    let bad = json!({"email": "alice@example.test", "password": "nope"});
    for _ in 0..5 {
        assert_eq!(
            h.request("POST", "/ui/session", &[], Some(bad.clone()))
                .await
                .status,
            422
        );
    }
    let r = h.request("POST", "/ui/session", &[], Some(bad)).await;
    assert_eq!(r.status, 429, "{}", r.body);
    // Even the right password is refused while throttled.
    let good = json!({"email": "alice@example.test", "password": PASSWORD});
    assert_eq!(
        h.request("POST", "/ui/session", &[], Some(good))
            .await
            .status,
        429
    );
    h.finish().await;
}

#[tokio::test]
async fn serves_the_web_ui_with_security_headers() {
    let dir = std::env::temp_dir().join(format!("coolify-rs-ui-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), "<!doctype html><title>ui</title>").unwrap();
    std::fs::write(dir.join("assets/app.js"), "console.log(1)").unwrap();
    let h = Harness::with_ui(dir.clone()).await;
    // Client-side routes fall back to index.html.
    let page = h.request("GET", "/projects/abc", &[], None).await;
    assert_eq!(page.status, 200);
    // The shell, with the instance's display name as its title (ADR 0020).
    assert_eq!(page.body, "<!doctype html><title>Coolify</title>");
    let csp = page.csp.unwrap_or_default();
    assert!(
        csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"),
        "{csp}"
    );
    let asset = h.request("GET", "/assets/app.js", &[], None).await;
    assert_eq!(asset.body, "console.log(1)");
    // API paths never fall through to the UI.
    h.request("GET", "/api/v1/nope", &[], None).await.assert(
        404,
        r#"{"message":"Not found.","docs":"https:\/\/coolify.io\/docs"}"#,
    );
    assert_eq!(h.request("GET", "/ui/nope", &[], None).await.status, 404);
    // Writes to UI paths are refused.
    assert_eq!(h.request("POST", "/projects", &[], None).await.status, 405);
    h.finish().await;
    let _ = std::fs::remove_dir_all(dir);
}

const SHELL: &str = r#"<!doctype html><html><head>
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<meta name="application-name" content="Coolify" />
<meta name="apple-mobile-web-app-title" content="Coolify" />
<meta property="og:site_name" content="Coolify" />
<meta property="og:title" content="Coolify" />
<meta name="twitter:title" content="Coolify" />
<title>Coolify</title>
</head><body><div id="app"></div></body></html>"#;

/// What the shell must say for `name`: the title and the five site-name tags, nothing else changed.
fn shell_with(name: &str) -> String {
    SHELL
        .replace("<title>Coolify</title>", &format!("<title>{name}</title>"))
        .replace(r#"content="Coolify""#, &format!(r#"content="{name}""#))
}

fn header<'a>(h: &'a axum::http::HeaderMap, name: &str) -> &'a str {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// `instance_settings.instance_name` is the name the HTML shell shows (ADR 0020), saved through the
/// admin's General settings, escaped, and never hidden by a cached copy of an older name.
#[tokio::test]
async fn the_shell_shows_the_instance_display_name() {
    let dir = std::env::temp_dir().join(format!("coolify-rs-shell-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), SHELL).unwrap();
    std::fs::write(dir.join("assets/app.js"), "console.log(1)").unwrap();
    std::fs::write(dir.join("logo.svg"), "<svg/>").unwrap();
    let h = Harness::with_ui(dir.clone()).await;

    // No name stored: the default, for guests too.
    let (status, head, body) = h.raw("GET", "/", &[]).await;
    assert_eq!(status, 200);
    assert_eq!(body, shell_with("Coolify"));
    assert!(header(&head, "content-type").starts_with("text/html"));
    assert_eq!(header(&head, "cache-control"), "no-cache, no-transform");
    assert_eq!(header(&head, "x-content-type-options"), "nosniff");
    assert_eq!(header(&head, "x-frame-options"), "DENY");
    assert_eq!(header(&head, "referrer-policy"), "same-origin");
    assert!(header(&head, "content-security-policy").contains("frame-ancestors 'none'"));
    assert_eq!(header(&head, "content-length"), body.len().to_string());
    // The file's date says nothing about the name, so only the ETag validates the shell.
    assert!(head.get("last-modified").is_none());
    let first = header(&head, "etag").to_owned();
    assert!(first.starts_with('"') && first.len() > 2, "{first}");
    for path in ["/projects/abc", "/index.html", "/login"] {
        let (status, _, body) = h.raw("GET", path, &[]).await;
        assert_eq!(
            (status.as_u16(), body.as_str()),
            (200, shell_with("Coolify").as_str()),
            "{path}"
        );
    }

    // HEAD: the same headers, no body.
    let (status, head_only, body) = h.raw("HEAD", "/", &[]).await;
    assert_eq!(status, 200);
    assert!(body.is_empty());
    assert_eq!(header(&head_only, "etag"), first);
    assert_eq!(
        header(&head_only, "content-length"),
        shell_with("Coolify").len().to_string()
    );

    // Revalidation with the current ETag, also as a weak validator in a list.
    let (status, head, body) = h.raw("GET", "/", &[("if-none-match", &first)]).await;
    assert_eq!((status.as_u16(), body.as_str()), (304, ""));
    assert_eq!(header(&head, "etag"), first);
    assert_eq!(header(&head, "x-frame-options"), "DENY");
    let weak = format!("\"other\", W/{first}");
    assert_eq!(h.raw("GET", "/x", &[("if-none-match", &weak)]).await.0, 304);
    // A date is not enough: the shell is answered whole.
    let (status, _, body) = h
        .raw(
            "GET",
            "/",
            &[("if-modified-since", "Fri, 01 Jan 2100 00:00:00 GMT")],
        )
        .await;
    assert_eq!(
        (status.as_u16(), body.as_str()),
        (200, shell_with("Coolify").as_str())
    );

    // Static files are served as they are, with their own validators and caching.
    let (status, head, body) = h.raw("GET", "/logo.svg", &[]).await;
    assert_eq!((status.as_u16(), body.as_str()), (200, "<svg/>"));
    assert_eq!(header(&head, "cache-control"), "no-cache");
    let modified = header(&head, "last-modified").to_owned();
    assert!(!modified.is_empty());
    assert_eq!(
        h.raw("GET", "/logo.svg", &[("if-modified-since", &modified)])
            .await
            .0,
        304
    );
    let (_, head, body) = h.raw("GET", "/assets/app.js", &[]).await;
    assert_eq!(body, "console.log(1)");
    assert_eq!(
        header(&head, "cache-control"),
        "public, max-age=31536000, immutable"
    );

    // An instance admin renames the instance through General settings.
    let (cookie, csrf) = h.ui_login("root@example.test").await;
    let session = [("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
    let rename = |name: &str| json!({"action": "submit", "values": {"instance_name": name, "instance_timezone": "UTC"}});
    let name = r#"  Prod «Zürich» 🚀 "</title><script>alert('x')</script>" & co  "#;
    let r = h
        .request("POST", "/ui/settings/general", &session, Some(rename(name)))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let shown = name.trim();
    assert_eq!(r.json()["settings"]["instance_name"], name);
    assert_eq!(r.json()["settings"]["display_name"], shown);
    let escaped = "Prod «Zürich» 🚀 &quot;&lt;/title&gt;&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;&quot; &amp; co";
    // The next request shows it, even to a browser that holds the old copy.
    let (status, head, body) = h.raw("GET", "/", &[("if-none-match", &first)]).await;
    assert_eq!(status, 200);
    assert_eq!(body, shell_with(escaped));
    assert!(!body.contains("<script>"));
    let renamed = header(&head, "etag").to_owned();
    assert_ne!(renamed, first);
    assert_eq!(
        h.raw("GET", "/", &[("if-none-match", &renamed)]).await.0,
        304
    );
    // The open UI takes the name from its session as well, as text: the UI never renders it as HTML.
    let r = h.request("GET", "/ui/session", &session, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["display_name"], shown);
    let (bob, bob_csrf) = h.ui_login("bob@example.test").await;
    let r = h
        .request(
            "GET",
            "/ui/session",
            &[
                ("cookie", bob.as_str()),
                ("x-csrf-token", bob_csrf.as_str()),
            ],
            None,
        )
        .await;
    assert_eq!(
        r.json()["display_name"],
        shown,
        "every member sees the instance's name"
    );

    // `/admin` keeps its answers: a guest is sent to log in; a session gets the page's status
    // (403 on a self-hosted instance) with the named shell, never a 304 that would hide it.
    let (status, head, _) = h.raw("GET", "/admin", &[]).await;
    assert_eq!(
        (status.as_u16(), header(&head, "location")),
        (302, "/login")
    );
    let (status, _, body) = h
        .raw(
            "GET",
            "/admin",
            &[("cookie", cookie.as_str()), ("if-none-match", &renamed)],
        )
        .await;
    assert_eq!(status, 403);
    assert_eq!(body, shell_with(escaped));
    let (status, head, body) = h
        .raw("HEAD", "/admin", &[("cookie", cookie.as_str())])
        .await;
    assert_eq!((status.as_u16(), body.as_str()), (403, ""));
    assert_eq!(
        header(&head, "content-length"),
        shell_with(escaped).len().to_string()
    );

    // The longest name the form takes is shown whole.
    let long = "ü".repeat(255);
    let r = h
        .request(
            "POST",
            "/ui/settings/general",
            &session,
            Some(rename(&long)),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(h.raw("GET", "/", &[]).await.2, shell_with(&long));

    // Blank or cleared: the default again.
    for blank in ["   ", ""] {
        let r = h
            .request(
                "POST",
                "/ui/settings/general",
                &session,
                Some(rename(blank)),
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.json()["settings"]["display_name"], "Coolify");
        let session_name =
            h.request("GET", "/ui/session", &session, None).await.json()["display_name"].clone();
        assert_eq!(session_name, "Coolify");
        let (_, head, body) = h.raw("GET", "/", &[]).await;
        assert_eq!(body, shell_with("Coolify"));
        assert_eq!(header(&head, "etag"), first);
    }
    h.finish().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn several_teams_without_a_stored_choice_wait_for_selection() {
    let h = Harness::with_extra_sql(
        "INSERT INTO team_user (team_id, user_id, role) VALUES (0, 1, 'member'); \
         UPDATE users SET current_team_id = NULL WHERE id = 1;",
    )
    .await;
    let (cookie, csrf) = h.ui_login("alice@example.test").await;
    let headers = [("cookie", cookie.as_str()), ("x-csrf-token", csrf.as_str())];
    let r = h.request("GET", "/ui/session", &headers, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.json()["current_team"].is_null());
    h.request("GET", "/ui/api/v1/projects", &headers, None)
        .await
        .assert(
            403,
            r#"{"message":"You are no longer a member of this team."}"#,
        );
    let r = h
        .request(
            "POST",
            "/ui/session/team",
            &headers,
            Some(json!({"team_id": 0})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["current_team"]["id"], 0);
    h.finish().await;
}
