//! Job directories under `/var/lib/coolify-dbhost/jobs` (ADR 0016, section 7): `request.json` until the
//! job has read it, `state.json` and `log.jsonl`. Directories are 0700 and files 0600: a request may hold
//! secrets, and logs name databases.
//!
//! A job's directory appears whole: its files are written in a directory of their own beside it, which is then renamed
//! into place. A job directory therefore always has its state, and an interrupted creation leaves nothing that stops
//! the same request from being sent again.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use coolify_dbhost::jobs::{JobStatus, LogEntry};
use coolify_dbhost::protocol::{Request, is_id};

const REQUEST: &str = "request.json";
const STATE: &str = "state.json";
const LOG: &str = "log.jsonl";
/// Starts the name of a job directory that is still being written. Never a job id, so nothing lists it as a job.
const STAGING: &str = ".new-";
/// How old a directory being written must be before a later creation takes it for one a crash left behind. Writing
/// one takes milliseconds.
const STAGING_STALE: Duration = Duration::from_secs(600);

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
    ///
    /// `request.json` and `state.json` are written in a directory of their own, which is then renamed to the job's:
    /// the job exists with its state, or not at all. A job directory without a state is what a creation that stopped
    /// half way left before jobs were made this way: it is removed, with the request and its secrets, and the job is
    /// created anew.
    pub fn create(&self, request: &Request, now: DateTime<Utc>) -> io::Result<Created> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        let dir = self.job_dir(&request.id)?;
        if let Some(status) = self.status(&request.id)? {
            return Ok(Created::Existing(status));
        }
        self.remove_stale_staging();
        let staging = self.staging_dir(&request.id);
        let status = JobStatus::queued(request.id.clone(), request.action, now);
        let placed = Self::write_staging(&staging, request, &status)
            .and_then(|()| self.place(&staging, &dir, &request.id));
        if let Err(e) = placed {
            // What cannot be removed now goes with the next creation's clean-up.
            let _ = remove_dir(&staging);
            // Another copy of the request created the job first.
            return match self.status(&request.id)? {
                Some(status) => Ok(Created::Existing(status)),
                None => Err(e),
            };
        }
        Ok(Created::New(status))
    }

    /// Renames the directory of a new job to the job's own. A job directory without a state in the way is removed
    /// first; one with a state is another copy of the request's job, and stays.
    fn place(&self, staging: &Path, dir: &Path, id: &str) -> io::Result<()> {
        if let Err(e) = fs::rename(staging, dir) {
            if !dir.is_dir() || self.status(id)?.is_some() {
                return Err(e);
            }
            remove_dir(dir)?;
            fs::rename(staging, dir)?;
        }
        Ok(())
    }

    /// A new directory beside the jobs for the files of job `id`, never one that exists.
    fn staging_dir(&self, id: &str) -> PathBuf {
        static CREATED: AtomicU64 = AtomicU64::new(0);
        self.dir.join(format!(
            "{STAGING}{id}.{}.{}",
            std::process::id(),
            CREATED.fetch_add(1, Ordering::Relaxed)
        ))
    }

    /// The directory of a new job, with its request and its state, written to disk.
    fn write_staging(staging: &Path, request: &Request, status: &JobStatus) -> io::Result<()> {
        DirBuilder::new().mode(0o700).create(staging)?;
        let body = serde_json::to_vec(request).map_err(io::Error::other)?;
        write_new(&staging.join(REQUEST), &body)?;
        write_new(
            &staging.join(STATE),
            &serde_json::to_vec(status).map_err(io::Error::other)?,
        )?;
        File::open(staging)?.sync_all()
    }

    /// Removes the directories of creations that stopped half way, and the requests in them.
    fn remove_stale_staging(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let stale = entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(STAGING))
                && entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age >= STAGING_STALE));
            if stale {
                let _ = remove_dir(&entry.path());
            }
        }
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

/// Writes a file that must not exist yet, 0600, to disk.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Removes a directory and what it holds; one that does not exist is no error.
fn remove_dir(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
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
    fn a_creation_that_stopped_half_way_never_blocks_the_request() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        let jobs = root.path().join("jobs");
        // What a crash between the directory and its state left: a request, with its secrets, and no state.
        let dir = jobs.join(ID);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(REQUEST), b"{\"secrets\":\"old\"}").unwrap();
        let mut request = Request::new(ID, Action::Preflight);
        request.secrets.insert("token", "fresh".into());
        assert!(matches!(
            store.create(&request, Utc::now()).unwrap(),
            Created::New(s) if s.state == JobState::Queued
        ));
        assert_eq!(
            store.take_request(ID).unwrap().secrets.get("token"),
            Some("fresh")
        );
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join(STATE)), 0o600);

        // A creation that stopped while writing its files left a directory beside the jobs: no job, and it goes
        // once it is old enough that no creation can still be writing it.
        let other = "2b9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6a";
        let stale = jobs.join(format!("{STAGING}{other}.1.0"));
        let fresh = jobs.join(format!("{STAGING}{other}.1.1"));
        for d in [&stale, &fresh] {
            fs::create_dir(d).unwrap();
            fs::write(d.join(REQUEST), b"{}").unwrap();
        }
        File::open(&stale)
            .unwrap()
            .set_modified(SystemTime::now() - STAGING_STALE - Duration::from_secs(1))
            .unwrap();
        let ids: Vec<String> = store
            .list(Utc::now())
            .unwrap()
            .into_iter()
            .map(|j| j.id)
            .collect();
        assert_eq!(ids, [ID]);
        store
            .create(&Request::new(other, Action::Preflight), Utc::now())
            .unwrap();
        assert!(!stale.exists());
        assert!(fresh.exists());
        assert!(store.status(other).unwrap().is_some());
        // Nothing else is left beside the jobs.
        let mut names: Vec<String> = fs::read_dir(&jobs)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                format!("{STAGING}{other}.1.1"),
                ID.to_owned(),
                other.to_owned()
            ]
        );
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
