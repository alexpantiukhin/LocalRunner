use crate::admission::LoadResource;
use crate::matching::{Mismatch, MismatchReason};
use crate::model::{JobId, Timestamp};
use crate::requirements::Requirements;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// `[pool]` of the broker policy: the shared budget of one pool (spec 3.6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolLimits {
    /// Memory of the pool in MB.
    pub mem_mb: u64,
    /// CPU of the pool.
    pub cpu: u32,
    /// Tags that one job at a time may hold, whether or not the order marks them exclusive.
    pub exclusive_tags: BTreeSet<String>,
}

/// Free part of the pool budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Free {
    /// Free memory in MB.
    pub mem_mb: u64,
    /// Free CPU.
    pub cpu: u32,
}

/// Why an order cannot start right now; it stays queued and shows the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wait {
    /// Not enough free pool memory.
    Memory {
        /// Needed MB.
        needed: u64,
        /// Free MB.
        free: u64,
    },
    /// Not enough free pool CPU.
    Cpu {
        /// Needed CPU.
        needed: u32,
        /// Free CPU.
        free: u32,
    },
    /// A tag is held by another job and one of the two holds it exclusively.
    Exclusive {
        /// The contested tag.
        tag: String,
        /// The job holding it.
        holder: JobId,
    },
    /// Another order that works in the client's directory of this one holds it exclusively.
    Directory {
        /// The job holding it.
        holder: JobId,
    },
    /// Part of the pool is reserved by a rule this order does not match.
    Reserved {
        /// Rule name or number.
        rule: String,
        /// Reserved CPU still unused by its orders.
        cpu: u32,
        /// CPU of the pool.
        pool_cpu: u32,
        /// Reserved MB still unused by its orders.
        mem_mb: u64,
        /// MB of the pool.
        pool_mem_mb: u64,
    },
    /// The group of the order reached its quota.
    Quota {
        /// Rule name or number.
        rule: String,
        /// Jobs of the group running now.
        running: u32,
        /// `max_running` of the quota, if set.
        max_running: Option<u32>,
        /// MB of the group running now.
        mem_mb: u64,
        /// `max_mem_mb` of the quota, if set.
        max_mem_mb: Option<u64>,
    },
    /// Every runner that suits the order is busy.
    RunnerBusy,
    /// No online runner that has reported its secrets suits the order; it waits only for
    /// runners that are offline and would suit it, or that have not reported their secrets yet
    /// and may declare them. Such an order is under the offline timer of the broker.
    RunnerOffline {
        /// Names of the offline runners that suit the order, sorted.
        runners: Vec<String>,
        /// Names of the runners that have not reported their secrets yet, sorted.
        unreported: Vec<String>,
    },
    /// Every runner that suits the order is draining: it takes no order until it stops or is
    /// started again.
    RunnerDraining,
    /// A speed measurement of the broker is ahead: nothing starts until it ends.
    Measurement,
    /// No registered runner suits the order.
    NoRunner,
    /// Starting now would delay the reserved start of the head order.
    HeadReserved {
        /// The head order.
        head: JobId,
        /// Its reserved start.
        at: Timestamp,
    },
    /// The machine of every suitable runner is busy with processes outside localrunner.
    ForeignLoad {
        /// The resource that is short.
        resource: LoadResource,
        /// Needed MB (with the headroom) or CPU.
        needed: u64,
        /// Free MB, or foreign CPU busy percent.
        level: u64,
    },
    /// The disk of every suitable runner has less free space than a job may start with.
    LowDisk {
        /// Free MB on the runner with the most.
        free_mb: u64,
        /// Needed MB: the runner's `[accept] min_free_disk_mb` or the job's `disk_mb`, the larger.
        needed_mb: u64,
    },
}

/// A disk size as people read it: megabytes below a gigabyte, gigabytes (rounded up with `up`,
/// else down) from there, so a runner 44 MB short of its floor does not read `0 GB`.
pub fn disk_text(mb: u64, up: bool) -> String {
    match mb < 1024 {
        true => format!("{mb} MB"),
        false => format!("{} GB", if up { mb.div_ceil(1024) } else { mb / 1024 }),
    }
}

