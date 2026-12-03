//! `App\Http\Middleware\SwitchToResourceTeam` (4.7.7): resource pages look up their records in
//! the session team. When a user opens a direct link to a record of another team they belong to,
//! the session switches to that team first, so that the page opens instead of a 404. Teams that
//! the user is not a member of are never switched to.
//!
//! The pages are the single-page app, so the switch runs when the browser loads the page's URL
//! (the UI fallback), before the page asks for its data.

use axum::http::HeaderMap;
use coolify_domain::TeamId;

use crate::state::AppState;

/// The record a page URL names (the route parameter of `TEAM_OWNED`, `GIT_SOURCES` or
/// `destination_uuid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Owned {
    /// A record with a `team_id` column, in this table.
    Team(&'static str),
    /// A git source: a system-wide one opens from every team.
    GitSource(&'static str),
    /// A `StandaloneDocker` or `SwarmDocker`: the team of its server.
    Destination,
}

/// The routes of `routes/web.php` with a parameter of `SwitchToResourceTeam`, as path segments:
/// the literal prefix, then the parameter. A route has only one such parameter.
pub(crate) fn resource_of(path: &str) -> Option<(Owned, String)> {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    let at = |i: usize| segments.get(i).copied().filter(|s| !s.is_empty());
    let found = match segments.as_slice() {
        ["project", ..] => at(1).map(|u| (Owned::Team("projects"), u)),
        ["server", ..] => at(1).map(|u| (Owned::Team("servers"), u)),
        ["storages", ..] => at(1).map(|u| (Owned::Team("s3_storages"), u)),
        ["security", "private-key", ..] => at(2).map(|u| (Owned::Team("private_keys"), u)),
        ["security", "cloud-tokens", ..] => {
            at(2).map(|u| (Owned::Team("cloud_provider_tokens"), u))
        }
        ["security", "cloud-init-scripts", ..] => {
            at(2).map(|u| (Owned::Team("cloud_init_scripts"), u))
        }
        ["shared-variables", "project", ..] => at(2).map(|u| (Owned::Team("projects"), u)),
        ["shared-variables", "environments", "project", ..] => {
            at(3).map(|u| (Owned::Team("projects"), u))
        }
        ["shared-variables", "server", ..] => at(2).map(|u| (Owned::Team("servers"), u)),
        ["source", "github", ..] => at(2).map(|u| (Owned::GitSource("github_apps"), u)),
        ["source", "gitlab", ..] => at(2).map(|u| (Owned::GitSource("gitlab_apps"), u)),
        ["source", "gitea", ..] => at(2).map(|u| (Owned::GitSource("gitea_apps"), u)),
        ["destination", ..] => at(1).map(|u| (Owned::Destination, u)),
        _ => None,
    };
    found.map(|(o, u)| (o, u.to_owned()))
}

/// `resourceTeamId()`: the team that owns the record, if it exists.
async fn team_of(state: &AppState, owned: &Owned, uuid: &str) -> Option<TeamId> {
    let pool = state.db.pool();
    let team: Result<Option<Option<TeamId>>, sqlx::Error> =
        match owned {
            Owned::Team(table) => {
                // `Server` is soft deleted; the other models are not.
                let live = if *table == "servers" {
                    " AND deleted_at IS NULL"
                } else {
                    ""
                };
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT team_id FROM {table} WHERE uuid = $1{live} LIMIT 1"
                )))
                .bind(uuid)
                .fetch_optional(pool)
                .await
            }
            Owned::GitSource(table) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT team_id FROM {table} WHERE uuid = $1 AND is_system_wide = false LIMIT 1"
                )))
                .bind(uuid)
                .fetch_optional(pool)
                .await
            }
            Owned::Destination => sqlx::query_scalar(
                "SELECT s.team_id FROM servers s WHERE s.deleted_at IS NULL AND s.id = COALESCE( \
                   (SELECT server_id FROM standalone_dockers WHERE uuid = $1 LIMIT 1), \
                   (SELECT server_id FROM swarm_dockers WHERE uuid = $1 LIMIT 1)) LIMIT 1",
            )
            .bind(uuid)
            .fetch_optional(pool)
            .await,
        };
    team.ok().flatten().flatten()
}

/// `SwitchToResourceTeam::handle` for a page `GET`: switches the session to the team of the
/// record when it is another team of the user. Never fails the page.
pub(crate) async fn switch_for_page(state: &AppState, headers: &HeaderMap, path: &str) {
    let Some((owned, uuid)) = resource_of(path) else {
        return;
    };
    let Ok(user) = crate::session::web_user(state, headers).await else {
        return;
    };
    let Some(team) = team_of(state, &owned, &uuid).await else {
        return;
    };
    if team != user.team_id && user.member_of(team) {
        user.refresh_session(state, team).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_urls_name_their_records() {
        let t = |p: &str| resource_of(p);
        assert_eq!(
            t("/project/abc/environment/def/application/ghi"),
            Some((Owned::Team("projects"), "abc".into()))
        );
        assert_eq!(
            t("/server/s1/proxy"),
            Some((Owned::Team("servers"), "s1".into()))
        );
        assert_eq!(
            t("/storages/st1/danger"),
            Some((Owned::Team("s3_storages"), "st1".into()))
        );
        assert_eq!(
            t("/security/private-key/k1"),
            Some((Owned::Team("private_keys"), "k1".into()))
        );
        assert_eq!(
            t("/security/cloud-tokens/c1"),
            Some((Owned::Team("cloud_provider_tokens"), "c1".into()))
        );
        assert_eq!(
            t("/security/cloud-init-scripts/i1"),
            Some((Owned::Team("cloud_init_scripts"), "i1".into()))
        );
        assert_eq!(
            t("/shared-variables/environments/project/p1/environment/e1"),
            Some((Owned::Team("projects"), "p1".into()))
        );
        assert_eq!(
            t("/shared-variables/server/s2/canvas"),
            Some((Owned::Team("servers"), "s2".into()))
        );
        assert_eq!(
            t("/source/github/g1/permissions"),
            Some((Owned::GitSource("github_apps"), "g1".into()))
        );
        assert_eq!(
            t("/destination/d1/resources"),
            Some((Owned::Destination, "d1".into()))
        );
        // Lists and other pages name no record.
        assert_eq!(t("/projects"), None);
        assert_eq!(t("/storages"), None);
        assert_eq!(t("/security/private-key"), None);
        assert_eq!(t("/shared-variables/team"), None);
        assert_eq!(t("/"), None);
    }
}
