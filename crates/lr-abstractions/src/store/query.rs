use super::broker_rows::{JobRecord, JobRow, SourceKind, SLOT_MARK};
use lr_core::{JobId, JobState, StepState, Timestamp};
use std::collections::BTreeMap;

/// How a run ended, as the history tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// In this state, and neither moved nor rejected.
    In(JobState),
    /// Refused at intake.
    Rejected,
    /// Given back to the hub.
    Moved,
}

/// Filter of `history` (spec 8); every set field must match, `offset` and `limit` cut the result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobFilter {
    /// Client key.
    pub client: Option<String>,
    /// Project.
    pub project: Option<String>,
    /// Source kind.
    pub source: Option<SourceKind>,
    /// Label `--as`.
    pub label: Option<String>,
    /// Profile.
    pub profile: Option<String>,
    /// State.
    pub state: Option<JobState>,
    /// Platform.
    pub platform: Option<String>,
    /// Runner.
    pub runner: Option<String>,
    /// Only runs with one of these job ids.
    pub jobs: Option<Vec<JobId>>,
    /// Only runs queued at or after this time.
    pub since: Option<Timestamp>,
    /// Only runs that started and did not finish before this time (a run still going counts).
    pub ran_since: Option<Timestamp>,
    /// Only runs that started at or before this time.
    pub ran_until: Option<Timestamp>,
    /// Only runs that are not final.
    pub active_only: bool,
    /// Only runs that are final.
    pub final_only: bool,
    /// Only runs of this client key, whatever `client` names: what a reader may see.
    pub readable: Option<String>,
    /// Only holds of slots of unmanaged runners, or only orders.
    pub slots: Option<bool>,
    /// Only runs given back to the hub, or only the others.
    pub moved: Option<bool>,
    /// Only runs that ended so.
    pub ending: Option<Ending>,
    /// Zone the run was granted in, as it is stored.
    pub zone: Option<String>,
    /// Only runs that ended at or after this time ([`JobRow::ended_at`]).
    pub ended_since: Option<Timestamp>,
    /// Skips this many runs, in the order of the result.
    pub offset: usize,
    /// Maximum number of runs, taken in the order of the result.
    pub limit: Option<usize>,
    /// Orders by finish time instead of queue time: the newest finished run first, ties by job
    /// id then client key, both descending; runs not finished come after them, newest queued
    /// first, ties again by job id then client key, both descending.
    pub by_finish: bool,
    /// Orders by [`JobRow::ended_at`], the last one first, ties by job id, queue time, then
    /// client key, all descending; wins over `by_finish`.
    pub by_end: bool,
}

impl JobFilter {
    /// Whether `job` passes every set field except `offset` and `limit`.
    pub fn matches(&self, job: &JobRow) -> bool {
        fn eq<T: PartialEq>(want: &Option<T>, have: &T) -> bool {
            want.as_ref().is_none_or(|w| w == have)
        }
        eq(&self.client, &job.key.client)
            && eq(&self.project, &job.project)
            && eq(&self.source, &job.source)
            && eq(&self.label, &job.label)
            && eq(&self.profile, &job.profile)
            && eq(&self.state, &job.state)
            && self
                .platform
                .as_ref()
                .is_none_or(|p| job.platform.as_ref() == Some(p))
            && self
                .runner
                .as_ref()
                .is_none_or(|r| job.runner.as_ref() == Some(r))
            && self
                .jobs
                .as_ref()
                .is_none_or(|ids| ids.contains(&job.key.job))
            && self.since.is_none_or(|s| job.queued_at >= s)
            && self
                .ran_since
                .is_none_or(|s| job.started_at.is_some() && job.finished_at.is_none_or(|f| f >= s))
            && self
                .ran_until
                .is_none_or(|u| job.started_at.is_some_and(|s| s <= u))
            && (!self.active_only || !job.state.is_final())
            && (!self.final_only || job.state.is_final())
            && eq(&self.readable, &job.key.client)
            && self
                .slots
                .is_none_or(|s| job.key.job.0.contains(SLOT_MARK) == s)
            && self.moved.is_none_or(|m| job.is_moved() == m)
            && self.ending.is_none_or(|e| e.matches(job))
            && self
                .zone
                .as_ref()
                .is_none_or(|z| job.zone.as_ref() == Some(z))
            && self.ended_since.is_none_or(|s| job.ended_at() >= s)
    }
}

