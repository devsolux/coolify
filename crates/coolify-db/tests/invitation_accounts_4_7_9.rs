//! 4.7.7: accounts that an invitation created (`users.created_by_invitation`), their first SSO
//! sign-in (`OauthLoginService::claimInvitationAccount`), `user:allow-sso-link`, and the root user
//! getting the root team back (`User::recreate_personal_team`).
#![cfg(feature = "testing")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use coolify_db::testing::TestDb;
use coolify_db::{auth_pages, team_pages};

const SEED: &str = r#"
INSERT INTO users (id, name, email, password, force_password_reset, created_by_invitation, two_factor_secret, remember_token) VALUES
  (1, 'a', 'a@example.test', 'x', false, false, NULL, 'r1'),
  (2, 'b', 'b@example.test', 'x', true, true, 'secret', 'r2'),
  (3, 'c', 'c@example.test', 'x', false, true, NULL, 'r3');
INSERT INTO teams (id, name, personal_team) VALUES (1, 'acme', false);
INSERT INTO team_user (team_id, user_id, role) VALUES (1, 1, 'owner'), (1, 3, 'member');
INSERT INTO personal_access_tokens (id, tokenable_type, tokenable_id, name, token, team_id, abilities) VALUES
  (1, 'App\Models\User', 2, 'b1', 't1', '1', '["read"]'),
  (2, 'App\Models\User', 1, 'a1', 't2', '1', '["read"]');
INSERT INTO passkeys (id, user_id, name, credential_id, credential) VALUES
  (1, 2, 'key', 'cred-b', '{}'), (2, 1, 'key', 'cred-a', '{}');
SELECT setval('users_id_seq', (SELECT max(id) FROM users));
SELECT setval('teams_id_seq', (SELECT max(id) FROM teams));
"#;

async fn scalar<T>(t: &TestDb, sql: &str) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(t.db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_flag_is_read_and_cleared_by_a_password_reset() {
    let t = TestDb::new(SEED).await;
    assert!(auth_pages::created_by_invitation(&t.db, 2).await.unwrap());
    assert!(!auth_pages::created_by_invitation(&t.db, 1).await.unwrap());
    // A missing user is not an invitation account.
    assert!(!auth_pages::created_by_invitation(&t.db, 99).await.unwrap());
    let now = chrono::Utc::now().naive_utc();
    // The reset link went to the mailbox, so its owner now holds the password.
    auth_pages::reset_password(&t.db, 3, "$2y$new", "remember", now)
        .await
        .unwrap();
    assert!(!auth_pages::created_by_invitation(&t.db, 3).await.unwrap());
}

#[tokio::test]
async fn an_invited_user_is_marked() {
    let t = TestDb::new(SEED).await;
    let now = chrono::Utc::now().naive_utc();
    let (id, _team) =
        team_pages::create_invited_user(&t.db, "new", "new@example.test", "$2y$x", now)
            .await
            .unwrap();
    assert!(auth_pages::created_by_invitation(&t.db, id).await.unwrap());
}

#[tokio::test]
async fn the_first_sso_sign_in_claims_an_unused_invitation_account() {
    let t = TestDb::new(SEED).await;
    let now = chrono::Utc::now().naive_utc();
    auth_pages::claim_invitation_account(&t.db, 2, "fresh-token", now)
        .await
        .unwrap();
    let (password, forced, verified, flag, remember): (
        Option<String>,
        bool,
        bool,
        bool,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT password, force_password_reset, email_verified_at IS NOT NULL, created_by_invitation, remember_token FROM users WHERE id = 2",
    )
    .fetch_one(t.db.pool())
    .await
    .unwrap();
    assert_eq!(password, None);
    assert!(!forced);
    assert!(verified);
    assert!(!flag);
    assert_eq!(remember.as_deref(), Some("fresh-token"));
    // The temporary password is gone, and with it the API tokens of the account.
    let tokens: i64 = scalar(
        &t,
        "SELECT count(*) FROM personal_access_tokens WHERE tokenable_id = 2",
    )
    .await;
    assert_eq!(tokens, 0);
    let others: i64 = scalar(
        &t,
        "SELECT count(*) FROM personal_access_tokens WHERE tokenable_id = 1",
    )
    .await;
    assert_eq!(others, 1);
}

#[tokio::test]
async fn allow_sso_link_removes_every_credential() {
    let t = TestDb::new(SEED).await;
    let now = chrono::Utc::now().naive_utc();
    auth_pages::allow_sso_link(&t.db, 2, "fresh-token", now)
        .await
        .unwrap();
    let (password, secret, flag): (Option<String>, Option<String>, bool) = sqlx::query_as(
        "SELECT password, two_factor_secret, created_by_invitation FROM users WHERE id = 2",
    )
    .fetch_one(t.db.pool())
    .await
    .unwrap();
    assert_eq!((password, secret, flag), (None, None, false));
    let passkeys: i64 = scalar(&t, "SELECT count(*) FROM passkeys WHERE user_id = 2").await;
    assert_eq!(passkeys, 0);
    let other_passkeys: i64 = scalar(&t, "SELECT count(*) FROM passkeys WHERE user_id = 1").await;
    assert_eq!(other_passkeys, 1);
    let tokens: i64 = scalar(
        &t,
        "SELECT count(*) FROM personal_access_tokens WHERE tokenable_id = 2",
    )
    .await;
    assert_eq!(tokens, 0);
}

#[tokio::test]
async fn the_root_user_gets_the_root_team_back() {
    let t = TestDb::new(
        r#"
INSERT INTO users (id, name, email, password) VALUES (0, 'root', 'root@example.test', 'x');
INSERT INTO teams (id, name, personal_team) VALUES (0, 'Root Team', true);
"#,
    )
    .await;
    let now = chrono::Utc::now().naive_utc();
    let team = team_pages::recreate_personal_team(&t.db, 0, "root", now)
        .await
        .unwrap();
    assert_eq!(team, 0);
    let teams: i64 = scalar(&t, "SELECT count(*) FROM teams").await;
    assert_eq!(teams, 1);
    let role: String = scalar(
        &t,
        "SELECT role FROM team_user WHERE team_id = 0 AND user_id = 0",
    )
    .await;
    assert_eq!(role, "owner");
    // A second call keeps one owner row.
    team_pages::recreate_personal_team(&t.db, 0, "root", now)
        .await
        .unwrap();
    let rows: i64 = scalar(
        &t,
        "SELECT count(*) FROM team_user WHERE team_id = 0 AND user_id = 0",
    )
    .await;
    assert_eq!(rows, 1);
}
