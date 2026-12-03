//! `/etc/coolify-dbhost/host.env` on the server: the agent is the only writer.

use std::io;

use coolify_dbhost::config::{Config, HostEnv, HostFacts, ParseError};
use coolify_dbhost::paths;

use crate::host::Host;

/// The server's RAM, CPUs and disk, as the sizing reads them.
pub fn facts(host: &dyn Host) -> HostFacts {
    let f = crate::preflight::facts(host);
    HostFacts {
        ram_mb: i64::try_from(f.ram_mb).unwrap_or(0),
        cpus: i64::try_from(f.cpus).unwrap_or(0),
        disk_gb: i64::try_from(f.disk_gb).unwrap_or(0),
    }
}

/// The settings on the server: empty before enrollment.
pub fn read(host: &dyn Host) -> Result<HostEnv, Error> {
    match host.read_file(paths::HOST_ENV) {
        Ok(text) => HostEnv::parse(&text).map_err(Error::Parse),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(HostEnv::default()),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Whether the host has settings, which enrollment writes.
pub fn exists(host: &dyn Host) -> bool {
    host.exists(paths::HOST_ENV)
}

/// Writes the settings, mode 0600, in a directory only root can read.
pub fn write(host: &dyn Host, env: &HostEnv) -> io::Result<()> {
    host.create_dir(paths::ETC_DIR, 0o750)?;
    host.write_file(paths::HOST_ENV, env.render().as_bytes(), 0o600)
}

/// The settings, resolved for this server.
pub fn load(host: &dyn Host) -> Result<(HostEnv, Config, HostFacts), Error> {
    let env = read(host)?;
    let facts = facts(host);
    let config = Config::resolve(&env, &facts);
    Ok((env, config, facts))
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Parse(ParseError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{} cannot be read: {e}", paths::HOST_ENV),
            Error::Parse(e) => write!(f, "{e}"),
        }
    }
}

impl From<Error> for io::Error {
    fn from(e: Error) -> io::Error {
        match e {
            Error::Io(e) => e,
            Error::Parse(p) => io::Error::new(io::ErrorKind::InvalidData, p.to_string()),
        }
    }
}
