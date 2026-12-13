//! The server's Valkey settings and the checks made of them before it starts (0119 §1;
//! 03 §9.2; 23 §3.6).
//!
//! `cache.valkey_url` names the Valkey (`redis://`, or `rediss://` for TLS);
//! `cache.valkey_password_file` holds its `AUTH` password; `cache.valkey_ca_file` is the
//! one authority a `rediss://` Valkey's certificate is verified against, for a private
//! one; `cache.valkey_timeout` bounds every command. The checks are the web tier's for its
//! own Valkey (0057 §5, A16), and read only configuration: whether the Valkey answers is
//! not checked here and does not stop the start (03 §9.8).

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The default of `cache.valkey_timeout`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(250);

/// The server's Valkey settings, as given.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// `cache.valkey_url`; unset, there is no L1.
    pub url: Option<String>,
    /// `cache.valkey_password_file`.
    pub password_file: Option<PathBuf>,
    /// `cache.valkey_ca_file`.
    pub ca_file: Option<PathBuf>,
    /// `cache.valkey_timeout`.
    pub timeout: Duration,
}

/// What a check found.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SettingsError {
    /// Configuration that cannot be right in any mode: it stops the start.
    #[error("{0}")]
    Wrong(String),
}

/// The settings checked: what the connection needs, and the failures of the deployment
/// requirements, which stop a `production` start and are warnings in `development`.
#[derive(Debug, Clone)]
pub struct Checked {
    /// The URL.
    pub url: String,
    /// The password, read from its file.
    pub password: Option<String>,
    /// The authority, read from its file (PEM).
    pub ca: Option<Vec<u8>>,
    /// `cache.valkey_timeout`.
    pub timeout: Duration,
    /// Deployment requirements the settings fail (0056 §10 line 3).
    pub failures: Vec<String>,
}

impl Settings {
    /// Checks the settings and reads their files. `None` where no Valkey is configured.
    ///
    /// # Errors
    /// [`SettingsError::Wrong`] for what cannot be right whatever the mode: a URL that is
    /// not a `redis://` or `rediss://` URL, a CA file without `rediss://`, a password or CA
    /// file that cannot be read, a password or CA file without a URL, a zero timeout.
    pub fn check(&self) -> Result<Option<Checked>, SettingsError> {
        let wrong = |s: String| SettingsError::Wrong(s);
        let Some(url) = self.url.as_deref().filter(|u| !u.is_empty()) else {
            if self.password_file.is_some() || self.ca_file.is_some() {
                return Err(wrong(
                    "--cache-valkey-password-file and --cache-valkey-ca-file need --cache-valkey-url"
                        .into(),
                ));
            }
            return Ok(None);
        };
        let tls = url.starts_with("rediss://");
        if !tls && !url.starts_with("redis://") {
            return Err(wrong(
                "--cache-valkey-url is a redis:// or rediss:// URL (03 §9.2)".into(),
            ));
        }
        redis::IntoConnectionInfo::into_connection_info(url)
            .map_err(|e| wrong(format!("--cache-valkey-url: {e}")))?;
        if self.ca_file.is_some() && !tls {
            return Err(wrong(
                "--cache-valkey-ca-file is for a rediss:// --cache-valkey-url".into(),
            ));
        }
        if self.timeout.is_zero() {
            return Err(wrong("--cache-valkey-timeout is more than zero".into()));
        }
        let read = |path: &Path, what: &str| {
            std::fs::read(path).map_err(|e| wrong(format!("{what} {}: {e}", path.display())))
        };
        let password = self
            .password_file
            .as_deref()
            .map(|p| {
                read(p, "--cache-valkey-password-file")
                    .map(|b| String::from_utf8_lossy(&b).trim().to_string())
            })
            .transpose()?;
        let ca = self
            .ca_file
            .as_deref()
            .map(|p| read(p, "--cache-valkey-ca-file"))
            .transpose()?;

        let mut failures = Vec::new();
        let internal = is_internal_url(url);
        if url_has_password(url) {
            failures.push(
                "--cache-valkey-url carries a password: secrets come from files \
                 (--cache-valkey-password-file; 0033 §12)"
                    .to_string(),
            );
        }
        if let Some(path) = &self.password_file {
            if readable_by_others(path) {
                failures.push(format!(
                    "{} is readable by others than its owner (0056 §10)",
                    path.display()
                ));
            }
        } else if !internal {
            failures.push(
                "--cache-valkey-url names a Valkey that is neither at an internal address nor \
                 given a password (--cache-valkey-password-file; 0056 §10)"
                    .to_string(),
            );
        }
        if !internal && !tls {
            failures.push(
                "--cache-valkey-url names a Valkey that is neither at an internal address nor \
                 reached over TLS (rediss://; 0056 §10)"
                    .to_string(),
            );
        }
        Ok(Some(Checked {
            url: url.to_string(),
            password,
            ca,
            timeout: self.timeout,
            failures,
        }))
    }
}

