//! Intake of an order that needs runner services (spec 3.6, 3.11): it is refused when the job
//! together with the memory of its services can never fit the pool, its quota or a runner.

use super::orders::{overridden, reject_reason};
use super::service_budget::{cheapest_service_mb, service_cost_mb, with_extra};
use super::Engine;
use lr_core::{check_runners, QueueEntry, Reject};
use lr_proto::{RejectReason, ResourceOverride};

impl Engine {
    /// Policy and runner checks of an order at intake, with the memory of its services: the
    /// pool, reserves and quotas see the job plus the cheapest cold start of its services, and
    /// each runner sees the job plus its own services.
    pub(crate) fn admit_fit(
        &self,
        entry: &QueueEntry,
        overrides: &ResourceOverride,
    ) -> Result<(), (RejectReason, String)> {
        let req = &entry.order.requirements;
        let extra = cheapest_service_mb(self.runners.values(), req, false);
        let job_mb = req.mem_mb;
        let with_services = |detail: String| {
            if extra == 0 {
                detail
            } else {
                format!("{detail} (job {job_mb} MB + services {extra} MB)")
            }
        };
        let policy = self.policy.policy();
        let raised = with_extra(self.cheapest_runner_values(entry), extra);
        policy.admit(&raised.order, &raised.client).map_err(|r| {
            overridden(&r, overrides, req, policy.pool())
                .unwrap_or_else(|| (reject_reason(&r), with_services(r.to_string())))
        })?;
        self.fits_a_runner(entry).map_err(|r| {
            let detail = r.to_string();
            let detail = match &r {
                Reject::NoMatchingRunner { .. } if !req.services.is_empty() => {
                    format!("{detail} (job {job_mb} MB + runner services)")
                }
                _ => detail,
            };
            (reject_reason(&r), detail)
        })
    }

    /// An order with formulas as the pool, the reserves and the quotas judge it at intake: with
    /// the smallest timeout and CPU count any registered runner gives it. Each runner is judged
    /// by its own values afterwards.
    fn cheapest_runner_values(&self, entry: &QueueEntry) -> QueueEntry {
        let mut out = entry.clone();
        let req = &entry.order.requirements;
        if req.scaling.is_none() {
            return out;
        }
        let views = self.runner_views();
        let values: Vec<(u64, u32)> = views
            .iter()
            .filter(|view| !view.slots_only)
            .map(|view| {
                let own = req.for_runner(&view.name, &view.caps);
                (own.timeout_s, own.cpu)
            })
            .collect();
        if let Some(timeout_s) = values.iter().map(|v| v.0).min() {
            out.order.requirements.timeout_s = timeout_s;
        }
        if let Some(cpu) = values.iter().map(|v| v.1).min() {
            out.order.requirements.cpu = cpu;
        }
        out
    }

    fn fits_a_runner(&self, entry: &QueueEntry) -> Result<(), Reject> {
        let views = self.runner_views();
        let req = &entry.order.requirements;
        if req.services.is_empty() || views.is_empty() {
            return check_runners(entry, &views, &self.site);
        }
        let mut mismatches = Vec::new();
        let mut elsewhere = false;
        for view in &views {
            let cost = self
                .runners
                .get(&view.name)
                .map_or(0, |s| service_cost_mb(s, req, false));
            let raised = with_extra(entry.clone(), cost);
            match check_runners(&raised, std::slice::from_ref(view), &self.site) {
                Ok(()) => return Ok(()),
                Err(Reject::NoMatchingRunner { runners }) => mismatches.extend(runners),
                Err(_) => elsewhere = true,
            }
        }
        if mismatches.is_empty() && elsewhere {
            Err(Reject::NoRunnerOnMachine)
        } else {
            Err(Reject::NoMatchingRunner {
                runners: mismatches,
            })
        }
    }
}
