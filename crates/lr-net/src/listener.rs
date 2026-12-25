use crate::auth::{accept_proof, Admit, KeyGate};
use crate::error::NetError;
use crate::fingerprint::Fingerprint;
use crate::listen_addr::ListenAddr;
use crate::slots::{Limits, Slot, Slots};
use crate::stream::StreamTransport;
use crate::tls::{channel_binding, BrokerIdentity};
use crate::unsent::{bound_unsent, SocketWarnings};
use async_trait::async_trait;
use lr_abstractions::{Listener, Peer, PeerAccess, Transport, TransportError};
use lr_core::Endpoint;
use lr_proto::{ProtocolError, ProtocolErrorCode};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

/// The broker's TLS listener (spec 3.8, 3.9). Every accepted connection has passed TLS with
/// the broker certificate and the signed-nonce key proof; the peer is its source address, the
/// proven key and its [`PeerAccess`]. Handshakes run in background tasks under the
/// [`Limits`], so a slow or flooding peer delays no other. A handshake keeps its slot until
/// the role took the transport; one the role does not take within `handover_timeout` is
/// closed.
pub struct TlsListener {
    local: SocketAddr,
    ready: Mutex<mpsc::Receiver<StreamTransport>>,
    task: JoinHandle<()>,
    released: watch::Receiver<bool>,
    freed: watch::Receiver<u64>,
}

/// The bound socket and, dropped after it, the signal that the port is free again.
struct Bound {
    tcp: TcpListener,
    _released: Released,
}

struct Released(watch::Sender<bool>);

impl Drop for Released {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

struct Shared {
    acceptor: TlsAcceptor,
    own: Fingerprint,
    gate: Arc<dyn KeyGate>,
    slots: Arc<Slots>,
    warnings: Arc<SocketWarnings>,
}

impl TlsListener {
    /// Binds `addr` with the default [`Limits`] and starts accepting. Keys are judged by
    /// `gate` after their proof.
    pub async fn bind(
        addr: ListenAddr,
        identity: &BrokerIdentity,
        gate: Arc<dyn KeyGate>,
    ) -> Result<TlsListener, NetError> {
        TlsListener::bind_with(addr, identity, gate, Limits::default()).await
    }

    /// Like [`TlsListener::bind`], reporting refused socket options to `warnings`.
    pub async fn bind_warned(
        addr: ListenAddr,
        identity: &BrokerIdentity,
        gate: Arc<dyn KeyGate>,
        warnings: Arc<SocketWarnings>,
    ) -> Result<TlsListener, NetError> {
        TlsListener::bind_all(addr, identity, gate, Limits::default(), warnings).await
    }

    /// Like [`TlsListener::bind`] with explicit limits.
    pub async fn bind_with(
        addr: ListenAddr,
        identity: &BrokerIdentity,
        gate: Arc<dyn KeyGate>,
        limits: Limits,
    ) -> Result<TlsListener, NetError> {
        let silent = Arc::new(SocketWarnings::silent());
        TlsListener::bind_all(addr, identity, gate, limits, silent).await
    }

    async fn bind_all(
        addr: ListenAddr,
        identity: &BrokerIdentity,
        gate: Arc<dyn KeyGate>,
        limits: Limits,
        warnings: Arc<SocketWarnings>,
    ) -> Result<TlsListener, NetError> {
        let tcp = TcpListener::bind(addr.socket_addr()).await?;
        let local = tcp.local_addr()?;
        let slots = Slots::new(limits);
        let freed = slots.freed();
        let shared = Arc::new(Shared {
            acceptor: TlsAcceptor::from(identity.server_config()?),
            own: identity.fingerprint(),
            gate,
            slots,
            warnings,
        });
        let (tx, rx) = mpsc::channel(1);
        let (released_tx, released) = watch::channel(false);
        let bound = Bound {
            tcp,
            _released: Released(released_tx),
        };
        let task = tokio::spawn(accept_loop(bound, shared, tx));
        Ok(TlsListener {
            local,
            ready: Mutex::new(rx),
            task,
            released,
            freed,
        })
    }

