//! Which servers can become database hosts (ADR 0016, section 3), and why the others cannot.
//!
//! A database host is a dedicated server: validated, with its host key pinned, managed as root, with no
//! Coolify resources and no Coolify proxy, and not the server coolify-rs runs on. The operating system and
//! the virtualisation are the preflight's to check, on the server itself.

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Enrolled,
    CoolifyServer,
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
            Reason::CoolifyServer => {
                "It runs coolify-rs. A database host needs a server of its own."
            }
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

/// Every reason the server cannot become a database host; empty when it can.
pub fn reasons(c: &Candidate) -> Vec<Reason> {
    let mut out = Vec::new();
    if c.enrolled {
        out.push(Reason::Enrolled);
    }
    if c.localhost {
        out.push(Reason::CoolifyServer);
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
    if c.resources > 0 {
        out.push(Reason::HasResources);
    }
    if c.proxy_type.as_deref() != Some("NONE") {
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
            localhost: true,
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
                Reason::CoolifyServer,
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
    fn a_missing_proxy_type_means_coolifys_default_proxy() {
        let c = Candidate {
            proxy_type: None,
            ..ready()
        };
        assert_eq!(reasons(&c), [Reason::HasProxy]);
    }
}