impl fmt::Display for Wait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory { needed, free } => write!(f, "needs {needed} MB, {free} free"),
            Self::Cpu { needed, free } => write!(f, "needs {needed} CPU, {free} free"),
            Self::Exclusive { tag, holder } => write!(f, "tag {tag} is held by job {holder}"),
            Self::Directory { holder } => write!(f, "the directory is held by job {holder}"),
            Self::Reserved {
                rule,
                cpu,
                pool_cpu,
                mem_mb,
                pool_mem_mb,
            } => {
                let mut parts = Vec::new();
                if *cpu > 0 {
                    parts.push(format!("{cpu} of {pool_cpu} cores"));
                }
                if *mem_mb > 0 {
                    parts.push(format!("{mem_mb} of {pool_mem_mb} MB"));
                }
                write!(f, "rule {rule}: {} reserved", parts.join(" and "))
            }
            Self::Quota {
                rule,
                running,
                max_running,
                mem_mb,
                max_mem_mb,
            } => {
                write!(f, "rule {rule}: group quota, {running} running")?;
                if let Some(max) = max_running {
                    write!(f, " of {max}")?;
                }
                write!(f, ", memory {mem_mb} MB")?;
                if let Some(max) = max_mem_mb {
                    write!(f, " of {max}")?;
                }
                Ok(())
            }
            Self::LowDisk { free_mb, needed_mb } => write!(
                f,
                "low disk: {} free of {} needed",
                disk_text(*free_mb, false),
                disk_text(*needed_mb, true)
            ),
            Self::RunnerBusy => write!(f, "the runner is busy"),
            Self::RunnerOffline {
                runners,
                unreported,
            } => {
                let mut parts = Vec::new();
                if !runners.is_empty() {
                    parts.push(format!(
                        "the matching runners are offline: {}",
                        runners.join(", ")
                    ));
                }
                match unreported.as_slice() {
                    [] => {}
                    [one] => parts.push(format!("runner {one} has not reported its secrets yet")),
                    many => parts.push(format!(
                        "runners {} have not reported their secrets yet",
                        many.join(", ")
                    )),
                }
                f.write_str(&parts.join("; "))
            }
            Self::RunnerDraining => write!(f, "the matching runners are draining"),
            Self::Measurement => write!(f, "a speed measurement is ahead"),
            Self::NoRunner => write!(f, "no matching runner"),
            Self::HeadReserved { head, at } => {
                write!(f, "the start is reserved for {head} at {at}")
            }
            Self::ForeignLoad {
                resource: LoadResource::Memory,
                needed,
                level,
            } => write!(
                f,
                "busy with foreign processes: {level} MB free, {needed} MB needed"
            ),
            Self::ForeignLoad {
                resource: LoadResource::Cpu,
                needed,
                level,
            } => write!(
                f,
                "busy with foreign processes: CPU {level}%, {needed} cores needed"
            ),
        }
    }
}

/// Why an order is refused at intake: it can never run here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// The order needs more memory than the whole pool.
    PoolMemory {
        /// Needed MB.
        needed: u64,
        /// Pool MB.
        limit: u64,
    },
    /// The order needs more CPU than the whole pool.
    PoolCpu {
        /// Needed CPU.
        needed: u32,
        /// Pool CPU.
        limit: u32,
    },
    /// The order timeout exceeds `[limits] max_job_timeout_s`.
    Timeout {
        /// Needed seconds.
        needed: u64,
        /// Ceiling seconds.
        ceiling: u64,
    },
    /// Reserves of rules the order does not match leave it too little of the pool.
    Reserved {
        /// Rule name or number.
        rule: String,
        /// Needed MB.
        mem_mb: u64,
        /// Needed CPU.
        cpu: u32,
    },
    /// The quota of the group is below the order even with nothing running.
    Quota {
        /// Rule name or number.
        rule: String,
        /// Needed MB.
        mem_mb: u64,
        /// `max_mem_mb` of the quota.
        max_mem_mb: Option<u64>,
        /// `max_running` of the quota.
        max_running: Option<u32>,
    },
    /// No registered runner suits the order; every runner with its reasons.
    NoMatchingRunner {
        /// Runner name and why it does not suit.
        runners: Vec<(String, Mismatch)>,
    },
    /// An order limited to the `local` zone and no runner of the client's installation is online.
    NoRunnerOnMachine,
}

