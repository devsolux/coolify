//! restic in a container, and the way data gets into a repository. The rules (retention, runs, the manifest) are in
//! `coolify_dbhost::backup`.
//!
//! Every restic runs in its own container from `RESTIC_IMAGE`, read-only, without a network unless it talks to S3. The
//! key is mounted read-only; the S3 keys reach it through an env file, never through the arguments of a process.

use std::io;

use coolify_dbhost::backup::{
    self as rules, BACKUP_CACHE, BACKUP_HOST, BACKUP_KEY, Item, Manifest, PAUSED_FILE,
    RESTIC_IMAGE, RESTIC_UPSTREAM, Repository, Run, RunStatus, SERVER_ID_FILE, Snapshot,
};
use coolify_dbhost::config::Config;
use coolify_dbhost::paths::ETC_DIR;
use serde_json::{Map, Value, json};

use crate::docker::EnvFile;
use crate::host::{Host, Output};
use crate::log::Sink;

/// The exit code of `restic cat config` for a repository that does not exist.
pub const MISSING: i32 = 10;
/// ... and for a key that does not open it.
pub const WRONG_KEY: i32 = 12;

/// Where restic writes and reads, and the data of one run.
pub struct Restic<'a> {
    pub h: &'a dyn Host,
    pub c: &'a Config,
    pub log: &'a dyn Sink,
    /// The file that holds the key: the server's backup key, or the copy a recovery was given.
    key: String,
}

impl std::fmt::Debug for Restic<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Restic").finish_non_exhaustive()
    }
}

/// The state of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Ready,
    Missing,
    /// Why it cannot be used.
    Broken(String),
}

impl State {
    pub fn text(&self) -> String {
        match self {
            State::Ready => "ready".into(),
            State::Missing => "missing".into(),
            State::Broken(why) => why.clone(),
        }
    }
}

/// A run being written: its name, the time its snapshots carry, its tags and the parts stored so far.
#[derive(Debug, Clone)]
pub struct Writing {
    pub run: String,
    pub time: String,
    pub server_tag: String,
    pub items: Vec<Item>,
    pub errors: Vec<String>,
}

impl Writing {
    pub fn tag(&self) -> String {
        format!("run:{}", self.run)
    }

    pub fn failed(&mut self, item: &str) {
        self.errors.push(item.to_owned());
    }
}

/// What a producer of a stream is: a program and its arguments.
pub type Command<'a> = (&'a str, &'a [&'a str]);

/// What reads a stream on its way into the repository, and says at its end whether it may be kept.
pub trait StreamCheck {
    /// One line, line break included.
    fn feed(&mut self, line: &[u8]);
    /// Why what was read must not be kept.
    fn verdict(&self) -> Result<(), String>;
}

impl<'a> Restic<'a> {
    pub fn new(h: &'a dyn Host, c: &'a Config, log: &'a dyn Sink) -> Self {
        Self {
            h,
            c,
            log,
            key: BACKUP_KEY.to_owned(),
        }
    }

    /// The same with the key in another file: a recovery reads the backups before the key is the server's.
    pub fn with_key(mut self, path: &str) -> Self {
        self.key = path.to_owned();
        self
    }

    /// Builds the local copy of the restic image with the agent's label, unless it exists.
    pub fn ensure_image(&self) -> io::Result<()> {
        if self
            .h
            .succeeds("docker", &["image", "inspect", RESTIC_IMAGE])
        {
            return Ok(());
        }
        let dockerfile = format!("FROM {RESTIC_UPSTREAM}\nLABEL coolify-dbhost.managed=true\n");
        let out = self.h.run(
            "docker",
            &["build", "--quiet", "--tag", RESTIC_IMAGE, "-"],
            Some(dockerfile.as_bytes()),
        )?;
        if !out.ok() {
            return Err(io::Error::other(format!(
                "the image {RESTIC_UPSTREAM} could not be loaded: {}",
                last_line(&out.reason())
            )));
        }
        Ok(())
    }

    fn local_dir(&self) -> String {
        rules::local_dir(self.c)
    }

