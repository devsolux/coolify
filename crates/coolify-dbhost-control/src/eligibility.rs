//! Which servers can become database hosts (ADR 0016, section 3, and ADR 0021), and why the others cannot.
//!
//! Every server becomes a dedicated host: validated, with its host key pinned, managed as root, with no Coolify
//! resources and no Coolify proxy. The server coolify-rs runs on becomes a shared host instead, beside coolify-rs, its
//! proxy and its applications, which stay. The operating system and the virtualisation are the preflight's to check,
//! on the server itself.

use coolify_dbhost::config::Placement;
use serde::Serialize;

/// What the eligibility check reads about a server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidate {
    /// The server coolify-rs runs on (`isLocalhost()`).
    pub localhost: bool,
    /// The SSH user.
    pub user: String,
    /// `isFunctional()`: reachable, usable and not disabled.
    pub functional: bool,
    /// A host key is pinned and checked on every connection.
    pub host_key_pinned: bool,
    /// `definedResources()->count()`.
    pub resources: i64,
    /// `proxyType()`.
    pub proxy_type: Option<String>,
    pub build_server: bool,
    pub swarm: bool,
    pub transferred: bool,
    /// Already enrolled.
    pub enrolled: bool,
}

impl Candidate {
    /// The placement the server gets: the coolify-rs server shares itself, every other server is dedicated.
    pub fn placement(&self) -> Placement {
        Placement::of_server(self.localhost)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Enrolled,
    Transferred,
    NotRoot,
    Unreachable,
    HostKeyNotPinned,
    HasResources,
    HasProxy,
    BuildServer,
    Swarm,
}

impl Reason {
    /// What is wrong and how to fix it, for the server list.
    pub fn message(self) -> &'static str {
        match self {
            Reason::Enrolled => "It is already a database host.",
            Reason::Transferred => "It was transferred to another team.",
            Reason::NotRoot => "Its SSH user is not root. A database host is managed as root.",
            Reason::Unreachable => "It is not reachable. Validate the server first.",
            Reason::HostKeyNotPinned => {
                "Its SSH host key is not pinned. Validate the server, and keep host key checking on."
            }
            Reason::HasResources => {
                "It has resources. A database host needs a server without applications, databases or services."
            }
            Reason::HasProxy => "It has a Coolify proxy. Set the proxy to None first.",
            Reason::BuildServer => "It is a build server.",
            Reason::Swarm => "It is part of a Swarm.",
        }
    }
}

/// Every reason the server cannot become a database host of its placement; empty when it can. A shared host keeps
/// coolify-rs's proxy and resources, so only a dedicated one must be without them.
pub fn reasons(c: &Candidate) -> Vec<Reason> {
    let dedicated = c.placement() == Placement::Dedicated;
    let mut out = Vec::new();
    if c.enrolled {
        out.push(Reason::Enrolled);
    }
    if c.transferred {
        out.push(Reason::Transferred);
    }
    if c.user != "root" {
        out.push(Reason::NotRoot);
    }
    if !c.functional {
        out.push(Reason::Unreachable);
    }
    if !c.host_key_pinned {
        out.push(Reason::HostKeyNotPinned);
    }
    if dedicated && c.resources > 0 {
        out.push(Reason::HasResources);
    }
    if dedicated && c.proxy_type.as_deref() != Some("NONE") {
        out.push(Reason::HasProxy);
    }
    if c.build_server {
        out.push(Reason::BuildServer);
    }
    if c.swarm {
        out.push(Reason::Swarm);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Candidate {
        Candidate {
            user: "root".into(),
            functional: true,
            host_key_pinned: true,
            proxy_type: Some("NONE".into()),
            ..Candidate::default()
        }
    }

    #[test]
    fn a_dedicated_validated_root_server_is_eligible() {
        assert!(reasons(&ready()).is_empty());
    }

    #[test]
    fn every_unmet_requirement_is_named() {
        let c = Candidate {
            localhost: false,
            user: "ubuntu".into(),
            functional: false,
            host_key_pinned: false,
            resources: 2,
            proxy_type: Some("TRAEFIK".into()),
            build_server: true,
            swarm: true,
            transferred: true,
            enrolled: true,
        };
        assert_eq!(
            reasons(&c),
            [
                Reason::Enrolled,
                Reason::Transferred,
                Reason::NotRoot,
                Reason::Unreachable,
                Reason::HostKeyNotPinned,
                Reason::HasResources,
                Reason::HasProxy,
                Reason::BuildServer,
                Reason::Swarm,
            ]
        );
    }

    #[test]
    fn the_coolify_rs_server_keeps_its_proxy_and_resources_as_a_shared_host() {
        let c = Candidate {
            localhost: true,
            resources: 12,
            proxy_type: Some("TRAEFIK".into()),
            ..ready()
        };
        assert_eq!(c.placement(), Placement::Shared);
        assert!(reasons(&c).is_empty());
        assert_eq!(
            reasons(&Candidate {
                proxy_type: None,
                ..c.clone()
            }),
            [],
            "Coolify's default proxy stays too"
        );
        // Everything else still counts.
        let c = Candidate {
            user: "ubuntu".into(),
            functional: false,
            host_key_pinned: false,
            build_server: true,
            swarm: true,
            enrolled: true,
            ..c
        };
        assert_eq!(
            reasons(&c),
            [
                Reason::Enrolled,
                Reason::NotRoot,
                Reason::Unreachable,
                Reason::HostKeyNotPinned,
                Reason::BuildServer,
                Reason::Swarm,
            ]
        );
        assert_eq!(
            Candidate {
                localhost: false,
                ..ready()
            }
            .placement(),
            Placement::Dedicated
        );
    }

    #[test]
    fn a_missing_proxy_type_means_coolifys_default_proxy() {
        let c = Candidate {
            proxy_type: None,
            ..ready()
        };
        assert_eq!(reasons(&c), [Reason::HasProxy]);
    }
}