impl fmt::Display for Reject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PoolMemory { needed, limit } => {
                write!(f, "needs {needed} MB, the pool maximum is {limit}")
            }
            Self::PoolCpu { needed, limit } => {
                write!(f, "needs {needed} CPU, the pool maximum is {limit}")
            }
            Self::Timeout { needed, ceiling } => {
                write!(f, "the timeout ceiling is {ceiling} s, {needed} needed")
            }
            Self::Reserved { rule, mem_mb, cpu } => write!(
                f,
                "rule {rule}: after the reserve the pool has no {mem_mb} MB and {cpu} CPU left"
            ),
            Self::Quota {
                rule,
                mem_mb,
                max_mem_mb,
                max_running,
            } => {
                write!(f, "rule {rule}: group quota")?;
                if let Some(max) = max_mem_mb {
                    write!(f, " {max} MB is less than {mem_mb}")?;
                }
                if let Some(max) = max_running {
                    write!(f, " max_running {max}")?;
                }
                Ok(())
            }
            Self::NoMatchingRunner { runners } => {
                if runners.is_empty() {
                    return write!(f, "no registered runners");
                }
                let unmanaged = |m: &Mismatch| m.reasons.contains(&MismatchReason::SlotsOnly);
                let parts: Vec<String> = runners
                    .iter()
                    .filter(|(_, m)| !unmanaged(m))
                    .map(|(n, m)| format!("{n}: {m}"))
                    .collect();
                if parts.is_empty() {
                    return f.write_str(
                        "no runner takes orders: the registered runners are all unmanaged",
                    );
                }
                f.write_str(&parts.join(" | "))
            }
            Self::NoRunnerOnMachine => {
                write!(f, "no runner on your installation, start it: up")
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Grant {
    mem_mb: u64,
    cpu: u32,
    tags: BTreeSet<String>,
    exclusive: BTreeSet<String>,
}

/// Pure bookkeeping of the pool budget: memory, CPU and held tags (spec 3.6, 6).
#[derive(Debug, Clone)]
pub struct Scheduler {
    limits: PoolLimits,
    grants: BTreeMap<JobId, Grant>,
}

impl Scheduler {
    /// An empty pool with these limits.
    pub fn new(limits: PoolLimits) -> Scheduler {
        Scheduler {
            limits,
            grants: BTreeMap::new(),
        }
    }

    /// Limits of the pool.
    pub fn limits(&self) -> &PoolLimits {
        &self.limits
    }

    /// Checks that `req` fits an otherwise empty pool.
    pub fn can_ever_fit(&self, req: &Requirements) -> Result<(), Reject> {
        if req.mem_mb > self.limits.mem_mb {
            return Err(Reject::PoolMemory {
                needed: req.mem_mb,
                limit: self.limits.mem_mb,
            });
        }
        if req.cpu > self.limits.cpu {
            return Err(Reject::PoolCpu {
                needed: req.cpu,
                limit: self.limits.cpu,
            });
        }
        Ok(())
    }

    /// Free memory and CPU.
    pub fn free(&self) -> Free {
        let mem = self
            .grants
            .values()
            .fold(0u64, |a, g| a.saturating_add(g.mem_mb));
        let cpu = self
            .grants
            .values()
            .fold(0u32, |a, g| a.saturating_add(g.cpu));
        Free {
            mem_mb: self.limits.mem_mb.saturating_sub(mem),
            cpu: self.limits.cpu.saturating_sub(cpu),
        }
    }

    /// Whether `job` holds a grant.
    pub fn holds(&self, job: &JobId) -> bool {
        self.grants.contains_key(job)
    }

    fn grant_of(&self, req: &Requirements) -> Grant {
        let mut tags = req.tags.clone();
        tags.extend(req.exclusive.iter().cloned());
        let mut exclusive = req.exclusive.clone();
        exclusive.extend(self.limits.exclusive_tags.intersection(&tags).cloned());
        Grant {
            mem_mb: req.mem_mb,
            cpu: req.cpu,
            tags,
            exclusive,
        }
    }

    /// Checks without side effects whether [`Scheduler::try_grant`] would succeed now.
    pub fn can_grant(&self, job: &JobId, req: &Requirements) -> Result<(), Wait> {
        if self.holds(job) {
            return Ok(());
        }
        let free = self.free();
        if req.mem_mb > free.mem_mb {
            return Err(Wait::Memory {
                needed: req.mem_mb,
                free: free.mem_mb,
            });
        }
        if req.cpu > free.cpu {
            return Err(Wait::Cpu {
                needed: req.cpu,
                free: free.cpu,
            });
        }
        let want = self.grant_of(req);
        for tag in &want.tags {
            for (holder, held) in &self.grants {
                if held.tags.contains(tag)
                    && (want.exclusive.contains(tag) || held.exclusive.contains(tag))
                {
                    return Err(Wait::Exclusive {
                        tag: tag.clone(),
                        holder: holder.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Grants memory, CPU and tags of `req` all at once or nothing; a job that already holds
    /// a grant keeps it unchanged.
    pub fn try_grant(&mut self, job: &JobId, req: &Requirements) -> Result<(), Wait> {
        self.can_grant(job, req)?;
        if !self.holds(job) {
            let grant = self.grant_of(req);
            self.grants.insert(job.clone(), grant);
        }
        Ok(())
    }

    /// Records the grant of a job that already runs, without checks (for example after a
    /// broker restart or a policy reload that shrank the pool).
    pub fn insert_running(&mut self, job: &JobId, req: &Requirements) {
        let grant = self.grant_of(req);
        self.grants.insert(job.clone(), grant);
    }

    /// Releases the grant of `job`; an unknown job is ignored.
    pub fn release(&mut self, job: &JobId) {
        self.grants.remove(job);
    }
}
