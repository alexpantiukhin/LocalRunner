use crate::model::Zone;
use crate::program::unmet;
use crate::requirements::{MachineRef, Requirements};
use crate::scaling::{speed_text, Scaling, SPEED_ONE};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// State of a runner service as far as matching is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStatus {
    /// Declared and usable.
    Available,
    /// Restart limit exhausted: the runner does not suit jobs that need it.
    Unavailable,
}

/// `[accept]` of `runner.toml`: a reserve for heavy orders.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Accept {
    /// Only orders needing at least this much memory are accepted.
    pub min_mem_mb: Option<u64>,
    /// A job starts only while the volume of the job root has at least this much free disk (the
    /// larger of this and the job's own `disk_mb` counts).
    pub min_free_disk_mb: Option<u64>,
}

/// What a runner reports about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    /// Platform labels of the owner.
    pub platforms: BTreeSet<String>,
    /// Memory capacity in MB.
    pub mem_mb: u64,
    /// CPU capacity.
    pub cpu: u32,
    /// Free disk space in MB.
    pub disk_mb: u64,
    /// Programs found (and checked) on the runner.
    pub programs: BTreeSet<String>,
    /// Versions of the programs that declare one, in the order of the runner; a program
    /// without versions is not a key.
    pub program_versions: BTreeMap<String, Vec<String>>,
    /// Declared tags.
    pub tags: BTreeSet<String>,
    /// `max_job_timeout_s`; `None` means no ceiling.
    pub max_job_timeout_s: Option<u64>,
    /// Declared services.
    pub services: BTreeMap<String, ServiceStatus>,
    /// Zone of the runner relative to the client.
    pub zone: Zone,
    /// Machine reference of the runner, see [`MachineRef`].
    pub machine: Option<MachineRef>,
    /// Reserve rule of the owner.
    pub accept: Accept,
    /// Command names the owner declared for clients limited to named commands.
    pub commands: BTreeSet<String>,
    /// Names of the `[secret.*]` the runner declares; `None` when the runner has not reported
    /// them (an older one, or one restored from the broker database that has not reconnected),
    /// which counts as "may declare": see [`MismatchReason::SecretsUnreported`].
    pub secrets: Option<BTreeSet<String>>,
    /// Names the runner provides to a job through `[job_env]` or `inherit`; `None` when the
    /// runner does not report them.
    pub job_env: Option<BTreeSet<String>>,
    /// Speed of one core as the benchmark of the runner measured it.
    pub core_score: Option<u64>,
    /// Version of that benchmark.
    pub bench: Option<u16>,
}

/// One reason a runner does not suit an order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MismatchReason {
    /// The runner has none of the platform.
    Platform {
        /// Needed platform.
        needed: String,
    },
    /// Not enough memory.
    Memory {
        /// Needed MB.
        needed: u64,
        /// Runner MB.
        available: u64,
    },
    /// Not enough CPU.
    Cpu {
        /// Needed CPU.
        needed: u32,
        /// Runner CPU.
        available: u32,
    },
    /// Not enough disk.
    Disk {
        /// Needed MB.
        needed: u64,
        /// Free MB.
        available: u64,
    },
    /// A program is missing or no version of it fits.
    Program {
        /// The requirements on the program as written, comma separated.
        name: String,
        /// The versions the runner has; `None` when it does not have the program at all.
        versions: Option<Vec<String>>,
    },
    /// A tag is not declared.
    Tag {
        /// Tag name.
        name: String,
    },
    /// The job timeout exceeds the runner ceiling.
    Timeout {
        /// Needed seconds.
        needed: u64,
        /// Ceiling seconds.
        ceiling: u64,
    },
    /// A service is not declared.
    ServiceMissing {
        /// Service name.
        name: String,
    },
    /// A service is unavailable.
    ServiceUnavailable {
        /// Service name.
        name: String,
    },
    /// The zone of the runner is not among the zones the order allows.
    Zone {
        /// Zone of the runner.
        runner: Zone,
        /// Zones the order allows.
        allowed: BTreeSet<Zone>,
    },

    /// The zone of the runner has steps only from profile variants and none fits the runner.
    Variant {
        /// Zone of the runner.
        zone: Zone,
    },
    /// A command name of the order is not declared by the runner.
    CommandMissing {
        /// Command name.
        name: String,
    },
    /// A secret the order asks for is not declared by the runner.
    SecretMissing {
        /// Secret name.
        name: String,
    },
    /// The order asks for secrets and the runner has not reported which it declares. The
    /// runner may declare them: it does not start the order, but an order that only this
    /// keeps from a runner is accepted and waits until the runner reports
    /// ([`Mismatch::awaits_secrets`]).
    SecretsUnreported,
    /// An environment variable the order needs is not provided by the runner.
    EnvMissing {
        /// Variable name.
        name: String,
    },
    /// The order is lighter than the owner's reserve.
    BelowAccept {
        /// Memory of the order.
        needed: u64,
        /// Required minimum.
        min: u64,
    },
    /// The runner is the virtual runner of an unmanaged registration and takes only its slot.
    SlotsOnly,
    /// The order is the slot of another virtual runner and runs only there.
    SlotOfAnotherRunner {
        /// Name of the virtual runner the slot belongs to.
        runner: String,
    },
    /// The runner already had this order and ran out of disk for it (`avoid` of the order).
    OutOfDiskBefore,
    /// A value computed for the speed of the runner does not suit it.
    Scaled {
        /// Speed of the runner in thousandths.
        speed_milli: u32,
        /// What does not suit.
        reason: Box<MismatchReason>,
    },
    /// A value computed for the runner is above the pool of the broker.
    PoolCpu {
        /// Needed CPU.
        needed: u32,
        /// Pool CPU.
        limit: u32,
    },
    /// A timeout computed for the runner is above the maximum of the broker.
    BrokerTimeout {
        /// Needed seconds.
        needed: u64,
        /// Maximum seconds.
        ceiling: u64,
    },
}

