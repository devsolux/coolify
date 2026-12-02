//! `App\Console\Commands\UserAllowSsoLink` (4.7.7): `user:allow-sso-link {email} {--force}`.

use std::io::{BufRead, Write};

use anyhow::{Context, Result};
use coolify_db::Db;
use serde_json::json;

/// `Command::SUCCESS` and `Command::FAILURE`.
pub const SUCCESS: i32 = 0;
pub const FAILURE: i32 = 1;

/// `Str::lower(trim($email))`.
pub fn normalized_email(email: &str) -> String {
    email.trim().to_lowercase()
}

/// `confirm('Continue?', default: false)`: only an explicit yes continues.
pub fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

fn confirm(question: &str) -> bool {
    print!("{question} (yes/no) [no]: ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    match std::io::stdin().lock().read_line(&mut answer) {
        Ok(_) => is_yes(&answer),
        Err(_) => false,
    }
}

/// `UserAllowSsoLink::handle`: the exit code.
pub async fn allow_sso_link(db: &Db, email: &str, force: bool) -> Result<i32> {
    let Some(user) = coolify_db::users::find_by_email(db, &normalized_email(email))
        .await
        .context("reading the account")?
    else {
        eprintln!("No account has this email address.");
        return Ok(FAILURE);
    };
    if !coolify_db::auth_pages::created_by_invitation(db, user.id)
        .await
        .context("reading the account")?
    {
        eprintln!("An invitation did not create this account, or SSO can link it already.");
        return Ok(FAILURE);
    }
    println!(
        "This removes the password, passkeys, two-factor authentication, sessions, and API tokens of {}.",
        user.email
    );
    println!("Do this only when you know that the owner of this email address asks for it.");
    if !force && !confirm("Continue?") {
        return Ok(FAILURE);
    }
    let now = chrono::Utc::now().naive_utc();
    coolify_db::auth_pages::allow_sso_link(
        db,
        user.id,
        &coolify_jobs::compose_parser::php::str_random(60),
        now,
    )
    .await
    .context("updating the account")?;
    // `auditLog('cli.user.sso_link_allowed', ...)`: nobody is signed in, so the actor is the system.
    let context = json!({
        "resource": "user",
        "target_user_id": user.id,
        "target_user_email": user.email,
    });
    if let Err(e) = coolify_db::audit::record(
        db,
        None,
        "cli.user.sso_link_allowed",
        &context,
        "info",
        &coolify_db::audit::Actor::default(),
        None,
        now,
    )
    .await
    {
        tracing::warn!(error = %e, "audit event persistence failed");
    }
    println!("The next SSO sign-in of {} links this account.", user.email);
    Ok(SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_email_is_trimmed_and_lowercased() {
        assert_eq!(
            normalized_email("  Alice@Example.TEST \n"),
            "alice@example.test"
        );
    }

    #[test]
    fn only_an_explicit_yes_continues() {
        assert!(is_yes("yes\n"));
        assert!(is_yes(" Y "));
        assert!(!is_yes("\n"));
        assert!(!is_yes("no"));
        assert!(!is_yes("yess"));
    }
}
