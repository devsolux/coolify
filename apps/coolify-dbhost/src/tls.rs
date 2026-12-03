//! TLS for the engines: database-deployer's `ensure_ca` and `ensure_server_cert` (`lib/common.sh`).
//!
//! One root CA per host, kept for ten years, so clients keep trusting it across server certificates; one server
//! certificate per engine or Redis, for 825 days, naming the container and `PUBLIC_HOST`. `openssl` does the work, as
//! in the deployer; the private keys never leave the host and never reach a log.

use std::io;

use coolify_dbhost::paths::{CA_DIR, CA_HOST_PATH, CLIENT_DIR};

use crate::host::Host;
use crate::log::Sink;

/// A certificate is issued again when less than this many seconds are left: 45 days.
const RENEW_BEFORE: &str = "3888000";

fn ca_key() -> String {
    format!("{CA_DIR}/ca-key.pem")
}

fn ca_cert() -> String {
    format!("{CA_DIR}/ca.pem")
}

fn hostname_short(h: &dyn Host) -> String {
    h.run("hostname", &["-s"], None)
        .ok()
        .filter(|o| o.ok())
        .map(|o| o.stdout.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

fn same(h: &dyn Host, a: &str, b: &str) -> bool {
    match (h.read_file(a), h.read_file(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// `install -m MODE -o OWNER -g GROUP SRC DST`.
fn install(h: &dyn Host, src: &str, dst: &str, mode: &str, owner: &str) -> io::Result<()> {
    let (user, group) = owner.split_once(':').unwrap_or((owner, owner));
    h.must("install", &["-m", mode, "-o", user, "-g", group, src, dst])?;
    Ok(())
}

/// `ensure_ca`: the root CA, created once; its certificate is published for clients at `/data/client/ca.pem`.
pub fn ensure_ca(h: &dyn Host, log: &dyn Sink) -> io::Result<()> {
    h.must(
        "install",
        &["-d", "-m", "0700", "-o", "root", "-g", "root", CA_DIR],
    )?;
    h.must(
        "install",
        &["-d", "-m", "0755", "-o", "root", "-g", "root", CLIENT_DIR],
    )?;
    let (key, cert) = (ca_key(), ca_cert());
    if !nonempty(h, &key) || !nonempty(h, &cert) {
        let subject = format!(
            "/O=coolify-dbhost/CN=coolify-dbhost Root CA {}",
            hostname_short(h)
        );
        h.must(
            "openssl",
            &[
                "req",
                "-x509",
                "-newkey",
                "rsa:4096",
                "-noenc",
                "-sha256",
                "-days",
                "3650",
                "-keyout",
                &key,
                "-out",
                &cert,
                "-subj",
                &subject,
                "-addext",
                "basicConstraints=critical,CA:TRUE,pathlen:0",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
            ],
        )?;
        log.ok("created the root CA (10 years)")?;
    }
    h.set_mode(&key, 0o400)?;
    h.set_mode(&cert, 0o444)?;
    if !same(h, &cert, CA_HOST_PATH) {
        install(h, &cert, CA_HOST_PATH, "0444", "root:root")?;
    }
    Ok(())
}

fn nonempty(h: &dyn Host, path: &str) -> bool {
    h.read_file(path).is_ok_and(|s| !s.is_empty())
}

/// The subject alternative names of a server certificate.
pub fn subject_alt_names(name: &str, public_host: &str) -> String {
    let mut san = format!("DNS:{name},DNS:localhost,IP:127.0.0.1,IP:::1");
    if !public_host.is_empty() {
        san.push_str(&format!(",DNS:{public_host}"));
    }
    san
}

/// `ensure_server_cert DIR NAME OWNER:GROUP`: `server-key.pem`, `server-cert.pem` and `ca.pem` in `dir`. A missing,
/// expiring, foreign or outdated certificate is issued again. Returns whether it was.
pub fn ensure_server_cert(
    h: &dyn Host,
    log: &dyn Sink,
    dir: &str,
    name: &str,
    owner: &str,
    public_host: &str,
) -> io::Result<bool> {
    let group = owner.split_once(':').map_or(owner, |(_, g)| g);
    h.must(
        "install",
        &["-d", "-m", "0750", "-o", "root", "-g", group, dir],
    )?;
    let cert = format!("{dir}/server-cert.pem");
    let key = format!("{dir}/server-key.pem");
    let host = if public_host.is_empty() {
        name
    } else {
        public_host
    };
    let ca = ca_cert();
    let verifies = |n: &str| {
        h.succeeds(
            "openssl",
            &["verify", "-CAfile", &ca, "-verify_hostname", n, &cert],
        )
    };
    let current = nonempty(h, &cert)
        && nonempty(h, &key)
        && h.succeeds(
            "openssl",
            &["x509", "-in", &cert, "-noout", "-checkend", RENEW_BEFORE],
        )
        && verifies(name)
        && verifies(host);
    let mut changed = false;
    if !current {
        let tmp = h.must("mktemp", &["-d"])?.stdout.trim().to_owned();
        let issued = issue(h, &tmp, name, public_host, &ca, dir, owner);
        let _ = h.run("rm", &["-rf", "--", &tmp], None);
        issued?;
        changed = true;
        log.ok(&format!(
            "issued the server certificate of {name} (825 days)"
        ))?;
    }
    let published = format!("{dir}/ca.pem");
    if !same(h, &ca, &published) {
        install(h, &ca, &published, "0444", owner)?;
    }
    Ok(changed)
}

fn issue(
    h: &dyn Host,
    tmp: &str,
    name: &str,
    public_host: &str,
    ca: &str,
    dir: &str,
    owner: &str,
) -> io::Result<()> {
    if tmp.is_empty() || !tmp.starts_with('/') {
        return Err(io::Error::other("mktemp gave no directory"));
    }
    let (key, csr, ext, cert) = (
        format!("{tmp}/key.pem"),
        format!("{tmp}/csr.pem"),
        format!("{tmp}/ext"),
        format!("{tmp}/cert.pem"),
    );
    let subject = format!("/O=coolify-dbhost/CN={name}");
    h.must(
        "openssl",
        &[
            "req", "-newkey", "rsa:3072", "-noenc", "-sha256", "-keyout", &key, "-out", &csr,
            "-subj", &subject,
        ],
    )?;
    h.write_file(
        &ext,
        format!(
            "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName={}\n",
            subject_alt_names(name, public_host)
        )
        .as_bytes(),
        0o600,
    )?;
    let serial = format!("{CA_DIR}/ca.srl");
    h.must(
        "openssl",
        &[
            "x509",
            "-req",
            "-sha256",
            "-days",
            "825",
            "-in",
            &csr,
            "-CA",
            ca,
            "-CAkey",
            &ca_key(),
            "-CAcreateserial",
            "-CAserial",
            &serial,
            "-extfile",
            &ext,
            "-out",
            &cert,
        ],
    )?;
    h.must(
        "openssl",
        &["verify", "-CAfile", ca, "-verify_hostname", name, &cert],
    )?;
    install(h, &key, &format!("{dir}/server-key.pem"), "0400", owner)?;
    install(h, &cert, &format!("{dir}/server-cert.pem"), "0444", owner)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_certificate_names_the_container_and_the_public_host() {
        assert_eq!(
            subject_alt_names("managed-mysql", ""),
            "DNS:managed-mysql,DNS:localhost,IP:127.0.0.1,IP:::1"
        );
        assert_eq!(
            subject_alt_names("managed-mysql", "db.example.com"),
            "DNS:managed-mysql,DNS:localhost,IP:127.0.0.1,IP:::1,DNS:db.example.com"
        );
    }
}
