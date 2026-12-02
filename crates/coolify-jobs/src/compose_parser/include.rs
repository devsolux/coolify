//! `App\Services\ComposeIncludeFlattener` (v4.7.9, #12528): resolves the `include` section of a
//! Compose file from a repository checkout into one Compose file, so the parser, the validation
//! and the deployment see every service. `docker compose config` does the merge and rebases the
//! paths of included files; Coolify only copies the included and extended (`extends.file`) files
//! that it validated into an empty folder first, so Compose cannot read anything outside the
//! repository. Compose reads no other file while it loads the model: `env_file`, `label_file` and
//! the `file` of secrets and configs stay as paths in the output.
//!
//! Upstream parses with `Yaml::PARSE_CUSTOM_TAGS`, so Compose merge tags (`!reset`,
//! `!override`) stay tagged values. The YAML parser here has no custom tags: a file that only
//! parses with them is read once more with those two tags removed, which keeps the structure
//! (`include`, `services`, `extends`) that the walk reads. Compose itself still gets the files
//! with their tags.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use coolify_compat::yaml::{Key, PhpValue};
use coolify_remote::{RunOptions, Target};

use super::php::{self, escapeshellarg};
use crate::Jobs;

/// `ComposeIncludeFlattener::MAX_FILES`.
pub const MAX_FILES: usize = 20;

/// `MIN_COMPOSE_VERSION`: older versions read the `env_file` of each service and ignore
/// `--no-path-resolution` and `--no-normalize`, so the flattened file loses its `env_file`
/// references and gets absolute paths of the flat folder.
pub const MIN_COMPOSE_VERSION: &str = "2.25.0";

const TOO_LARGE_MARKER: &str = "__COOLIFY_COMPOSE_TOO_LARGE__";

/// `Application::MAX_DOCKER_COMPOSE_SIZE_BYTES`.
const MAX_COMPOSE_BYTES: usize = 5 * 1024 * 1024;

/// `Yaml::parse()` without an alias limit of its own.
const MAX_ALIASES: usize = 50;

/// What `flatten()` throws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncludeError {
    /// `DeploymentException`: an include is not safe to use (the message users see).
    Rejected(String),
    /// `RuntimeException` (or a YAML `ParseException`): a server command failed.
    Command(String),
}

impl IncludeError {
    pub fn message(&self) -> &str {
        match self {
            IncludeError::Rejected(m) | IncludeError::Command(m) => m,
        }
    }
}

fn rejected(m: impl Into<String>) -> IncludeError {
    IncludeError::Rejected(m.into())
}

static MERGE_TAG: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?m)(^|[\s\[\{,:-])!(?:reset|override)(?:[ \t]+|$)")
        .unwrap_or_else(|_| unreachable!())
});

/// `Yaml::parse($content, Yaml::PARSE_CUSTOM_TAGS)` for the walk; see the module comment.
fn parse_with_merge_tags(content: &str) -> Option<PhpValue> {
    if let Ok(v) = coolify_compat::yaml_parse::parse(content, MAX_ALIASES) {
        return Some(v);
    }
    if !MERGE_TAG.is_match(content) {
        return None;
    }
    let stripped = MERGE_TAG.replace_all(content, "$1");
    coolify_compat::yaml_parse::parse(&stripped, MAX_ALIASES).ok()
}

fn arr(v: &PhpValue) -> Option<&[(Key, PhpValue)]> {
    match v {
        PhpValue::Array(items) => Some(items),
        _ => None,
    }
}

/// `ComposeIncludeFlattener::hasIncludes($compose)`.
pub fn has_includes(compose: &str) -> bool {
    parse_with_merge_tags(compose)
        .as_ref()
        .and_then(arr)
        .is_some_and(|items| items.iter().any(|(k, _)| *k == Key::Str("include".into())))
}

/// One entry of the `include` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeEntry {
    /// Repository paths of the included files.
    pub files: Vec<String>,
    /// Repository path of the project directory of the entry.
    pub project_directory: String,
    /// Repository paths of the `env_file` of the entry.
    pub env_files: Vec<String>,
}

