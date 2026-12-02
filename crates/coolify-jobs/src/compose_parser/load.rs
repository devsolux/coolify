//! `Application::loadComposeFile($isInit)` (app/Models/Application.php): `getGitRemoteStatus()`,
//! `composeFileReadCommands()` (a clone without checkout on the destination server, the file read
//! from the branch tip's objects), `validateDockerComposeForInjection()`, `parse()` and
//! `reconcileDockerComposeDomains()`.
//!
//! Sources: public GitHub Apps, private GitHub Apps (installation token), deploy keys and other
//! public repositories, and GitLab and Gitea Apps.

use std::sync::LazyLock;

use chrono::NaiveDateTime;
use coolify_compat::yaml::PhpValue;
use coolify_db::records::Record;
use coolify_remote::RunOptions;
use serde_json::Value;

use super::application::{self, Run};
use super::domains;
use super::php::{self, escapeshellarg};
use super::validate;
use crate::Jobs;
use crate::applications::deploy::git::{ImportSettings, set_git_import_settings_with};
use crate::applications::git_ssh;

/// `Application::MAX_DOCKER_COMPOSE_SIZE_BYTES`.
const MAX_COMPOSE_BYTES: usize = 5 * 1024 * 1024;
const GITHUB_APP: &str = r"App\Models\GithubApp";
const GITLAB_APP: &str = r"App\Models\GitlabApp";
const GITEA_APP: &str = r"App\Models\GiteaApp";

/// What `loadComposeFile()` throws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// `RuntimeException` (and other exceptions): the message as upstream shows it.
    Runtime(String),
    /// `DeploymentException`: the message is HTML-escaped by upstream already.
    Deployment(String),
}

impl LoadError {
    pub fn message(&self) -> &str {
        match self {
            LoadError::Runtime(m) | LoadError::Deployment(m) => m,
        }
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for LoadError {}

fn rt(m: impl Into<String>) -> LoadError {
    LoadError::Runtime(m.into())
}

/// `Application::deploymentType()` and the source it reads.
enum Kind {
    DeployKey,
    GithubApp(Record),
    /// A `GitlabApp` or `GiteaApp` source.
    Oauth(Record, bool),
    Other,
}

/// `gitSshCommand($uuid, $port, $identityFile)`.
fn git_ssh_command(uuid: &str, port: &str, identity: Option<&str>) -> String {
    git_ssh::git_ssh_command(uuid, Some(port), identity, true)
}

/// `Application::gitUsesSsh()`: whether git can reach the repository over SSH. Only an http(s)
/// URL without a deploy key, a GitHub App, and a connected GitLab or Gitea source (which clone
/// with a token over HTTPS) never use SSH.
fn git_uses_ssh(kind: &Kind, git_repository: &str) -> bool {
    match kind {
        Kind::DeployKey => return true,
        Kind::GithubApp(_) => return false,
        Kind::Oauth(src, _) => {
            let filled = |k: &str| {
                src.get(k)
                    .and_then(Value::as_str)
                    .is_some_and(|v| !v.is_empty())
            };
            if filled("access_token") && filled("refresh_token") {
                return false;
            }
        }
        Kind::Other => {}
    }
    let lower = git_repository.to_ascii_lowercase();
    !(lower.starts_with("http://") || lower.starts_with("https://"))
}

/// `Application::serverGitSshSetupPrefix($uuid)`: `gitSshSetupCommand()` and ` && ` for git
/// commands that run on the server, not in a helper container. The files are removed when the
/// script exits. Git over HTTP(S) gets no setup: for a non-root SSH user the setup makes the sudo
/// parser run the whole line with bash, which the server may not have.
fn server_git_ssh_setup_prefix(uses_ssh: bool, uuid: &str, known_hosts: Option<&str>) -> String {
    if !uses_ssh {
        return String::new();
    }
    format!(
        "trap 'rm -f {} {}' EXIT && {} && ",
        git_ssh::git_ssh_config_file(uuid),
        git_ssh::git_known_hosts_file(uuid),
        git_ssh::git_ssh_setup_command(uuid, known_hosts, true)
    )
}

static SSH_MATCH: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"((.*?)://)?(.*@.*:.*)").unwrap_or_else(|_| unreachable!())
});
static SCP: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^(?P<user>[A-Za-z0-9._-]+)@(?P<host>\[[0-9A-Fa-f:.]+\]|[^:\[\]]+):(?:(?P<port>\d+)/)?(?P<path>.+)$")
        .unwrap_or_else(|_| unreachable!())
});

