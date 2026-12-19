//! The console is always loopback HTTP. Each listener policy selects exactly
//! one LAN transport. Publication follows durable configuration and TLS setup.
mod identity;

use crate::storage::write_private_json;
use identity::{LocalAuthority, SavedAuthority, SuppliedCertificate};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

fn invalid(err: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err.to_string())
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Http,
    Https,
}

impl Mode {
    pub fn scheme(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CertificateFiles {
    pub host: String,
    pub chain: PathBuf,
    pub key: PathBuf,
}

// The file contains the intermediate signing key when using a local CA.
// Never serialize it in a console response, even on loopback.
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Settings {
    mode: Mode,
    external: Option<CertificateFiles>,
    local: Option<SavedAuthority>,
}

enum Endpoint {
    Http,
    Local(Box<LocalAuthority>),
    External(SuppliedCertificate),
}

pub(crate) struct Policy(Endpoint);

#[derive(Serialize)]
#[serde(tag = "source", rename_all = "lowercase")]
pub(crate) enum TlsDetails {
    Local {
        #[serde(rename = "caSha256")]
        ca_sha256: String,
    },
    External {
        host: String,
        #[serde(rename = "certSha256")]
        cert_sha256: String,
    },
}

impl Policy {
    fn prepare(settings: &mut Settings) -> io::Result<Arc<Self>> {
        let endpoint = match (settings.mode, settings.external.as_ref()) {
            (Mode::Http, _) => Endpoint::Http,
            (Mode::Https, Some(files)) => Endpoint::External(SuppliedCertificate::load(files)?),
            (Mode::Https, None) => {
                if settings.local.is_none() {
                    settings.local = Some(SavedAuthority::generate()?);
                }
                Endpoint::Local(Box::new(
                    settings.local.as_ref().expect("generated issuer").load()?,
                ))
            }
        };
        Ok(Arc::new(Self(endpoint)))
    }

    pub(crate) fn mode(&self) -> Mode {
        match self.0 {
            Endpoint::Http => Mode::Http,
            _ => Mode::Https,
        }
    }

    pub(crate) fn details(&self) -> Option<TlsDetails> {
        match &self.0 {
            Endpoint::Local(local) => Some(TlsDetails::Local {
                ca_sha256: local.fingerprint.clone(),
            }),
            Endpoint::External(ext) => Some(TlsDetails::External {
                host: ext.host.clone(),
                cert_sha256: ext.fingerprint.clone(),
            }),
            Endpoint::Http => None,
        }
    }

    pub(crate) fn root(&self) -> Option<&[u8]> {
        match &self.0 {
            Endpoint::Local(local) => Some(&local.root),
            _ => None,
        }
    }

    pub(crate) fn external_host(&self) -> Option<&str> {
        match &self.0 {
            Endpoint::External(ext) => Some(&ext.host),
            _ => None,
        }
    }

    pub(crate) fn acceptor(&self, ip: Ipv4Addr) -> io::Result<TlsAcceptor> {
        match &self.0 {
            Endpoint::Local(local) => local.acceptor(ip),
            Endpoint::External(ext) => Ok(ext.tls.clone()),
            Endpoint::Http => Err(io::Error::other("HTTPS is not active")),
        }
    }
}

#[derive(Default)]
pub struct LaunchOptions {
    pub mode: Option<Mode>,
    pub certificate: Option<CertificateFiles>,
    pub local_certificate: bool,
}

pub struct Transport {
    path: Option<PathBuf>,
    settings: Settings,
    live: watch::Sender<Arc<Policy>>,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            path: None,
            settings: Settings::default(),
            live: watch::channel(Arc::new(Policy(Endpoint::Http))).0,
        }
    }
}

impl Transport {
    pub fn load(path: impl AsRef<Path>, options: LaunchOptions) -> io::Result<Self> {
        let path = path.as_ref();
        let existed = match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => true,
            Ok(_) => return Err(invalid("transport settings must be a regular file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        let mut settings: Settings = if existed {
            let file = fs::File::open(path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
                    file.set_permissions(fs::Permissions::from_mode(0o600))?;
                }
            }
            serde_json::from_reader(file)?
        } else {
            Settings::default()
        };
        if settings.mode == Mode::Https && settings.local.is_none() && settings.external.is_none() {
            return Err(invalid("missing saved HTTPS identity"));
        }
        let mut changed = false;
        if let Some(mode) = options.mode {
            changed |= settings.mode != mode;
            settings.mode = mode;
        }
        if options.local_certificate {
            changed |= settings.external.take().is_some();
        }
        if let Some(files) = options.certificate {
            changed |= settings.external.as_ref() != Some(&files);
            settings.external = Some(files);
        }
        let policy = Policy::prepare(&mut settings)?;
        if changed {
            write_private_json(path, &settings)?;
        }
        Ok(Self {
            path: Some(path.to_owned()),
            settings,
            live: watch::channel(policy).0,
        })
    }

    pub fn mode(&self) -> Mode {
        self.settings.mode
    }

    pub(crate) fn current(&self) -> Arc<Policy> {
        self.live.borrow().clone()
    }
    pub(crate) fn subscribe(&self) -> watch::Receiver<Arc<Policy>> {
        self.live.subscribe()
    }

    pub(crate) fn switch(&mut self, mode: Mode) -> io::Result<bool> {
        if self.mode() == mode {
            return Ok(false);
        }
        let mut next = self.settings.clone();
        next.mode = mode;
        let policy = Policy::prepare(&mut next)?;
        if let Some(path) = self.path.as_ref() {
            write_private_json(path, &next)?;
        }
        self.settings = next;
        self.live.send_replace(policy);
        Ok(true)
    }
}

impl LaunchOptions {
    pub fn parse(args: impl IntoIterator<Item = String>) -> io::Result<Self> {
        let mut args = args.into_iter();
        let mut mode = None;
        let (mut host, mut chain, mut key) = (None, None, None);
        let mut local = false;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--http" | "--https" if mode.is_none() => {
                    mode = Some(if arg == "--http" {
                        Mode::Http
                    } else {
                        Mode::Https
                    });
                }
                "--local-cert" if !local => local = true,
                "--tls-host" | "--tls-cert" | "--tls-key" => {
                    let value = args
                        .next()
                        .filter(|s| !s.is_empty() && !s.starts_with("--"))
                        .ok_or_else(|| invalid(format!("missing value for {arg}")))?;
                    match arg.as_str() {
                        "--tls-host" if host.is_none() => host = Some(value),
                        "--tls-cert" if chain.is_none() => {
                            chain = Some(std::path::absolute(value)?)
                        }
                        "--tls-key" if key.is_none() => key = Some(std::path::absolute(value)?),
                        _ => return Err(invalid(format!("duplicate {arg}"))),
                    }
                }
                _ => return Err(invalid(format!("unknown or conflicting option {arg}"))),
            }
        }
        let certificate = match (host, chain, key) {
            (None, None, None) => None,
            (Some(host), Some(chain), Some(key)) if !local => {
                Some(CertificateFiles { host, chain, key })
            }
            _ => {
                return Err(invalid(
                    "use --local-cert or supply --tls-host, --tls-cert and --tls-key together",
                ))
            }
        };
        if local || certificate.is_some() {
            if mode == Some(Mode::Http) {
                return Err(invalid("TLS options require HTTPS"));
            }
            mode = Some(Mode::Https);
        }
        Ok(Self {
            mode,
            certificate,
            local_certificate: local,
        })
    }
}
