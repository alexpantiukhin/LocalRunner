use crate::engine::{BrokerEvent, Event, Shared};
use crate::limits::OUT_FRAMES;
use lr_abstractions::{Frame, Level, Transport};
use lr_core::{Timestamp, Zone};
use lr_proto::{
    receive, BrokerToHub, Hello, HubToBroker, PeerKind, Received, HEARTBEAT_INTERVAL_S,
    MISSED_HEARTBEATS_OFFLINE, PROTOCOL_VERSION,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Notify, OwnedSemaphorePermit, Semaphore};

const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

pub(crate) fn heartbeat() -> Duration {
    Duration::from_secs(HEARTBEAT_INTERVAL_S)
}

pub(crate) fn silence_limit() -> Duration {
    Duration::from_secs(HEARTBEAT_INTERVAL_S.saturating_mul(u64::from(MISSED_HEARTBEATS_OFFLINE)))
}

/// Bytes of one log read the hub holds for a reader slower than the broker.
pub const LOG_READ_BYTES: usize = 64 * 1024 * 1024;

type Key = (String, u64);

pub(crate) struct Held {
    pub(crate) msg: BrokerToHub,
    pub(crate) room: OwnedSemaphorePermit,
}

struct Stream {
    tx: mpsc::UnboundedSender<Held>,
    room: Arc<Semaphore>,
}

impl Stream {
    fn hold(&self, msg: BrokerToHub, size: usize) -> bool {
        let need = size.saturating_add(std::mem::size_of::<Held>());
        u32::try_from(need)
            .ok()
            .and_then(|n| self.room.clone().try_acquire_many_owned(n).ok())
            .is_some_and(|room| self.tx.send(Held { msg, room }).is_ok())
    }
}

pub(crate) struct Pending {
    log_read_bytes: usize,
    waiting: Mutex<HashMap<Key, oneshot::Sender<BrokerToHub>>>,
    streams: Mutex<HashMap<Key, Stream>>,
    silent: Mutex<HashMap<String, Timestamp>>,
}

/// A question to a broker that nobody waits for once this is dropped.
pub(crate) struct Question<'a> {
    pending: &'a Pending,
    broker: String,
    req: u64,
}

impl Question<'_> {
    pub(crate) fn broker(&self) -> &str {
        &self.broker
    }

    /// The broker did not answer in time: choices do not wait for it until it answers any
    /// capability query, reconnects, or `until` comes.
    pub(crate) fn unanswered(self, until: Timestamp) {
        let pending = self.pending;
        if let Ok(mut waiting) = pending.waiting.lock() {
            if waiting.remove(&key(&self.broker, self.req)).is_some() {
                if let Ok(mut silent) = pending.silent.lock() {
                    silent.insert(self.broker.clone(), until);
                }
            }
        }
    }
}

impl Drop for Question<'_> {
    fn drop(&mut self) {
        self.pending.forget(self.req, &self.broker);
    }
}

fn key(broker: &str, req: u64) -> Key {
    (broker.to_string(), req)
}

impl Pending {
    pub(crate) fn new(log_read_bytes: usize) -> Pending {
        Pending {
            log_read_bytes,
            waiting: Mutex::default(),
            streams: Mutex::default(),
            silent: Mutex::default(),
        }
    }

    pub(crate) fn stream(&self, req: u64, broker: &str) -> mpsc::UnboundedReceiver<Held> {
        let (tx, rx) = mpsc::unbounded_channel();
        let room = Arc::new(Semaphore::new(self.log_read_bytes));
        if let Ok(mut s) = self.streams.lock() {
            s.insert(key(broker, req), Stream { tx, room });
        }
        rx
    }

    pub(crate) fn forget_stream(&self, req: u64, broker: &str) {
        if let Ok(mut s) = self.streams.lock() {
            s.remove(&key(broker, req));
        }
    }

    fn close_streams(&self, broker: &str) {
        if let Ok(mut s) = self.streams.lock() {
            s.retain(|(b, _), _| b != broker);
        }
    }

    fn feed(&self, broker: &str, req: u64, msg: BrokerToHub, size: usize) -> Option<BrokerToHub> {
        let Ok(mut s) = self.streams.lock() else {
            return Some(msg);
        };
        let k = key(broker, req);
        let Some(stream) = s.get(&k) else {
            return Some(msg);
        };
        if !stream.hold(msg, size) {
            s.remove(&k);
        }
        None
    }

    pub(crate) fn ask(
        &self,
        req: u64,
        broker: &str,
    ) -> (Question<'_>, oneshot::Receiver<BrokerToHub>) {
        let rx = self.register(req, broker);
        let question = Question {
            pending: self,
            broker: broker.to_string(),
            req,
        };
        (question, rx)
    }

    pub(crate) fn is_silent(&self, broker: &str, now: Timestamp) -> bool {
        self.silent
            .lock()
            .is_ok_and(|s| s.get(broker).is_some_and(|until| *until > now))
    }