/// `convertGitUrl($gitRepository, $deploymentType, $source)`: `(repository, port)`.
fn convert_git_url(repo: &str, kind: &Kind, source: Option<&Record>) -> (String, String) {
    let mut repository = repo.to_owned();
    let mut port = "22".to_owned();
    if matches!(kind, Kind::DeployKey)
        && !SSH_MATCH.is_match(repo)
        && let Some(src) = source
    {
        let host = src
            .get("html_url")
            .and_then(Value::as_str)
            .and_then(|u| php::SpatieUrl::from_string(u).ok())
            .map(|u| u.host)
            .unwrap_or_default();
        let custom_port = src
            .get("custom_port")
            .map(|v| v.to_string().trim_matches('"').to_owned())
            .unwrap_or_default();
        let user = src
            .get("custom_user")
            .and_then(Value::as_str)
            .unwrap_or_default();
        port = custom_port.clone();
        if !host.is_empty() {
            repository = if src.get("custom_port").and_then(Value::as_i64) == Some(22) {
                format!("{user}@{host}:{repo}")
            } else {
                format!("ssh://{user}@{host}:{custom_port}/{repo}")
            };
        }
    }
    if repository.contains("://") {
        if let Some(p) = php::parse_url(&repository).and_then(|u| u.port) {
            port = p.to_string();
        }
    } else if let Some(c) = SCP.captures(&repository) {
        let host = c["host"].trim().to_owned();
        let path = c["path"].trim_start_matches('/').to_owned();
        if let Some(p) = c
            .name("port")
            .filter(|_| !host.is_empty() && !path.is_empty())
        {
            port = p.as_str().to_owned();
            repository = format!("{}@{host}:{path}", &c["user"]);
        }
    }
    (repository, port)
}

/// The commands of `generateGitLsRemoteCommands(exec_in_docker: false)` joined like
/// `gitCommandsAsShellCommand()`, and of `serverCheckout()`: `(ls_remote, clone, git)`.
struct GitCommands {
    ls_remote: String,
    clone: String,
    git: String,
}

fn ssh_key_setup(uuid: &str, key_b64: &str) -> Vec<String> {
    let loc = format!("/root/.ssh/id_rsa_coolify_{uuid}");
    vec![
        format!(
            "trap 'rm -f {loc} {} {}' EXIT",
            git_ssh::git_ssh_config_file(uuid),
            git_ssh::git_known_hosts_file(uuid)
        ),
        "mkdir -p /root/.ssh".into(),
        format!("echo '{key_b64}' | base64 -d | tee {loc} > /dev/null"),
        format!("chmod 600 {loc}"),
    ]
}