impl fmt::Display for MismatchReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Platform { needed } => write!(f, "platform {needed} is not declared"),
            Self::Memory { needed, available } => {
                write!(f, "needs {needed} MB, the runner has {available}")
            }
            Self::Cpu { needed, available } => {
                write!(f, "needs {needed} CPU, the runner has {available}")
            }
            Self::Disk { needed, available } => {
                write!(f, "needs {needed} MB of disk, {available} free")
            }
            Self::Program {
                name,
                versions: None,
            } => write!(f, "{name} not found"),
            Self::Program {
                name,
                versions: Some(has),
            } if has.is_empty() => write!(f, "needs {name}, runner has no version"),
            Self::Program {
                name,
                versions: Some(has),
            } => write!(f, "needs {name}, runner has {}", has.join(", ")),
            Self::Tag { name } => write!(f, "tag {name} is not declared"),
            Self::Timeout { needed, ceiling } => {
                write!(
                    f,
                    "needs a timeout of {needed} s, the runner ceiling is {ceiling} s"
                )
            }
            Self::ServiceMissing { name } => write!(f, "service {name} is not described"),
            Self::ServiceUnavailable { name } => write!(f, "service {name} is unavailable"),
            Self::Zone { runner, allowed } => {
                let list: Vec<&str> = allowed.iter().map(|z| z.as_str()).collect();
                write!(
                    f,
                    "the zone of runner {runner} is not among the allowed zones {}",
                    list.join(", ")
                )
            }
            Self::Variant { zone } => write!(
                f,
                "no variant of the profile fits this runner in the zone {zone}"
            ),
            Self::CommandMissing { name } => write!(f, "command {name} is not described"),
            Self::SecretMissing { name } => {
                write!(f, "secret {name} is not declared by the runner")
            }
            Self::SecretsUnreported => write!(f, "the runner has not reported its secrets yet"),
            Self::EnvMissing { name } => {
                write!(
                    f,
                    "environment variable {name} is not provided by the runner"
                )
            }
            Self::BelowAccept { needed, min } => {
                write!(
                    f,
                    "an order of {needed} MB is below the runner minimum of {min} MB"
                )
            }
            Self::SlotsOnly => write!(
                f,
                "the runner takes only the slot of its unmanaged registration"
            ),
            Self::SlotOfAnotherRunner { runner } => {
                write!(f, "the slot runs only on its own runner {runner}")
            }
            Self::OutOfDiskBefore => write!(f, "ran out of disk for this order before"),
            Self::Scaled {
                speed_milli,
                reason,
            } => write!(f, "{reason} (speed {})", speed_text(*speed_milli)),
            Self::PoolCpu { needed, limit } => {
                write!(f, "needs {needed} CPU, the pool maximum is {limit}")
            }
            Self::BrokerTimeout { needed, ceiling } => {
                write!(f, "the timeout ceiling is {ceiling} s, {needed} needed")
            }
        }
    }
}

/// Every reason a runner does not suit an order; never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mismatch {
    /// The reasons, in a fixed order.
    pub reasons: Vec<MismatchReason>,
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<String> = self.reasons.iter().map(|r| r.to_string()).collect();
        f.write_str(&parts.join("; "))
    }
}

impl std::error::Error for Mismatch {}

impl Mismatch {
    /// Whether the only thing that keeps the runner from the order is that it has not
    /// reported its secrets yet: the runner may still take the order, so intake accepts it and
    /// it waits for the report.
    pub fn awaits_secrets(&self) -> bool {
        self.reasons
            .iter()
            .all(|r| matches!(r, MismatchReason::SecretsUnreported))
    }
}

