//! Network glue of the assembly: one listener over the broker's IPC and TLS listeners, one
//! dialer that picks IPC or TLS, and admission of local IPC peers by `[[local_user]]`.

use async_trait::async_trait;
use lr_abstractions::{Dialer, Listener, Peer, PeerAccess, Transport, TransportError};
use lr_broker::policy::LocalUserEntry;
use lr_broker::{LocalAdmission, LocalClient};
use lr_core::Endpoint;
use lr_net::{ClientKey, LocalUser, LocalUsers, SocketWarnings, TlsDialer};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

/// Several listeners seen as one; more can be added while it runs (the TLS listener starts when
/// the first join code is issued, spec 3.8).
pub struct MergedListener {
    tx: mpsc::Sender<Result<Box<dyn Transport>, TransportError>>,
    rx: Mutex<mpsc::Receiver<Result<Box<dyn Transport>, TransportError>>>,
    tasks: std::sync::Mutex<Vec<JoinHandle<()>>>,
}

impl Default for MergedListener {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel(16);
        MergedListener {
            tx,
            rx: Mutex::new(rx),
            tasks: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl MergedListener {
    /// Accepts from `inner` too, until it closes.
    pub fn add(&self, inner: Arc<dyn Listener>) {
        let tx = self.tx.clone();
        let task = tokio::spawn(async move {
            loop {
                match inner.accept().await {
                    Ok(t) => {
                        if tx.send(Ok(t)).await.is_err() {
                            return;
                        }
                    }
                    Err(TransportError::Closed) => return,
                    Err(e) => {
                        if tx.send(Err(e)).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(task);
    }
}

impl Drop for MergedListener {
    fn drop(&mut self) {
        for t in self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            t.abort();
        }
    }
}

#[async_trait]
impl Listener for MergedListener {
    async fn accept(&self) -> Result<Box<dyn Transport>, TransportError> {
        self.rx
            .lock()
            .await
            .recv()
            .await
            .unwrap_or(Err(TransportError::Closed))
    }
}

/// Dials local IPC when no fingerprint is given and TLS with the pinned fingerprint otherwise.
pub struct RoutingDialer {
    /// Local IPC.
    pub ipc: Arc<dyn Dialer>,
    /// TLS to joined brokers.
    pub tls: Arc<dyn Dialer>,
}

#[async_trait]
impl Dialer for RoutingDialer {
    async fn dial(
        &self,
        address: &str,
        fingerprint: Option<&str>,
    ) -> Result<Box<dyn Transport>, TransportError> {
        match fingerprint {
            None => self.ipc.dial(address, None).await,
            Some(f) => self.tls.dial(address, Some(f)).await,
        }
    }
}

/// TLS with the participant key of a file. The key appears with the first join, which may come
/// while the role runs, so it is read at the first dial that finds it.
pub struct KeyFileDialer {
    key: PathBuf,
    warnings: Arc<SocketWarnings>,
    tls: OnceLock<TlsDialer>,
}

impl KeyFileDialer {
    /// A dialer for the key at `key`; a key that is already there and cannot be read is an error.
    pub fn new(key: PathBuf, warnings: Arc<SocketWarnings>) -> Result<KeyFileDialer, String> {
        let dialer = KeyFileDialer {
            key,
            warnings,
            tls: OnceLock::new(),
        };
        if dialer.key.exists() {
            dialer.tls()?;
        }
        Ok(dialer)
    }

    fn tls(&self) -> Result<&TlsDialer, String> {
        if let Some(tls) = self.tls.get() {
            return Ok(tls);
        }
        let key =
            ClientKey::load(&self.key).map_err(|e| format!("{}: {e}", self.key.display()))?;
        let tls = TlsDialer::new(Arc::new(key)).with_warnings(self.warnings.clone());
        Ok(self.tls.get_or_init(|| tls))
    }
}

#[async_trait]
impl Dialer for KeyFileDialer {
    async fn dial(
        &self,
        address: &str,
        fingerprint: Option<&str>,
    ) -> Result<Box<dyn Transport>, TransportError> {
        if self.tls.get().is_none() && !self.key.exists() {
            return Err(TransportError::Refused(
                "this participant has no key for TLS brokers yet (join first)".into(),
            ));
        }
        let tls = self.tls().map_err(TransportError::Refused)?;
        tls.dial(address, fingerprint).await
    }
}

/// Dials the broker of this machine where it is at the moment of each dial: the address
/// `default` stands for it, and `resolve` says where it is now (the broker service's socket
/// appears when the service starts). Every other address is dialed as it is.
pub struct LocalBrokerDialer {
    inner: Arc<dyn Dialer>,
    default: String,
    resolve: Box<dyn Fn() -> String + Send + Sync>,
}

impl LocalBrokerDialer {
    /// A dialer over `inner`.
    pub fn new(
        inner: Arc<dyn Dialer>,
        default: String,
        resolve: impl Fn() -> String + Send + Sync + 'static,
    ) -> LocalBrokerDialer {
        LocalBrokerDialer {
            inner,
            default,
            resolve: Box::new(resolve),
        }
    }
}

#[async_trait]
impl Dialer for LocalBrokerDialer {
    async fn dial(
        &self,
        address: &str,
        fingerprint: Option<&str>,
    ) -> Result<Box<dyn Transport>, TransportError> {
        if fingerprint.is_some() || address != self.default {
            return self.inner.dial(address, fingerprint).await;
        }
        let now = (self.resolve)();
        let named = |e: String| {
            if now == address {
                e
            } else {
                format!("{now}: {e}")
            }
        };
        self.inner.dial(&now, None).await.map_err(|e| match e {
            TransportError::Unreachable(e) => TransportError::Unreachable(named(e)),
            TransportError::Io(e) => TransportError::Io(named(e)),
            other => other,
        })
    }
}

/// Whether an OS user administers this machine.
pub type AdminCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Admits local IPC peers named in `[[local_user]]` with the OS rules of `lr-net` (bare Windows
/// names are local accounts of this computer, SIDs allowed), plus the broker owners: the OS
/// users with rights on the broker's state directory (spec 3.5, 3.9) — the account the broker
/// runs as (a person, or the service account) and the administrators of the machine. Only
/// local IPC peers come here; network peers never become owners.
pub struct NetAdmission {
    owners: Vec<String>,
    admin: AdminCheck,
    known: std::sync::Mutex<std::collections::HashMap<String, bool>>,
}

impl NetAdmission {
    /// Admission with these OS users (kernel spelling) as broker owners, and no administrator.
    pub fn new(owners: Vec<String>) -> NetAdmission {
        NetAdmission {
            owners,
            admin: Arc::new(|_| false),
            known: Default::default(),
        }
    }

    /// The same admission where users `admin` says administer this machine are owners too
    /// (normally [`lr_net::is_machine_admin`]); answers are remembered per user.
    pub fn with_admins(mut self, admin: AdminCheck) -> NetAdmission {
        self.admin = admin;
        self
    }

    fn is_owner(&self, os_user: &str) -> bool {
        if self.owners.iter().any(|o| same(o, os_user)) {
            return true;
        }
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(answer) = known.get(os_user) {
            return *answer;
        }
        let answer = (self.admin)(os_user);
        known.insert(os_user.to_string(), answer);
        answer
    }
}

fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

impl LocalAdmission for NetAdmission {
    fn admit(&self, os_user: &str, users: &[LocalUserEntry]) -> Option<LocalClient> {
        let list = LocalUsers::new(
            users
                .iter()
                .map(|u| LocalUser {
                    name: u.name.clone(),
                    label: u.label.clone(),
                })
                .collect(),
        );
        let peer = Peer {
            endpoint: Endpoint::Ipc {
                os_user: os_user.to_string(),
            },
            key: None,
            access: PeerAccess::Local,
        };
        let listed = list.admit(&peer).ok();
        let owner = self.is_owner(os_user);
        if listed.is_none() && !owner {
            return None;
        }
        Some(LocalClient {
            key: format!("local:{os_user}"),
            label: listed.map(|c| c.label).unwrap_or_default(),
            owner,
        })
    }
}