async fn git_commands(
    jobs: &Jobs,
    run: &Run<'_>,
    kind: &Kind,
    source: Option<&Record>,
    uuid: &str,
    checkout_dir: &str,
) -> Result<GitCommands, LoadError> {
    let app = run.app();
    let branch = app.str("git_branch").unwrap_or_default().to_owned();
    let (repository, port) =
        convert_git_url(app.str("git_repository").unwrap_or_default(), kind, source);
    if crate::applications::deploy::git::is_option_like(&repository) {
        return Err(rt(crate::applications::deploy::git::INVALID_REPOSITORY));
    }
    let shallow = app.setting_bool("is_git_shallow_clone_enabled");
    let depth = if shallow { " --depth=1" } else { "" };
    let mut submodule_flags = String::new();
    if app.setting_bool("is_git_submodules_enabled") {
        submodule_flags.push_str(" --recurse-submodules");
        if shallow {
            submodule_flags.push_str(" --shallow-submodules");
        }
    }
    // `--` ends the options, so a repository value that starts with `-` is not read as a git option.
    let mut clone = format!(
        "git clone{depth}{submodule_flags} --no-checkout -b {} --",
        escapeshellarg(&branch)
    );
    let uses_ssh = git_uses_ssh(kind, app.str("git_repository").unwrap_or_default());
    let setup = server_git_ssh_setup_prefix(uses_ssh, uuid, app.str("git_ssh_known_hosts"));
    let base = escapeshellarg(checkout_dir);
    let key_loc = format!("/root/.ssh/id_rsa_coolify_{uuid}");
    // `setGitImportSettings(..., onlyCheckout: true)`: Git LFS downloads skipped, and the commit
    // checkout when the application pins a commit.
    let settings = ImportSettings {
        shallow,
        submodules: app.setting_bool("is_git_submodules_enabled"),
        lfs: app.setting_bool("is_git_lfs_enabled"),
    };
    let commit = app.str("git_commit_sha").unwrap_or("HEAD").to_owned();
    let import = |clone: String, public: bool, ssh: Option<&str>, git_config: Option<&str>| {
        set_git_import_settings_with(
            uuid,
            &clone,
            settings,
            public,
            &commit,
            ssh,
            git_config,
            checkout_dir,
            true,
        )
    };
    let out = match kind {
        Kind::GithubApp(src) => {
            let html_url = src
                .get("html_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if src
                .get("is_public")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let url = format!("{html_url}/{repository}");
                GitCommands {
                    ls_remote: format!("git ls-remote -- {}", escapeshellarg(&url)),
                    clone: import(
                        format!("{clone} {} {base}", escapeshellarg(&url)),
                        true,
                        None,
                        None,
                    ),
                    git: "git".into(),
                }
            } else {
                let token = crate::github::installation_token(
                    &jobs.0.db,
                    jobs.0.encrypter.as_ref(),
                    Some(src),
                )
                .await
                .map_err(rt)?;
                let encoded = rawurlencode(&token);
                let parsed = php::parse_url(&html_url).unwrap_or_default();
                let (scheme, host) = (
                    parsed.scheme.unwrap_or_default(),
                    parsed.host.unwrap_or_default(),
                );
                let repo_url = format!("{scheme}://x-access-token:{encoded}@{host}/{repository}");
                let option = crate::git_http::git_token_url_rewrite_options(
                    &format!("{scheme}://x-access-token:{encoded}@{host}/"),
                    &format!("{scheme}://{host}/"),
                    &host,
                    src.get("custom_user").and_then(Value::as_str),
                );
                clone = clone.replacen("git clone", &format!("git {option} clone"), usize::MAX);
                GitCommands {
                    ls_remote: format!("git ls-remote -- {}", escapeshellarg(&repo_url)),
                    clone: import(
                        format!("{clone} {} {base}", escapeshellarg(&repo_url)),
                        false,
                        None,
                        Some(&option),
                    ),
                    git: format!("git {option}"),
                }
            }
        }
        Kind::Oauth(src, gitea) => {
            let html_url = src
                .get("html_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let filled = |k: &str| {
                src.get(k)
                    .and_then(Value::as_str)
                    .is_some_and(|v| !v.is_empty())
            };
            let enc = run.encrypter();
            if filled("access_token") && filled("refresh_token") {
                let token = if *gitea {
                    crate::gitea::clone_token(&jobs.0.db, enc, src).await
                } else {
                    crate::gitlab::clone_token(&jobs.0.db, enc, src).await
                }
                .map_err(rt)?;
                let encoded = rawurlencode(&token);
                let (scheme, host, prefix) = crate::git_http::oauth_url_parts(&html_url);
                let option = crate::git_http::git_token_url_rewrite_options(
                    &format!("{scheme}://oauth2:{encoded}@{host}{prefix}/"),
                    &format!("{scheme}://{host}{prefix}/"),
                    crate::git_http::host_without_port(&host),
                    src.get("custom_user").and_then(Value::as_str),
                );
                let repo_url =
                    format!("{scheme}://oauth2:{encoded}@{host}{prefix}/{repository}.git");
                clone = clone.replacen("git clone", &format!("git {option} clone"), usize::MAX);
                GitCommands {
                    ls_remote: format!("git ls-remote -- {}", escapeshellarg(&repo_url)),
                    clone: import(
                        format!("{clone} {} {base}", escapeshellarg(&repo_url)),
                        false,
                        None,
                        Some(&option),
                    ),
                    git: format!("git {option}"),
                }
            } else if let Some(pem) = crate::github::team_private_key(&jobs.0.db, enc, src).await {
                use base64::Engine as _;
                let key_b64 = base64::engine::general_purpose::STANDARD.encode(pem.as_bytes());
                let source_port = src
                    .get("custom_port")
                    .and_then(Value::as_i64)
                    .unwrap_or(22)
                    .to_string();
                let ssh = git_ssh_command(uuid, &source_port, Some(&key_loc));
                let env = format!("GIT_SSH_COMMAND=\"{ssh}\"");
                let mut ls = ssh_key_setup(uuid, &key_b64);
                ls.push(format!(
                    "{env} git ls-remote -- {}",
                    escapeshellarg(&repository)
                ));
                let mut cl = ssh_key_setup(uuid, &key_b64);
                cl.push(import(
                    format!("{env} {clone} {} {base}", escapeshellarg(&repository)),
                    false,
                    Some(&ssh),
                    None,
                ));
                GitCommands {
                    ls_remote: ls.join(" && "),
                    clone: cl.join(" && "),
                    git: format!("{env} git"),
                }
            } else {
                GitCommands {
                    ls_remote: format!("git ls-remote -- {}", escapeshellarg(&repository)),
                    clone: import(
                        format!("{clone} {} {base}", escapeshellarg(&repository)),
                        true,
                        None,
                        None,
                    ),
                    git: "git".into(),
                }
            }
        }
        Kind::DeployKey => {
            let key_id = app.int("private_key_id").unwrap_or(0);
            let cipher = coolify_db::git_sources::private_key_ciphertext(&jobs.0.db, key_id)
                .await
                .map_err(|e| rt(e.to_string()))?
                .ok_or_else(|| rt("Private key not found. Please add a private key to the application and try again."))?;
            let pem = run
                .encrypter()
                .decrypt_string(&cipher)
                .or_else(|_| run.encrypter().decrypt_maybe_serialized(&cipher))
                .map_err(|_| rt("The MAC is invalid."))?;
            use base64::Engine as _;
            let key_b64 = base64::engine::general_purpose::STANDARD.encode(pem.as_bytes());
            let ssh = git_ssh_command(uuid, &port, Some(&key_loc));
            let env = format!("GIT_SSH_COMMAND=\"{ssh}\"");
            let mut ls = ssh_key_setup(uuid, &key_b64);
            ls.push(format!(
                "{env} git ls-remote -- '{}'",
                repository.replace('\'', "'\\''")
            ));
            let mut cl = ssh_key_setup(uuid, &key_b64);
            cl.push(import(
                format!("{env} {clone} {} {base}", escapeshellarg(&repository)),
                false,
                Some(&ssh),
                None,
            ));
            GitCommands {
                ls_remote: ls.join(" && "),
                clone: cl.join(" && "),
                git: format!("{env} git"),
            }
        }
        Kind::Other => {
            // `gitHttpsCredentialConfigOption()`.
            let option = crate::applications::deploy::git::git_https_config_option(
                app.str("git_repository"),
                true,
                app.str("git_https_username"),
                crate::applications::deploy::git::git_https_password(app, Some(run.encrypter()))
                    .as_deref(),
            );
            let git = option
                .as_ref()
                .map_or_else(|| "git".to_owned(), |o| format!("git {o}"));
            // Without a deploy key git uses the SSH key of the server's SSH user.
            let ssh_env = if uses_ssh {
                format!(
                    "GIT_SSH_COMMAND=\"{}\" ",
                    git_ssh::git_ssh_command(uuid, Some(&port), Some("/root/.ssh/id_rsa"), false)
                )
            } else {
                String::new()
            };
            GitCommands {
                ls_remote: format!(
                    "{ssh_env}{git} ls-remote -- {}",
                    escapeshellarg(&repository)
                ),
                clone: import(
                    format!(
                        "{} {} {base}",
                        clone.replace("git clone", &format!("{git} clone")),
                        escapeshellarg(&repository)
                    ),
                    true,
                    None,
                    option.as_deref(),
                ),
                git: "git".into(),
            }
        }
    };
    // Callers read data from stdout after the checkout, so the checkout's progress goes to stderr.
    Ok(GitCommands {
        ls_remote: format!("{setup}{}", out.ls_remote),
        clone: format!(
            "exec >&2 && {setup}{}",
            out.clone.replace(" clone ", " clone --quiet ")
        ),
        ..out
    })
}

