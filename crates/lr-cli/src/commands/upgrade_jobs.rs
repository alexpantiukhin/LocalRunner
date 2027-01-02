//! The jobs `upgrade` meets: what runs and waits now, and what the user decides about it —
//! wait for the running jobs, cancel them, or give up.

use super::confirm::{pick, proceed, Console, Strength};
use super::timefmt::{format_ms, now};
use super::upgrade_pool::is_own_name;
use super::view::{known_brokers, read};
use crate::paths::Layout;
use lr_core::Timestamp;
use lr_proto::{ReadReply, ReadRequest, StatusFilter, StatusView, STATUS_LIMIT_MAX};
use std::collections::BTreeSet;
use std::future::Future;

/// How the runners are stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Running jobs finish first.
    Wait,
    /// Running jobs are cancelled; the runners exit within 30 s.
    Cancel,
}

/// The jobs of the brokers the hub of this OS user knows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    /// A line per running job.
    pub running: Vec<String>,
    /// The running jobs and the runners they run on, in the order of `running`.
    pub running_jobs: Vec<RunningJob>,
    /// The ids of all the queued orders.
    pub queued: Vec<String>,
    /// Why the jobs are not known, when they are not.
    pub note: Option<String>,
    /// The running jobs were read from the runners of this machine or from the brokers that
    /// answered, so the list of own jobs can be trusted even when `note` names a broker that
    /// did not answer.
    pub listing: bool,
    /// A line per broker that could not be read, with the reason.
    pub unreadable: Vec<String>,
    /// The runners that answered, when the running jobs were read from the runners of this
    /// machine; `None` when the brokers were asked, which know the jobs of every runner.
    pub answered: Option<BTreeSet<String>>,
}

impl Activity {
    /// Whether a job runs now.
    pub fn busy(&self) -> bool {
        !self.running.is_empty()
    }

    /// The runners of `names` that surely run no job: none when a broker could not be read, and
    /// not one that did not answer when the runners themselves were asked.
    pub fn idle(&self, names: &[String]) -> Vec<String> {
        if !self.listing || !self.unreadable.is_empty() {
            return Vec::new();
        }
        let works = |name: &str| {
            let mut runners = self.running_jobs.iter().filter_map(|j| j.runner.as_deref());
            runners.any(|r| is_own_name(r, name))
        };
        let answered = |name: &String| self.answered.as_ref().is_none_or(|a| a.contains(name));
        names
            .iter()
            .filter(|name| answered(name) && !works(name))
            .cloned()
            .collect()
    }

    /// What `upgrade --cancel` does to the jobs, each as a full list: the running jobs of the
    /// runners it stops (`local`, by name) are cancelled, the jobs of other runners keep running
    /// (listed only when there are any), and the queued orders stay. A runner the broker lists
    /// by its bare name (it joined over the network) is taken for this installation's by that
    /// name alone, so a runner of another machine with the same name is counted as well: a
    /// note names those jobs.
    pub fn cancel_lines(&self, local: &BTreeSet<String>) -> Vec<String> {
        let list = |ids: Vec<String>| match ids.is_empty() {
            true => "none".to_string(),
            false => ids.join(", "),
        };
        let (cancelled, elsewhere) = self.split(local);
        let by_name: Vec<String> = cancelled
            .iter()
            .filter(|j| j.runner.as_deref().is_some_and(|r| local.contains(r)))
            .map(|j| j.job.clone())
            .collect();
        let ids = |jobs: Vec<&RunningJob>| jobs.iter().map(|j| j.job.clone()).collect::<Vec<_>>();
        let mut out = vec![format!("cancelling: {}", list(ids(cancelled)))];
        if !by_name.is_empty() {
            out.push(format!(
                "note: {} run on a runner matched to this installation by name only; a same-named runner of another machine is not told apart and its job keeps running",
                by_name.join(", ")
            ));
        }
        if !elsewhere.is_empty() {
            out.push(format!("still running elsewhere: {}", list(ids(elsewhere))));
        }
        out.push(format!("staying queued: {}", list(self.queued.clone())));
        out
    }

