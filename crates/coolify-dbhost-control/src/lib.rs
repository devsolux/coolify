//! Database hosts in coolify-rs (ADR 0016): the side that installs and calls the agent, keeps the record of
//! each task, and guards database hosts against Coolify's own resources and proxy.
//!
//! The feature is off unless `COOLIFY_RS_DATABASE_HOSTS=on`. The [`guard`]s apply whether it is on or off.

pub mod agent;
pub mod bundle;
pub mod eligibility;
pub mod guard;
pub mod records;
pub mod schema;
pub mod service;
#[cfg(feature = "testing")]
pub mod testing;
pub mod transport;

pub use records::LogLimits;
pub use service::{DbHosts, StartError, Targets, Timing};

/// The switch: `COOLIFY_RS_DATABASE_HOSTS`.
pub const FLAG_ENV: &str = "COOLIFY_RS_DATABASE_HOSTS";

/// Whether the value of [`FLAG_ENV`] turns the feature on: `on`, and nothing else.
pub fn flag_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("on"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_on_turns_the_feature_on() {
        assert!(super::flag_on(Some("on")));
        assert!(super::flag_on(Some(" ON ")));
        for off in [
            None,
            Some(""),
            Some("off"),
            Some("1"),
            Some("true"),
            Some("yes"),
        ] {
            assert!(!super::flag_on(off), "{off:?}");
        }
    }
}
