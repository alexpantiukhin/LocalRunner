//! Unmanaged runners: third-party runners on the broker's machine that hold the whole pool
//! through hooks. Each registration is a virtual runner that takes only its own slot; a waiting
//! slot is planned like an order, a granted one is a reservation of the whole pool until it is
//! released or its time to live runs out.

use super::conn::ConnId;
use super::fits::client_view;
use super::local::LOCAL_RUNNER_PREFIX;
use super::paused::mode_text;
use super::reserve::requirements_of;
use super::{Client, Engine, Role};
use lr_abstractions::{Level, ReserveRow, UnmanagedRow};
use lr_core::{
    ClientView, Declared, Endpoint, JobId, JobState, Order, QueueEntry, RunnerView, Timestamp,
    Zone, SLOT_PREFIX,
};
use lr_proto::{
    BlockingJob, BrokerToHub, FreezeMode, HeldSlot, ProtocolError, ProtocolErrorCode, QueueEvent,
    RunnerInfo, RunnerKind, RunnerLiveness, SlotAcquire, SlotDenied, SlotGranted, SlotReleased,
    SlotWaiting, UnmanagedAdd, UnmanagedInfo, UnmanagedKind, UnmanagedState, WaitingSlot,
    WireCapabilities,
};
use std::collections::{BTreeMap, BTreeSet};

/// One request for a slot not granted yet: the connection that waits for the answer. The waiting
/// requests of one name are kept together, the oldest first; the slot is planned once, with the
/// client and the time of the oldest, and its grant answers all of them.
pub(crate) struct SlotWait {
    pub(crate) conn: ConnId,
    /// The job it is made for, when the hook named one: an opaque text, only compared.
    pub(crate) job: Option<String>,
    /// Its place in the order of arrival, see [`SlotArrivals`].
    pub(crate) arrival: u64,
    pub(crate) since: Timestamp,
    /// The hook asked to be told what it waits for.
    pub(crate) progress: bool,
    /// What it was told last, so only a change is sent again.
    pub(crate) told: Option<(u32, u32, Option<String>, Vec<String>)>,
}

fn span_text(s: u64) -> String {
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min", s / 60),
        _ => format!("{} h {} min", s / 3600, s / 60 % 60),
    }
}

/// Who holds a granted slot: kept from the grant until the hold ends, to write its history record.
pub(crate) struct SlotHolder {
    pub(crate) client: ClientView,
    pub(crate) queued_at: Timestamp,
    pub(crate) priority: Option<i64>,
}

/// One that a held slot was granted to, by the grant itself or by an acquire while it was held.
pub(crate) struct SlotRecipient {
    /// Its connection; none for the holder from before a restart of the broker.
    pub(crate) conn: Option<ConnId>,
    /// The job it named.
    pub(crate) job: Option<String>,
    /// Its place in the order of arrival, see [`SlotArrivals`]; 0 for the holder from before a
    /// restart.
    pub(crate) arrival: u64,
    /// When its own time to live ends.
    pub(crate) expires_at: Timestamp,
}

impl SlotRecipient {
    fn remains(&self, ending: &Ending, now: Timestamp) -> bool {
        self.expires_at > now && !ending.covers(self.conn, self.job.as_deref(), self.arrival)
    }
}

/// The order in which the jobs of each unmanaged runner first asked for its slot since the broker
/// started. A job keeps its place when it asks again, until its release or that of a newer job.
#[derive(Default)]
pub(crate) struct SlotArrivals {
    last: u64,
    jobs: BTreeMap<String, BTreeMap<String, u64>>,
}

impl SlotArrivals {
    fn of(&mut self, name: &str, job: Option<&str>) -> u64 {
        let known = job.and_then(|j| self.jobs.get(name)?.get(j).copied());
        known.unwrap_or_else(|| {
            self.last += 1;
            if let Some(job) = job {
                let jobs = self.jobs.entry(name.to_string()).or_default();
                jobs.insert(job.to_string(), self.last);
            }
            self.last
        })
    }

    fn ending(&self, name: &str, job: Option<&str>) -> Ending {
        let Some(job) = job else {
            return Ending::All;
        };
        Ending::Job {
            job: job.to_string(),
            arrival: self.jobs.get(name).and_then(|jobs| jobs.get(job)).copied(),
        }
    }

    fn forget(&mut self, name: &str, ending: &Ending) {
        match ending {
            Ending::Request { .. } | Ending::Job { arrival: None, .. } => {}
            Ending::All => {
                self.jobs.remove(name);
            }
            Ending::Job {
                arrival: Some(ended),
                ..
            } => {
                let Some(jobs) = self.jobs.get_mut(name) else {
                    return;
                };
                jobs.retain(|_, a| *a > *ended);
                if jobs.is_empty() {
                    self.jobs.remove(name);
                }
            }
        }
    }
}

/// What a release ends of the requests and the hold of a runner.
enum Ending {
    /// The request of this connection and what its job was granted: the hook that asked gives up.
    Request { conn: ConnId, job: Option<String> },
    /// All: the end of a job that the release does not name.
    All,
    /// The end of a job: what it asked for and what arrived before it; when its arrival is not
    /// known, what it asked for and what names no job.
    Job { job: String, arrival: Option<u64> },
}

