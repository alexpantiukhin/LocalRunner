use lr_abstractions::fakes::FakeNetwork;
use lr_abstractions::{Frame, Listener, Peer, PeerAccess, Transport};
use lr_core::{Endpoint, JobId, JobState, Leftover, MachineRef, Timestamp, Zone};
use lr_proto::{
    decode, Accepted, BrokerLoad, BrokerToHub, CapabilitiesQuery, CapabilitiesReply, Chunk,
    HubCancel, HubToBroker, IntakeRefusal, JobResult, NotWaiting, Order, ProtocolError, ReasonCode,
    Rejected, Returned, RunnerCaps, StartedNotice, Welcome, WindowLoad, WireCapabilities,
    PROTOCOL_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

#[derive(Clone)]
pub enum OnOrder {
    Accept,
    Reject(ReasonCode, String),
    Silent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OnWithdraw {
    Return,
    NotWaiting,
    Ignore,
}

#[derive(Clone)]
pub struct Script {
    pub runners: Vec<RunnerCaps>,
    pub answer_queries: bool,
    pub on_order: OnOrder,
    pub refuse: Option<ProtocolError>,
    pub start_now: Option<bool>,
    pub refusal: Option<IntakeRefusal>,
    pub on_withdraw: OnWithdraw,
    pub load: Option<BrokerLoad>,
    pub more_loads: Vec<WindowLoad>,
    pub leftover: Option<Leftover>,
    pub capacity: Option<usize>,
    pub exclusive_dir: bool,
    pub variant_programs: bool,
    pub speed_formulas: bool,
    pub wait: Option<String>,
}

fn more_loads(q: &CapabilitiesQuery, script: &Script) -> Vec<WindowLoad> {
    let asked = |l: &&WindowLoad| q.more_windows_s.contains(&l.window_s);
    script.more_loads.iter().filter(asked).cloned().collect()
}

pub fn caps(platforms: &[&str], machine: Option<&str>) -> WireCapabilities {
    WireCapabilities {
        core_score: None,
        bench: None,
        environment: None,
        os: None,
        secrets: Default::default(),
        job_env: Default::default(),
        platforms: platforms.iter().map(|p| p.to_string()).collect(),
        mem_mb: 8192,
        cpu: 8,
        disk_mb: 100_000,
        programs: BTreeSet::new(),
        tags: BTreeSet::new(),
        max_job_timeout_s: None,
        services: BTreeMap::new(),
        machine: machine.map(|m| MachineRef(m.into())),
        accept_min_mem_mb: None,
        accept_min_free_disk_mb: None,
        cache_max_mb: None,
        cache_used_mb: None,
        cache_free_mb: None,
        service_mem_mb: Default::default(),
        commands: Default::default(),
        enforcement: None,
        version: None,
        enforce_limit: false,
        programs_missing: Default::default(),
        program_versions: Default::default(),
    }
}

impl Script {
    pub fn linux(zone: Zone) -> Script {
        Script {
            runners: vec![RunnerCaps {
                name: "r1".into(),
                online: true,
                zone,
                caps: caps(&["linux"], None),
            }],
            answer_queries: true,
            on_order: OnOrder::Accept,
            refuse: None,
            start_now: None,
            refusal: None,
            on_withdraw: OnWithdraw::Ignore,
            load: None,
            more_loads: Vec::new(),
            leftover: None,
            capacity: None,
            exclusive_dir: true,
            variant_programs: true,
            speed_formulas: true,
            wait: None,
        }
    }

    pub fn local_runner() -> Script {
        Script {
            runners: vec![RunnerCaps {
                name: "local:r1".into(),
                online: true,
                zone: Zone::Local,
                caps: caps(&[], Some("local:alex")),
            }],
            answer_queries: true,
            on_order: OnOrder::Accept,
            refuse: None,
            start_now: None,
            refusal: None,
            on_withdraw: OnWithdraw::Ignore,
            load: None,
            more_loads: Vec::new(),
            leftover: None,
            capacity: None,
            exclusive_dir: true,
            variant_programs: true,
            speed_formulas: true,
            wait: None,
        }
    }

    /// A broker of an earlier version: it does not say that it knows `exclusive_dir`.
    pub fn without_exclusive_dir(mut self) -> Script {
        self.exclusive_dir = false;
        self
    }

    /// A broker of an earlier version: it does not know the programs of a profile variant.
    pub fn without_variant_programs(mut self) -> Script {
        self.variant_programs = false;
        self
    }

    /// A broker of an earlier version: it does not compute formulas.
    pub fn without_speed_formulas(mut self) -> Script {
        self.speed_formulas = false;
        self
    }

    pub fn on_withdraw(mut self, on: OnWithdraw) -> Script {
        self.on_withdraw = on;
        self
    }

    /// The probe is answered with a refusal, as a broker whose policy would refuse the order.
    pub fn refuses_the_probe(mut self, code: ReasonCode, detail: &str) -> Script {
        self.refusal = Some(IntakeRefusal {
            code,
            detail: detail.into(),
        });
        self
    }

    /// The broker starts at most `capacity` orders at a time: the probe is answered from the
    /// orders it holds then, as a broker that plans each order as it comes.
    pub fn capacity(mut self, capacity: usize) -> Script {
        self.capacity = Some(capacity);
        self
    }

    /// The probe is answered "not now" with what the order would wait for.
    pub fn would_wait(mut self, wait: &str) -> Script {
        self.start_now = Some(false);
        self.wait = Some(wait.into());
        self
    }

    pub fn start_now(mut self, now: bool) -> Script {
        self.start_now = Some(now);
        self
    }

    pub fn on_order(mut self, on: OnOrder) -> Script {
        self.on_order = on;
        self
    }
}

#[derive(Default)]
struct State {
    script: Option<Script>,
    received: Vec<HubToBroker>,
    hellos: usize,
    conn: Option<Arc<dyn Transport>>,
    seq: BTreeMap<JobId, u64>,
    zone: Option<Zone>,
    held: BTreeSet<JobId>,
}

#[derive(Clone)]
pub struct FakeBroker {
    state: Arc<Mutex<State>>,
    changed: Arc<watch::Sender<u64>>,
}

fn listener_peer(address: &str) -> Peer {
    if address == super::LOCAL_IPC {
        return Peer {
            endpoint: Endpoint::Ipc {
                os_user: "alex".into(),
            },
            key: None,
            access: PeerAccess::Local,
        };
    }
    let name = address.split(':').next().unwrap_or(address);
    Peer {
        endpoint: Endpoint::Addr("10.0.0.9".parse().unwrap()),
        key: Some(format!("fp-{name}")),
        access: PeerAccess::PinnedBroker,
    }
}

impl FakeBroker {
    pub fn listen(net: &FakeNetwork, address: &str, zone: Zone, script: Script) -> FakeBroker {
        let listener = net.listen(address, listener_peer(address));
        let broker = FakeBroker {
            state: Arc::new(Mutex::new(State {
                script: Some(script),
                zone: Some(zone),
                ..State::default()
            })),
            changed: Arc::new(watch::channel(0).0),
        };
        let b = broker.clone();
        tokio::spawn(async move {
            while let Ok(t) = listener.accept().await {
                let t: Arc<dyn Transport> = Arc::from(t);
                let b = b.clone();
                tokio::spawn(async move { b.serve(t).await });
            }
        });
        broker
    }

    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn touch(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    pub fn report_zone(&self, zone: Option<Zone>) {
        self.state.lock().unwrap().zone = zone;
    }

    fn script(&self) -> Script {
        self.state.lock().unwrap().script.clone().unwrap()
    }

    pub fn set(&self, f: impl FnOnce(&mut Script)) {
        f(self.state.lock().unwrap().script.as_mut().unwrap());
    }

    async fn reply(t: &Arc<dyn Transport>, msg: &BrokerToHub) {
        let _ = t.send(Frame::json(msg).unwrap()).await;
    }

    async fn serve(&self, t: Arc<dyn Transport>) {
        let Ok(first) = t.recv().await else { return };
        let Ok(HubToBroker::Hello(_)) = decode::<HubToBroker>(first.as_bytes()) else {
            return;
        };
        let script = self.script();
        if let Some(e) = script.refuse {
            Self::reply(&t, &BrokerToHub::Error(e)).await;
            t.close().await;
            return;
        }
        let zone = self.state.lock().unwrap().zone;
        Self::reply(
            &t,
            &BrokerToHub::Welcome(Welcome {
                version: PROTOCOL_VERSION,
                zone,
                heartbeat_s: 15,
                broker_lost_kill_s: Some(180),
                broker_version: None,
                exclusive_dir: script.exclusive_dir,
                variant_programs: script.variant_programs,
                speed_formulas: script.speed_formulas,
            }),
        )
        .await;
        {
            let mut s = self.state.lock().unwrap();
            s.hellos += 1;
            s.conn = Some(t.clone());
        }
        self.touch();
        while let Ok(frame) = t.recv().await {
            let Ok(msg) = decode::<HubToBroker>(frame.as_bytes()) else {
                continue;
            };
            {
                let mut state = self.state.lock().unwrap();
                state.received.push(msg.clone());
                if let HubToBroker::Order(o) = &msg {
                    state.seq.remove(&o.job);
                    state.held.insert(o.job.clone());
                }
            }
            self.touch();
            let script = self.script();
            match msg {
                HubToBroker::CapabilitiesQuery(q) if script.answer_queries => {
                    let held = self.state.lock().unwrap().held.len();
                    let start_now = script.capacity.map(|c| held < c).or(script.start_now);
                    let reply = BrokerToHub::CapabilitiesReply(CapabilitiesReply {
                        req: q.req,
                        zone: zone.unwrap_or(Zone::Remote),
                        runners: script.runners.clone(),
                        start_now: q.probe.as_ref().and(start_now),
                        refusal: q.probe.as_ref().and(script.refusal.clone()),
                        load: q.load_window_s.and(script.load.clone()),
                        more_loads: more_loads(&q, &script),
                        leftover: q.probe.as_ref().and(script.leftover),
                        wait: q.probe.as_ref().and(script.wait.clone()),
                    });
                    Self::reply(&t, &reply).await;
                }
                HubToBroker::Order(o) => match script.on_order {
                    OnOrder::Accept => {
                        let a = BrokerToHub::Accepted(Accepted {
                            job: o.job.clone(),
                            order_seq: o.seq,
                            waiting: None,
                            timeout_trimmed_to: None,
                        });
                        Self::reply(&t, &a).await;
                    }
                    OnOrder::Reject(code, detail) => {
                        self.state.lock().unwrap().held.remove(&o.job);
                        let r = BrokerToHub::Rejected(Rejected {
                            job: o.job.clone(),
                            order_seq: o.seq,
                            code,
                            detail,
                        });
                        Self::reply(&t, &r).await;
                    }
                    OnOrder::Silent => {}
                },
                HubToBroker::Withdraw(w) if script.on_withdraw == OnWithdraw::Return => {
                    self.state.lock().unwrap().held.remove(&w.job);
                    let seq = self.next_seq(&w.job);
                    let back = BrokerToHub::Returned(Returned {
                        job: w.job,
                        seq,
                        code: ReasonCode::Moved,
                        detail: Some("given back".into()),
                        runner: None,
                    });
                    Self::reply(&t, &back).await;
                }
                HubToBroker::Withdraw(w) if script.on_withdraw == OnWithdraw::NotWaiting => {
                    let none = BrokerToHub::NotWaiting(NotWaiting {
                        job: w.job,
                        state: Some(JobState::Cancelled),
                    });
                    Self::reply(&t, &none).await;
                }
                HubToBroker::Cancel(c) => {
                    let ack = BrokerToHub::Ack(lr_proto::Ack {
                        job: c.job.clone(),
                        seq: c.seq,
                    });
                    Self::reply(&t, &ack).await;
                }
                _ => {}
            }
        }
    }

    pub fn received(&self) -> Vec<HubToBroker> {
        self.state.lock().unwrap().received.clone()
    }

    pub fn orders(&self) -> Vec<Order> {
        self.received()
            .into_iter()
            .filter_map(|m| match m {
                HubToBroker::Order(o) => Some(o),
                _ => None,
            })
            .collect()
    }

    pub fn cancels(&self) -> Vec<HubCancel> {
        self.received()
            .into_iter()
            .filter_map(|m| match m {
                HubToBroker::Cancel(c) => Some(c),
                _ => None,
            })
            .collect()
    }

    pub fn withdrawn(&self) -> BTreeSet<JobId> {
        self.received()
            .into_iter()
            .filter_map(|m| match m {
                HubToBroker::Withdraw(w) => Some(w.job),
                _ => None,
            })
            .collect()
    }

    pub fn withdraws(&self) -> usize {
        self.received()
            .iter()
            .filter(|m| matches!(m, HubToBroker::Withdraw(_)))
            .count()
    }

    pub fn queries(&self) -> usize {
        self.received()
            .iter()
            .filter(|m| matches!(m, HubToBroker::CapabilitiesQuery(_)))
            .count()
    }

    pub fn acks(&self) -> Vec<(JobId, u64)> {
        self.received()
            .into_iter()
            .filter_map(|m| match m {
                HubToBroker::Ack(a) => Some((a.job, a.seq)),
                _ => None,
            })
            .collect()
    }

    pub fn resumed(&self) -> bool {
        self.received()
            .iter()
            .any(|m| matches!(m, HubToBroker::Resume(_)))
    }

    pub fn hellos(&self) -> usize {
        self.state.lock().unwrap().hellos
    }

    pub fn next_seq(&self, job: &JobId) -> u64 {
        let mut s = self.state.lock().unwrap();
        let n = s.seq.entry(job.clone()).or_insert(0);
        *n += 1;
        *n
    }

    pub async fn send(&self, msg: BrokerToHub) {
        let conn = self
            .state
            .lock()
            .unwrap()
            .conn
            .clone()
            .expect("hub connected");
        Self::reply(&conn, &msg).await;
    }

    pub async fn send_frame(&self, frame: Frame) {
        let conn = self
            .state
            .lock()
            .unwrap()
            .conn
            .clone()
            .expect("hub connected");
        let _ = conn.send(frame).await;
    }

    pub async fn started(&self, job: &JobId) {
        let seq = self.next_seq(job);
        self.send(BrokerToHub::Started(StartedNotice {
            job: job.clone(),
            seq,
            runner: "r1".into(),
            started_at: Timestamp(1),
        }))
        .await;
    }

    pub async fn chunk(&self, job: &JobId, text: &str) {
        let seq = self.next_seq(job);
        self.send(BrokerToHub::Chunk(Chunk {
            job: job.clone(),
            seq,
            step: Some(0),
            text: text.into(),
        }))
        .await;
    }

    pub async fn result(&self, job: &JobId, state: JobState, exit_code: Option<i32>) {
        let seq = self.next_seq(job);
        self.send(BrokerToHub::JobResult(JobResult {
            job: job.clone(),
            seq,
            state,
            exit_code,
            reason: None,
            detail: None,
            peak_disk_mb: None,
            cpu_held: None,
            peak_mem_mb: None,
            finished_at: None,
        }))
        .await;
    }

    pub async fn result_at(
        &self,
        job: &JobId,
        state: JobState,
        exit_code: Option<i32>,
        finished_at: Timestamp,
    ) {
        let seq = self.next_seq(job);
        self.send(BrokerToHub::JobResult(JobResult {
            job: job.clone(),
            seq,
            state,
            exit_code,
            reason: None,
            detail: None,
            peak_disk_mb: None,
            cpu_held: None,
            peak_mem_mb: None,
            finished_at: Some(finished_at),
        }))
        .await;
    }

    pub async fn returned(&self, job: &JobId, code: ReasonCode) {
        let seq = self.next_seq(job);
        self.send(BrokerToHub::Returned(Returned {
            job: job.clone(),
            seq,
            code,
            detail: Some("runner gone".into()),
            runner: None,
        }))
        .await;
    }

    pub async fn disconnect(&self) {
        let conn = self.state.lock().unwrap().conn.take();
        if let Some(c) = conn {
            c.close().await;
        }
    }
}