    /// The arguments of `docker run` for restic on `repo`, then `args`. `mounts` are extra `--volume` values.
    fn argv(
        &self,
        repo: Repository,
        mounts: &[String],
        env: Option<&EnvFile>,
        args: &[&str],
    ) -> Vec<String> {
        let name = format!(
            "coolify-dbhost-restic-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        );
        let mut v: Vec<String> = [
            "run",
            "--rm",
            "--interactive",
            "--name",
            &name,
            "--log-driver",
            "none",
            "--hostname",
            BACKUP_HOST,
            "--cpu-shares",
            "256",
            "--oom-score-adj",
            "500",
            "--security-opt",
            "no-new-privileges",
            "--read-only",
            "--tmpfs",
            "/tmp",
            "--volume",
            &format!("{}:/run/backup.key:ro", self.key),
            "--volume",
            &format!("{BACKUP_CACHE}:/cache"),
            "--env",
            "RESTIC_PASSWORD_FILE=/run/backup.key",
            "--env",
            "RESTIC_FROM_PASSWORD_FILE=/run/backup.key",
            "--env",
            "RESTIC_CACHE_DIR=/cache",
            "--env",
            "RESTIC_PROGRESS_FPS=0.1",
            "--env",
            "GOGC=30",
            "--env",
            "TZ=UTC",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        if self.h.exists(&self.local_dir()) {
            v.push("--volume".into());
            v.push(format!("{}:/repository", self.local_dir()));
        }
        let network = if let Some(env) = env {
            v.push("--env-file".into());
            v.push(env.path().to_owned());
            "bridge"
        } else {
            "none"
        };
        v.push("--env".into());
        v.push(match repo {
            Repository::S3 => format!("RESTIC_REPOSITORY={}", rules::s3_repository(self.c)),
            Repository::Server => "RESTIC_REPOSITORY=/repository".into(),
        });
        v.push("--network".into());
        v.push(network.into());
        for m in mounts {
            v.push("--volume".into());
            v.push(m.clone());
        }
        v.push(RESTIC_IMAGE.into());
        v.push("--retry-lock".into());
        v.push("15m".into());
        v.push("-o".into());
        v.push("s3.bucket-lookup=path".into());
        v.push("-o".into());
        v.push(format!("s3.region={}", self.c.get("BACKUP_S3_REGION")));
        v.extend(args.iter().map(|a| (*a).to_owned()));
        v
    }

    /// The S3 keys for a restic that talks to S3: `repo` is S3, or an argument names an S3 repository.
    fn s3_env(&self, repo: Repository, args: &[&str]) -> io::Result<Option<EnvFile<'a>>> {
        if repo != Repository::S3 && !args.iter().any(|a| a.starts_with("s3:")) {
            return Ok(None);
        }
        EnvFile::new(
            self.h,
            &[
                ("AWS_ACCESS_KEY_ID", self.c.get("BACKUP_S3_ACCESS_KEY_ID")),
                (
                    "AWS_SECRET_ACCESS_KEY",
                    self.c.get("BACKUP_S3_SECRET_ACCESS_KEY"),
                ),
                ("AWS_DEFAULT_REGION", self.c.get("BACKUP_S3_REGION")),
            ],
        )
        .map(Some)
    }

    /// Runs restic on a repository with these arguments.
    pub fn run(&self, repo: Repository, args: &[&str]) -> io::Result<Output> {
        self.run_with(repo, &[], args)
    }

    /// The same with extra mounts.
    pub fn run_with(
        &self,
        repo: Repository,
        mounts: &[String],
        args: &[&str],
    ) -> io::Result<Output> {
        let env = self.s3_env(repo, args)?;
        let argv = self.argv(repo, mounts, env.as_ref(), args);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        self.h.run("docker", &refs, None)
    }

    /// Runs restic on a repository with these arguments, with the standard output of `producer` as its input, without a
    /// shell and without the stream passing through the agent.
    pub fn from_stream(
        &self,
        repo: Repository,
        producer: Command<'_>,
        args: &[&str],
    ) -> io::Result<(Output, Output)> {
        let env = self.s3_env(repo, args)?;
        let argv = self.argv(repo, &[], env.as_ref(), args);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        self.h.pipe(producer, ("docker", &refs))
    }

    /// Runs restic on a repository with these arguments, with the standard output of `producer` streamed through the
    /// agent as its input: `check` reads every line on its way into the repository, which gets it unchanged.
    pub fn from_stream_through(
        &self,
        repo: Repository,
        producer: Command<'_>,
        args: &[&str],
        check: &mut dyn StreamCheck,
    ) -> io::Result<(Output, Output)> {
        let env = self.s3_env(repo, args)?;
        let argv = self.argv(repo, &[], env.as_ref(), args);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        self.h.stream(
            producer,
            &mut |line, out| {
                check.feed(line);
                out.extend_from_slice(line);
            },
            Some(("docker", &refs)),
        )
    }

    /// Runs restic on a repository with these arguments, its standard output streamed into `consumer`.
    pub fn into_stream(
        &self,
        repo: Repository,
        args: &[&str],
        consumer: Command<'_>,
    ) -> io::Result<(Output, Output)> {
        let env = self.s3_env(repo, args)?;
        let argv = self.argv(repo, &[], env.as_ref(), args);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        self.h.pipe(("docker", &refs), consumer)
    }

    /// Runs restic on a repository with these arguments, its standard output streamed through the agent into
    /// `consumer`: each line restic prints passes through `each` ([`Host::stream`]). Without a consumer the lines are
    /// only read.
    pub fn through(
        &self,
        repo: Repository,
        args: &[&str],
        each: &mut dyn FnMut(&[u8], &mut Vec<u8>),
        consumer: Option<Command<'_>>,
    ) -> io::Result<(Output, Output)> {
        let env = self.s3_env(repo, args)?;
        let argv = self.argv(repo, &[], env.as_ref(), args);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        self.h.stream(("docker", &refs), each, consumer)
    }

    /// Whether S3 answers: restic itself would repeat a failing request for a quarter of an hour.
    pub fn s3_reachable(&self) -> bool {
        self.h.succeeds(
            "curl",
            &[
                "--silent",
                "--output",
                "/dev/null",
                "--max-time",
                "20",
                "--retry",
                "3",
                "--retry-delay",
                "10",
                "--retry-all-errors",
                self.c.get("BACKUP_S3_ENDPOINT"),
            ],
        )
    }

    /// The state of a repository.
    pub fn state(&self, repo: Repository) -> io::Result<State> {
        if repo == Repository::Server && !self.h.exists(&format!("{}/config", self.local_dir())) {
            return Ok(State::Missing);
        }
        if repo == Repository::S3 && !self.s3_reachable() {
            return Ok(State::Broken(format!(
                "{} is not reachable",
                self.c.get("BACKUP_S3_ENDPOINT")
            )));
        }
        let out = self.run(repo, &["cat", "config"])?;
        Ok(match out.code {
            Some(0) => State::Ready,
            Some(MISSING) => State::Missing,
            Some(WRONG_KEY) => State::Broken(format!(
                "the key {BACKUP_KEY} does not open this repository"
            )),
            _ => State::Broken(clip(&last_line(&combined(&out)), 200)),
        })
    }

    /// Generates the backup key once. A server that holds backups but has lost its key gets no new one: that would make
    /// the old backups unreadable next to the new ones.
    pub fn ensure_key(&self) -> io::Result<()> {
        if self
            .h
            .read_file(BACKUP_KEY)
            .is_ok_and(|k| !k.trim().is_empty())
        {
            self.h.set_mode(BACKUP_KEY, 0o400)?;
            return Ok(());
        }
        let backup_dir = self.c.get("BACKUP_DIR");
        if self.h.exists(&format!("{}/config", self.local_dir()))
            || self.h.exists(&format!("{backup_dir}/pgbackrest/archive"))
        {
            return Err(io::Error::other(format!(
                "{backup_dir} holds backups, but {BACKUP_KEY} is missing; put the saved key there"
            )));
        }
        self.h.create_dir(ETC_DIR, 0o750)?;
        let key = crate::mysql::random_hex(self.h, 32)?;
        self.h
            .write_file(BACKUP_KEY, format!("{key}\n").as_bytes(), 0o400)?;
        self.log.ok("generated the backup key")
    }

    /// Creates a repository unless it exists. Both repositories share the parameters that cut data into blocks, so a
    /// copy stores nothing twice. A new one takes them from the other when that one exists.
    pub fn ensure_repository(&self, repo: Repository) -> io::Result<()> {
        self.ensure_image()?;
        self.h.create_dir(BACKUP_CACHE, 0o700)?;
        if repo == Repository::Server {
            self.h.create_dir(self.c.get("BACKUP_DIR"), 0o700)?;
            self.h.create_dir(&self.local_dir(), 0o700)?;
        }
        match self.state(repo)? {
            State::Ready => Ok(()),
            State::Missing => {
                let s3_repository = rules::s3_repository(self.c);
                let mut args = vec!["init", "--quiet"];
                if repo == Repository::S3 && self.state(Repository::Server)? == State::Ready {
                    args.extend(["--from-repo", "/repository", "--copy-chunker-params"]);
                } else if repo == Repository::Server
                    && self.c.s3_configured()
                    && self.state(Repository::S3)? == State::Ready
                {
                    args.extend(["--from-repo", &s3_repository, "--copy-chunker-params"]);
                }
                let out = self.run(repo, &args)?;
                if !out.ok() {
                    return Err(io::Error::other(format!(
                        "cannot create the backup repository ({}): {}",
                        repo.as_str(),
                        clip(&last_line(&combined(&out)), 200)
                    )));
                }
                self.log.ok(&format!(
                    "created the backup repository ({})",
                    repo.as_str()
                ))
            }
            State::Broken(why) => Err(io::Error::other(format!(
                "backup repository ({}): {why}",
                repo.as_str()
            ))),
        }
    }

    /// The snapshots of a repository, narrowed by the restic options in `filter`.
    pub fn snapshots(&self, repo: Repository, filter: &[&str]) -> io::Result<Vec<Snapshot>> {
        let mut args = vec!["snapshots", "--json", "--no-lock"];
        args.extend_from_slice(filter);
        let out = self.run(repo, &args)?;
        if !out.ok() {
            return Err(io::Error::other(format!(
                "the backups ({}) could not be listed: {}",
                repo.as_str(),
                clip(&last_line(&combined(&out)), 200)
            )));
        }
        let text = out.stdout.trim();
        if text.is_empty() || text == "null" {
            return Ok(Vec::new());
        }
        serde_json::from_str(text).map_err(|e| {
            io::Error::other(format!(
                "restic listed the backups ({}) in a form this agent does not read: {e}",
                repo.as_str()
            ))
        })
    }

    /// The finished runs of a repository, oldest first.
    pub fn runs(&self, repo: Repository) -> io::Result<Vec<Run>> {
        Ok(rules::list_runs(
            &self.snapshots(repo, &["--tag", "manifest"])?,
        ))
    }

    /// The newest complete run of a repository, otherwise the newest partial one.
    pub fn latest(&self, repo: Repository) -> io::Result<Option<String>> {
        Ok(rules::latest_run(&self.runs(repo)?).map(str::to_owned))
    }

    /// The newest snapshot of `item` in a run.
    pub fn snapshot_of(
        &self,
        repo: Repository,
        run: &str,
        item: &str,
    ) -> io::Result<Option<String>> {
        let tag = format!("run:{run}");
        let s = self.snapshots(repo, &["--tag", &tag])?;
        Ok(rules::snapshot_of(&s, run, item).map(str::to_owned))
    }

    /// The manifest of a run.
    pub fn manifest(&self, repo: Repository, run: &str) -> io::Result<Manifest> {
        let Some(id) = self.snapshot_of(repo, run, "manifest.json")? else {
            return Err(io::Error::other(format!(
                "the run {run} is not in the repository ({})",
                repo.as_str()
            )));
        };
        let out = self.run(repo, &["dump", "--quiet", &id, "/manifest.json"])?;
        if !out.ok() {
            return Err(io::Error::other(format!(
                "the manifest of {run} could not be read: {}",
                clip(&last_line(&combined(&out)), 200)
            )));
        }
        let manifest: Manifest = serde_json::from_str(&out.stdout)
            .map_err(|e| io::Error::other(format!("the manifest of {run} is damaged: {e}")))?;
        if manifest.format != rules::MANIFEST_FORMAT {
            return Err(io::Error::other(format!(
                "the manifest of {run} has an unsupported format"
            )));
        }
        if manifest.run != run {
            return Err(io::Error::other(format!(
                "the manifest does not belong to run {run}"
            )));
        }
        Ok(manifest)
    }

    /// This server's tag, `server:ID`, the id generated once.
    pub fn server_tag(&self) -> io::Result<String> {
        let id = self
            .h
            .read_file(SERVER_ID_FILE)
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        if !id.is_empty() {
            return Ok(format!("server:{id}"));
        }
        self.h.create_dir(ETC_DIR, 0o750)?;
        let id = crate::mysql::random_hex(self.h, 8)?;
        self.h
            .write_file(SERVER_ID_FILE, format!("{id}\n").as_bytes(), 0o644)?;
        Ok(format!("server:{id}"))
    }

    /// Refuses a repository that holds runs of another server.
    pub fn check_owner(&self, repo: Repository) -> io::Result<()> {
        let tag = self.server_tag()?;
        let foreign = rules::foreign_runs(&self.snapshots(repo, &["--tag", "manifest"])?, &tag);
        if foreign == 0 {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "the backup repository ({}) holds backups of another server; give each server its own BACKUP_S3_PREFIX or BACKUP_DIR",
                repo.as_str()
            )))
        }
    }

    /// Starts a run: its name, with `suffix`, and the time its snapshots carry.
    pub fn begin(&self, suffix: &str) -> io::Result<Writing> {
        let (run, time) = rules::run_name(chrono::Utc::now(), suffix);
        Ok(Writing {
            run,
            time,
            server_tag: self.server_tag()?,
            items: Vec::new(),
            errors: Vec::new(),
        })
    }

    fn backup_args<'b>(&self, w: &'b Writing, tag: &'b str) -> Vec<&'b str> {
        vec![
            "--host",
            BACKUP_HOST,
            "--time",
            &w.time,
            "--tag",
            tag,
            "--tag",
            &w.server_tag,
        ]
    }

    /// Keeps what a command prints as the item. Nothing is kept when the command fails; its last line of standard error
    /// is logged.
    pub fn store_stream(
        &self,
        w: &mut Writing,
        item: &str,
        meta: Map<String, Value>,
        producer: Command<'_>,
    ) -> io::Result<bool> {
        self.store_from(w, item, meta, producer, None)
    }

    /// [`Self::store_stream`] with `check` reading the stream on its way: what it refuses is not kept either, and its
    /// reason is logged as the item's error.
    pub fn store_checked_stream(
        &self,
        w: &mut Writing,
        item: &str,
        meta: Map<String, Value>,
        producer: Command<'_>,
        check: &mut dyn StreamCheck,
    ) -> io::Result<bool> {
        self.store_from(w, item, meta, producer, Some(check))
    }

    fn store_from(
        &self,
        w: &mut Writing,
        item: &str,
        meta: Map<String, Value>,
        producer: Command<'_>,
        check: Option<&mut dyn StreamCheck>,
    ) -> io::Result<bool> {
        let repo = rules::primary(self.c);
        let tag = w.tag();
        let filename = format!("/{item}");
        let mut args = vec!["backup", "--json", "--stdin", "--stdin-filename", &filename];
        args.extend(self.backup_args(w, &tag));
        let (made, stored, refused) = match check {
            None => {
                let (made, stored) = self.from_stream(repo, producer, &args)?;
                (made, stored, None)
            }
            Some(check) => {
                let (made, stored) = self.from_stream_through(repo, producer, &args, check)?;
                (made, stored, check.verdict().err())
            }
        };
        let Some(summary) = summary(&stored.stdout) else {
            self.log
                .error(&format!("{item}: the repository did not accept it"))?;
            return Ok(false);
        };
        if !stored.ok() {
            self.log
                .error(&format!("{item}: the repository did not accept it"))?;
            return Ok(false);
        }
        let failed = if made.ok() {
            refused
        } else {
            Some(clip(&last_line(&made.stderr), 200))
        };
        if let Some(why) = failed {
            if let Some(id) = summary.get("snapshot_id").and_then(Value::as_str) {
                let _ = self.run(repo, &["forget", "--quiet", id]);
            }
            self.log.error(&format!("{item}: {why}"))?;
            return Ok(false);
        }
        w.items.push(Item::new(item, &summary, meta));
        Ok(true)
    }

    /// `store_stream` for text the agent already holds, such as the dump of the accounts: it goes in on standard input.
    pub fn store_bytes(
        &self,
        w: &mut Writing,
        item: &str,
        meta: Map<String, Value>,
        bytes: &[u8],
    ) -> io::Result<bool> {
        let repo = rules::primary(self.c);
        let tag = w.tag();
        let filename = format!("/{item}");
        let mut args = vec!["backup", "--json", "--stdin", "--stdin-filename", &filename];
        args.extend(self.backup_args(w, &tag));
        let env = self.s3_env(repo, &args)?;
        let argv = self.argv(repo, &[], env.as_ref(), &args);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let out = self.h.run("docker", &refs, Some(bytes))?;
        match summary(&out.stdout) {
            Some(summary) if out.ok() => {
                w.items.push(Item::new(item, &summary, meta));
                Ok(true)
            }
            _ => {
                self.log.error(&format!(
                    "{item}: the repository did not accept it: {}",
                    clip(&last_line(&out.stderr), 200)
                ))?;
                Ok(false)
            }
        }
    }

    /// Stores a directory: `source` on this server becomes `/ITEM` in the snapshot. Files that changed while they were
    /// read are a warning (restic's exit code 3); the rest of the snapshot is complete.
    pub fn store_directory(
        &self,
        w: &mut Writing,
        item: &str,
        meta: Map<String, Value>,
        source: &str,
    ) -> io::Result<bool> {
        let repo = rules::primary(self.c);
        let tag = w.tag();
        let target = format!("/{item}");
        let mut args = vec!["backup", "--json", "--exclude-caches"];
        args.extend(self.backup_args(w, &tag));
        args.push(&target);
        let out = self.run_with(repo, &[format!("{source}:{target}:ro")], &args)?;
        let Some(summary) = summary(&out.stdout) else {
            self.log
                .error(&format!("{item}: {}", clip(&last_line(&out.stderr), 200)))?;
            return Ok(false);
        };
        if !out.ok() {
            self.log
                .warn(&format!("{item}: some files changed while they were read"))?;
        }
        w.items.push(Item::new(item, &summary, meta));
        Ok(true)
    }

    /// Stores the item `files`: several paths of this server under one parent, `/files`.
    pub fn store_files(
        &self,
        w: &mut Writing,
        paths: &[String],
        excludes: &[String],
    ) -> io::Result<bool> {
        let repo = rules::primary(self.c);
        let tag = w.tag();
        let mounts: Vec<String> = paths.iter().map(|p| format!("{p}:/files{p}:ro")).collect();
        let mut args = vec!["backup", "--json"];
        args.extend(self.backup_args(w, &tag));
        for e in excludes {
            args.push("--exclude");
            args.push(e);
        }
        args.push("/files");
        let out = self.run_with(repo, &mounts, &args)?;
        let Some(summary) = summary(&out.stdout) else {
            self.log
                .error(&format!("files: {}", clip(&last_line(&out.stderr), 200)))?;
            return Ok(false);
        };
        let mut meta = Map::new();
        meta.insert("kind".into(), json!("files"));
        meta.insert("paths".into(), json!(paths));
        w.items.push(Item::new("files", &summary, meta));
        Ok(true)
    }

    /// Stores the manifest, the last snapshot of a run.
    pub fn store_manifest(&self, w: &Writing, status: RunStatus) -> io::Result<()> {
        let repo = rules::primary(self.c);
        let host = self
            .h
            .read_file("/etc/hostname")
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        let manifest = Manifest {
            format: rules::MANIFEST_FORMAT,
            run: w.run.clone(),
            status,
            host,
            completed: chrono::Utc::now().timestamp(),
            items: w.items.clone(),
            errors: w.errors.clone(),
        };
        let text = serde_json::to_string(&manifest).map_err(io::Error::other)?;
        let tag = w.tag();
        let mut args = vec![
            "backup",
            "--quiet",
            "--stdin",
            "--stdin-filename",
            "/manifest.json",
        ];
        args.extend(self.backup_args(w, &tag));
        args.extend(["--tag", "manifest", "--tag", status.as_str()]);
        let env = self.s3_env(repo, &args)?;
        let argv = self.argv(repo, &[], env.as_ref(), &args);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let out = self.h.run("docker", &refs, Some(text.as_bytes()))?;
        if out.ok() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "the manifest could not be written: {}",
                clip(&last_line(&combined(&out)), 200)
            )))
        }
    }

    /// Forgets this server's snapshots older than `days` in a repository, then prunes it with the options in `prune`.
    pub fn apply_retention(&self, repo: Repository, days: i64, prune: &[&str]) -> io::Result<()> {
        let tag = self.server_tag()?;
        let snapshots = self.snapshots(repo, &["--tag", &tag])?;
        let ids = rules::retention_drop(&snapshots, days).map_err(io::Error::other)?;
        if ids.is_empty() {
            return Ok(());
        }
        let mut args = vec!["forget", "--quiet"];
        args.extend(ids.iter().map(String::as_str));
        let out = self.run(repo, &args)?;
        if !out.ok() {
            return Err(io::Error::other(clip(&last_line(&combined(&out)), 200)));
        }
        let mut args = vec!["prune", "--quiet"];
        args.extend_from_slice(prune);
        let out = self.run(repo, &args)?;
        if out.ok() {
            Ok(())
        } else {
            Err(io::Error::other(clip(&last_line(&combined(&out)), 200)))
        }
    }

    /// How much of the disk of `BACKUP_DIR` is free, in percent.
    pub fn free_percent(&self) -> io::Result<i64> {
        let out = self
            .h
            .must("df", &["--output=pcent", self.c.get("BACKUP_DIR")])?;
        let used: i64 = out
            .stdout
            .lines()
            .last()
            .unwrap_or_default()
            .chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .map_err(|_| io::Error::other("df gave no usage"))?;
        Ok(100 - used)
    }

    /// MB available in `BACKUP_DIR`, and its total.
    pub fn space_mb(&self) -> io::Result<(i64, i64)> {
        let out = self.h.must("df", &["-Pm", self.c.get("BACKUP_DIR")])?;
        let line = out.stdout.lines().nth(1).unwrap_or_default();
        let cols: Vec<&str> = line.split_whitespace().collect();
        let n = |i: usize| cols.get(i).and_then(|v| v.parse::<i64>().ok());
        match (n(3), n(1)) {
            (Some(free), Some(total)) => Ok((free, total)),
            _ => Err(io::Error::other("df gave no size")),
        }
    }

    /// Removes the oldest runs on this server until `BACKUP_MIN_FREE_PERCENT` of the disk is free. The newest stays,
    /// the newest three when there is no copy in S3. Returns false when the disk stays too full.
    pub fn free_space(&self) -> io::Result<bool> {
        if !self.c.local_enabled() || self.state(Repository::Server)? != State::Ready {
            return Ok(true);
        }
        let keep = if self.c.s3_enabled() { 1 } else { 3 };
        let min: i64 = self.c.get("BACKUP_MIN_FREE_PERCENT").parse().unwrap_or(20);
        let mut removed = 0;
        while self.free_percent()? < min {
            let used = self
                .h
                .must("du", &["-sm", self.c.get("BACKUP_DIR")])?
                .stdout
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            let (_, total) = self.space_mb()?;
            if used * 100 < total * 5 {
                self.log.warn(&format!(
                    "only {}% of the disk is free, but the backups use just {used} MB: something else fills the disk",
                    self.free_percent()?
                ))?;
                return Ok(false);
            }
            let mut runs: Vec<String> = self
                .snapshots(Repository::Server, &[])?
                .iter()
                .filter_map(|s| s.run().map(str::to_owned))
                .collect();
            runs.sort();
            runs.dedup();
            let Some(oldest) = rules::next_to_free(&runs, keep).map(str::to_owned) else {
                self.log.warn(&format!(
                    "only {}% of the disk is free, and only the newest backups are left on this server",
                    self.free_percent()?
                ))?;
                return Ok(false);
            };
            let tag = format!("run:{oldest}");
            let ids: Vec<String> = self
                .snapshots(Repository::Server, &["--tag", &tag])?
                .into_iter()
                .map(|s| s.id)
                .collect();
            let mut args = vec!["forget", "--quiet", "--prune"];
            args.extend(ids.iter().map(String::as_str));
            let out = self.run(Repository::Server, &args)?;
            if !out.ok() {
                return Err(io::Error::other(clip(&last_line(&combined(&out)), 200)));
            }
            removed += 1;
            self.log.warn(&format!(
                "removed the backup {oldest} from this server to free space"
            ))?;
        }
        if removed > 0 {
            self.log
                .ok(&format!("{}% of the disk is free", self.free_percent()?))?;
        }
        Ok(true)
    }
}