/// `rawurlencode()`.
fn rawurlencode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// `composeFileReadCommands($uuid)`.
fn compose_file_read_commands(run: &Run<'_>, uuid: &str, git: &GitCommands) -> Vec<String> {
    let app = run.app();
    let checkout_dir = format!("/tmp/{uuid}/checkout");
    let base = app.str("base_directory").unwrap_or("/");
    let location = app
        .str("docker_compose_location")
        .unwrap_or("/docker-compose.yaml");
    let compose_file = format!("{}{location}", base.trim_end_matches('/'))
        .trim_start_matches('/')
        .to_owned();
    // `composeFileSubmoduleCommand()`: appended to the clone script, because a deploy key is
    // removed when that script exits.
    let submodule_command = app.setting_bool("is_git_submodules_enabled").then(|| {
        let depth = if app.setting_bool("is_git_shallow_clone_enabled") {
            " --depth=1"
        } else {
            ""
        };
        let escaped = escapeshellarg(&compose_file);
        format!(
            "cd {} && git read-tree HEAD && git ls-files -s | while read -r mode object stage path; do if [ \"$mode\" = 160000 ]; then case {escaped} in \"$path\"/*) {} submodule update --init --recursive{depth} -- \"$path\" >/dev/null || exit 1 ;; esac; fi; done",
            escapeshellarg(&checkout_dir),
            git.git
        )
    });
    let enter = if submodule_command.is_none() {
        String::new()
    } else {
        super::include::enter_submodule_script()
    };
    let read = [
        format!("file={};", escapeshellarg(&compose_file)),
        enter,
        "git ls-tree HEAD -- \"$file\" | {".into(),
        "read -r mode type object path;".into(),
        "case \"$mode\" in".into(),
        "100644|100755) ;;".into(),
        "120000) echo 'The Docker Compose file is a symbolic link.' >&2; exit 1 ;;".into(),
        "*) echo 'No such file' >&2; exit 1 ;;".into(),
        "esac;".into(),
        format!("if [ \"$(git cat-file -s \"$object\")\" -gt {MAX_COMPOSE_BYTES} ]; then echo '__COOLIFY_COMPOSE_TOO_LARGE__';"),
        "else git cat-file blob \"$object\"; fi;".into(),
        "}".into(),
    ]
    .join(" ");
    let mut cmds = vec![
        // v4.7.7: no `-p` and no `rm -rf` first: mkdir fails when the folder exists, so another
        // user of the server cannot plant the folder or a symbolic link at the path before the clone.
        format!("mkdir /tmp/{uuid}"),
        format!("cd /tmp/{uuid}"),
        format!(
            "sh -c {}",
            escapeshellarg(&match &submodule_command {
                Some(sub) => format!("{} && {sub}", git.clone),
                None => git.clone.clone(),
            })
        ),
        format!("cd {checkout_dir}"),
    ];
    cmds.push(format!("sh -c {}", escapeshellarg(&read)));
    cmds
}