/// Checks that the runner named `runner` has everything the order requires (spec 4, 3.10, 3.11).
///
/// The programs are the ones of the profile variant the runner matches, when it has its own.
/// Memory and CPU are compared with the runner capacity; the free pool budget is
/// the scheduler's concern.
pub fn satisfies(caps: &Capabilities, req: &Requirements, runner: &str) -> Result<(), Mismatch> {
    let req = req.for_runner(runner, caps);
    let req = req.as_ref();
    let scaled = |key: fn(&Scaling) -> &Option<String>, reason: MismatchReason| match &req.scaling {
        Some(s) if key(s).is_some() => MismatchReason::Scaled {
            speed_milli: s.applied_milli.unwrap_or(SPEED_ONE),
            reason: Box::new(reason),
        },
        _ => reason,
    };
    let timeout_key: fn(&Scaling) -> &Option<String> = |s| &s.timeout;
    let cpu_key: fn(&Scaling) -> &Option<String> = |s| &s.cpu;
    let mut reasons = Vec::new();
    if let Some(platform) = &req.platform {
        if !caps.platforms.contains(platform) {
            reasons.push(MismatchReason::Platform {
                needed: platform.clone(),
            });
        }
    }
    if req.mem_mb > caps.mem_mb {
        reasons.push(MismatchReason::Memory {
            needed: req.mem_mb,
            available: caps.mem_mb,
        });
    }
    if req.cpu > caps.cpu {
        let reason = MismatchReason::Cpu {
            needed: req.cpu,
            available: caps.cpu,
        };
        reasons.push(scaled(cpu_key, reason));
    }
    if let Some(limit) = req.scaling.as_ref().and_then(|s| s.limit_cpu) {
        if req.cpu > limit && req.scaling.as_ref().is_some_and(|s| s.cpu.is_some()) {
            let reason = MismatchReason::PoolCpu {
                needed: req.cpu,
                limit,
            };
            reasons.push(scaled(cpu_key, reason));
        }
    }
    if req.disk_mb > caps.disk_mb {
        reasons.push(MismatchReason::Disk {
            needed: req.disk_mb,
            available: caps.disk_mb,
        });
    }
    let wanted = req
        .programs_for(caps.zone, caps, runner)
        .iter()
        .map(|p| p.name.as_str());
    for (name, versions) in unmet(wanted, &caps.programs, &caps.program_versions) {
        reasons.push(MismatchReason::Program { name, versions });
    }
    for tag in req.tags.union(&req.exclusive) {
        if !caps.tags.contains(tag) {
            reasons.push(MismatchReason::Tag { name: tag.clone() });
        }
    }
    if let Some(ceiling) = caps.max_job_timeout_s {
        if req.timeout_s > ceiling {
            let reason = MismatchReason::Timeout {
                needed: req.timeout_s,
                ceiling,
            };
            reasons.push(scaled(timeout_key, reason));
        }
    }
    if let Some(s) = req.scaling.as_ref().filter(|s| s.timeout.is_some()) {
        if let Some(ceiling) = s.limit_timeout_s.filter(|max| req.timeout_s > *max) {
            let reason = MismatchReason::BrokerTimeout {
                needed: req.timeout_s,
                ceiling,
            };
            reasons.push(scaled(timeout_key, reason));
        }
    }
    for service in &req.services {
        match caps.services.get(service) {
            None => reasons.push(MismatchReason::ServiceMissing {
                name: service.clone(),
            }),
            Some(ServiceStatus::Unavailable) => reasons.push(MismatchReason::ServiceUnavailable {
                name: service.clone(),
            }),
            Some(ServiceStatus::Available) => {}
        }
    }
    for name in &req.commands {
        if !caps.commands.contains(name) {
            reasons.push(MismatchReason::CommandMissing { name: name.clone() });
        }
    }
    match &caps.secrets {
        Some(declared) => {
            for name in req.secrets.iter().filter(|n| !declared.contains(*n)) {
                reasons.push(MismatchReason::SecretMissing { name: name.clone() });
            }
        }
        None if !req.secrets.is_empty() => reasons.push(MismatchReason::SecretsUnreported),
        None => {}
    }
    if let Some(provided) = &caps.job_env {
        for name in req.env.iter().filter(|n| !provided.contains(*n)) {
            reasons.push(MismatchReason::EnvMissing { name: name.clone() });
        }
    }
    if let Some(allowed) = &req.zones {
        if !allowed.contains(&caps.zone) {
            reasons.push(MismatchReason::Zone {
                runner: caps.zone,
                allowed: allowed.clone(),
            });
        }
    }
    if let Some(filters) = req.variant_gate.get(&caps.zone) {
        if !filters.iter().any(|w| {
            w.fits(
                caps.zone,
                &caps.platforms,
                &caps.tags,
                &caps.programs,
                &caps.program_versions,
            )
        }) {
            reasons.push(MismatchReason::Variant { zone: caps.zone });
        }
    }
    if let Some(min) = caps.accept.min_mem_mb {
        if req.mem_mb < min {
            reasons.push(MismatchReason::BelowAccept {
                needed: req.mem_mb,
                min,
            });
        }
    }
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(Mismatch { reasons })
    }
}