    /// The running jobs split into those on the runners of this installation (`local`, by name)
    /// and the others.
    pub fn split(&self, local: &BTreeSet<String>) -> (Vec<&RunningJob>, Vec<&RunningJob>) {
        self.running_jobs.iter().partition(|j| {
            j.runner
                .as_deref()
                .is_some_and(|r| local.iter().any(|name| is_own_name(r, name)))
        })
    }

    /// The activity that blocks this upgrade: only the running jobs of the runners it stops
    /// (`local`, by name); the queued orders stay as they are.
    pub fn blocking(&self, local: &BTreeSet<String>) -> Activity {
        let mine = |j: &RunningJob| {
            j.runner
                .as_deref()
                .is_some_and(|r| local.iter().any(|name| is_own_name(r, name)))
        };
        let keep: Vec<bool> = self.running_jobs.iter().map(mine).collect();
        let pick = |i: usize| keep.get(i).copied().unwrap_or(false);
        Activity {
            running: self
                .running
                .iter()
                .enumerate()
                .filter(|(i, _)| pick(*i))
                .map(|(_, l)| l.clone())
                .collect(),
            running_jobs: self
                .running_jobs
                .iter()
                .enumerate()
                .filter(|(i, _)| pick(*i))
                .map(|(_, j)| j.clone())
                .collect(),
            queued: self.queued.clone(),
            note: self.note.clone(),
            listing: self.listing,
            unreadable: self.unreadable.clone(),
            answered: self.answered.clone(),
        }
    }

    /// The lines for running jobs that this upgrade does not stop; none when there are none.
    /// They name the jobs and then say what stopping the hub does to them.
    pub fn elsewhere_lines(&self, local: &BTreeSet<String>) -> Vec<String> {
        let (_, elsewhere) = self.split(local);
        if elsewhere.is_empty() {
            return Vec::new();
        }
        let ids: Vec<String> = elsewhere.iter().map(|j| j.job.clone()).collect();
        let mut out = vec![format!(
            "running on other runners: {} (not waited for)",
            ids.len()
        )];
        out.extend(listed(&ids));
        out.extend(hub_stop_effect());
        out
    }

    /// Adds the jobs of one broker's whole `status` (every page of its queue).
    pub fn add(&mut self, v: &StatusView) {
        let job = |id: &str| id != lr_proto::MEASUREMENT_JOB;
        self.queued.extend(
            v.queue
                .iter()
                .filter(|q| job(&q.summary.job.0))
                .map(|q| q.summary.job.0.clone()),
        );
        for r in v.running.iter().filter(|r| job(&r.summary.job.0)) {
            let s = &r.summary;
            let running = s.started_at.map_or(String::new(), |t| {
                format!(", running {}", format_ms(now().0.saturating_sub(t.0)))
            });
            self.running.push(format!(
                "{} on {} ({}){running}",
                s.job.0,
                s.runner.as_deref().unwrap_or("?"),
                s.profile.as_deref().unwrap_or(&s.client_label)
            ));
            self.running_jobs.push(RunningJob {
                job: s.job.0.clone(),
                runner: s.runner.clone(),
                running_ms: s.started_at.map(|t| now().0.saturating_sub(t.0)),
            });
        }
    }

    /// The lines shown before the question; `cancel`, `yes` and `timed` say whether `--cancel`,
    /// `--yes` and `--wait-timeout` were given. Without `--cancel` and `--yes` the user still
    /// chooses, so the wait is not presented as decided.
    pub fn lines(&self, cancel: bool, yes: bool, timed: bool) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(note) = &self.note {
            out.push(note.clone());
        }
        if self.busy() {
            let fate = match (cancel, yes) {
                (true, _) => "the upgrade cancels them",
                (false, true) => "the upgrade waits for them",
                (false, false) => "you choose: wait for them or cancel them",
            };
            out.push(format!("running jobs: {} ({fate})", self.running.len()));
            out.extend(self.running.iter().map(|l| format!("  {l}")));
            if !cancel {
                let give_up = match timed {
                    true => "",
                    false => ", --wait-timeout <time> gives up",
                };
                out.push(format!("  --cancel cancels them{give_up}"));
            }
        }
        if !self.queued.is_empty() {
            out.push(format!(
                "waiting orders: {} (stay queued)",
                self.queued.len()
            ));
            out.extend(listed(&self.queued));
        }
        if out.is_empty() {
            out.push("no job runs or waits".into());
        }
        out
    }
}