impl Ending {
    fn matches(self, job: &JobRow) -> bool {
        let moved = matches!(job.state, JobState::Cancelled | JobState::Failed) && job.is_moved();
        match self {
            Ending::In(state) => job.state == state && !moved && !job.is_rejected(),
            Ending::Rejected => job.is_rejected(),
            Ending::Moved => moved,
        }
    }
}

/// One page of the history with what the whole selection counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobPage {
    /// The rows of the page.
    pub rows: Vec<JobRow>,
    /// How many runs the filter selects, with those outside the page.
    pub total: u64,
    /// How many of them were given back to the hub.
    pub moved: u64,
}

/// Filter of `stats` (spec 8).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatsQuery {
    /// Client key; the owner of the broker leaves it empty to see the whole pool.
    pub client: Option<String>,
    /// Project.
    pub project: Option<String>,
    /// Profile.
    pub profile: Option<String>,
    /// Only runs queued at or after this time.
    pub since: Option<Timestamp>,
}

/// Median and 95th percentile, nearest rank; `None` without samples.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spread {
    /// 50th percentile.
    pub median: Option<u64>,
    /// 95th percentile.
    pub p95: Option<u64>,
}

impl Spread {
    fn of(mut samples: Vec<u64>) -> Spread {
        Spread {
            median: nearest_rank(&mut samples, 50),
            p95: nearest_rank(&mut samples, 95),
        }
    }
}

/// Statistics of one step name within a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepStats {
    /// Step name.
    pub name: String,
    /// Steps that started.
    pub runs: u64,
    /// Steps that passed.
    pub passed: u64,
    /// Duration of started and ended steps, ms.
    pub duration_ms: Spread,
}

/// Memory of the runs of a profile: what the latest run declared and what the runs really used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryStats {
    /// `mem_mb` of the latest run of the profile.
    pub declared_mb: Option<u64>,
    /// Runs that reported a peak.
    pub measured: u64,
    /// Median peak, MB.
    pub median_mb: Option<u64>,
    /// Greatest peak, MB.
    pub max_mb: Option<u64>,
}

/// Statistics of one profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileStats {
    /// Profile name.
    pub profile: String,
    /// Final runs.
    pub runs: u64,
    /// Passed runs.
    pub passed: u64,
    /// Failed runs.
    pub failed: u64,
    /// Timed out runs.
    pub timeouts: u64,
    /// Cancelled runs.
    pub cancelled: u64,
    /// Lost runs.
    pub lost: u64,
    /// Wait from `queued_at` to `started_at`, ms, for runs that started.
    pub wait_ms: Spread,
    /// Duration from `started_at` to `finished_at`, ms, for runs that started.
    pub duration_ms: Spread,
    /// Per step name, in step order of first appearance.
    pub steps: Vec<StepStats>,
    /// Declared and real memory.
    pub mem: MemoryStats,
}

/// How much of the pool a client used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientUsage {
    /// Client key.
    pub client: String,
    /// Client label.
    pub label: String,
    /// Final runs.
    pub runs: u64,
    /// Sum of run durations, ms.
    pub busy_ms: u64,
}

/// Statistics of the history (spec 8 `stats`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    /// Per profile, by name.
    pub profiles: Vec<ProfileStats>,
    /// Per client, by client key.
    pub clients: Vec<ClientUsage>,
}

/// Nearest-rank percentile `pct` (1..=100) of `values`; sorts them. `None` when empty.
pub fn nearest_rank(values: &mut [u64], pct: u8) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let n = values.len();
    let rank = (usize::from(pct.clamp(1, 100)) * n).div_ceil(100);
    Some(values[rank.max(1) - 1])
}