impl Ending {
    fn covers(&self, conn: Option<ConnId>, job: Option<&str>, arrival: u64) -> bool {
        match self {
            Ending::Request { conn: of, job: own } => {
                conn == Some(*of) || (own.is_some() && job == own.as_deref())
            }
            Ending::All => true,
            Ending::Job { job: ended, .. } if job == Some(ended) => true,
            Ending::Job {
                arrival: Some(ended),
                ..
            } => arrival < *ended,
            Ending::Job { arrival: None, .. } => job.is_none(),
        }
    }
}

/// Those a held slot was granted to since the broker started. The hold ends with the last of
/// them.
#[derive(Default)]
pub(crate) struct SlotRecipients {
    /// Those that neither withdrew nor ended since.
    pub(crate) granted: Vec<SlotRecipient>,
    /// The connections that withdrew while others remained: a repeated release of theirs changes
    /// nothing.
    pub(crate) withdrawn: Vec<ConnId>,
}

/// The job id of the history record of the hold of `name` that began at `taken_at`.
pub(crate) fn slot_run_id(name: &str, taken_at: Timestamp) -> JobId {
    JobId(format!("{name} (slot @{})", taken_at.0))
}

/// The job id of the slot of the virtual runner `name` in the planner.
pub(crate) fn slot_id(name: &str) -> JobId {
    JobId(format!("{SLOT_PREFIX}{name}"))
}

/// The name of the virtual runner whose slot `id` is, when it is a slot.
pub(crate) fn slot_name(id: &JobId) -> Option<&str> {
    id.0.strip_prefix(SLOT_PREFIX)
}

/// How a slot is shown in texts and explanations.
pub(crate) fn shown_slot(name: &str) -> JobId {
    JobId(format!("{name} (slot)"))
}