/// What stopping the hub does to the running jobs that the upgrade does not stop: nothing is
/// cancelled and they keep running, detached by the restarted hub; only a command that waits on
/// one ends (exit 3).
pub fn hub_stop_effect() -> Vec<String> {
    vec![
        "  stopping the hub does not cancel them: they keep running at their brokers".into(),
        format!(
            "  `run` or `submit --wait` on them ends with exit 3 (`wait` too, after {} s without the hub)",
            super::jobs::RECONNECT_WITHIN.as_secs()
        ),
        "  `localrunner wait <job>` reads the result once the hub is back".into(),
        "  the upgrade detaches them: the end of the process that sent them no longer cancels them"
            .into(),
        "  a hub absent longer than `[orphans] absent_after_min` leaves waiting orders to the policy"
            .into(),
    ]
}

/// `ids` as indented lines of at most 100 columns.
pub(super) fn listed(ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        match out.last_mut() {
            Some(line) if line.len() + id.len() + 2 <= 100 => {
                line.push_str(", ");
                line.push_str(id);
            }
            last => {
                if let Some(line) = last {
                    line.push(',');
                }
                out.push(format!("  {id}"));
            }
        }
    }
    out
}

/// The job a runner of a node without a hub reports, with what it knows of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportedJob {
    /// The job.
    pub job: String,
    /// Its profile.
    pub profile: Option<String>,
    /// The label of its client key.
    pub client_label: Option<String>,
    /// When the runner took it.
    pub since: Option<Timestamp>,
}

/// The activity of a node without a hub at `now`, from what its runners report: `(name, job)`
/// for each runner of this installation whose control channel answered, `job` the one it runs
/// now.
pub fn activity_from_runners(
    reports: &[(String, Option<ReportedJob>)],
    now: Timestamp,
) -> Activity {
    let mut out = Activity {
        note: Some(
            "the hub is not running: the running jobs are read from the runners of this machine; waiting orders are not known"
                .into(),
        ),
        listing: true,
        answered: Some(reports.iter().map(|(name, _)| name.clone()).collect()),
        ..Activity::default()
    };
    for (name, reported) in reports {
        let Some(r) = reported else { continue };
        let what = r
            .profile
            .as_ref()
            .or(r.client_label.as_ref())
            .map_or(String::new(), |w| format!(" ({w})"));
        let running_ms = r.since.map(|t| now.0.saturating_sub(t.0));
        let running = running_ms.map_or(String::new(), |ms| format!(", running {}", format_ms(ms)));
        out.running
            .push(format!("{} on local:{name}{what}{running}", r.job));
        out.running_jobs.push(RunningJob {
            job: r.job.clone(),
            runner: Some(format!("local:{name}")),
            running_ms,
        });
    }
    out
}

async fn runner_reports(layout: &Layout) -> Vec<(String, Option<ReportedJob>)> {
    let Ok(principal) = lr_net::current_os_principal() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for name in layout.runner_names() {
        if let Some(lr_proto::ControlReply::Link {
            running_job,
            running_profile,
            running_client_label,
            running_since,
            ..
        }) = crate::runner_channel::status(layout, &principal, &name).await
        {
            let job = running_job.map(|job| ReportedJob {
                job,
                profile: running_profile,
                client_label: running_client_label,
                since: running_since,
            });
            out.push((name, job));
        }
    }
    out
}

/// Asks the hub of this OS user which jobs run and wait; without a hub the running jobs are
/// read from the runners of this machine, and the waiting orders are not known.
pub async fn activity(layout: &Layout) -> Activity {
    let Ok(client) = super::jobs::hub(layout).await else {
        return activity_from_runners(&runner_reports(layout).await, now());
    };
    let mut out = Activity::default();
    match known_brokers(&client).await {
        Err(e) => out.note = Some(format!("jobs are not known: {e}")),
        Ok(brokers) => {
            out.listing = true;
            for b in brokers {
                if !b.available {
                    out.note = Some(format!(
                        "broker {} is unreachable: its jobs are not known",
                        b.name
                    ));
                    out.unreadable
                        .push(format!("broker {} is unreachable", b.name));
                    continue;
                }
                let (client, name) = (&client, &b.name);
                let read_page = |cursor: Option<String>| async move {
                    let filter = StatusFilter {
                        limit: Some(STATUS_LIMIT_MAX),
                        cursor,
                        ..StatusFilter::default()
                    };
                    match read(client, name, ReadRequest::Status(filter)).await? {
                        ReadReply::Status(v) => {
                            let next = v.next.clone();
                            Ok((*v, next))
                        }
                        other => Err(format!("broker {name}: {other:?}")),
                    }
                };
                match pages(read_page).await {
                    Ok(views) => {
                        let mut whole = views.into_iter();
                        if let Some(mut first) = whole.next() {
                            first.queue.extend(whole.flat_map(|v| v.queue));
                            out.add(&first);
                        }
                    }
                    Err(e) => {
                        out.unreadable.push(e.clone());
                        out.note = Some(e);
                    }
                }
            }
        }
    }
    client.close().await;
    out
}