static CREDENTIALS: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?i)([a-z][a-z0-9+.-]*://)[^/\s@'"]+@"#).unwrap_or_else(|_| unreachable!())
});

/// `gitFailureReason($summary, $errorOutput)`.
fn git_failure_reason(summary: &str, error: &str, app_uuid: &str) -> String {
    let masked = CREDENTIALS.replace_all(error.trim(), "$1***@").into_owned();
    tracing::warn!(application_uuid = %app_uuid, error = %masked, "{summary}");
    git_failure_reason_text(&masked)
}

/// The text `gitFailureReason()` returns for the (credential-masked) error output: a hint to
/// review the SSH host key when the host key check failed, else the last error lines without the
/// progress, known-hosts and multiplexing notes and the generic access hint that Git and SSH
/// print around the real cause.
pub fn git_failure_reason_text(masked: &str) -> String {
    if masked.contains("you have requested strict checking") {
        return format!(
            "<br><br>Reason: {}",
            php::html_escape(
                "No SSH host key is saved for this Git host, and the SSH client on the server (OpenSSH older than 7.6) cannot trust a new host key on first use. Open Source > SSH host keys and use Fetch current host key. Compare the fingerprint with the Git host administrator before you accept it."
            )
        );
    }
    if masked.contains("Host key verification failed") {
        return format!(
            "<br><br>Reason: {}",
            php::html_escape(
                "The Git host sent an SSH host key that is not the saved or published key. Open Source > SSH host keys and use Fetch current host key. Compare the fingerprint with the Git host administrator before you accept it."
            )
        );
    }
    const NOISE: [&str; 7] = [
        "Cloning into",
        "Warning: Permanently added",
        "Control socket connect(",
        "ControlSocket ",
        "mux_client_",
        "Please make sure you have the correct access rights",
        "and the repository exists.",
    ];
    let lines: Vec<&str> = masked
        .split('\n')
        .map(|l| l.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B']))
        .filter(|l| php::truthy(&PhpValue::Str((*l).to_owned())))
        .collect();
    let mut reason: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| !NOISE.iter().any(|n| l.starts_with(n)))
        .collect();
    if reason.len() > 10 {
        reason = reason.split_off(reason.len() - 10);
    }
    if reason.is_empty() {
        reason = lines.last().copied().into_iter().collect();
    }
    if reason.is_empty() {
        return String::new();
    }
    let shown: Vec<String> = reason
        .iter()
        .map(|r| {
            let limited = if r.chars().count() > 300 {
                format!("{}...", r.chars().take(300).collect::<String>().trim_end())
            } else {
                (*r).to_owned()
            };
            php::html_escape(&limited)
        })
        .collect();
    format!("<br><br>Reason: {}", shown.join("<br>"))
}