/// Parses `cache.valkey_timeout`: a whole number with `ms` or `s`, or milliseconds alone.
///
/// # Errors
/// Anything else.
pub fn parse_timeout(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (n, unit) = if let Some(n) = s.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1000)
    } else {
        (s, 1)
    };
    n.trim()
        .parse::<u64>()
        .map(|n| Duration::from_millis(n * unit))
        .map_err(|_| format!("`{s}` is not a duration such as 250ms or 1s"))
}

/// Whether a Valkey URL carries a password of its own, which belongs in a file (0033 §12).
fn url_has_password(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or_default();
    authority
        .rsplit_once('@')
        .and_then(|(userinfo, _)| userinfo.split_once(':'))
        .is_some_and(|(_, p)| !p.is_empty())
}

/// Whether a Valkey URL names an internal address (0056 §10 line 3): a literal loopback,
/// private, shared or link-local address, or `localhost`. A name is not resolved: a Valkey
/// reached by name is given a password and TLS.
fn is_internal_url(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = host.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(is_internal_address)
}

/// An internal address: loopback, private, shared (100.64/10) or link-local; for IPv6,
/// loopback, unique local or link-local. As the web tier judges one (0057 §4).
fn is_internal_address(ip: std::net::IpAddr) -> bool {
    match ip.to_canonical() {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        }
        std::net::IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Whether a file's mode lets its group or anyone else read it.
fn readable_by_others(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o044 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_TIMEOUT, Settings, SettingsError, parse_timeout};
    use std::time::Duration;

    fn settings(url: &str) -> Settings {
        Settings {
            url: Some(url.into()),
            timeout: DEFAULT_TIMEOUT,
            ..Settings::default()
        }
    }

    fn secret(name: &str, mode: u32) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("ts-cache-{name}-{}", std::process::id()));
        std::fs::write(&path, "pw\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        path
    }

    // 03 §9.2: unset, there is no L1.
    #[test]
    fn unset_is_no_l1() {
        let s = Settings {
            timeout: DEFAULT_TIMEOUT,
            ..Settings::default()
        };
        assert!(s.check().unwrap().is_none());
    }

    // 03 §9.2: a Valkey at a literal internal address needs neither a password nor TLS.
    #[test]
    fn an_internal_valkey_passes() {
        for url in [
            "redis://127.0.0.1:6379/0",
            "redis://localhost/1",
            "redis://10.0.0.5",
            "redis://[::1]:6379",
        ] {
            let c = settings(url).check().unwrap().unwrap();
            assert!(c.failures.is_empty(), "{url}: {:?}", c.failures);
        }
    }

    // 03 §9.2; 0056 §10 line 3: a Valkey named by host name, or at a public address,
    // needs a password and TLS.
    #[test]
    fn a_valkey_not_internal_needs_a_password_and_tls() {
        let c = settings("redis://cache.example.org:6379")
            .check()
            .unwrap()
            .unwrap();
        assert_eq!(c.failures.len(), 2, "{:?}", c.failures);
        let pw = secret("pw-ok", 0o600);
        let c = Settings {
            password_file: Some(pw.clone()),
            ..settings("rediss://cache.example.org:6380")
        }
        .check()
        .unwrap()
        .unwrap();
        assert!(c.failures.is_empty(), "{:?}", c.failures);
        assert_eq!(c.password.as_deref(), Some("pw"));
        std::fs::remove_file(pw).unwrap();
    }

    // 0033 §12: a password belongs in a file, not the URL, and the file is the owner's.
    #[test]
    fn secrets_come_from_files_their_owner_alone_reads() {
        let c = settings("redis://:hunter2@127.0.0.1")
            .check()
            .unwrap()
            .unwrap();
        assert_eq!(c.failures.len(), 1);
        #[cfg(unix)]
        {
            let pw = secret("pw-open", 0o644);
            let c = Settings {
                password_file: Some(pw.clone()),
                ..settings("redis://127.0.0.1")
            }
            .check()
            .unwrap()
            .unwrap();
            assert_eq!(c.failures.len(), 1, "{:?}", c.failures);
            std::fs::remove_file(pw).unwrap();
        }
    }

    // 0119 §1: configuration that cannot be right stops the start in any mode.
    #[test]
    fn configuration_that_cannot_be_right_is_refused() {
        let wrong = |s: Settings| matches!(s.check(), Err(SettingsError::Wrong(_)));
        assert!(wrong(settings("http://127.0.0.1")));
        assert!(wrong(Settings {
            ca_file: Some("/nonexistent".into()),
            ..settings("redis://127.0.0.1")
        }));
        assert!(wrong(Settings {
            password_file: Some("/nonexistent/pw".into()),
            ..settings("redis://127.0.0.1")
        }));
        assert!(wrong(Settings {
            timeout: Duration::ZERO,
            ..settings("redis://127.0.0.1")
        }));
        assert!(wrong(Settings {
            password_file: Some("/x".into()),
            timeout: DEFAULT_TIMEOUT,
            ..Settings::default()
        }));
    }

    #[test]
    fn timeouts() {
        assert_eq!(parse_timeout("250ms"), Ok(Duration::from_millis(250)));
        assert_eq!(parse_timeout("2s"), Ok(Duration::from_secs(2)));
        assert_eq!(parse_timeout("100"), Ok(Duration::from_millis(100)));
        assert!(parse_timeout("soon").is_err());
    }
}