/// The jobs of `jobs` that run on the runners of this installation (`local`, by name).
pub fn own(jobs: Vec<RunningJob>, local: &BTreeSet<String>) -> Vec<RunningJob> {
    jobs.into_iter()
        .filter(|j| {
            j.runner
                .as_deref()
                .is_some_and(|r| local.iter().any(|name| is_own_name(r, name)))
        })
        .collect()
}

/// A running job and the runner it runs on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunningJob {
    /// The job.
    pub job: String,
    /// The runner, as the broker names it.
    pub runner: Option<String>,
    /// How long it has run, in ms, when known.
    pub running_ms: Option<u64>,
}

const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// What `upgrade` prints while it waits for the running jobs: the lines at the start, then one
/// line when the set of running jobs changes and one line every minute, so a long wait stays
/// short in a terminal and in a log.
#[derive(Debug, Clone)]
pub struct WaitProgress {
    jobs: BTreeSet<String>,
    printed: std::time::Duration,
}

impl WaitProgress {
    /// The progress of a wait that starts with `activity`, and the lines printed at its start:
    /// what is waited for, that no new job is taken meanwhile, and a line per running job.
    pub fn start(activity: &Activity) -> (Self, Vec<String>) {
        let n = activity.running.len();
        let mut lines = vec![format!(
            "waiting for {} to finish; new jobs are not taken while upgrade waits (Ctrl+C stops waiting, nothing is replaced)",
            jobs_word(n)
        )];
        lines.extend(activity.running.iter().map(|l| format!("  {l}")));
        let jobs = activity
            .running_jobs
            .iter()
            .map(|j| j.job.clone())
            .collect();
        let progress = Self {
            jobs,
            printed: std::time::Duration::ZERO,
        };
        (progress, lines)
    }

    /// The line to print for the jobs running `elapsed` after the wait began: when the set of
    /// jobs changed or a minute passed since the last line; otherwise nothing.
    pub fn observe(&mut self, jobs: &[RunningJob], elapsed: std::time::Duration) -> Option<String> {
        self.observe_with(jobs, elapsed, &[])
    }

    /// [`WaitProgress::observe`] with the runners that still answer: the line names them, so a
    /// wait that outlasts the jobs says what it is waiting for. A runner that has no job left
    /// still hands its result to the broker, runs its cleanup hooks and stops its services
    /// before it exits.
    pub fn observe_with(
        &mut self,
        jobs: &[RunningJob],
        elapsed: std::time::Duration,
        answering: &[String],
    ) -> Option<String> {
        let ids: BTreeSet<String> = jobs.iter().map(|j| j.job.clone()).collect();
        if ids == self.jobs && elapsed < self.printed + PROGRESS_EVERY {
            return None;
        }
        self.jobs = ids;
        self.printed = elapsed;
        let draining = match answering {
            [] => String::new(),
            names => format!("; still draining: {}", names.join(", ")),
        };
        if jobs.is_empty() {
            return Some(match answering {
                [] => "the jobs have finished, waiting for the runners to stop".into(),
                names => format!(
                    "the jobs have finished, waiting for the runners to stop: {} (a runner first runs its cleanup hooks, hands the result to the broker and stops its services)",
                    names.join(", ")
                ),
            });
        }
        let longest = jobs.iter().filter_map(|j| j.running_ms).max();
        Some(match longest {
            Some(ms) => format!(
                "waiting for {}, running {}{draining}",
                jobs_word(jobs.len()),
                age(ms)
            ),
            None => format!("waiting for {}{draining}", jobs_word(jobs.len())),
        })
    }
}

