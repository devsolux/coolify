//! Job directories under `/var/lib/coolify-dbhost/jobs` (ADR 0016, section 7): `request.json` until the
//! job has read it, `state.json` and `log.jsonl`. Directories are 0700 and files 0600: a request may hold
//! secrets, and logs name databases.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use coolify_dbhost::jobs::{JobStatus, LogEntry};
use coolify_dbhost::protocol::{Request, is_id};

const REQUEST: &str = "request.json";
const STATE: &str = "state.json";
const LOG: &str = "log.jsonl";

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

/// What [`Store::create`] found.
#[derive(Debug)]
pub enum Created {
    /// A new job, queued.
    New(JobStatus),
    /// A job with this id exists: the request was sent before.
    Existing(JobStatus),
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_owned())
}

impl Store {
    /// The jobs of the state directory `state_dir`.
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join(coolify_dbhost::paths::JOBS_DIR),
        }
    }

    fn job_dir(&self, id: &str) -> io::Result<PathBuf> {
        if is_id(id) {
            Ok(self.dir.join(id))
        } else {
            Err(invalid("a job id must be a lowercase UUID"))
        }
    }

    /// Creates the job of a write, or finds the one an earlier copy of the request created.
    pub fn create(&self, request: &Request, now: DateTime<Utc>) -> io::Result<Created> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        let dir = self.job_dir(&request.id)?;
        match DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return match self.status(&request.id)? {
                    Some(status) => Ok(Created::Existing(status)),
                    None => Err(io::Error::other("the job exists but has no state")),
                };
            }
            Err(e) => return Err(e),
        }
        let body = serde_json::to_vec(request).map_err(io::Error::other)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(REQUEST))?;
        file.write_all(&body)?;
        file.sync_all()?;
        let status = JobStatus::queued(request.id.clone(), request.action, now);
        self.save(&status)?;
        Ok(Created::New(status))
    }

    pub fn status(&self, id: &str) -> io::Result<Option<JobStatus>> {
        match fs::read(self.job_dir(id)?.join(STATE)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Writes `state.json` whole: a reader sees the old state or the new one, never half of one.
    pub fn save(&self, status: &JobStatus) -> io::Result<()> {
        let dir = self.job_dir(&status.id)?;
        let tmp = dir.join(".state.json.tmp");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&serde_json::to_vec(status).map_err(io::Error::other)?)?;
        file.sync_all()?;
        fs::rename(tmp, dir.join(STATE))
    }

    /// Reads the request and deletes it, so its secrets do not stay on disk while the job runs.
    pub fn take_request(&self, id: &str) -> io::Result<Request> {
        let path = self.job_dir(id)?.join(REQUEST);
        let mut bytes = Vec::new();
        File::open(&path)?.read_to_end(&mut bytes)?;
        fs::remove_file(&path)?;
        let request = serde_json::from_slice(&bytes).map_err(io::Error::other);
        bytes.fill(0);
        request
    }

    /// Appends one line to the job's log.
    pub fn append(&self, id: &str, entry: &LogEntry) -> io::Result<()> {
        let mut line = serde_json::to_vec(entry).map_err(io::Error::other)?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(self.job_dir(id)?.join(LOG))?;
        file.write_all(&line)
    }

    /// The whole log; empty before the first line.
    pub fn log(&self, id: &str) -> io::Result<Vec<u8>> {
        match fs::read(self.job_dir(id)?.join(LOG)) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// Every job within its retention, newest first.
    pub fn list(&self, now: DateTime<Utc>) -> io::Result<Vec<JobStatus>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut jobs = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            let Some(id) = name.to_str().filter(|n| is_id(n)) else {
                continue;
            };
            if let Some(status) = self.status(id)?
                && !status.expired(now)
            {
                jobs.push(status);
            }
        }
        jobs.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        Ok(jobs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use coolify_dbhost::jobs::{JobState, Level};
    use coolify_dbhost::protocol::Action;
    use std::os::unix::fs::PermissionsExt as _;

    const ID: &str = "0b9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6a";

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_request_creates_one_job_and_a_repeat_finds_it() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        let mut request = Request::new(ID, Action::Preflight);
        request.secrets.insert("token", "hunter2".into());
        let now = Utc::now();
        assert!(matches!(
            store.create(&request, now).unwrap(),
            Created::New(_)
        ));
        assert!(matches!(
            store.create(&request, now).unwrap(),
            Created::Existing(s) if s.state == JobState::Queued
        ));
        let dir = root.path().join("jobs").join(ID);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("request.json")), 0o600);
        assert_eq!(mode(&dir.join("state.json")), 0o600);

        let back = store.take_request(ID).unwrap();
        assert_eq!(back.secrets.get("token"), Some("hunter2"));
        assert!(!dir.join("request.json").exists());
    }

    #[test]
    fn logs_append_and_lists_keep_fourteen_days() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        let now = Utc::now();
        store
            .create(&Request::new(ID, Action::Preflight), now)
            .unwrap();
        let entry = LogEntry {
            ts: now,
            level: Level::Ok,
            component: "preflight".into(),
            msg: "line".into(),
            progress: None,
        };
        store.append(ID, &entry).unwrap();
        store.append(ID, &entry).unwrap();
        let log = store.log(ID).unwrap();
        assert_eq!(coolify_dbhost::jobs::read_lines(&log, 0).0.len(), 2);

        let old = "1b9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6a";
        store
            .create(
                &Request::new(old, Action::Preflight),
                now - chrono::Duration::days(15),
            )
            .unwrap();
        let ids: Vec<String> = store.list(now).unwrap().into_iter().map(|j| j.id).collect();
        assert_eq!(ids, [ID]);
    }

    #[test]
    fn ids_never_name_a_path_outside_the_jobs_directory() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        assert!(store.status("../../etc").is_err());
        assert!(store.log("/etc/shadow").is_err());
        assert!(
            store
                .create(&Request::new("..", Action::Preflight), Utc::now())
                .is_err()
        );
    }
}