/// `isset($array[$key])`: present and not null.
fn isset<'a>(items: &'a [(Key, PhpValue)], key: &str) -> Option<&'a PhpValue> {
    php::get_key(items, &Key::from_php_string(key)).filter(|v| **v != PhpValue::Null)
}

/// `includeEntries($compose, $projectDirectory)`: the files of each entry in the `include`
/// section, as repository paths. Main-file includes resolve against the project directory; the
/// includes of an included file resolve against its own project directory.
pub fn include_entries(
    compose: &[(Key, PhpValue)],
    project_directory: &str,
) -> Result<Vec<IncludeEntry>, IncludeError> {
    let Some(include) = php::get_key(compose, &Key::Str("include".into())) else {
        return Ok(Vec::new());
    };
    let Some(list) = arr(include).filter(|items| php::is_list(items)) else {
        return Err(rejected("The include section must be a list."));
    };
    let mut entries = Vec::new();
    for (_, include) in list {
        let wrapped;
        let include = match include {
            PhpValue::Str(_) => {
                wrapped = vec![(Key::Str("path".into()), include.clone())];
                &wrapped[..]
            }
            PhpValue::Array(items) => &items[..],
            _ => return Err(rejected("Each include entry needs a path.")),
        };
        let Some(path) = isset(include, "path") else {
            return Err(rejected("Each include entry needs a path."));
        };
        let paths: Vec<PhpValue> = match path {
            PhpValue::Str(_) => vec![path.clone()],
            PhpValue::Array(items) if !items.is_empty() && php::is_list(items) => {
                items.iter().map(|(_, v)| v.clone()).collect()
            }
            _ => {
                return Err(rejected(
                    "Each include path must be a string or a non-empty list of strings.",
                ));
            }
        };
        let files = paths
            .iter()
            .map(|p| repository_path(p, project_directory, "include path"))
            .collect::<Result<Vec<_>, _>>()?;
        let entry_directory = match isset(include, "project_directory") {
            Some(dir) => repository_path(dir, project_directory, "include project_directory")?,
            None => directory_of(&files[0]),
        };
        // `(array) ($include['env_file'] ?? [])`.
        let env_files = match isset(include, "env_file") {
            None => Vec::new(),
            Some(PhpValue::Array(items)) => items.iter().map(|(_, v)| v.clone()).collect(),
            Some(other) => vec![other.clone()],
        }
        .iter()
        .map(|p| repository_path(p, project_directory, "include env_file"))
        .collect::<Result<Vec<_>, _>>()?;
        entries.push(IncludeEntry {
            files,
            project_directory: entry_directory,
            env_files,
        });
    }
    Ok(entries)
}

/// `extendsFiles($compose, $projectDirectory)`: the `extends.file` references of the services,
/// as repository paths. Docker Compose reads these files while it loads the model, so Coolify
/// validates and copies them like included files.
pub fn extends_files(
    compose: &[(Key, PhpValue)],
    project_directory: &str,
) -> Result<Vec<String>, IncludeError> {
    let mut files: Vec<String> = Vec::new();
    let services = php::get_key(compose, &Key::Str("services".into()))
        .and_then(arr)
        .unwrap_or_default();
    for (_, service) in services {
        let file = arr(service)
            .and_then(|s| php::get_key(s, &Key::Str("extends".into())))
            .and_then(arr)
            .and_then(|e| isset(e, "file"));
        if let Some(file) = file {
            let path = repository_path(file, project_directory, "extends file")?;
            if !files.contains(&path) {
                files.push(path);
            }
        }
    }
    Ok(files)
}