/// The remote commands of one `loadComposeFile()` run and what interpreting their output needs.
#[derive(Debug, Clone)]
pub struct LoadPlan {
    /// `getGitRemoteStatus()`: one command.
    pub ls_remote: String,
    /// `composeFileReadCommands($uuid)`: one `instant_remote_process` call.
    pub read: Vec<String>,
    /// `rm -rf /tmp/{uuid}` (the `finally` block).
    pub cleanup: String,
    is_deploy_key: bool,
}

/// The commands `loadComposeFile()` runs on the destination server, with the checkout folder
/// `/tmp/{uuid}`.
pub async fn plan(jobs: &Jobs, run: &Run<'_>, uuid: &str) -> Result<LoadPlan, LoadError> {
    let app = run.app();
    let source_type = app.str("source_type").unwrap_or_default().to_owned();
    let source_id = app.int("source_id");
    let private_key_id = app.int("private_key_id");
    let source = match source_id {
        Some(id) if source_type == GITHUB_APP => {
            coolify_db::git_sources::github_app(&jobs.0.db, id)
                .await
                .map_err(|e| rt(e.to_string()))?
        }
        Some(id) if source_type == GITLAB_APP || source_type == GITEA_APP => {
            let table = if source_type == GITLAB_APP {
                "gitlab_apps"
            } else {
                "gitea_apps"
            };
            coolify_db::git_sources::source_row(&jobs.0.db, table, id)
                .await
                .map_err(|e| rt(e.to_string()))?
        }
        _ => None,
    };
    let kind = if private_key_id.is_some_and(|k| k > 0) {
        Kind::DeployKey
    } else if let Some(s) = source.clone() {
        if source_type == GITHUB_APP {
            Kind::GithubApp(s)
        } else {
            Kind::Oauth(s, source_type == GITEA_APP)
        }
    } else if private_key_id == Some(0) {
        Kind::DeployKey
    } else {
        Kind::Other
    };
    // `ensureGitSourceExists()` (v4.7.9).
    if let Some(message) = crate::applications::deploy::git::missing_git_source_error(
        matches!(kind, Kind::Other),
        Some(source_type.as_str()),
        source_id,
    ) {
        return Err(rt(message));
    }
    let git = git_commands(
        jobs,
        run,
        &kind,
        source.as_ref(),
        uuid,
        &format!("/tmp/{uuid}/checkout"),
    )
    .await?;
    Ok(LoadPlan {
        read: compose_file_read_commands(run, uuid, &git),
        ls_remote: git.ls_remote,
        cleanup: format!("rm -rf /tmp/{uuid}"),
        is_deploy_key: matches!(kind, Kind::DeployKey),
    })
}