fn kind_text(kind: UnmanagedKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

pub(super) fn kind_of(text: &str) -> UnmanagedKind {
    serde_json::from_value(serde_json::Value::String(text.to_string()))
        .unwrap_or(UnmanagedKind::Unknown)
}

fn refusal(code: ProtocolErrorCode, message: String) -> ProtocolError {
    ProtocolError {
        code,
        message,
        supported: None,
    }
}

fn storage_error(e: lr_abstractions::StoreError) -> ProtocolError {
    refusal(
        ProtocolErrorCode::Unavailable,
        format!("storage failed: {e}; nothing changed"),
    )
}

fn virtual_endpoint() -> Endpoint {
    Endpoint::Ipc {
        os_user: String::new(),
    }
}

fn virtual_caps(mem_mb: u64, cpu: u32) -> WireCapabilities {
    WireCapabilities {
        bench: None,
        platforms: BTreeSet::new(),
        mem_mb,
        cpu,
        disk_mb: 0,
        programs: BTreeSet::new(),
        program_versions: BTreeMap::new(),
        tags: BTreeSet::new(),
        max_job_timeout_s: None,
        services: BTreeMap::new(),
        machine: None,
        accept_min_mem_mb: None,
        accept_min_free_disk_mb: None,
        cache_max_mb: None,
        cache_used_mb: None,
        cache_free_mb: None,
        service_mem_mb: BTreeMap::new(),
        commands: BTreeSet::new(),
        enforcement: None,
        version: None,
        enforce_limit: false,
        programs_missing: BTreeSet::new(),
        environment: None,
        os: None,
        secrets: BTreeMap::new(),
        job_env: BTreeSet::new(),
    }
}

impl Engine {
    pub(crate) fn unmanaged_changed(&self, name: &str) {
        self.publish(
            None,
            QueueEvent::RunnerChanged {
                name: name.to_string(),
            },
        );
    }

    fn slot_row(&self, name: &str, ttl_s: u64, now: Timestamp) -> ReserveRow {
        let pool = self.policy.policy().pool();
        ReserveRow {
            name: name.to_string(),
            mem_mb: pool.mem_mb,
            cpu: pool.cpu,
            tags: Vec::new(),
            exclusive: Vec::new(),
            taken_at: now,
            expires_at: now.plus_secs(ttl_s),
            slot: true,
        }
    }

    /// Whether the reservation `name` is the held slot of a registration.
    pub(crate) fn is_slot_row(&self, name: &str) -> bool {
        self.held_slot(name).is_some()
    }

    /// The held slot of the registration `name`: its reservation, when the grant marked it as a
    /// slot.
    pub(crate) fn held_slot(&self, name: &str) -> Option<&ReserveRow> {
        if !self.unmanaged.contains_key(name) {
            return None;
        }
        self.reserves.get(name).filter(|r| r.slot)
    }

    pub(crate) async fn load_unmanaged(&mut self) {
        match self.store.unmanaged().await {
            Ok(rows) => {
                self.unmanaged = rows.into_iter().map(|r| (r.name.clone(), r)).collect();
            }
            Err(e) => self.diag(
                Level::Error,
                "storage failed: could not load the unmanaged runners at start",
                &[("error", &e.to_string())],
            ),
        }
    }

    /// Registers the unmanaged runner of `req`, replacing a registration of the same name and
    /// kind; the answer lists what the user should know. It takes the name over: a reservation
    /// of the name is dropped, except the held slot of the registration it replaces.
    pub(crate) async fn unmanaged_add(
        &mut self,
        req: UnmanagedAdd,
    ) -> Result<Vec<String>, ProtocolError> {
        let name = req.name;
        if name.is_empty() {
            return Err(refusal(
                ProtocolErrorCode::Malformed,
                "an unmanaged runner needs a name".into(),
            ));
        }
        if name.contains(':') {
            return Err(refusal(
                ProtocolErrorCode::Malformed,
                format!("unmanaged runner name {name} must not contain a colon"),
            ));
        }
        if req.ttl_s == 0 {
            return Err(refusal(
                ProtocolErrorCode::Malformed,
                "the time to live of a held slot must be above zero".into(),
            ));
        }
        let local = format!("{LOCAL_RUNNER_PREFIX}{name}");
        if self.runners.contains_key(&name) || self.runners.contains_key(&local) {
            return Err(refusal(
                ProtocolErrorCode::NameTaken,
                format!("runner name {name} belongs to a runner of the broker"),
            ));
        }
        let kind = kind_text(req.kind);
        if let Some(old) = self.unmanaged.get(&name) {
            if old.kind != kind {
                return Err(refusal(
                    ProtocolErrorCode::NameTaken,
                    format!(
                        "unmanaged runner {name} is registered with kind {}; remove it first: localrunner unmanaged remove {name}",
                        old.kind
                    ),
                ));
            }
        }
        let old = self.unmanaged.get(&name);
        if let (Some(old_dir), Some(dir)) = (old.and_then(|o| o.dir.as_deref()), req.dir.as_deref())
        {
            if old_dir != dir {
                return Err(refusal(
                    ProtocolErrorCode::NameTaken,
                    format!(
                        "unmanaged runner {name} is registered for {old_dir}, not {dir}; its hooks there stay active: remove it first: localrunner unmanaged remove {name}"
                    ),
                ));
            }
        }
        let (last_hook_at, last_hook) =
            old.map_or((None, None), |o| (o.last_hook_at, o.last_hook.clone()));
        let row = UnmanagedRow {
            name: name.clone(),
            kind,
            dir: req.dir,
            ttl_s: req.ttl_s,
            registered_at: self.now(),
            last_hook_at,
            last_hook,
            label: req.label.or_else(|| old.and_then(|o| o.label.clone())),
            freeze: match req.freeze {
                None | Some(FreezeMode::Unknown) => old.map_or_else(
                    || mode_text(FreezeMode::On).to_string(),
                    |o| o.freeze.clone(),
                ),
                Some(mode) => mode_text(mode).to_string(),
            },
        };
        let keep_slot = self.held_slot(&name).is_some();
        self.store
            .put_unmanaged(row.clone())
            .await
            .map_err(storage_error)?;
        self.diag(
            Level::Info,
            "unmanaged runner registered",
            &[("runner", &name), ("kind", &row.kind)],
        );
        self.unmanaged.insert(name.clone(), row);
        self.unmanaged_changed(&name);
        if keep_slot {
            return Ok(Vec::new());
        }
        if let Err(e) = self.store.drop_reserve(&name).await {
            return Err(refusal(
                ProtocolErrorCode::Unavailable,
                format!(
                    "unmanaged runner {name} is registered, but its old reservation could not be removed: storage failed: {e}"
                ),
            ));
        }
        if self.reserves.remove(&name).is_some() {
            self.plan().await;
        }
        Ok(Vec::new())
    }

    /// Removes the registration `name` with its waiting or held slot: the reservation of the
    /// name first, then the registration, each in the store before memory. A failure of the
    /// first step changes nothing; a failure of the second leaves the registration in place and
    /// the error says whether a reservation was released before it. The answer is the
    /// directory the removed registration was stored with.
    pub(crate) async fn unmanaged_remove(
        &mut self,
        name: &str,
    ) -> Result<Option<String>, ProtocolError> {
        let Some(dir) = self.unmanaged.get(name).map(|row| row.dir.clone()) else {
            return Err(refusal(
                ProtocolErrorCode::Malformed,
                format!("no unmanaged runner {name} is registered"),
            ));
        };
        let released = self.reserves.contains_key(name);
        if released {
            self.store.drop_reserve(name).await.map_err(storage_error)?;
            self.record_slot_end(name, false).await;
            self.reserves.remove(name);
        }
        let dropped = self.store.drop_unmanaged(name).await;
        if let Err(e) = dropped {
            let message = if released {
                self.unmanaged_changed(name);
                self.plan().await;
                format!(
                    "storage failed: {e}; the reservation of {name} was released but the registration remains"
                )
            } else {
                format!("storage failed: {e}; the registration of {name} remains")
            };
            return Err(refusal(ProtocolErrorCode::Unavailable, message));
        }
        self.unmanaged.remove(name);
        self.left_frozen.remove(name);
        self.end_waits(
            name,
            &format!("unmanaged runner {name} was removed"),
            false,
            &Ending::All,
        );
        self.slot_arrivals.forget(name, &Ending::All);
        self.unmanaged_changed(name);
        self.diag(Level::Info, "unmanaged runner removed", &[("runner", name)]);
        self.plan().await;
        Ok(dir)
    }

    /// Writes the history record of the hold of `name` that ends now: passed when the holder
    /// released it, timeout when its time to live ran out, counted up to that time.
    pub(crate) async fn record_slot_end(&mut self, name: &str, lapsed: bool) {
        let Some(row) = self.reserves.get(name).filter(|r| r.slot).cloned() else {
            return;
        };
        let holder = self.slot_holders.remove(name);
        self.slot_recipients.remove(name);
        let ended = if lapsed { row.expires_at } else { self.now() };
        let (client, queued_at, priority) = match holder {
            Some(h) => (h.client, h.queued_at, h.priority),
            None => (
                ClientView {
                    key: format!("{SLOT_PREFIX}{name}"),
                    label: self
                        .unmanaged
                        .get(name)
                        .and_then(|r| r.label.clone())
                        .unwrap_or_default(),
                    machine_id: String::new(),
                    endpoint: virtual_endpoint(),
                },
                row.taken_at,
                None,
            ),
        };
        let key = lr_abstractions::JobKey {
            client: client.key.clone(),
            job: slot_run_id(name, row.taken_at),
        };
        let job = lr_abstractions::JobRow {
            key,
            project: String::new(),
            source: lr_abstractions::SourceKind::Session,
            label: client.label.clone(),
            note: Some("slot of the unmanaged runner".into()),
            cwd: self
                .unmanaged
                .get(name)
                .and_then(|r| r.dir.clone())
                .unwrap_or_default(),
            profile: String::new(),
            platform: None,
            runner: Some(name.to_string()),
            client_machine: client.machine_id.clone(),
            client_label: client.label.clone(),
            os_user: String::new(),
            secrets: Vec::new(),
            queued_at,
            started_at: Some(row.taken_at),
            finished_at: Some(ended),
            state: if lapsed {
                JobState::Timeout
            } else {
                JobState::Passed
            },
            exit_code: (!lapsed).then_some(0),
            cancelled_by: None,
            cancel_reason: lapsed.then(|| "the time to live of the slot ran out".to_string()),
            peak_mem_mb: None,
            peak_disk_mb: None,
            cpu_held: None,
            zone: None,
            priority,
            rule: None,
            runner_os: None,
            ran_with: None,
        };
        let resolved = serde_json::json!({
            "requirements": {
                "mem_mb": row.mem_mb,
                "cpu": row.cpu,
                "timeout_s": row.expires_at.millis_since(row.taken_at) / 1000,
            }
        });
        let record = lr_abstractions::JobRecord {
            job,
            steps: Vec::new(),
            spec: lr_abstractions::JobSpecRow {
                resolved_json: resolved.to_string(),
            },
            github: None,
            log: None,
        };
        if let Err(e) = self.store.record_slot_run(record).await {
            self.diag(
                Level::Error,
                "storage failed: the history record of a slot was not written",
                &[("runner", name), ("error", &e.to_string())],
            );
        }
    }

    /// Sets or clears the client label of the registration `name`; a waiting slot is planned
    /// again with it, a held slot keeps what it was granted.
    pub(crate) async fn unmanaged_label(
        &mut self,
        name: &str,
        label: Option<String>,
    ) -> Result<(), ProtocolError> {
        let Some(mut row) = self.unmanaged.get(name).cloned() else {
            return Err(refusal(
                ProtocolErrorCode::Malformed,
                format!("no unmanaged runner {name} is registered"),
            ));
        };
        row.label = label;
        self.store
            .put_unmanaged(row.clone())
            .await
            .map_err(storage_error)?;
        self.diag(
            Level::Info,
            "unmanaged runner label set",
            &[("runner", name)],
        );
        self.unmanaged.insert(name.to_string(), row);
        self.unmanaged_changed(name);
        self.plan().await;
        Ok(())
    }

    /// Drops the waiting requests for `name` and tells their connections why, and whether a
    /// release ended them; whether there was one. Only the requests `ending` covers are dropped.
    fn end_waits(&mut self, name: &str, message: &str, released: bool, ending: &Ending) -> bool {
        let Some(waits) = self.slot_waits.remove(name) else {
            return false;
        };
        let (ended, kept): (Vec<SlotWait>, Vec<SlotWait>) = waits
            .into_iter()
            .partition(|w| ending.covers(Some(w.conn), w.job.as_deref(), w.arrival));
        if !kept.is_empty() {
            self.slot_waits.insert(name.to_string(), kept);
        }
        let any = !ended.is_empty();
        for wait in ended {
            self.send(
                wait.conn,
                &BrokerToHub::SlotDenied(SlotDenied {
                    name: name.to_string(),
                    message: message.to_string(),
                    released,
                }),
            );
        }
        any
    }

    /// Drops the waiting request of `conn` for `name` without an answer and leaves the requests
    /// of other connections waiting; whether there was one.
    fn withdraw_wait(&mut self, conn: ConnId, name: &str) -> bool {
        let Some(waits) = self.slot_waits.get_mut(name) else {
            return false;
        };
        let before = waits.len();
        waits.retain(|w| w.conn != conn);
        let withdrawn = waits.len() < before;
        if waits.is_empty() {
            self.slot_waits.remove(name);
        }
        withdrawn
    }

    /// Whether `conn` had asked for the slot of `name`: it waits for it or was granted it.
    fn asked_from(&self, conn: ConnId, name: &str) -> bool {
        let waits = self.slot_waits.get(name).into_iter().flatten();
        let recipients = self.slot_recipients.get(name);
        waits.map(|w| w.conn).any(|c| c == conn)
            || recipients.is_some_and(|to| {
                to.withdrawn.contains(&conn) || to.granted.iter().any(|r| r.conn == Some(conn))
            })
    }

    /// Whether a release from `conn` ends the hold of `name`: no recipient remains that `ending`
    /// does not cover and whose time to live is not over. A recipient that gave up changes nothing
    /// when it says so again.
    fn release_ends_hold(&self, conn: ConnId, name: &str, ending: &Ending, now: Timestamp) -> bool {
        self.slot_recipients.get(name).is_none_or(|to| {
            !to.withdrawn.contains(&conn) && !to.granted.iter().any(|r| r.remains(ending, now))
        })
    }

    /// Takes the recipients `ending` covers, and those whose time to live is over, out of the hold
    /// of `name` that goes on.
    fn leave_hold(&mut self, conn: ConnId, name: &str, ending: &Ending, now: Timestamp) {
        let Some(to) = self.slot_recipients.get_mut(name) else {
            return;
        };
        if to.withdrawn.contains(&conn) {
            return;
        }
        to.granted.retain(|r| r.remains(ending, now));
        if matches!(ending, Ending::Request { .. }) {
            to.withdrawn.push(conn);
        }
    }

    /// Brings the expiry of the hold of `name` back to the latest of those that remain; whether it
    /// changed.
    async fn shorten_hold(&mut self, name: &str) -> bool {
        let latest = self
            .slot_recipients
            .get(name)
            .and_then(|to| to.granted.iter().map(|r| r.expires_at).max());
        let Some((mut row, latest)) = self.held_slot(name).cloned().zip(latest) else {
            return false;
        };
        if latest >= row.expires_at {
            return false;
        }
        row.expires_at = latest;
        if let Err(e) = self.reserve_put(row).await {
            self.diag(
                Level::Error,
                "the time to live of a shared slot was not shortened",
                &[("runner", name), ("error", &e)],
            );
            return false;
        }
        true
    }

    /// Counts `conn` with `job` among the recipients of the held slot of `name`, in the place of an
    /// earlier request of the same connection or the same job.
    fn join_grant(
        &mut self,
        conn: ConnId,
        job: Option<String>,
        arrival: u64,
        name: &str,
        expires_at: Timestamp,
    ) {
        let to = self.slot_recipients.entry(name.to_string()).or_default();
        to.withdrawn.retain(|c| *c != conn);
        to.granted
            .retain(|r| r.conn != Some(conn) && (job.is_none() || r.job != job));
        to.granted.push(SlotRecipient {
            conn: Some(conn),
            job,
            arrival,
            expires_at,
        });
    }

    fn deny(&self, conn: ConnId, name: &str, message: String) {
        self.send(
            conn,
            &BrokerToHub::SlotDenied(SlotDenied {
                name: name.to_string(),
                message,
                released: false,
            }),
        );
    }

    async fn touch_unmanaged(&mut self, name: &str, event: &str) {
        let now = self.now();
        self.left_frozen.remove(name);
        if let Some(row) = self.unmanaged.get_mut(name) {
            row.last_hook_at = Some(now);
            row.last_hook = Some(event.to_string());
        }
        if let Err(e) = self.store.touch_unmanaged(name, now, event).await {
            self.diag(
                Level::Error,
                "storage failed: could not record a hook of an unmanaged runner",
                &[("runner", name), ("error", &e.to_string())],
            );
        }
    }

    /// A hook asks for the slot of `name`: granted at once when it is held already (its time to
    /// live starts again), else queued until the planner grants it. The requests of other
    /// connections for the same name keep waiting, and the grant answers all of them.
    ///
    /// On one connection, a wait that a later request of the same connection replaces is answered
    /// only by the reply to that later request.
    pub(crate) async fn slot_acquire(&mut self, conn: ConnId, ask: SlotAcquire) {
        let SlotAcquire {
            name,
            progress,
            job,
        } = ask;
        let name = name.as_str();
        let Some(ttl_s) = self.unmanaged.get(name).map(|r| r.ttl_s) else {
            return self.deny(
                conn,
                name,
                format!(
                    "no unmanaged runner {name} is registered at the broker; register it: localrunner unmanaged add {name}"
                ),
            );
        };
        self.touch_unmanaged(name, "acquire").await;
        let arrival = self.slot_arrivals.of(name, job.as_deref());
        let now = self.now();
        if let Some(mut row) = self.held_slot(name).cloned() {
            let before = row.expires_at;
            row.expires_at = now.plus_secs(ttl_s);
            return match self.reserve_put(row.clone()).await {
                Ok(()) => {
                    self.slot_recipients
                        .entry(name.to_string())
                        .or_insert_with(|| SlotRecipients {
                            granted: vec![SlotRecipient {
                                conn: None,
                                job: None,
                                arrival: 0,
                                expires_at: before,
                            }],
                            withdrawn: Vec::new(),
                        });
                    self.join_grant(conn, job, arrival, name, row.expires_at);
                    self.send(
                        conn,
                        &BrokerToHub::SlotGranted(SlotGranted {
                            name: name.to_string(),
                            expires_at: row.expires_at,
                        }),
                    )
                }
                Err(e) => self.deny(conn, name, format!("{e}; the slot was not renewed")),
            };
        }
        self.withdraw_wait(conn, name);
        self.slot_waits
            .entry(name.to_string())
            .or_default()
            .push(SlotWait {
                conn,
                job,
                arrival,
                since: now,
                progress,
                told: None,
            });
        self.unmanaged_changed(name);
        self.plan().await;
    }

    /// A hook gives the slot of `name` back or stops waiting for it. The store is changed
    /// first: when it fails, the slot stays held and the answer is a denial. A reservation of the
    /// name that is not marked as a slot is left alone and not held.
    ///
    /// A connection that waits for the name, or was granted it together with others, withdraws only
    /// its own request, answered by the reply to the release. A release from any other connection
    /// comes from the end of a job. When it names the `job`, it ends the requests and the hold of
    /// that job and of what asked before it: a job that was killed never releases its hold. It never
    /// ends what asked later. Without a `job` it ends the hold and denies every waiting request.
    pub(crate) async fn slot_release(&mut self, conn: ConnId, name: &str, job: Option<&str>) {
        let known = self.unmanaged.contains_key(name);
        if known {
            self.touch_unmanaged(name, "release").await;
        }
        let slot_held = known && self.held_slot(name).is_some();
        let now = self.now();
        let ending = if self.asked_from(conn, name) {
            Ending::Request {
                conn,
                job: job.map(str::to_string),
            }
        } else {
            self.slot_arrivals.ending(name, job)
        };
        let held = slot_held && self.release_ends_hold(conn, name, &ending, now);
        if held {
            if let Err(e) = self.store.drop_reserve(name).await {
                return self.deny(
                    conn,
                    name,
                    format!("storage failed: {e}; the slot stays held"),
                );
            }
            self.record_slot_end(name, false).await;
            self.reserves.remove(name);
            self.diag(Level::Info, "slot released", &[("runner", name)]);
        } else if slot_held {
            self.leave_hold(conn, name, &ending, now);
        }
        let shortened = slot_held && !held && self.shorten_hold(name).await;
        self.slot_arrivals.forget(name, &ending);
        let waited = self.withdraw_wait(conn, name)
            || self.end_waits(
                name,
                &format!("the wait for {name} was released"),
                true,
                &ending,
            );
        self.send(
            conn,
            &BrokerToHub::SlotReleased(SlotReleased {
                name: name.to_string(),
                held,
            }),
        );
        if held || waited || shortened {
            self.unmanaged_changed(name);
            self.plan().await;
        }
    }

    /// Drops the waiting slots of a connection that closed: a killed hook holds nothing.
    pub(crate) async fn drop_slot_waits(&mut self, conn: ConnId) {
        let gone: Vec<String> = self
            .slot_waits
            .iter()
            .filter(|(_, waits)| waits.iter().any(|w| w.conn == conn))
            .map(|(name, _)| name.clone())
            .collect();
        if gone.is_empty() {
            return;
        }
        for name in &gone {
            self.withdraw_wait(conn, name);
            self.diag(
                Level::Info,
                "a waiting slot is dropped: its connection closed",
                &[("runner", name)],
            );
            self.unmanaged_changed(name);
        }
        self.plan().await;
    }

    /// Grants the slot `name` the planner started: it becomes a reservation of the whole pool
    /// and every waiting hook of the name is told when it lapses.
    /// A grant that cannot be recorded answers the waiting hooks with a denial, so they fail open
    /// and start their job, and the result tells the planner to run again.
    pub(crate) async fn grant_slot(&mut self, name: &str, now: Timestamp) -> bool {
        let Some((conn, since)) = self.oldest_wait(name).map(|w| (w.conn, w.since)) else {
            return false;
        };
        let Some(ttl_s) = self.unmanaged.get(name).map(|r| r.ttl_s) else {
            return false;
        };
        let group = self.slot_client(conn).map(|c| {
            let view = self.slot_view(name, &c);
            self.policy.policy().group_of(&view)
        });
        let row = self.slot_row(name, ttl_s, now);
        if let Err(e) = self.reserve_put(row.clone()).await {
            self.diag(
                Level::Error,
                "storage failed: a slot was not granted; the waiting hooks are denied",
                &[("runner", name), ("error", &e)],
            );
            self.end_waits(
                name,
                &format!(
                    "the broker could not record the grant: {e}; the job starts without a slot"
                ),
                false,
                &Ending::All,
            );
            self.unmanaged_changed(name);
            return true;
        }
        let granted = self.slot_waits.remove(name).unwrap_or_default();
        self.slot_recipients.remove(name);
        if let Some(client) = self.slot_client(conn) {
            let view = self.slot_view(name, &client);
            let (_, priority) = self.slot_standing(name, Some(&client), since);
            self.slot_holders.insert(
                name.to_string(),
                SlotHolder {
                    client: view,
                    queued_at: since,
                    priority,
                },
            );
        }
        if let Some(group) = group {
            self.served.record(&group, now);
        }
        self.diag(Level::Info, "slot granted", &[("runner", name)]);
        self.unmanaged_changed(name);
        for wait in granted {
            self.join_grant(wait.conn, wait.job, wait.arrival, name, row.expires_at);
            self.send(
                wait.conn,
                &BrokerToHub::SlotGranted(SlotGranted {
                    name: name.to_string(),
                    expires_at: row.expires_at,
                }),
            );
        }
        false
    }

    /// The request the slot of `name` is planned and shown by.
    fn oldest_wait(&self, name: &str) -> Option<&SlotWait> {
        self.slot_waits.get(name)?.first()
    }

    /// The client a slot is planned as: the hook's client, with the label of the registration
    /// when it has one.
    fn slot_view(&self, name: &str, client: &Client) -> ClientView {
        let mut view = client_view(client);
        if let Some(label) = self.unmanaged.get(name).and_then(|r| r.label.clone()) {
            view.label = label;
        }
        view
    }

    /// The client label and the priority a slot has: of the hook's client when it is known,
    /// else of the registration's label alone.
    fn slot_standing(
        &self,
        name: &str,
        client: Option<&Client>,
        since: Timestamp,
    ) -> (Option<String>, Option<i64>) {
        let view = match client {
            Some(c) => self.slot_view(name, c),
            None => ClientView {
                key: String::new(),
                label: self
                    .unmanaged
                    .get(name)
                    .and_then(|r| r.label.clone())
                    .unwrap_or_default(),
                machine_id: String::new(),
                endpoint: virtual_endpoint(),
            },
        };
        let entry = QueueEntry {
            order: Order {
                job: slot_id(name),
                requirements: requirements_of(
                    &self.slot_row(name, self.unmanaged.get(name).map_or(0, |r| r.ttl_s), since),
                    self.unmanaged.get(name).map_or(0, |r| r.ttl_s),
                ),
                enqueued_at: since,
                declared: Declared::default(),
                wanted_priority: None,
                avoid: Default::default(),
                runner_stages: Vec::new(),
            },
            client: view.clone(),
            accepted_at: since,
        };
        let label = (!view.label.is_empty()).then(|| view.label.clone());
        (
            label,
            Some(self.policy.policy().priority_origin(&entry).priority),
        )
    }

    fn slot_client(&self, conn: ConnId) -> Option<Client> {
        match &self.conns.get(&conn)?.role {
            Role::Hub(client) | Role::Slot(client) => Some(client.clone()),
            _ => None,
        }
    }

    /// The waiting slots as queue entries of the whole pool, by the client of the hook that
    /// asked, so the rules of the policy order them like orders.
    pub(crate) fn slot_entries(&self) -> Vec<QueueEntry> {
        self.slot_waits
            .keys()
            .filter_map(|name| {
                let wait = self.oldest_wait(name)?;
                let reg = self.unmanaged.get(name)?;
                let client = self.slot_client(wait.conn)?;
                let row = self.slot_row(name, reg.ttl_s, wait.since);
                Some(QueueEntry {
                    order: Order {
                        job: slot_id(name),
                        requirements: requirements_of(&row, reg.ttl_s),
                        enqueued_at: wait.since,
                        declared: Declared::default(),
                        wanted_priority: None,
                        avoid: Default::default(),
                        runner_stages: Vec::new(),
                    },
                    client: self.slot_view(name, &client),
                    accepted_at: wait.since,
                })
            })
            .collect()
    }

    /// One virtual runner per registration: it takes only its own slot.
    pub(crate) fn slot_views(&self) -> Vec<RunnerView> {
        let pool = self.policy.policy().pool();
        self.unmanaged
            .keys()
            .map(|name| RunnerView {
                name: name.clone(),
                caps: virtual_caps(pool.mem_mb, pool.cpu).into_capabilities(Zone::Local),
                endpoint: virtual_endpoint(),
                online: true,
                draining: false,
                load: None,
                slots_only: true,
            })
            .collect()
    }

    /// The held slots as jobs that hold the pool, for the explanation of a waiting order.
    pub(crate) fn held_slot_blockers(&self, now: Timestamp) -> Vec<BlockingJob> {
        self.reserves
            .values()
            .filter(|row| self.is_slot_row(&row.name))
            .map(|row| BlockingJob {
                job: shown_slot(&row.name),
                label: None,
                profile: None,
                running: true,
                elapsed_s: now.millis_since(row.taken_at) / 1000,
                timeout_s: row.expires_at.millis_since(row.taken_at) / 1000,
                slot: Some(row.name.clone()),
            })
            .collect()
    }

    /// Who holds the pool now, one text each: a running job by its client label and time, a
    /// held slot by its runner.
    fn holder_texts(&self, now: Timestamp) -> Vec<String> {
        let mut out: Vec<String> = self
            .active
            .iter()
            .filter(|j| j.runner.is_some())
            .map(|j| {
                let since = j.started_at.unwrap_or(j.assigned_at);
                let who = if j.entry.client.label.is_empty() {
                    j.entry.client.key.clone()
                } else {
                    j.entry.client.label.clone()
                };
                format!(
                    "job of {who}, running {}",
                    span_text(now.millis_since(since) / 1000)
                )
            })
            .collect();
        out.extend(self.reserves.values().map(|row| {
            let kind = if self.is_slot_row(&row.name) {
                "slot"
            } else {
                "reservation"
            };
            format!(
                "{kind} of {}, held {}",
                row.name,
                span_text(now.millis_since(row.taken_at) / 1000)
            )
        }));
        out
    }

    /// Records the places of the waiting slots after a planning pass and tells each hook that
    /// asked what changed: its place, its reason and who holds the pool.
    pub(crate) fn tell_slot_waiters(&mut self, waiting: &[JobId], now: Timestamp) {
        let of = u32::try_from(waiting.len()).unwrap_or(u32::MAX);
        self.slot_positions = waiting
            .iter()
            .enumerate()
            .filter_map(|(i, id)| {
                let name = slot_name(id)?.to_string();
                Some((name, (u32::try_from(i + 1).unwrap_or(u32::MAX), of)))
            })
            .collect();
        let holders = self.holder_texts(now);
        let mut sends = Vec::new();
        let waits = self
            .slot_waits
            .iter_mut()
            .flat_map(|(name, waits)| waits.iter_mut().map(move |w| (name, w)));
        for (name, wait) in waits.filter(|(_, w)| w.progress) {
            let Some(&(position, of)) = self.slot_positions.get(name) else {
                continue;
            };
            let reason = self.slot_wait_reasons.get(name).map(|(t, _)| t.clone());
            let now_told = (position, of, reason.clone(), holders.clone());
            if wait.told.as_ref() == Some(&now_told) {
                continue;
            }
            wait.told = Some(now_told);
            sends.push((
                wait.conn,
                SlotWaiting {
                    name: name.clone(),
                    position,
                    of,
                    waited_s: now.millis_since(wait.since) / 1000,
                    reason,
                    holders: holders.clone(),
                },
            ));
        }
        for (conn, msg) in sends {
            self.send(conn, &BrokerToHub::SlotWaiting(msg));
        }
    }

    /// The held slots as rows of `status`, shown with the running jobs.
    pub(crate) fn held_slot_rows(&self, now: Timestamp) -> Vec<HeldSlot> {
        self.reserves
            .values()
            .filter(|row| self.is_slot_row(&row.name))
            .map(|row| {
                let (client_label, priority) = match self.slot_holders.get(&row.name) {
                    Some(h) => (
                        (!h.client.label.is_empty()).then(|| h.client.label.clone()),
                        h.priority,
                    ),
                    None => self.slot_standing(&row.name, None, row.taken_at),
                };
                HeldSlot {
                    runner: row.name.clone(),
                    held_since: row.taken_at,
                    held_s: now.millis_since(row.taken_at) / 1000,
                    ttl_s: row.expires_at.millis_since(row.taken_at) / 1000,
                    client_label,
                    priority,
                }
            })
            .collect()
    }

    /// The waiting slots as rows of `status`, shown with the queue, with the reason the planner
    /// gave for each wait.
    pub(crate) fn waiting_slot_rows(&self, now: Timestamp) -> Vec<WaitingSlot> {
        self.slot_waits
            .keys()
            .filter(|name| self.unmanaged.contains_key(*name))
            .filter_map(|name| {
                let wait = self.oldest_wait(name)?;
                let why = self.slot_wait_reasons.get(name);
                let client = self.slot_client(wait.conn);
                let (client_label, priority) =
                    self.slot_standing(name, client.as_ref(), wait.since);
                Some(WaitingSlot {
                    client_label,
                    priority,
                    position: self.slot_positions.get(name).map(|p| p.0),
                    runner: name.clone(),
                    waiting_since: wait.since,
                    waiting_s: now.millis_since(wait.since) / 1000,
                    wait_reason: why.map(|(text, _)| text.clone()),
                    wait_code: why.map(|(_, code)| code.to_string()),
                })
            })
            .collect()
    }

    pub(crate) fn unmanaged_infos(&self, client: &Client) -> Vec<RunnerInfo> {
        let now = self.now();
        let pool_name = self.policy.file().pool.display_name().to_string();
        let (free_mem, free_cpu) = self.pool_free();
        let pool = self.policy.policy().pool();
        let zone = match client.endpoint {
            Endpoint::Ipc { .. } => Zone::Local,
            Endpoint::Addr(_) => self.zone_of_peer(&client.endpoint),
        };
        self.unmanaged
            .values()
            .map(|row| {
                let held = self.held_slot(&row.name);
                let state = if held.is_some() {
                    UnmanagedState::Held
                } else if self.slot_waits.contains_key(&row.name) {
                    UnmanagedState::Waiting
                } else if row.last_hook_at.is_none() {
                    UnmanagedState::Unknown
                } else {
                    UnmanagedState::Idle
                };
                RunnerInfo {
                    speed_milli: None,
                    speed_manual: false,
                    other_machine: false,
                    name: row.name.clone(),
                    online: true,
                    caps: virtual_caps(pool.mem_mb, pool.cpu),
                    last_seen: row.last_hook_at,
                    free_mem_mb: free_mem,
                    free_cpu,
                    held_tags: Vec::new(),
                    services: Vec::new(),
                    unmet: Vec::new(),
                    liveness: Some(RunnerLiveness::Online),
                    silent_for_s: row.last_hook_at.map(|t| now.millis_since(t) / 1000),
                    kind: Some(RunnerKind::Unmanaged),
                    pool: Some(pool_name.clone()),
                    can_start_now: Some(false),
                    busy: Some(held.is_some()),
                    zone: Some(zone),
                    unmanaged: Some(UnmanagedInfo {
                        kind: kind_of(&row.kind),
                        dir: row.dir.clone(),
                        ttl_s: row.ttl_s,
                        state,
                        held_since: held.map(|r| r.taken_at),
                        hooks_seen_at: row.last_hook_at,
                        last_hook: row.last_hook.clone(),
                        label: row.label.clone(),
                        freeze: Some(self.freeze_state(row)),
                    }),
                    reconnecting: false,
                }
            })
            .collect()
    }
}