/// `prefixRelativeBindSources($compose)`: Docker Compose prints the rebased bind sources of
/// included files without `./`. Coolify only treats a source that starts with `.`, `/` or `~`
/// as a host path.
pub fn prefix_relative_bind_sources(compose: &mut PhpValue) {
    let Some(services) = compose.get_mut("services") else {
        return;
    };
    let PhpValue::Array(services) = services else {
        return;
    };
    for (_, service) in services.iter_mut() {
        let Some(PhpValue::Array(volumes)) = service.get_mut("volumes") else {
            continue;
        };
        for (_, volume) in volumes.iter_mut() {
            if php::get(volume, "type") != Some(&PhpValue::Str("bind".into())) {
                continue;
            }
            let Some(PhpValue::Str(source)) = volume.get_mut("source") else {
                continue;
            };
            if !source.is_empty()
                && !source.starts_with('.')
                && !source.starts_with('/')
                && !source.starts_with('~')
                && !source.starts_with('$')
            {
                *source = format!("./{source}");
            }
        }
    }
}

static REMOTE_SSH: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[\w.-]+@[\w.-]+:").unwrap_or_else(|_| unreachable!()));

/// `repositoryPath($path, $relativeTo, $label)`.
fn repository_path(
    path: &PhpValue,
    relative_to: &str,
    label: &str,
) -> Result<String, IncludeError> {
    let path = match path {
        PhpValue::Str(s)
            if !s
                .trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
                .is_empty() =>
        {
            s
        }
        _ => {
            return Err(rejected(format!(
                "Each {label} must be a non-empty string."
            )));
        }
    };
    if path.contains("://") || REMOTE_SSH.is_match(path) {
        return Err(rejected(format!(
            "Remote includes are not supported ({path}). Add the file to the repository instead."
        )));
    }
    if path.contains('$') {
        return Err(rejected(format!(
            "The {label} {path} cannot use variables."
        )));
    }
    if path.bytes().any(|b| b < 0x20 || b == b'\\') {
        return Err(rejected(format!(
            "The {label} {path} contains characters that are not allowed."
        )));
    }
    if path.starts_with('/') || path.starts_with('~') {
        return Err(rejected(format!(
            "The {label} {path} must be a relative path inside the repository."
        )));
    }
    let mut segments: Vec<&str> = Vec::new();
    let joined = format!("{relative_to}/{path}");
    for segment in joined.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            if segments.pop().is_none() {
                return Err(rejected(format!(
                    "The {label} {path} must stay inside the repository."
                )));
            }
            continue;
        }
        segments.push(segment);
    }
    Ok(segments.join("/"))
}

/// PHP's `dirname()` for the paths here (no trailing slash; `.` without a slash).
fn dirname(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_owned(),
        Some(i) => path[..i].to_owned(),
        None => ".".to_owned(),
    }
}

/// `directoryOf($file)`.
fn directory_of(file: &str) -> String {
    let directory = dirname(file);
    if directory == "." {
        String::new()
    } else {
        directory
    }
}

/// `ComposeIncludeFlattener::enterSubmoduleScript()`: shell that goes into the submodule that
/// contains `$file` (relative to the current Git repository), and strips the submodule path from
/// `$file`, so the next Git command reads the commit that the gitlink selects. It fails when the
/// submodule is not checked out, so the read cannot fall back to the superproject.
pub fn enter_submodule_script() -> String {
    [
        "while sub=$(git ls-tree -r HEAD | while read -r mode type object path; do",
        "if [ \"$mode\" = 160000 ]; then case \"$file\" in \"$path\"/*) echo \"$path\"; break ;; esac; fi; done) && [ -n \"$sub\" ];",
        "do { cd \"$sub\" && [ -e .git ]; } || { echo \"The Git submodule $sub is not checked out.\" >&2; exit 1; }; file=\"${file#\"$sub\"/}\"; done;",
    ]
    .join(" ")
}