    /// The bound address (the real port when bound to port 0).
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// A counter that grows by one every time a joining connection gives its slot back;
    /// waiting for it to move tells a caller that a joining slot is free again.
    pub fn slot_releases(&self) -> watch::Receiver<u64> {
        self.freed.clone()
    }

    /// Stops accepting at once; [`TlsListener::closed`] says when the port is free.
    pub fn close(&self) {
        self.task.abort();
    }

    /// Waits until the listening socket is closed and its port can be bound again; it only
    /// ends after [`TlsListener::close`] (or the drop of the listener).
    pub async fn closed(&self) {
        let mut released = self.released.clone();
        let _ = released.wait_for(|freed| *freed).await;
    }
}

impl Drop for TlsListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn accept_loop(bound: Bound, shared: Arc<Shared>, tx: mpsc::Sender<StreamTransport>) {
    loop {
        let (stream, from) = match bound.tcp.accept().await {
            Ok(x) => x,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let ip = from.ip().to_canonical();
        let Some(slot) = shared.slots.acquire(ip) else {
            drop(stream);
            continue;
        };
        let (shared, tx) = (shared.clone(), tx.clone());
        tokio::spawn(async move {
            let limits = shared.slots.limits().clone();
            let done =
                tokio::time::timeout(limits.handshake_timeout, handshake(stream, ip, &shared))
                    .await;
            if let Ok(Some(transport)) = done {
                let _ = tokio::time::timeout(limits.handover_timeout, tx.send(transport)).await;
            }
            drop(slot);
        });
    }
}

async fn handshake(
    stream: TcpStream,
    ip: std::net::IpAddr,
    shared: &Shared,
) -> Option<StreamTransport> {
    let _ = stream.set_nodelay(true);
    bound_unsent(&stream, &shared.warnings);
    let mut tls = shared.acceptor.accept(stream).await.ok()?;
    let binding = channel_binding(tls.get_ref().1).ok()?;
    let gate = JoiningGate {
        inner: shared.gate.as_ref(),
        slots: &shared.slots,
        ip,
        slot: std::sync::Mutex::new(None),
    };
    let proof = accept_proof(&mut tls, &shared.own, &binding, &gate).await;
    let (key, admit) = match proof {
        Ok(x) => x,
        Err(_) => {
            let _ = tls.shutdown().await;
            return None;
        }
    };
    let access = match admit {
        Admit::Member => {
            shared.slots.remember(ip);
            PeerAccess::Member
        }
        _ => PeerAccess::Joining,
    };
    let peer = Peer {
        endpoint: Endpoint::Addr(ip),
        key: Some(key),
        access,
    };
    let transport = StreamTransport::new(tls, peer);
    if access != PeerAccess::Joining {
        return Some(transport);
    }
    let slot = gate.slot.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    let limits = shared.slots.limits();
    Some(transport.join_only(limits.join_timeout, limits.joining_lifetime, slot))
}

struct JoiningGate<'a> {
    inner: &'a dyn KeyGate,
    slots: &'a Arc<Slots>,
    ip: std::net::IpAddr,
    slot: std::sync::Mutex<Option<Slot>>,
}

#[async_trait]
impl KeyGate for JoiningGate<'_> {
    async fn admit(&self, public_key: &str) -> Admit {
        match self.inner.admit(public_key).await {
            Admit::Joining => match self.slots.acquire_joining(self.ip) {
                Some(slot) => {
                    *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(slot);
                    Admit::Joining
                }
                None => Admit::Refused(ProtocolError {
                    code: ProtocolErrorCode::RateLimited,
                    message: "too many joining connections; try again later".into(),
                    supported: None,
                }),
            },
            other => other,
        }
    }
}

#[async_trait]
impl Listener for TlsListener {
    async fn accept(&self) -> Result<Box<dyn Transport>, TransportError> {
        let mut ready = self.ready.lock().await;
        match ready.recv().await {
            Some(t) => Ok(Box::new(t)),
            None => Err(TransportError::Closed),
        }
    }
}