/// The live line of a wait, turned by one step per `frame`: the jobs still waited for, or the
/// runners once no job is left.
pub fn spinner_line(frame: usize, jobs: &[RunningJob]) -> String {
    let turn = ['|', '/', '-', '\\'][frame % 4];
    if jobs.is_empty() {
        return format!("{turn} waiting for the runners to stop");
    }
    let ids: Vec<&str> = jobs.iter().map(|j| j.job.as_str()).collect();
    format!(
        "{turn} waiting for {}: {}",
        jobs_word(jobs.len()),
        ids.join(", ")
    )
}

/// What follows the jobs that `upgrade` waits for: the replacement, the update of the broker
/// OS service when `service`, and the roles `restart` started again.
pub fn after_wait_line(service: bool, restart: &str) -> String {
    let service = match service {
        true => " and the broker service updated",
        false => "",
    };
    format!("after the jobs: the binary is replaced{service}, then these start again: {restart}")
}

fn jobs_word(n: usize) -> String {
    match n {
        1 => "1 job".into(),
        n => format!("{n} jobs"),
    }
}

fn age(ms: u64) -> String {
    let minutes = ms / 60_000;
    match ms {
        0..=59_999 => format!("{} s", ms / 1000),
        _ if minutes < 60 => format!("{minutes} min"),
        _ => format!("{} h {:02} min", minutes / 60, minutes % 60),
    }
}

/// Every page of a paged answer: `ask` gets the token of the previous page (`None` first) and
/// returns a page and the token of the next one; reading stops at the end (no token) or when a
/// token comes back unchanged.
pub async fn pages<T, F, Fut>(mut ask: F) -> Result<Vec<T>, String>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = Result<(T, Option<String>), String>>,
{
    let mut out = Vec::new();
    let mut cursor = None;
    loop {
        let (page, next) = ask(cursor.clone()).await?;
        out.push(page);
        match next {
            Some(n) if Some(&n) != cursor.as_ref() => cursor = Some(n),
            _ => return Ok(out),
        }
    }
}

/// What the user decides about the jobs: the mode, or `None` when they give up (`aborted` is
/// printed). Without running jobs it is the plain question `question`. With them, `yes` waits
/// (or cancels with `cancel`); at a terminal the user picks; without a terminal nothing
/// goes on. The cancel question counts only the jobs on the runners of this installation
/// (`local`), the ones a cancel stops.
pub fn choose(
    activity: &Activity,
    local: &BTreeSet<String>,
    yes: bool,
    cancel: bool,
    question: &str,
    console: &mut Console<'_>,
) -> Result<Option<Mode>, String> {
    let mode = if cancel { Mode::Cancel } else { Mode::Wait };
    let action = "upgrade stops the roles and replaces the binary";
    if !activity.busy() {
        return Ok(proceed(action, question, Strength::Normal, yes, console)?.then_some(Mode::Wait));
    }
    let n = activity.running.len();
    if yes {
        return Ok(Some(mode));
    }
    let refusal = format!(
        "{n} job(s) run: upgrade waits for them or cancels them; confirm with --yes (wait) or --yes --cancel (cancel the running jobs)"
    );
    if cancel {
        if !console.terminal {
            return Err(refusal);
        }
        let (here, elsewhere) = activity.split(local);
        let others = match elsewhere.len() {
            0 => String::new(),
            k => format!(" ({k} on other runners keep running)"),
        };
        let q = format!("cancel {} running job(s){others} and upgrade?", here.len());
        return Ok(proceed(
            "upgrade cancels the running jobs",
            &q,
            Strength::Destructive,
            false,
            console,
        )?
        .then_some(Mode::Cancel));
    }
    let q = format!(
        "{n} job(s) run. Wait for them to finish (w; it can take long, Ctrl+C stops waiting and nothing is replaced), cancel them now (c), or abort?"
    );
    let modes = [Mode::Wait, Mode::Cancel];
    let choice = pick(&refusal, &q, &[('w', "wait"), ('c', "cancel")], console)?;
    Ok(choice.map(|i| modes[i]))
}