/// `copyFileScript($checkoutDirectory, $flatDirectory, $file)`: writes the file from the Git
/// object store as a regular file into the flat folder and prints it. `git show` prints the
/// target of a symbolic link instead of following it. A file in a Git submodule is read from the
/// submodule, at the commit that the superproject selects.
pub fn copy_file_script(checkout_directory: &str, flat_directory: &str, file: &str) -> String {
    let target_path = format!("{flat_directory}/{file}");
    let target = escapeshellarg(&target_path);
    format!(
        "mkdir -p {} && cd {} && file={}; {} git show \"HEAD:$file\" > {target} && if [ \"$(wc -c < {target})\" -gt {MAX_COMPOSE_BYTES} ]; then echo {TOO_LARGE_MARKER}; else cat {target}; fi",
        escapeshellarg(&dirname(&target_path)),
        escapeshellarg(checkout_directory),
        escapeshellarg(file),
        enter_submodule_script(),
    )
}

/// The script of `runComposeConfig()`: Compose stops when an `env_file` of an include does not
/// exist. Coolify does not interpolate the Compose file, so empty files are enough.
pub fn compose_config_script(
    flat_directory: &str,
    compose_file: &str,
    project_directory: &str,
    env_files: &[String],
) -> String {
    let mut parts: Vec<String> = env_files
        .iter()
        .map(|env_file| {
            let path = format!("{flat_directory}/{env_file}");
            format!(
                "mkdir -p {} && touch {}",
                escapeshellarg(&dirname(&path)),
                escapeshellarg(&path)
            )
        })
        .collect();
    parts.push(format!(
        "cd {} && COMPOSE_EXPERIMENTAL_GIT_REMOTE=0 COMPOSE_EXPERIMENTAL_OCI_REMOTE=0 docker compose --project-directory {} -f {} config --no-interpolate --no-path-resolution --no-normalize",
        escapeshellarg(flat_directory),
        escapeshellarg(&format!("./{project_directory}")),
        escapeshellarg(&format!("./{compose_file}")),
    ));
    parts.join(" && ")
}

/// `executeInDocker($container, $command)`.
fn in_docker(container: &str, command: &str) -> String {
    format!(
        "docker exec {container} bash -c '{}'",
        command.replace('\'', "'\\''")
    )
}

/// The checks of `ensureComposeVersion()` on the output of `docker compose version --short`.
pub fn compose_version_error(output: Option<&str>) -> Option<String> {
    let version = output
        .unwrap_or_default()
        .trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
        .trim_start_matches('v');
    let valid = {
        let mut parts = version.splitn(3, '.');
        let numeric = |s: Option<&str>| {
            s.is_some_and(|s| s.chars().next().is_some_and(|c| c.is_ascii_digit()))
        };
        let (a, b, c) = (parts.next(), parts.next(), parts.next());
        a.is_some_and(|a| !a.is_empty() && a.chars().all(|c| c.is_ascii_digit()))
            && b.is_some_and(|b| !b.is_empty() && b.chars().all(|c| c.is_ascii_digit()))
            && numeric(c)
    };
    if valid && php::version_compare(version, MIN_COMPOSE_VERSION) >= 0 {
        return None;
    }
    let found = if version.is_empty() {
        "no Docker Compose".to_owned()
    } else {
        format!("Docker Compose {version}")
    };
    Some(format!(
        "The include section needs Docker Compose {MIN_COMPOSE_VERSION} or later on the server. The server has {found}."
    ))
}

/// `new ComposeIncludeFlattener($server, $checkoutDirectory, $flatDirectory, $container)`.
#[derive(Debug)]
pub struct Flattener<'a> {
    pub jobs: &'a Jobs,
    pub target: &'a Target,
    /// Git checkout of the repository.
    pub checkout_directory: String,
    /// Empty folder for the validated files, outside the checkout.
    pub flat_directory: String,
    /// Container on the server that has the checkout, for example the deployment helper.
    pub container: Option<String>,
}