/// Lets every Redis go that a run froze.
pub fn unpause_all(h: &dyn Host) -> io::Result<()> {
    let Ok(list) = h.read_file(PAUSED_FILE) else {
        return Ok(());
    };
    for id in list.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let _ = h.run("docker", &["unpause", id], None);
    }
    h.remove_file(PAUSED_FILE)
}

/// Freezes a container, and records it first so that it is let go again.
pub fn pause(h: &dyn Host, container: &str) -> io::Result<()> {
    let mut list = h.read_file(PAUSED_FILE).unwrap_or_default();
    list.push_str(container);
    list.push('\n');
    h.write_file(PAUSED_FILE, list.as_bytes(), 0o600)?;
    let _ = h.run("docker", &["pause", container], None);
    Ok(())
}

/// The summary line of `restic backup --json`.
fn summary(stdout: &str) -> Option<Value> {
    stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .rfind(|v| v.get("message_type").and_then(Value::as_str) == Some("summary"))
}

fn combined(out: &Output) -> String {
    format!("{}\n{}", out.stdout, out.stderr)
}

/// The last line that says something.
pub fn last_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or_default()
        .to_owned()
}

pub fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::config::{HostEnv, HostFacts};

    const RUN: &str = "docker run --rm --interactive --name coolify-dbhost-restic-";

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(
            &HostEnv::parse(&format!("BACKUP_LOCAL_ENABLED=true\n{text}")).unwrap(),
            &facts,
        )
    }

    fn calls(h: &Fake, prefix: &str) -> Vec<String> {
        h.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with(prefix))
            .cloned()
            .collect()
    }

    #[test]
    fn restic_runs_without_a_network_and_with_the_key_mounted_read_only() {
        let h = Fake::default();
        h.answer(RUN, 0, "");
        let c = config("");
        let log = Lines::default();
        Restic::new(&h, &c, &log)
            .run(Repository::Server, &["cat", "config"])
            .unwrap();
        let call = calls(&h, RUN).remove(0);
        assert!(call.contains("--volume /etc/coolify-dbhost/backup.key:/run/backup.key:ro"));
        assert!(call.contains("--network none"));
        assert!(call.contains("--env RESTIC_REPOSITORY=/repository"));
        assert!(call.contains("--hostname coolify-dbhost"));
        assert!(call.ends_with(
            "coolify-dbhost/restic:0.20.0 --retry-lock 15m -o s3.bucket-lookup=path -o s3.region=eu-central-1 cat config"
        ));
        assert!(!call.contains("--env-file"));
    }

    #[test]
    fn s3_keys_go_through_an_env_file_and_never_through_the_arguments() {
        let h = Fake::default();
        h.answer("mktemp", 0, "/run/coolify-dbhost/env.abc\n")
            .answer(RUN, 0, "");
        let c = config(
            "BACKUP_S3_ENABLED=true\nBACKUP_S3_BUCKET=b\nBACKUP_S3_ACCESS_KEY_ID=AKID\nBACKUP_S3_SECRET_ACCESS_KEY=TOPSECRET\n",
        );
        let log = Lines::default();
        Restic::new(&h, &c, &log)
            .run(Repository::S3, &["snapshots"])
            .unwrap();
        let call = calls(&h, RUN).remove(0);
        assert!(!call.contains("TOPSECRET") && !call.contains("AKID"));
        assert!(call.contains("--env-file /run/coolify-dbhost/env.abc"));
        assert!(call.contains("--network bridge"));
        assert!(call.contains(
            "RESTIC_REPOSITORY=s3:https://s3.hidrive.strato.com/b/database-backups/restic"
        ));
        assert!(
            h.content("/run/coolify-dbhost/env.abc").is_none(),
            "the env file is removed after the run"
        );
    }

    #[test]
    fn the_state_of_a_repository_follows_the_exit_code_of_restic() {
        let c = config("");
        let log = Lines::default();
        let missing = Fake::default();
        assert_eq!(
            Restic::new(&missing, &c, &log)
                .state(Repository::Server)
                .unwrap(),
            State::Missing
        );
        let ready = Fake::default();
        ready
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .answer(RUN, 0, "{}");
        assert_eq!(
            Restic::new(&ready, &c, &log)
                .state(Repository::Server)
                .unwrap(),
            State::Ready
        );
        let wrong = Fake::default();
        wrong
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .answer(RUN, 12, "");
        assert_eq!(
            Restic::new(&wrong, &c, &log)
                .state(Repository::Server)
                .unwrap(),
            State::Broken(
                "the key /etc/coolify-dbhost/backup.key does not open this repository".into()
            )
        );
    }

    #[test]
    fn a_lost_key_beside_old_backups_is_refused_and_a_new_one_is_generated_otherwise() {
        let c = config("");
        let log = Lines::default();
        let old = Fake::default();
        old.file("/var/backups/coolify-dbhost/restic/config", "x");
        let err = Restic::new(&old, &c, &log).ensure_key().unwrap_err();
        assert!(
            err.to_string()
                .contains("holds backups, but /etc/coolify-dbhost/backup.key is missing")
        );
        assert!(old.content(BACKUP_KEY).is_none());
        let new = Fake::default();
        new.answer("openssl rand -hex 32", 0, &format!("{}\n", "ab".repeat(32)));
        Restic::new(&new, &c, &log).ensure_key().unwrap();
        assert_eq!(new.mode(BACKUP_KEY), Some(0o400));
        assert_eq!(new.content(BACKUP_KEY).unwrap().trim().len(), 64);
        // A key that exists is kept.
        Restic::new(&new, &c, &log).ensure_key().unwrap();
        assert_eq!(new.count("openssl rand"), 1);
    }

    #[test]
    fn a_stream_that_fails_keeps_nothing() {
        let summary = r#"{"message_type":"summary","snapshot_id":"snap1","total_bytes_processed":10,"data_added":5}"#;
        let h = Fake::default();
        h.file(SERVER_ID_FILE, "abc\n")
            .answer(RUN, 0, summary)
            .fail(
                "docker exec managed-mysql mysqldump",
                "mysqldump: Got error: 1045",
            );
        let c = config("");
        let log = Lines::default();
        let r = Restic::new(&h, &c, &log);
        let mut w = r.begin("").unwrap();
        let ok = r
            .store_stream(
                &mut w,
                "managed-mysql/full",
                Map::new(),
                ("docker", &["exec", "managed-mysql", "mysqldump"]),
            )
            .unwrap();
        assert!(!ok);
        assert!(w.items.is_empty());
        assert!(
            calls(&h, RUN)
                .iter()
                .any(|c| c.ends_with("forget --quiet snap1"))
        );
        assert!(
            log.text()
                .contains("managed-mysql/full: mysqldump: Got error: 1045")
        );
        let good = Fake::default();
        good.file(SERVER_ID_FILE, "abc\n").answer(RUN, 0, summary);
        let r = Restic::new(&good, &c, &log);
        let mut w = r.begin("").unwrap();
        assert!(
            r.store_stream(&mut w, "files", Map::new(), ("true", &[]))
                .unwrap()
        );
        assert_eq!(w.items[0].size, 10);
        let tags = format!("--tag run:{} --tag server:abc", w.run);
        assert!(calls(&good, RUN).iter().any(|c| c.contains(&tags)));
    }

    #[test]
    fn every_manifest_reader_requires_the_current_format_and_selected_run() {
        let run = "20261201T020000Z";
        for (format, name, reason) in [
            (2, run, "unsupported format"),
            (3, "20261202T020000Z", "does not belong"),
        ] {
            let h = Fake::default();
            let manifest = serde_json::json!({"format":format,"run":name,"status":"complete","host":"db","completed":0,"items":[]});
            h.answer_inner(
                " snapshots --json",
                0,
                r#"[{"id":"m","paths":["/manifest.json"],"tags":["run:20261201T020000Z"]}]"#,
            )
            .answer_inner(" dump --quiet m /manifest.json", 0, &manifest.to_string());
            let c = config("");
            let log = Lines::default();
            let err = Restic::new(&h, &c, &log)
                .manifest(Repository::Server, run)
                .unwrap_err();
            assert!(err.to_string().contains(reason), "{err}");
        }
    }

    #[test]
    fn another_servers_runs_are_refused() {
        let list = r#"[{"id":"m1","time":"t","paths":["/manifest.json"],"tags":["run:20261201T020000Z","server:other","manifest","complete"]}]"#;
        let h = Fake::default();
        h.file(SERVER_ID_FILE, "abc\n").answer(RUN, 0, list);
        let c = config("");
        let log = Lines::default();
        let err = Restic::new(&h, &c, &log)
            .check_owner(Repository::Server)
            .unwrap_err();
        assert!(err.to_string().contains("holds backups of another server"));
    }

    #[test]
    fn a_redis_that_a_run_froze_is_let_go() {
        let h = Fake::default();
        pause(&h, "redis-shop").unwrap();
        pause(&h, "redis-crm").unwrap();
        assert_eq!(
            h.content(PAUSED_FILE).as_deref(),
            Some("redis-shop\nredis-crm\n")
        );
        unpause_all(&h).unwrap();
        assert!(h.ran("docker unpause redis-crm"));
        assert!(h.content(PAUSED_FILE).is_none());
    }
}