    fn heard(&self, broker: &str) {
        if let Ok(mut s) = self.silent.lock() {
            s.remove(broker);
        }
    }

    pub(crate) fn register(&self, req: u64, broker: &str) -> oneshot::Receiver<BrokerToHub> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut w) = self.waiting.lock() {
            w.insert(key(broker, req), tx);
        }
        rx
    }

    pub(crate) fn forget(&self, req: u64, broker: &str) {
        if let Ok(mut w) = self.waiting.lock() {
            w.remove(&key(broker, req));
        }
    }

    pub(crate) fn deliver(&self, broker: &str, req: u64, msg: BrokerToHub) {
        let waiter = self
            .waiting
            .lock()
            .ok()
            .and_then(|mut w| w.remove(&key(broker, req)));
        if matches!(msg, BrokerToHub::CapabilitiesReply(_)) {
            self.heard(broker);
        }
        if let Some(tx) = waiter {
            let _ = tx.send(msg);
        }
    }
}

#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) name: String,
    pub(crate) address: String,
    pub(crate) fingerprint: Option<String>,
}

pub(crate) fn spawn(
    target: Target,
    shared: Arc<Shared>,
    events: mpsc::Sender<Event>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move { run(target, shared, events).await })
}

async fn run(target: Target, shared: Arc<Shared>, events: mpsc::Sender<Event>) {
    let mut backoff = BACKOFF_MIN;
    loop {
        if events.is_closed() {
            return;
        }
        match shared
            .dialer
            .dial(&target.address, target.fingerprint.as_deref())
            .await
        {
            Ok(t) => {
                let t: Arc<dyn Transport> = Arc::from(t);
                if session(&target, &shared, &events, t).await {
                    backoff = BACKOFF_MIN;
                }
            }
            Err(e) => shared.diag(
                Level::Debug,
                "broker unreachable",
                &[("broker", &target.name), ("error", &e.to_string())],
            ),
        }
        shared.clock.sleep(backoff).await;
        backoff = backoff.saturating_mul(2).min(BACKOFF_MAX);
    }
}

pub(crate) async fn send_within(shared: &Shared, t: &dyn Transport, frame: Frame) -> bool {
    tokio::select! {
        r = t.send(frame) => r.is_ok(),
        _ = shared.clock.sleep(silence_limit()) => false,
    }
}

async fn first_frame(shared: &Shared, t: &dyn Transport) -> Option<BrokerToHub> {
    let frame = tokio::select! {
        r = t.recv() => r.ok()?,
        _ = shared.clock.sleep(silence_limit()) => return None,
    };
    match receive::<BrokerToHub>(frame.as_bytes(), PeerKind::Network) {
        Ok(Received::Message(m)) => Some(m),
        _ => None,
    }
}

async fn session(
    target: &Target,
    shared: &Arc<Shared>,
    events: &mpsc::Sender<Event>,
    t: Arc<dyn Transport>,
) -> bool {
    let hello = HubToBroker::Hello(Hello {
        version: PROTOCOL_VERSION,
        name: shared.name.clone(),
        capabilities: None,
        slot_only: false,
    });
    let Ok(frame) = Frame::json(&hello) else {
        return false;
    };
    if !send_within(shared, t.as_ref(), frame).await {
        t.close().await;
        return false;
    }
    let (zone, version, exclusive_dir): (Option<Zone>, Option<String>, bool) =
        match first_frame(shared, t.as_ref()).await {
            Some(BrokerToHub::Welcome(w)) => (w.zone, w.broker_version, w.exclusive_dir),
            Some(BrokerToHub::Error(e)) => {
                shared.diag(
                    Level::Warn,
                    "broker refused the hub",
                    &[("broker", &target.name), ("error", &e.message)],
                );
                let _ = events
                    .send(Event::Broker(target.name.clone(), BrokerEvent::Refused(e)))
                    .await;
                t.close().await;
                return false;
            }
            _ => {
                t.close().await;
                return false;
            }
        };
    shared.diag(Level::Info, "broker connected", &[("broker", &target.name)]);
    shared.pending.heard(&target.name);
    let (out_tx, out_rx) = mpsc::channel(OUT_FRAMES);
    if let Some(f) = crate::bus::subscription(shared) {
        let _ = out_tx.try_send(f);
    }
    let kill = Arc::new(Notify::new());
    let connected = BrokerEvent::Connected {
        zone,
        version,
        exclusive_dir,
        out: out_tx,
        kill: kill.clone(),
    };
    if events
        .send(Event::Broker(target.name.clone(), connected))
        .await
        .is_err()
    {
        return true;
    }
    let connected_at = std::time::Instant::now();
    let reason = tokio::select! {
        _ = writer(shared, t.as_ref(), out_rx) => "the send side ended",
        _ = reader(target, shared, events, t.as_ref()) => "connection closed or unreadable",
        _ = kill.notified() => "closed by the hub: send queue full or a reconnect was asked",
    };
    let connected_for = format!("{}", connected_at.elapsed().as_secs());
    shared.diag(
        Level::Warn,
        "broker left the hub's list",
        &[
            ("broker", &target.name),
            ("reason", reason),
            ("connected_s", &connected_for),
        ],
    );
    shared.pending.close_streams(&target.name);
    t.close().await;
    let _ = events
        .send(Event::Broker(
            target.name.clone(),
            BrokerEvent::Disconnected,
        ))
        .await;
    true
}