/// The rest of `loadComposeFile()` once the commands ran: `ls_remote` is the error message of
/// `getGitRemoteStatus()`, `read` the trimmed output (or the error message) of the read commands.
pub async fn apply(
    run: &mut Run<'_>,
    plan: &LoadPlan,
    ls_remote: Result<(), String>,
    read: Option<Result<Option<String>, String>>,
) -> Result<(), LoadError> {
    let app = run.app().clone();
    let branch = app.str("git_branch").unwrap_or_default().to_owned();
    let workdir = app
        .str("base_directory")
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_owned();
    let compose_location = app
        .str("docker_compose_location")
        .unwrap_or_default()
        .to_owned();
    if let Err(e) = ls_remote {
        return Err(rt(format!(
            "Failed to read Git source. Please verify repository access and try again.{}",
            git_failure_reason("Failed to read Git source.", &e, &app.uuid)
        )));
    }
    let content = match read.unwrap_or(Ok(None)) {
        Ok(out) => {
            let out = out.unwrap_or_default();
            if out == "__COOLIFY_COMPOSE_TOO_LARGE__" || out.len() > MAX_COMPOSE_BYTES {
                return Err(rt("Docker Compose file exceeds the 5 MiB size limit."));
            }
            out
        }
        Err(m) => {
            if m.contains("The Docker Compose file is a symbolic link.") {
                return Err(rt(format!(
                    "Docker Compose file at {workdir}{compose_location} (branch: {branch}) is a symbolic link. Coolify reads only regular files from the repository. Commit the file itself instead of a link to it."
                )));
            }
            if m.contains("No such file") {
                return Err(rt(format!(
                    "Docker Compose file not found at: {workdir}{compose_location} (branch: {branch})<br><br>Check if you used the right extension (.yaml or .yml) in the compose file name."
                )));
            }
            if m.contains("fatal: repository") && m.contains("does not exist") {
                if plan.is_deploy_key {
                    return Err(rt(
                        "Your deploy key does not have access to the repository. Please check your deploy key and try again.",
                    ));
                }
                return Err(rt(
                    "Repository does not exist. Please check your repository URL and try again.",
                ));
            }
            return Err(rt(format!(
                "Failed to read the Docker Compose file from the repository.{}",
                git_failure_reason(
                    "Failed to read the Docker Compose file from the repository.",
                    &m,
                    &app.uuid
                )
            )));
        }
    };
    if !php::truthy(&PhpValue::Str(content.clone())) {
        return Err(rt(format!(
            "Docker Compose file at {workdir}{compose_location} (branch: {branch}) is empty.<br><br>Check that the file in the repository has content and that your changes are committed and pushed."
        )));
    }
    if let Err(e) = validate::validate_docker_compose_for_injection(&content) {
        return Err(LoadError::Deployment(php::html_escape(&format!(
            "The Docker Compose file at {workdir}{compose_location} (branch: {branch}) is not safe to use, so Coolify did not load it. {e}"
        ))));
    }
    run.set_docker_compose_raw(Some(content));
    run.save().await.map_err(rt)?;
    if run.parsing_version() < 3 {
        return Err(rt(
            "Compose parsing versions before 3 (parseDockerComposeFile) are not ported.",
        ));
    }
    let parsed = application::application_parser(run, 0, None)
        .await
        .map_err(rt)?;
    if run
        .docker_compose_domains()
        .is_some_and(|d| php::truthy(&PhpValue::Str(d.to_owned())))
    {
        reconcile_docker_compose_domains(run, &parsed)
            .await
            .map_err(rt)?;
    }
    Ok(())
}

