//! `LocalPersistentVolume::replacedComposeHostPath()` (v4.7.9): the host path that a variable of
//! the Compose file now gives a volume, or `None`. Older Coolify releases made a short-syntax
//! volume such as `${DATA}/config:/config` a named volume, also when the resource set DATA. While
//! this storage entry exists, the parsers keep the volume so that the resource keeps its data
//! (`keepSavedComposeNamedVolume()`).

use coolify_compat::yaml::PhpValue;

use super::{php, validate, volumes};
use crate::Jobs;

/// The resource of a `local_persistent_volumes` row, as `replacedComposeHostPath()` reads it.
#[derive(Debug, Clone, Copy)]
pub enum VolumeOwner<'a> {
    /// A Docker Compose application.
    Application(i64),
    /// A service application or database (`name`) of the service `service_id`.
    ServicePart { service_id: i64, name: &'a str },
}

/// The short-syntax volumes of the services that the owner reads (`$this->isServiceResource()`:
/// only the service of the part) whose saved name (`composeShortVolumeSavedName()`) is
/// `volume_name`.
fn matching_volumes(
    compose: &str,
    uuid: &str,
    only_service: Option<&str>,
    volume_name: &str,
) -> Vec<String> {
    let Ok(yaml) = validate::parse_docker_compose_yaml(compose) else {
        return Vec::new();
    };
    let Some(PhpValue::Array(services)) = php::get(&yaml, "services") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, service) in services {
        if only_service.is_some_and(|only| name.as_string() != only) {
            continue;
        }
        let Some(PhpValue::Array(items)) = php::get(service, "volumes") else {
            continue;
        };
        for (_, volume) in items {
            let PhpValue::Str(volume) = volume else {
                continue;
            };
            if volumes::compose_short_volume_saved_name(volume, uuid).as_deref()
                == Some(volume_name)
            {
                out.push(volume.clone());
            }
        }
    }
    out
}

/// `LocalPersistentVolume::replacedComposeHostPath()`. Errors are `None` (the `catch`).
pub async fn replaced_compose_host_path(
    jobs: &Jobs,
    owner: VolumeOwner<'_>,
    volume_name: &str,
) -> Option<String> {
    let now = Jobs::now();
    match owner {
        VolumeOwner::Application(app_id) => {
            let app = coolify_db::applications::find_by_id(&jobs.0.db, app_id)
                .await
                .ok()??;
            let compose = app
                .str("docker_compose_raw")
                .filter(|c| !c.trim().is_empty())?
                .to_owned();
            let candidates = matching_volumes(&compose, &app.uuid, None, volume_name);
            if candidates.is_empty() {
                return None;
            }
            let run = super::application::Run::load(jobs, app_id, now)
                .await
                .ok()?;
            let variables = run.compose_volume_source_variables(false).await.ok()?;
            candidates
                .iter()
                .find_map(|v| volumes::compose_short_volume_variable_host_path(v, &variables))
        }
        VolumeOwner::ServicePart { service_id, name } => {
            let service = coolify_db::services::find_by_id(&jobs.0.db, service_id)
                .await
                .ok()??;
            let compose = service
                .str("docker_compose_raw")
                .filter(|c| !c.trim().is_empty())?
                .to_owned();
            let candidates = matching_volumes(&compose, &service.uuid, Some(name), volume_name);
            if candidates.is_empty() {
                return None;
            }
            let run = super::service_parser::ServiceRun::load(jobs, service_id, now)
                .await
                .ok()?;
            let variables = run.compose_volume_source_variables().await.ok()?;
            candidates
                .iter()
                .find_map(|v| volumes::compose_short_volume_variable_host_path(v, &variables))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only short-syntax volumes with a variable whose old name is the storage entry match, and a
    /// service part reads only its own service.
    #[test]
    fn matching_volumes_finds_the_saved_short_syntax_volume() {
        let compose = "services:\n  app:\n    image: nginx\n    volumes:\n      - ${DATA}/config:/config\n      - other:/other\n  db:\n    image: postgres\n    volumes:\n      - ${DATA}/config:/var/lib\n";
        let name = volumes::compose_short_volume_saved_name("${DATA}/config:/config", "u1")
            .expect("a saved name");
        assert_eq!(
            matching_volumes(compose, "u1", None, &name),
            ["${DATA}/config:/config", "${DATA}/config:/var/lib"]
        );
        assert_eq!(
            matching_volumes(compose, "u1", Some("app"), &name),
            ["${DATA}/config:/config"]
        );
        assert!(matching_volumes(compose, "u1", Some("app"), "u1_other").is_empty());
        assert!(matching_volumes("not: [valid", "u1", None, &name).is_empty());
    }
}