fn span(from: Option<Timestamp>, to: Option<Timestamp>) -> Option<u64> {
    Some(to?.millis_since(from?))
}

/// The statistics every [`super::BrokerStore`] returns: computed over final runs matching
/// `query`, so the SQLite store and the fake agree by construction.
pub fn compute_stats(jobs: &[JobRecord], query: &StatsQuery) -> Stats {
    let filter = JobFilter {
        client: query.client.clone(),
        project: query.project.clone(),
        profile: query.profile.clone(),
        since: query.since,
        ..JobFilter::default()
    };
    let selected: Vec<&JobRecord> = jobs
        .iter()
        .filter(|r| r.job.state.is_final() && filter.matches(&r.job))
        .collect();
    let mut by_profile: BTreeMap<&str, Vec<&JobRecord>> = BTreeMap::new();
    let mut clients: BTreeMap<&str, ClientUsage> = BTreeMap::new();
    for r in &selected {
        by_profile.entry(&r.job.profile).or_default().push(r);
        let usage = clients
            .entry(&r.job.key.client)
            .or_insert_with(|| ClientUsage {
                client: r.job.key.client.clone(),
                label: r.job.client_label.clone(),
                runs: 0,
                busy_ms: 0,
            });
        usage.runs += 1;
        usage.busy_ms += span(r.job.started_at, r.job.finished_at).unwrap_or(0);
    }
    Stats {
        profiles: by_profile
            .into_iter()
            .map(|(name, runs)| profile_stats(name, &runs))
            .collect(),
        clients: clients.into_values().collect(),
    }
}

fn memory_stats(runs: &[&JobRecord]) -> MemoryStats {
    let mut peaks: Vec<u64> = runs.iter().filter_map(|r| r.job.peak_mem_mb).collect();
    let declared_mb = runs
        .iter()
        .max_by_key(|r| r.job.queued_at)
        .and_then(|r| serde_json::from_str::<serde_json::Value>(&r.spec.resolved_json).ok())
        .and_then(|v| v["requirements"]["mem_mb"].as_u64());
    MemoryStats {
        declared_mb,
        measured: peaks.len() as u64,
        median_mb: nearest_rank(&mut peaks, 50),
        max_mb: peaks.iter().copied().max(),
    }
}

fn profile_stats(name: &str, runs: &[&JobRecord]) -> ProfileStats {
    let count = |s: JobState| runs.iter().filter(|r| r.job.state == s).count() as u64;
    let started: Vec<&&JobRecord> = runs.iter().filter(|r| r.job.started_at.is_some()).collect();
    let mut steps: Vec<(String, Vec<u64>, u64, u64)> = Vec::new();
    for r in runs {
        for s in &r.steps {
            if s.started_at.is_none() {
                continue;
            }
            let i = match steps.iter().position(|e| e.0 == s.name) {
                Some(i) => i,
                None => {
                    steps.push((s.name.clone(), Vec::new(), 0, 0));
                    steps.len() - 1
                }
            };
            let entry = &mut steps[i];
            entry.2 += 1;
            if s.state == StepState::Passed {
                entry.3 += 1;
            }
            if let Some(d) = span(s.started_at, s.finished_at) {
                entry.1.push(d);
            }
        }
    }
    ProfileStats {
        mem: memory_stats(runs),
        profile: name.to_string(),
        runs: runs.len() as u64,
        passed: count(JobState::Passed),
        failed: count(JobState::Failed),
        timeouts: count(JobState::Timeout),
        cancelled: count(JobState::Cancelled),
        lost: count(JobState::Lost),
        wait_ms: Spread::of(
            started
                .iter()
                .filter_map(|r| span(Some(r.job.queued_at), r.job.started_at))
                .collect(),
        ),
        duration_ms: Spread::of(
            started
                .iter()
                .filter_map(|r| span(r.job.started_at, r.job.finished_at))
                .collect(),
        ),
        steps: steps
            .into_iter()
            .map(|(name, durations, runs, passed)| StepStats {
                name,
                runs,
                passed,
                duration_ms: Spread::of(durations),
            })
            .collect(),
    }
}