/// `Application::loadComposeFile($isInit)`.
pub async fn load_compose_file(
    jobs: &Jobs,
    app_id: i64,
    is_init: bool,
    now: NaiveDateTime,
) -> Result<(), LoadError> {
    let mut run = Run::load(jobs, app_id, now).await.map_err(rt)?;
    if is_init
        && run
            .docker_compose_raw()
            .is_some_and(|r| php::truthy(&PhpValue::Str(r.to_owned())))
    {
        return Ok(());
    }
    let uuid = coolify_domain::new_public_id();
    let plan = plan(jobs, &run, &uuid).await?;
    let server_id = run
        .app()
        .server_id()
        .ok_or_else(|| rt("The application has no destination server."))?;
    let row = coolify_db::servers::find_by_id(&jobs.0.db, server_id)
        .await
        .map_err(|e| rt(e.to_string()))?
        .ok_or_else(|| rt("Server not found."))?;
    let target = crate::server::ServerInfo::from_row(&row)
        .target(jobs)
        .await
        .map_err(rt)?;
    let ls_remote = jobs
        .remote()
        .run(
            &target,
            &[plan.ls_remote.as_str()],
            RunOptions::op("application.git_ls_remote"),
        )
        .await
        .map(|_| ())
        .map_err(|e| e.message);
    let read = if ls_remote.is_ok() {
        let refs: Vec<&str> = plan.read.iter().map(String::as_str).collect();
        let mut result = jobs
            .remote()
            .run(
                &target,
                &refs,
                RunOptions::op("application.load_compose_file"),
            )
            .await
            .map_err(|e| e.message);
        // v4.7.9: a file with an `include` section is flattened from the checkout before the
        // cleanup (`ComposeIncludeFlattener`).
        if let Ok(Some(content)) = &result
            && content != "__COOLIFY_COMPOSE_TOO_LARGE__"
            && content.len() <= MAX_COMPOSE_BYTES
            && super::include::has_includes(content)
        {
            let workdir = run
                .app()
                .str("base_directory")
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_owned();
            let compose_file = run
                .app()
                .str("docker_compose_location")
                .unwrap_or_default()
                .to_owned();
            let flattener = super::include::Flattener {
                jobs,
                target: &target,
                checkout_directory: format!("/tmp/{uuid}/checkout"),
                flat_directory: format!("/tmp/{uuid}/flat"),
                container: None,
            };
            match flattener
                .flatten(
                    format!("{workdir}{compose_file}").trim_start_matches('/'),
                    workdir.trim_matches('/'),
                )
                .await
            {
                Ok(flattened) => result = Ok(Some(flattened)),
                // A `RuntimeException` goes through the generic read failure.
                Err(super::include::IncludeError::Command(m)) => result = Err(m),
                Err(super::include::IncludeError::Rejected(m)) => {
                    let _ = jobs
                        .remote()
                        .run_quiet(
                            &target,
                            &[plan.cleanup.as_str()],
                            RunOptions::op("application.load_compose_file"),
                        )
                        .await;
                    let branch = run.app().str("git_branch").unwrap_or_default().to_owned();
                    return Err(LoadError::Deployment(php::html_escape(&format!(
                        "The Docker Compose file at {workdir}{compose_file} (branch: {branch}) has an include that Coolify cannot use, so Coolify did not load it. {m}"
                    ))));
                }
            }
        }
        let _ = jobs
            .remote()
            .run_quiet(
                &target,
                &[plan.cleanup.as_str()],
                RunOptions::op("application.load_compose_file"),
            )
            .await;
        Some(result)
    } else {
        None
    };
    apply(&mut run, &plan, ls_remote, read).await
}

/// `reconcileDockerComposeDomains($parsedServices)`.
pub(crate) async fn reconcile_docker_compose_domains(
    run: &mut Run<'_>,
    parsed: &super::ParsedCompose,
) -> Result<(), String> {
    let names: Vec<String> = parsed
        .services()
        .iter()
        .map(|(k, _)| k.as_string())
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    let decoded = match run.docker_compose_domains().and_then(php::json_decode) {
        Some(PhpValue::Array(items)) => items,
        _ => Vec::new(),
    };
    let rekeyed = domains::rekey_compose_domains_to_service_names(&decoded, &names);
    let kept: Vec<_> = rekeyed
        .into_iter()
        .filter(|(k, _)| domains::find_compose_service_name(&k.as_string(), &names).is_some())
        .collect();
    run.set_docker_compose_domains(
        (!kept.is_empty()).then(|| php::json_encode(&PhpValue::Array(kept))),
    );
    run.save().await
}
