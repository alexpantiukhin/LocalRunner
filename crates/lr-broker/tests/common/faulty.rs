use async_trait::async_trait;
use lr_abstractions::fakes::MemoryBrokerStore;
use lr_abstractions::{
    Admission, Applied, BrokerStore, Inbound, Intake, JobFilter, JobKey, JobPage, JobRecord,
    JobRow, JobSpecRow, Join, JoinCodeRow, LogAppend, MachineRow, OrderRow, OutboxBacklog,
    OutboxEntry, OutboxKind, PruneLimits, PruneReport, Revoked, RunnerRow, RunnerState, Stats,
    StatsQuery, StepUpdate, StoreError, Transition,
};
use lr_core::{JobId, Timestamp};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{watch, Notify};

pub struct FaultyStore {
    pub inner: Arc<MemoryBrokerStore>,
    pub fail_accept: AtomicBool,
    pub hold_accept: AtomicBool,
    pub accept_entered: Notify,
    pub accept_release: Notify,
    pub fail_accept_seq: AtomicBool,
    pub fail_update_step: AtomicBool,
    pub fail_transition: AtomicBool,
    pub fail_requeue: AtomicBool,
    pub fail_push_result: AtomicBool,
    pub panic_prune: AtomicBool,
    pub fail_prune: AtomicBool,
    pub hold_prune: AtomicBool,
    pub prune_release: Notify,
    pub prunes: Mutex<Vec<PruneLimits>>,
    pub expires: Mutex<Vec<Timestamp>>,
    pub pending: Mutex<Vec<OutboxEntry>>,
    pub whole_log_reads: AtomicUsize,
    pub filters: Mutex<Vec<JobFilter>>,
    pub loaded: Mutex<Vec<String>>,
    pub given: AtomicUsize,
    pub runner_states: AtomicUsize,
    pub fail_reserve: AtomicBool,
    pub fail_unmanaged: AtomicBool,
    pub hold_drop: AtomicBool,
    pub drop_entered: Notify,
    pub drop_release: Notify,
    changed: watch::Sender<u64>,
}