impl Flattener<'_> {
    /// `run($script)`: the script as one `sh -c` line, so the non-root sudo parser runs the
    /// redirects as root too.
    async fn run(&self, script: &str) -> Result<String, IncludeError> {
        let mut command = format!("sh -c {}", escapeshellarg(script));
        if let Some(container) = &self.container {
            command = in_docker(container, &command);
        }
        self.jobs
            .remote()
            .run(
                self.target,
                &[command.as_str()],
                RunOptions::op("compose.include_flatten"),
            )
            .await
            .map(Option::unwrap_or_default)
            .map_err(|e| IncludeError::Command(e.message))
    }

    /// `ensureComposeVersion()`.
    async fn ensure_compose_version(&self) -> Result<(), IncludeError> {
        let command = match &self.container {
            None => "docker compose version --short".to_owned(),
            Some(container) => in_docker(container, "docker compose version --short"),
        };
        let output = self
            .jobs
            .remote()
            .run_quiet(
                self.target,
                &[command.as_str()],
                RunOptions::op("compose.include_flatten"),
            )
            .await;
        match compose_version_error(output.as_deref()) {
            Some(message) => Err(rejected(message)),
            None => Ok(()),
        }
    }

    /// `copyFile($file)`.
    async fn copy_file(&self, file: &str) -> Result<String, IncludeError> {
        let content = self
            .run(&copy_file_script(
                &self.checkout_directory,
                &self.flat_directory,
                file,
            ))
            .await?;
        if content == TOO_LARGE_MARKER {
            return Err(rejected(format!("{file} exceeds the 5 MiB size limit.")));
        }
        Ok(content)
    }

    /// `flatten($composeFile, $projectDirectory)`: `compose_file` is the repository path of the
    /// main Compose file (`app/docker-compose.yml`), `project_directory` the repository path of
    /// the base directory, which the deployment uses as the project directory.
    pub async fn flatten(
        &self,
        compose_file: &str,
        project_directory: &str,
    ) -> Result<String, IncludeError> {
        self.ensure_compose_version().await?;
        // Compose resolves the includes of a file against the project directory of each entry
        // that reaches it.
        let mut pending: std::collections::VecDeque<(String, String)> =
            std::collections::VecDeque::from([(
                compose_file.to_owned(),
                project_directory.to_owned(),
            )]);
        let mut queued: HashSet<(String, String)> =
            HashSet::from([(compose_file.to_owned(), project_directory.to_owned())]);
        let mut files: HashSet<String> = HashSet::from([compose_file.to_owned()]);
        let mut contents: HashMap<String, String> = HashMap::new();
        let mut env_files: Vec<String> = Vec::new();
        let mut queue = |file: String,
                         directory: String,
                         pending: &mut std::collections::VecDeque<(String, String)>|
         -> Result<(), IncludeError> {
            let key = (file.clone(), directory.clone());
            if queued.contains(&key) {
                return Ok(());
            }
            if !files.contains(&file) && files.len() >= MAX_FILES {
                return Err(rejected(format!(
                    "A Docker Compose file can include and extend at most {} files.",
                    MAX_FILES - 1
                )));
            }
            files.insert(file.clone());
            queued.insert(key);
            pending.push_back((file, directory));
            Ok(())
        };
        while let Some((file, directory)) = pending.pop_front() {
            let content = match contents.get(&file) {
                Some(c) => c.clone(),
                None => {
                    let c = self.copy_file(&file).await?;
                    contents.insert(file.clone(), c.clone());
                    c
                }
            };
            let compose = match parse_with_merge_tags(&content) {
                Some(PhpValue::Array(items)) => items,
                _ => return Err(rejected(format!("{file} is not a Docker Compose file."))),
            };
            for entry in include_entries(&compose, &directory)? {
                env_files.extend(entry.env_files);
                for included in entry.files {
                    queue(included, entry.project_directory.clone(), &mut pending)?;
                }
            }
            for extended in extends_files(&compose, &directory)? {
                let directory = directory_of(&extended);
                queue(extended, directory, &mut pending)?;
            }
        }
        let mut unique: Vec<String> = Vec::new();
        for f in env_files {
            if !unique.contains(&f) {
                unique.push(f);
            }
        }
        let flattened = self
            .run(&compose_config_script(
                &self.flat_directory,
                compose_file,
                project_directory,
                &unique,
            ))
            .await?;
        if flattened.len() > MAX_COMPOSE_BYTES {
            return Err(rejected(
                "The Docker Compose file with its included files exceeds the 5 MiB size limit.",
            ));
        }
        flatten_output(&flattened)
    }
}

