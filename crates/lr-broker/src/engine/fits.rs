use super::{Client, Engine};
use lr_core::{
    routing::suitable_for, ClientView, Declared, JobId, MismatchReason, Order, QueueEntry,
    Requirements,
};
use lr_proto::{
    IntakeRefusal, OrderSpec, ReasonCode, RejectReason, ResourceOverride, RunnerFit,
    RunnerLiveness, LONG_OFFLINE_S,
};
use std::collections::BTreeSet;

pub(crate) fn client_view(client: &Client) -> ClientView {
    ClientView {
        key: client.key.clone(),
        label: client.label.clone(),
        machine_id: client.machine_id.clone(),
        endpoint: client.endpoint.clone(),
    }
}

fn refusal((reason, detail): (RejectReason, String)) -> IntakeRefusal {
    IntakeRefusal {
        code: ReasonCode::Rejected(reason),
        detail,
    }
}

impl Engine {
    /// What this broker would answer to `spec` of `client` at intake, by the rules that decide
    /// an arriving order (limit of active orders, zones, policy, runners); `None` when it
    /// would take the order. Nothing is queued.
    pub(crate) fn intake_refusal(
        &self,
        client: &Client,
        spec: &OrderSpec,
    ) -> Option<IntakeRefusal> {
        let mut spec = spec.clone();
        spec.requirements.commands = self.command_names(&client.key, &client.label, &spec);
        let entry = self.queue_entry(client, &spec, JobId("#probe".into()));
        self.admit(&entry, &spec).err().map(refusal)
    }

    /// The same verdict for requirements alone, when the steps are not at hand: it judges what
    /// the requirements decide (limit of active orders, secrets, services, command names,
    /// pool, runners).
    pub(crate) fn intake_refusal_of(
        &self,
        client: &Client,
        req: &Requirements,
    ) -> Option<IntakeRefusal> {
        let now = self.now();
        let mut requirements = req.clone();
        self.limit_scaling(&mut requirements);
        self.drop_own_speeds(&mut requirements, &client.endpoint);
        let entry = QueueEntry {
            order: Order {
                job: JobId("#probe".into()),
                requirements,
                enqueued_at: now,
                declared: Declared::default(),
                wanted_priority: None,
                avoid: Default::default(),
                runner_stages: Vec::new(),
            },
            client: client_view(client),
            accepted_at: now,
        };
        self.queue_limit(&client.key)
            .and_then(|()| self.allowed_by_requirements(&entry))
            .and_then(|()| self.admit_fit(&entry, &ResourceOverride::default()))
            .err()
            .map(refusal)
    }

    /// [`Engine::fit_list`] for an order of `client` that is not at this broker yet: when the
    /// broker would refuse the order at intake, no runner fits it, and each verdict says why.
    pub(crate) fn fit_list_for_intake(
        &self,
        client: &Client,
        req: &Requirements,
    ) -> Vec<RunnerFit> {
        let mut limited = req.clone();
        self.limit_scaling(&mut limited);
        self.drop_own_speeds(&mut limited, &client.endpoint);
        let mut fits = self.fit_list(&client_view(client), &limited);
        if let Some(r) = self.intake_refusal_of(client, req) {
            let repeats_runners = r.code == ReasonCode::Rejected(RejectReason::NoMatchingRunner);
            for fit in &mut fits {
                fit.fits = false;
                if repeats_runners && !fit.reasons.is_empty() {
                    continue;
                }
                fit.reasons.insert(
                    0,
                    format!("the broker would refuse the order: {}", r.detail),
                );
            }
        }
        fits
    }

    fn verdicts(
        &self,
        client: &ClientView,
        req: &Requirements,
        avoid: &BTreeSet<String>,
    ) -> Vec<(RunnerFit, bool)> {
        let now = self.now();
        self.runner_views()
            .iter()
            .filter_map(|view| {
                let (state, long_offline) = match self.runners.get(&view.name) {
                    Some(slot) => {
                        let state = slot.liveness(now);
                        let long = state == RunnerLiveness::Offline
                            && now.millis_since(slot.last_heard) / 1000 >= LONG_OFFLINE_S;
                        (state, long)
                    }
                    None if view.slots_only => (RunnerLiveness::Online, false),
                    None => return None,
                };
                let mut reasons: Vec<String> = match suitable_for(client, req, view, &self.site) {
                    Ok(_) => Vec::new(),
                    Err(m) => m.reasons.iter().map(ToString::to_string).collect(),
                };
                if avoid.contains(&view.name) {
                    reasons.push(MismatchReason::OutOfDiskBefore.to_string());
                }
                let own = req.for_runner(&view.name).ran_with();
                let fit = RunnerFit {
                    runner: view.name.clone(),
                    fits: reasons.is_empty(),
                    reasons,
                    state,
                    unmanaged: view.slots_only,
                    speed_milli: own.map(|o| o.speed_milli),
                    timeout_s: own.map(|o| o.timeout_s),
                    cpu: own.map(|o| o.cpu),
                };
                Some((fit, long_offline))
            })
            .collect()
    }

    /// The verdict of every runner for the requirements `req` of an order of `client`, by the
    /// scheduler's own check, with the state of each runner; runners offline for
    /// `LONG_OFFLINE_S` or longer are left out. The zone of a runner is judged relative to
    /// `client`: the client of the order while it is queued or running, the client that asks for
    /// a finished job or a bare requirements query (as `RunnerInfo.zone` is).
    pub(crate) fn fit_list(&self, client: &ClientView, req: &Requirements) -> Vec<RunnerFit> {
        self.fit_list_avoiding(client, req, &BTreeSet::new())
    }

    pub(crate) fn fit_list_of(&self, entry: &QueueEntry) -> Vec<RunnerFit> {
        let order = &entry.order;
        self.fit_list_avoiding(&entry.client, &order.requirements, &order.avoid)
    }

    fn fit_list_avoiding(
        &self,
        client: &ClientView,
        req: &Requirements,
        avoid: &BTreeSet<String>,
    ) -> Vec<RunnerFit> {
        self.verdicts(client, req, avoid)
            .into_iter()
            .filter(|(_, long_offline)| !long_offline)
            .map(|(fit, _)| fit)
            .collect()
    }

    pub(crate) fn refused(&self, entry: &QueueEntry) -> Vec<String> {
        let order = &entry.order;
        let mut refused: Vec<String> = self
            .verdicts(&entry.client, &order.requirements, &order.avoid)
            .into_iter()
            .filter(|(fit, _)| !fit.fits && !self.unmanaged.contains_key(&fit.runner))
            .map(|(fit, _)| format!("{}: {}", fit.runner, fit.reasons.join("; ")))
            .collect();
        refused.sort();
        refused
    }
}