impl FaultyStore {
    pub fn new(inner: Arc<MemoryBrokerStore>) -> FaultyStore {
        FaultyStore {
            inner,
            fail_accept: AtomicBool::new(false),
            hold_accept: AtomicBool::new(false),
            accept_entered: Notify::new(),
            accept_release: Notify::new(),
            fail_accept_seq: AtomicBool::new(false),
            fail_update_step: AtomicBool::new(false),
            fail_transition: AtomicBool::new(false),
            fail_requeue: AtomicBool::new(false),
            fail_push_result: AtomicBool::new(false),
            panic_prune: AtomicBool::new(false),
            fail_prune: AtomicBool::new(false),
            hold_prune: AtomicBool::new(false),
            prune_release: Notify::new(),
            prunes: Mutex::new(Vec::new()),
            expires: Mutex::new(Vec::new()),
            pending: Mutex::new(Vec::new()),
            whole_log_reads: AtomicUsize::new(0),
            filters: Mutex::new(Vec::new()),
            loaded: Mutex::new(Vec::new()),
            given: AtomicUsize::new(0),
            runner_states: AtomicUsize::new(0),
            fail_reserve: AtomicBool::new(false),
            fail_unmanaged: AtomicBool::new(false),
            hold_drop: AtomicBool::new(false),
            drop_entered: Notify::new(),
            drop_release: Notify::new(),
            changed: watch::channel(0).0,
        }
    }

    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn changed(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    pub fn set(flag: &AtomicBool) {
        flag.store(true, Ordering::SeqCst);
    }

    pub fn clear(flag: &AtomicBool) {
        flag.store(false, Ordering::SeqCst);
    }

    pub fn reads(&self) -> usize {
        self.whole_log_reads.load(Ordering::SeqCst)
    }

    pub fn seen_filters(&self) -> Vec<JobFilter> {
        self.filters.lock().unwrap().clone()
    }
}

fn io() -> StoreError {
    StoreError::Io("disk full".into())
}

#[async_trait]
impl BrokerStore for FaultyStore {
    async fn accept(&self, intake: Intake) -> Result<Admission, StoreError> {
        if self.fail_accept.load(Ordering::SeqCst) {
            return Err(io());
        }
        if self.hold_accept.load(Ordering::SeqCst) {
            self.accept_entered.notify_one();
            self.accept_release.notified().await;
        }
        self.inner.accept(intake).await
    }
    async fn record_slot_run(&self, run: lr_abstractions::JobRecord) -> Result<(), StoreError> {
        self.inner.record_slot_run(run).await
    }
    async fn orders(&self) -> Result<Vec<OrderRow>, StoreError> {
        self.inner.orders().await
    }
    async fn grant(&self, key: &JobKey, runner: &str) -> Result<(), StoreError> {
        self.inner.grant(key, runner).await
    }
    async fn grant_with(
        &self,
        key: &JobKey,
        runner: &str,
        placement: lr_abstractions::Placement,
    ) -> Result<(), StoreError> {
        self.inner.grant_with(key, runner, placement).await
    }
    async fn requeue(&self, key: &JobKey) -> Result<(), StoreError> {
        if self.fail_requeue.load(Ordering::SeqCst) {
            return Err(io());
        }
        self.inner.requeue(key).await
    }
    async fn transition(&self, key: &JobKey, change: Transition) -> Result<Applied, StoreError> {
        if self.fail_transition.load(Ordering::SeqCst) {
            return Err(io());
        }
        self.inner.transition(key, change).await
    }
    async fn record_cancel(
        &self,
        key: &JobKey,
        by: &str,
        reason: &str,
    ) -> Result<Applied, StoreError> {
        self.inner.record_cancel(key, by, reason).await
    }
    async fn replace_spec(&self, key: &JobKey, spec: JobSpecRow) -> Result<Applied, StoreError> {
        self.inner.replace_spec(key, spec).await
    }
    async fn update_step(&self, key: &JobKey, update: StepUpdate) -> Result<Applied, StoreError> {
        if self.fail_update_step.load(Ordering::SeqCst) {
            return Err(io());
        }
        self.inner.update_step(key, update).await
    }
    async fn accept_seq(&self, key: &JobKey, from: Inbound, seq: u64) -> Result<bool, StoreError> {
        if self.fail_accept_seq.load(Ordering::SeqCst) {
            return Err(io());
        }
        self.inner.accept_seq(key, from, seq).await
    }
    async fn last_seq(&self, key: &JobKey, from: Inbound) -> Result<u64, StoreError> {
        self.inner.last_seq(key, from).await
    }
    async fn next_seq_to_runner(&self, key: &JobKey) -> Result<u64, StoreError> {
        self.inner.next_seq_to_runner(key).await
    }
    async fn append_log(
        &self,
        key: &JobKey,
        data: &[u8],
        at: Timestamp,
        limit_bytes: u64,
    ) -> Result<LogAppend, StoreError> {
        self.inner.append_log(key, data, at, limit_bytes).await
    }
    async fn read_log(&self, key: &JobKey) -> Result<Vec<u8>, StoreError> {
        self.whole_log_reads.fetch_add(1, Ordering::SeqCst);
        self.inner.read_log(key).await
    }
    async fn read_log_tail(&self, key: &JobKey, max_bytes: u64) -> Result<Vec<u8>, StoreError> {
        self.inner.read_log_tail(key, max_bytes).await
    }
    async fn job(&self, key: &JobKey) -> Result<Option<JobRecord>, StoreError> {
        self.loaded.lock().unwrap().push(key.job.0.clone());
        self.inner.job(key).await
    }
    async fn job_rows(&self, filter: &JobFilter) -> Result<Vec<JobRow>, StoreError> {
        let rows = self.inner.job_rows(filter).await?;
        self.given.fetch_add(rows.len(), Ordering::SeqCst);
        Ok(rows)
    }
    async fn job_page(&self, filter: &JobFilter) -> Result<JobPage, StoreError> {
        let page = self.inner.job_page(filter).await?;
        self.given.fetch_add(page.rows.len(), Ordering::SeqCst);
        Ok(page)
    }
    async fn oldest_run_start(&self) -> Result<Option<Timestamp>, StoreError> {
        self.inner.oldest_run_start().await
    }
    async fn jobs(&self, filter: &JobFilter) -> Result<Vec<JobRecord>, StoreError> {
        self.filters.lock().unwrap().push(filter.clone());
        let runs = self.inner.jobs(filter).await?;
        self.given.fetch_add(runs.len(), Ordering::SeqCst);
        Ok(runs)
    }
    async fn stats(&self, query: &StatsQuery) -> Result<Stats, StoreError> {
        self.inner.stats(query).await
    }
    async fn forget_run(&self, key: &JobKey) -> Result<bool, StoreError> {
        self.inner.forget_run(key).await
    }
    async fn prune(&self, limits: PruneLimits) -> Result<PruneReport, StoreError> {
        if self.panic_prune.swap(false, Ordering::SeqCst) {
            panic!("injected prune panic");
        }
        self.prunes.lock().unwrap().push(limits);
        self.changed();
        if self.hold_prune.load(Ordering::SeqCst) {
            self.prune_release.notified().await;
        }
        if self.fail_prune.load(Ordering::SeqCst) {
            self.changed();
            return Err(io());
        }
        let report = self.inner.prune(limits).await;
        self.changed();
        report
    }
    async fn issue_code(&self, code: JoinCodeRow) -> Result<(), StoreError> {
        self.inner.issue_code(code).await
    }
    async fn join_code(&self, code_hash: &str) -> Result<Option<JoinCodeRow>, StoreError> {
        self.inner.join_code(code_hash).await
    }
    async fn join_codes(&self) -> Result<Vec<JoinCodeRow>, StoreError> {
        self.inner.join_codes().await
    }
    async fn put_reserve(&self, row: lr_abstractions::ReserveRow) -> Result<(), StoreError> {
        if self.fail_reserve.load(Ordering::SeqCst) {
            return Err(io());
        }
        self.inner.put_reserve(row).await
    }
    async fn drop_reserve(&self, name: &str) -> Result<bool, StoreError> {
        if self.hold_drop.load(Ordering::SeqCst) {
            self.drop_entered.notify_one();
            self.drop_release.notified().await;
        }
        if self.fail_reserve.load(Ordering::SeqCst) {
            return Err(io());
        }
        self.inner.drop_reserve(name).await
    }
    async fn reserves(&self) -> Result<Vec<lr_abstractions::ReserveRow>, StoreError> {
        self.inner.reserves().await
    }
    async fn put_unmanaged(&self, row: lr_abstractions::UnmanagedRow) -> Result<(), StoreError> {
        if self.fail_unmanaged.load(Ordering::SeqCst) {
            return Err(io());
        }
        self.inner.put_unmanaged(row).await
    }
    async fn drop_unmanaged(&self, name: &str) -> Result<bool, StoreError> {
        if self.fail_unmanaged.load(Ordering::SeqCst) {
            return Err(io());
        }
        self.inner.drop_unmanaged(name).await
    }
    async fn unmanaged(&self) -> Result<Vec<lr_abstractions::UnmanagedRow>, StoreError> {
        self.inner.unmanaged().await
    }
    async fn touch_unmanaged(
        &self,
        name: &str,
        at: Timestamp,
        event: &str,
    ) -> Result<bool, StoreError> {
        self.inner.touch_unmanaged(name, at, event).await
    }
    async fn redeem(&self, join: Join) -> Result<MachineRow, StoreError> {
        self.inner.redeem(join).await
    }
    async fn machines(&self) -> Result<Vec<MachineRow>, StoreError> {
        self.inner.machines().await
    }
    async fn machine_by_key(&self, public_key: &str) -> Result<Option<MachineRow>, StoreError> {
        self.inner.machine_by_key(public_key).await
    }
    async fn touch_machine(&self, name: &str, at: Timestamp) -> Result<(), StoreError> {
        self.inner.touch_machine(name, at).await
    }
    async fn revoke(&self, name: &str, at: Timestamp) -> Result<Revoked, StoreError> {
        self.inner.revoke(name, at).await
    }
    async fn upsert_runner(&self, runner: RunnerRow) -> Result<(), StoreError> {
        self.inner.upsert_runner(runner).await
    }
    async fn set_runner_state(
        &self,
        name: &str,
        state: RunnerState,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let done = self.inner.set_runner_state(name, state, at).await;
        self.runner_states.fetch_add(1, Ordering::SeqCst);
        self.changed();
        done
    }
    async fn runners(&self) -> Result<Vec<RunnerRow>, StoreError> {
        self.inner.runners().await
    }
    async fn push_result(
        &self,
        client: &str,
        job: &JobId,
        kind: OutboxKind,
        payload: String,
        at: Timestamp,
        limit_bytes: u64,
    ) -> Result<Option<u64>, StoreError> {
        if self.fail_push_result.load(Ordering::SeqCst) {
            return Err(io());
        }
        self.inner
            .push_result(client, job, kind, payload, at, limit_bytes)
            .await
    }
    async fn pending_results(&self, client: &str) -> Result<Vec<OutboxEntry>, StoreError> {
        let staged = self.pending.lock().unwrap().clone();
        if !staged.is_empty() {
            return Ok(staged);
        }
        self.inner.pending_results(client).await
    }
    async fn ack_results(&self, client: &str, job: &JobId, seq: u64) -> Result<usize, StoreError> {
        self.inner.ack_results(client, job, seq).await
    }
    async fn expire_results(&self, before: Timestamp) -> Result<usize, StoreError> {
        self.expires.lock().unwrap().push(before);
        let expired = self.inner.expire_results(before).await;
        self.changed();
        expired
    }
    async fn results_backlog(&self) -> Result<OutboxBacklog, StoreError> {
        self.inner.results_backlog().await
    }
}