async fn writer(shared: &Shared, t: &dyn Transport, mut out: mpsc::Receiver<Frame>) {
    loop {
        let frame = tokio::select! {
            f = out.recv() => match f {
                Some(f) => f,
                None => return,
            },
            _ = shared.clock.sleep(heartbeat()) => match Frame::json(&HubToBroker::Heartbeat) {
                Ok(f) => f,
                Err(_) => return,
            },
        };
        if !send_within(shared, t, frame).await {
            shared.diag(Level::Warn, "broker stopped reading, reconnecting", &[]);
            return;
        }
    }
}

async fn reader(target: &Target, shared: &Shared, events: &mpsc::Sender<Event>, t: &dyn Transport) {
    loop {
        let frame = tokio::select! {
            r = t.recv() => match r {
                Ok(f) => f,
                Err(_) => return,
            },
            _ = shared.clock.sleep(silence_limit()) => {
                shared.diag(Level::Warn, "broker silent, reconnecting", &[("broker", &target.name)]);
                return;
            }
        };
        let size = frame.as_bytes().len();
        let msg = match receive::<BrokerToHub>(frame.as_bytes(), PeerKind::Network) {
            Ok(Received::Message(m)) => m,
            Ok(Received::Ignored(_)) => continue,
            Err(e) => {
                shared.diag(
                    Level::Warn,
                    "message from broker refused",
                    &[("broker", &target.name), ("error", &e.to_string())],
                );
                continue;
            }
        };
        match msg {
            BrokerToHub::CapabilitiesReply(r) => {
                let req = r.req;
                shared
                    .pending
                    .deliver(&target.name, req, BrokerToHub::CapabilitiesReply(r));
            }
            BrokerToHub::ReadReply(a) => {
                let req = a.req;
                if let Some(msg) =
                    shared
                        .pending
                        .feed(&target.name, req, BrokerToHub::ReadReply(a), size)
                {
                    shared.pending.deliver(&target.name, req, msg);
                }
            }
            BrokerToHub::LogChunk(l) => {
                let req = l.req;
                shared
                    .pending
                    .feed(&target.name, req, BrokerToHub::LogChunk(l), size);
            }
            BrokerToHub::Event(e) => crate::bus::publish(shared, &target.name, e.event),
            BrokerToHub::Heartbeat | BrokerToHub::Welcome(_) | BrokerToHub::Joined(_) => {}
            other => {
                let event =
                    Event::Broker(target.name.clone(), BrokerEvent::Message(Box::new(other)));
                if events.send(event).await.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_proto::LogChunk;
    use tokio::sync::mpsc::error::TryRecvError;

    const MIB: usize = 1024 * 1024;

    fn feed(p: &Pending, text: usize) {
        let chunk = BrokerToHub::LogChunk(LogChunk {
            req: 1,
            text: "x".repeat(text),
            end: false,
        });
        p.feed("b", 1, chunk, text);
    }

    #[test]
    fn a_log_read_holds_64_mb_whatever_the_frame_size() {
        for text in [8 * 1024, 64 * 1024, 680 * 1024] {
            let p = Pending::new(LOG_READ_BYTES);
            let mut rx = p.stream(1, "b");
            for _ in 0..(128 * MIB / text) {
                feed(&p, text);
            }
            let mut held = 0;
            let end = loop {
                match rx.try_recv() {
                    Ok(_) => held += text,
                    Err(e) => break e,
                }
            };
            assert_eq!(end, TryRecvError::Disconnected, "frames of {text} bytes");
            assert!(
                (60 * MIB..=64 * MIB).contains(&held),
                "{held} bytes held in frames of {text} bytes"
            );
        }
    }

    #[test]
    fn a_log_read_that_keeps_up_is_not_limited_by_its_length() {
        let p = Pending::new(LOG_READ_BYTES);
        let mut rx = p.stream(1, "b");
        for _ in 0..300 {
            feed(&p, 680 * 1024);
            assert!(rx.try_recv().is_ok());
        }
    }

    #[test]
    fn frames_without_text_take_room_too() {
        let p = Pending::new(LOG_READ_BYTES);
        let mut rx = p.stream(1, "b");
        for _ in 0..MIB {
            feed(&p, 0);
        }
        while rx.try_recv().is_ok() {}
        assert_eq!(rx.try_recv().err(), Some(TryRecvError::Disconnected));
    }
}