/// The end of `flatten()`: the output of `docker compose config` as Coolify's Compose file.
pub fn flatten_output(flattened: &str) -> Result<String, IncludeError> {
    let mut compose = coolify_compat::yaml_parse::parse(flattened, MAX_ALIASES)
        .map_err(|e| IncludeError::Command(e.message()))?;
    if !matches!(compose, PhpValue::Array(_)) {
        return Err(IncludeError::Command(
            "docker compose config returned no Compose file.".into(),
        ));
    }
    prefix_relative_bind_sources(&mut compose);
    let dumped = coolify_compat::yaml::dump_with_indent(&compose, 10, 2);
    if dumped.len() > MAX_COMPOSE_BYTES {
        return Err(rejected(
            "The Docker Compose file with its included files exceeds the 5 MiB size limit.",
        ));
    }
    Ok(dumped)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn yaml(s: &str) -> Vec<(Key, PhpValue)> {
        match coolify_compat::yaml_parse::parse(s, 50).expect("yaml") {
            PhpValue::Array(items) => items,
            _ => panic!("not a mapping"),
        }
    }

    fn message(r: Result<Vec<IncludeEntry>, IncludeError>) -> String {
        r.expect_err("rejected").message().to_owned()
    }

    #[test]
    fn detects_an_include_section() {
        assert!(has_includes("include:\n  - other.yml\nservices: {}\n"));
        assert!(!has_includes("services:\n  web:\n    image: nginx\n"));
        assert!(!has_includes("not: [valid"));
        // A Compose merge tag does not hide the section.
        assert!(has_includes(
            "include:\n  - a.yml\nservices:\n  web:\n    ports: !reset []\n"
        ));
    }

    /// `ComposeIncludeFlattenerTest`: entries resolve against the project directory.
    #[test]
    fn include_entries_resolve_paths() {
        let compose = yaml(
            "include:\n  - db/compose.yml\n  - path: [a.yml, ../shared/b.yml]\n    project_directory: ./proj\n    env_file: .env.inc\n",
        );
        let entries = include_entries(&compose, "app").expect("entries");
        assert_eq!(
            entries,
            vec![
                IncludeEntry {
                    files: vec!["app/db/compose.yml".into()],
                    project_directory: "app/db".into(),
                    env_files: vec![],
                },
                IncludeEntry {
                    files: vec!["app/a.yml".into(), "shared/b.yml".into()],
                    project_directory: "app/proj".into(),
                    env_files: vec!["app/.env.inc".into()],
                },
            ]
        );
        assert_eq!(
            include_entries(&yaml("include:\n  - a.yml\n"), "")
                .expect("entries")
                .first()
                .map(|e| e.project_directory.clone()),
            Some(String::new())
        );
        assert!(
            include_entries(&yaml("services: {}\n"), "")
                .expect("none")
                .is_empty()
        );
    }

    #[test]
    fn include_entries_reject_unsafe_paths() {
        assert_eq!(
            message(include_entries(&yaml("include: a.yml\n"), "")),
            "The include section must be a list."
        );
        assert_eq!(
            message(include_entries(&yaml("include:\n  - env_file: x\n"), "")),
            "Each include entry needs a path."
        );
        assert_eq!(
            message(include_entries(&yaml("include:\n  - path: []\n"), "")),
            "Each include path must be a string or a non-empty list of strings."
        );
        assert_eq!(
            message(include_entries(&yaml("include:\n  - ../x.yml\n"), "")),
            "The include path ../x.yml must stay inside the repository."
        );
        assert_eq!(
            message(include_entries(&yaml("include:\n  - /etc/x.yml\n"), "")),
            "The include path /etc/x.yml must be a relative path inside the repository."
        );
        assert_eq!(
            message(include_entries(&yaml("include:\n  - '${X}/a.yml'\n"), "")),
            "The include path ${X}/a.yml cannot use variables."
        );
        assert_eq!(
            message(include_entries(
                &yaml("include:\n  - https://example.com/a.yml\n"),
                ""
            )),
            "Remote includes are not supported (https://example.com/a.yml). Add the file to the repository instead."
        );
        assert_eq!(
            message(include_entries(
                &yaml("include:\n  - git@github.com:o/r.git\n"),
                ""
            )),
            "Remote includes are not supported (git@github.com:o/r.git). Add the file to the repository instead."
        );
        assert_eq!(
            message(include_entries(&yaml("include:\n  - 'a\\b.yml'\n"), "")),
            "The include path a\\b.yml contains characters that are not allowed."
        );
        assert_eq!(
            message(include_entries(&yaml("include:\n  - path: ['']\n"), "")),
            "Each include path must be a non-empty string."
        );
        assert_eq!(
            message(include_entries(&yaml("include:\n  - 1\n"), "")),
            "Each include entry needs a path."
        );
    }

    #[test]
    fn extends_files_are_unique_repository_paths() {
        let compose = yaml(
            "services:\n  a:\n    extends:\n      file: base.yml\n      service: x\n  b:\n    extends:\n      file: ./base.yml\n  c:\n    extends: other\n",
        );
        assert_eq!(
            extends_files(&compose, "app").expect("files"),
            vec!["app/base.yml".to_owned()]
        );
    }

    #[test]
    fn relative_bind_sources_get_a_dot_prefix() {
        let mut compose = coolify_compat::yaml_parse::parse(
            "services:\n  web:\n    volumes:\n      - type: bind\n        source: data\n        target: /d\n      - type: bind\n        source: ./ok\n        target: /o\n      - type: volume\n        source: named\n        target: /n\n",
            50,
        )
        .expect("yaml");
        prefix_relative_bind_sources(&mut compose);
        let dumped = coolify_compat::yaml::dump_with_indent(&compose, 10, 2);
        assert!(dumped.contains("source: ./data"), "{dumped}");
        assert!(dumped.contains("source: ./ok"), "{dumped}");
        assert!(dumped.contains("source: named"), "{dumped}");
    }

    #[test]
    fn the_server_needs_a_recent_docker_compose() {
        assert_eq!(compose_version_error(Some("v2.29.1\n")), None);
        assert_eq!(compose_version_error(Some("2.25.0")), None);
        assert_eq!(
            compose_version_error(Some("2.24.7")).as_deref(),
            Some(
                "The include section needs Docker Compose 2.25.0 or later on the server. The server has Docker Compose 2.24.7."
            )
        );
        assert_eq!(
            compose_version_error(None).as_deref(),
            Some(
                "The include section needs Docker Compose 2.25.0 or later on the server. The server has no Docker Compose."
            )
        );
    }

    #[test]
    fn scripts_match_upstream() {
        assert_eq!(
            copy_file_script("/tmp/u/checkout", "/tmp/u/flat", "app/db.yml"),
            format!(
                "mkdir -p '/tmp/u/flat/app' && cd '/tmp/u/checkout' && file='app/db.yml'; {} git show \"HEAD:$file\" > '/tmp/u/flat/app/db.yml' && if [ \"$(wc -c < '/tmp/u/flat/app/db.yml')\" -gt 5242880 ]; then echo __COOLIFY_COMPOSE_TOO_LARGE__; else cat '/tmp/u/flat/app/db.yml'; fi",
                enter_submodule_script()
            )
        );
        assert_eq!(
            compose_config_script("/tmp/u/flat", "docker-compose.yml", "", &["x/.e".into()]),
            "mkdir -p '/tmp/u/flat/x' && touch '/tmp/u/flat/x/.e' && cd '/tmp/u/flat' && COMPOSE_EXPERIMENTAL_GIT_REMOTE=0 COMPOSE_EXPERIMENTAL_OCI_REMOTE=0 docker compose --project-directory './' -f './docker-compose.yml' config --no-interpolate --no-path-resolution --no-normalize"
        );
    }
}
