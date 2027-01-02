//! `submit`, `run`, `wait`, `jobs` and `cancel` (spec 7, 11.1): the CLI collects the identity
//! and talks to its hub over the local CLI channel.

use super::confirm::{proceed, Console, Stdio, Strength};
use super::log_cmd::{cli_redactor, LogPrinter};
use super::wait_events::Place;
use super::OrderArgs;
use crate::broker_local::{self, BrokerLink};
use crate::facts::{collect_github, collect_session};
use crate::ipc_client::IpcClient;
use crate::paths::Layout;
use lr_core::{Identity, JobId, JobState};
use lr_obs::Redactor;
use lr_proto::{
    CancelRequest, CancelTarget, CliReply, CliRequest, IpcChannel, ReasonCode, SubmitRequest,
    MEASUREMENT_JOB,
};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

const HUB_NOT_RUNNING: &str = "the hub is not running; start it: localrunner up";

/// Where `status` and `runners` read from.
pub enum ReadSource {
    /// The hub of the current OS user, which asks all its brokers.
    Hub(IpcClient),
    /// The broker of this machine, asked directly because no hub runs.
    Broker(BrokerLink),
}

fn reads_local_broker(layout: &Layout, broker: Option<&str>) -> bool {
    let asked = match broker {
        Some(name) => name == "local",
        None => {
            let roles = crate::init::roles(layout);
            match roles.is_empty() {
                true => !layout.root.join("hub.db").exists(),
                false => !roles.contains(&crate::init::NodeRole::Hub),
            }
        }
    };
    asked && crate::build::local_broker_configured(layout)
}

/// The hub, or the broker of this machine when the hub does not run and either `broker` is
/// `local` or no broker is named and this machine has no hub. When the hub does not run, this
/// machine has a broker and it is not read, the error names `localrunner <command> --broker local`.
pub async fn read_source(
    layout: &Layout,
    command: &str,
    broker: Option<&str>,
) -> Result<ReadSource, String> {
    match hub(layout).await {
        Ok(client) => Ok(ReadSource::Hub(client)),
        Err(e) if e == HUB_NOT_RUNNING && reads_local_broker(layout, broker) => broker_local::open(
            layout,
        )
        .await
        .map(ReadSource::Broker)
        .map_err(|why| {
            format!("the hub is not running and the broker of this machine cannot be asked: {why}")
        }),
        Err(e) if e == HUB_NOT_RUNNING && crate::build::local_broker_configured(layout) => {
            Err(format!(
                "the hub is not running; read the broker of this machine: localrunner {command} --broker local; or start the hub: localrunner up"
            ))
        }
        Err(e) => Err(e),
    }
}

/// Opens the CLI channel of the current OS user's hub.
pub async fn hub(layout: &Layout) -> Result<IpcClient, String> {
    let principal = lr_net::current_os_principal().map_err(|e| e.to_string())?;
    let address = layout.hub_ipc(&principal);
    IpcClient::connect(&address, IpcChannel::Cli)
        .await
        .map_err(|e| match e.starts_with(&format!("{address}: ")) {
            true => HUB_NOT_RUNNING.to_string(),
            false => format!("the hub did not open its channel: {e}"),
        })
}

fn identity(label: Option<&str>, note: Option<&str>) -> Result<Identity, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let result = if env.get("GITHUB_ACTIONS").map(|v| v.trim()) == Some("true") {
        collect_github(&env, label, note, &cwd)
    } else {
        let label = label.ok_or("--as LABEL is required outside GitHub Actions (spec 7.1)")?;
        collect_session(label, note, &cwd)
    };
    result.map_err(|e| e.to_string())
}

/// The process exit code of a finished job: 0 when it passed, its own non-zero code when it
/// failed with one, 1 otherwise.
pub fn exit_code(state: JobState, code: Option<i32>) -> i32 {
    match state {
        JobState::Passed => 0,
        _ => code.filter(|c| *c != 0).unwrap_or(1),
    }
}

fn unexpected(reply: &CliReply) -> String {
    match reply {
        CliReply::Error(e) => format!("{:?}: {}", e.code, e.message),
        CliReply::Rejected { code, detail } => format!("rejected ({code}): {detail}"),
        other => format!("unexpected answer from the hub: {other:?}"),
    }
}

/// How following a job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// The job finished.
    Exit {
        /// Final state.
        state: JobState,
        /// Exit code of the job.
        exit_code: Option<i32>,
        /// Reason code.
        reason: Option<ReasonCode>,
        /// How long the job was at its CPU quota, when that was noticeable.
        cpu_held: Option<lr_core::CpuHeld>,
    },
    /// The hub refused the order.
    Rejected,
    /// The connection to the hub was lost and did not come back: the order may still be alive.
    Lost {
        /// What the connection reported.
        why: String,
    },
    /// `--timeout` ran out: the order is not over and keeps running.
    TimedOut,
}

/// The exit code of a wait that ended because the connection to the hub was lost.
pub const EXIT_LOST: i32 = 3;
/// The exit code of a wait that ended because `--timeout` ran out.
pub const EXIT_TIMED_OUT: i32 = 4;
/// The exit code of a wait that itself failed: the hub cannot be reached, refuses the wait or
/// does not know the job.
pub const EXIT_WAIT_FAILED: i32 = 5;

/// How long `wait` tries to get the hub back before it gives up with [`EXIT_LOST`].
pub const RECONNECT_WITHIN: std::time::Duration = std::time::Duration::from_secs(60);

impl Ended {
    /// The exit code for the process.
    pub fn process_code(&self) -> i32 {
        match self {
            Ended::Exit {
                state,
                exit_code: code,
                ..
            } => exit_code(*state, *code),
            Ended::Rejected => 1,
            Ended::Lost { .. } => EXIT_LOST,
            Ended::TimedOut => EXIT_TIMED_OUT,
        }
    }

    /// The exit code of `wait --json`: 0 passed, 1 did not pass (refused included), else as
    /// [`Ended::process_code`]; the job's own code is in the JSON line.
    pub fn json_code(&self) -> i32 {
        match self {
            Ended::Exit {
                state: JobState::Passed,
                ..
            } => 0,
            Ended::Exit { .. } | Ended::Rejected => 1,
            Ended::Lost { .. } => EXIT_LOST,
            Ended::TimedOut => EXIT_TIMED_OUT,
        }
    }

    /// Whether the order is over (the wait stopped for no other reason).
    pub fn finished(&self) -> bool {
        match self {
            Ended::Exit { state, reason, .. } => {
                super::history_cmd::is_over(*state, reason.as_ref())
            }
            Ended::Rejected => true,
            Ended::Lost { .. } | Ended::TimedOut => false,
        }
    }

    /// Why a wait that did not see the end stopped: `connection_lost` or `timeout`.
    pub fn stopped_because(&self) -> Option<&'static str> {
        match self {
            Ended::Lost { .. } => Some("connection_lost"),
            Ended::TimedOut => Some("timeout"),
            _ => None,
        }
    }

    /// The sentence on standard error for a wait that stopped before the order ended.
    pub fn stop_notice(&self, job: &JobId) -> Option<String> {
        match self {
            Ended::Lost { why } => Some(format!(
                "job {job}: the connection to the hub is lost ({why}); the order may still be running: run `localrunner wait {job}` again"
            )),
            Ended::TimedOut => Some(format!(
                "job {job}: the wait stopped at --timeout; the order is not over and keeps running: run `localrunner wait {job}` again"
            )),
            _ => None,
        }
    }
}

/// Hands the output of `job` to `out` as it comes, whole lines masked by `redactor`, until the
/// job ends; the result is the exit code for the process. When the hub goes away first, `note`
/// gets the sentence that names `localrunner wait <job>`.
pub async fn follow(
    client: &IpcClient,
    job: &JobId,
    redactor: &Arc<Redactor>,
    out: &mut dyn FnMut(&str),
    note: &mut dyn FnMut(&str),
) -> Result<i32, String> {
    let ended = follow_to_end(client, job, redactor, out).await?;
    if let Some(notice) = ended.stop_notice(job) {
        note(&notice);
    }
    Ok(ended.process_code())
}

/// [`follow`], returning how the job ended.
pub async fn follow_to_end(
    client: &IpcClient,
    job: &JobId,
    redactor: &Arc<Redactor>,
    out: &mut dyn FnMut(&str),
) -> Result<Ended, String> {
    follow_to_end_with(client, job, redactor, out, true).await
}

/// The line on stderr when a followed job ends, `None` when `announce` is off (a `wait` over
/// several jobs prints its own result line on stdout).
pub fn exit_notice(
    job: &JobId,
    state: JobState,
    reason: Option<&ReasonCode>,
    announce: bool,
) -> Option<String> {
    let why = reason.map(|r| format!(", {r}")).unwrap_or_default();
    announce.then(|| format!("job {job}: {state:?}{why}"))
}

async fn follow_to_end_with(
    client: &IpcClient,
    job: &JobId,
    redactor: &Arc<Redactor>,
    out: &mut dyn FnMut(&str),
    announce: bool,
) -> Result<Ended, String> {
    let mut printer = LogPrinter::new(redactor.clone());
    loop {
        let reply = client.recv::<CliReply>().await;
        if !matches!(reply, Ok(CliReply::Output { .. })) {
            let rest = printer.finish();
            if !rest.is_empty() {
                out(&rest);
            }
        }
        let reply = match reply {
            Ok(r) => r,
            Err(why) => return Ok(Ended::Lost { why }),
        };
        match reply {
            CliReply::Output { job: j, text } if &j == job => {
                let done = printer.push(&text);
                if !done.is_empty() {
                    out(&done);
                }
            }
            CliReply::Exit {
                job: j,
                state,
                exit_code,
                reason,
                cpu_held,
            } if &j == job => {
                if let Some(line) = exit_notice(job, state, reason.as_ref(), announce) {
                    eprintln!("{line}");
                }
                return Ok(Ended::Exit {
                    state,
                    exit_code,
                    reason,
                    cpu_held,
                });
            }
            CliReply::Rejected { code, detail } => {
                eprintln!("job {job} rejected ({code}): {detail}");
                return Ok(Ended::Rejected);
            }
            CliReply::Error(e) => return Err(format!("{:?}: {}", e.code, e.message)),
            _ => continue,
        }
    }
}

/// What the hub answers to `wait` for an order it no longer holds.
const NOT_HELD: &str = "is not known to this hub";

/// The record of `job` in the history of the brokers: the broker that holds it and its summary.
async fn recorded(
    layout: &Layout,
    job: &JobId,
) -> Option<(String, lr_proto::JobSummary, Option<String>)> {
    let client = hub(layout).await.ok()?;
    let found = super::history_cmd::find_job(&client, None, job).await;
    let os = match &found {
        Ok((broker, detail)) => super::history_cmd::os_of(&client, broker, detail).await,
        Err(_) => None,
    };
    client.close().await;
    found
        .ok()
        .map(|(broker, detail)| (broker, detail.summary, os))
}

/// How a finished record ended, as `wait` would have seen it; `None` while the order is not over.
pub fn ended_of(s: &lr_proto::JobSummary) -> Option<Ended> {
    if super::history_cmd::is_rejected(s) {
        return Some(Ended::Rejected);
    }
    super::history_cmd::is_over(s.state, s.reason.as_ref()).then(|| Ended::Exit {
        state: s.state,
        exit_code: s.exit_code,
        reason: s.reason.clone(),
        cpu_held: s.cpu_held,
    })
}

/// The answer of `wait` for an order the hub has forgotten: the end read from the history of the
/// brokers, with where it ran, or the error of the hub with the command that works.
async fn from_history(
    layout: &Layout,
    job: &JobId,
    hub_error: String,
) -> Result<(Ended, Place), String> {
    if !hub_error.contains(NOT_HELD) {
        return Err(hub_error);
    }
    match recorded(layout, job).await {
        Some((broker, s, os)) => match ended_of(&s) {
            Some(ended) => {
                let mut place = Place::default();
                place.fill(&broker, &s);
                place.runner_os = os;
                Ok((ended, place))
            }
            None if super::history_cmd::is_moved(&s) => Err(format!(
                "job {job} is not known to this hub; broker {broker} gave it back to be placed at another broker and no broker lists its end: see: localrunner history show {job}"
            )),
            None => Err(format!(
                "job {job} is not known to this hub, but broker {broker} lists it as {:?}: see: localrunner history show {job}",
                s.state
            )),
        },
        None => Err(hub_error),
    }
}

/// The notice of `wait` that its answer comes from the history, not from the hub.
fn history_notice(job: &JobId) -> String {
    format!("job {job} finished earlier and is no longer held by the hub; the result is read from the history (log: localrunner log {job}, record: localrunner history show {job})")
}

/// `place` completed from the record of the broker that ran the order; what the events told stays
/// when there is no such record.
pub async fn placed(layout: &Layout, job: &JobId, ended: &Ended, mut place: Place) -> Place {
    if ended.finished() && place.broker.is_none() {
        if let Some((broker, s, os)) = recorded(layout, job)
            .await
            .filter(|(_, s, _)| !super::history_cmd::is_moved(s))
        {
            place.fill(&broker, &s);
            place.runner_os = os;
        }
    }
    place
}

/// The `wait --json` line: the job, its final state, exit code and reason (`null` when the
/// hub refused the order).
pub fn ended_json(job: &JobId, ended: &Ended) -> serde_json::Value {
    ended_json_at(job, ended, &Place::default())
}

/// [`ended_json`] with where the order ran: `finished` tells the end of the order from a wait
/// that stopped (`stopped_because`: `connection_lost` or `timeout`), `runner` and `moved` say
/// where it ran.
pub fn ended_json_at(job: &JobId, ended: &Ended, place: &Place) -> serde_json::Value {
    let (state, exit_code, reason) = match ended {
        Ended::Exit {
            state,
            exit_code,
            reason,
            ..
        } => (
            serde_json::json!(state),
            serde_json::json!(exit_code),
            serde_json::json!(reason),
        ),
        _ => (
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
        ),
    };
    let mut line = serde_json::json!({
        "job": job,
        "state": state,
        "exit_code": exit_code,
        "reason": reason,
        "finished": ended.finished(),
        "stopped_because": ended.stopped_because(),
        "runner": place.runner,
        "broker": place.broker,
        "platform": place.platform,
        "runner_os": place.runner_os,
        "moved": place.moved,
    });
    if let Ended::Exit {
        cpu_held: Some(held),
        ..
    } = ended
    {
        line["cpu_held"] = serde_json::json!(held);
    }
    line
}

/// How many last lines of the log `wait` prints without `--full`.
pub const WAIT_TAIL_LINES: usize = 50;

/// The last lines of an output that arrives in pieces; older lines are only counted.
pub struct Tail {
    cap: usize,
    lines: VecDeque<String>,
    partial: String,
    dropped: usize,
}

impl Tail {
    /// An empty tail that keeps the last `cap` lines.
    pub fn new(cap: usize) -> Tail {
        Tail {
            cap,
            lines: VecDeque::new(),
            partial: String::new(),
            dropped: 0,
        }
    }

    fn add(&mut self, line: String) {
        if self.lines.len() == self.cap {
            self.lines.pop_front();
            self.dropped += 1;
        }
        self.lines.push_back(line);
    }

    /// Takes the next piece of output; a line is complete at its newline.
    pub fn push(&mut self, text: &str) {
        self.partial.push_str(text);
        while let Some(end) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=end).collect();
            self.add(line.trim_end_matches(['\n', '\r']).to_string());
        }
    }

    /// The kept lines, one per line, and the hint on reading the rest, `None` when nothing
    /// was left out.
    pub fn finish(mut self, job: &JobId) -> (String, Option<String>) {
        if !self.partial.is_empty() {
            let rest = std::mem::take(&mut self.partial);
            self.add(rest);
        }
        let mut body = String::new();
        if self.dropped > 0 {
            body.push_str(&format!(
                "... {} earlier lines left out ...\n",
                self.dropped
            ));
        }
        for line in &self.lines {
            body.push_str(line);
            body.push('\n');
        }
        let hint = (self.dropped > 0).then(|| {
            format!(
                "showing the last {} lines of the log; all of it: localrunner wait {job} --full, or localrunner log {job} --tail 200\n",
                self.cap
            )
        });
        (body, hint)
    }
}

/// Writes the hub's warnings about a placed order to `err` (stderr), one per line, so the
/// JobId on stdout stays alone.
pub fn print_warnings(warnings: &[String], err: &mut impl Write) {
    for w in warnings {
        let _ = writeln!(err, "{w}");
    }
}

/// Whether an order outlives its sending process: always with `--detach`, and by default for
/// a `submit` that does not wait, unless `--no-detach` asks for the old behavior.
pub fn effective_detach(detach: bool, no_detach: bool, wait: bool) -> bool {
    detach || (!wait && !no_detach)
}

/// The hint block printed to stderr after a detached `submit`: the order and ready-to-copy
/// commands to follow, read and cancel it.
pub fn detach_hint(job: &JobId, profile: Option<&str>, label: &str) -> String {
    let profile = profile.unwrap_or("default");
    format!(
        "queued {job} (profile {profile}, label {label})\n\
         follow:  localrunner wait {job}   (run it as a background task; interrupting it cancels nothing)\n\
         log:     localrunner log {job} --tail 50   (never read the whole log)\n\
         result:  localrunner wait {job} --json   (one line with state and exit_code)\n\
         cancel:  localrunner cancel {job} --as {label}\n"
    )
}

/// How long the hub may hold the answer of a `submit` for the broker's verdict on the order, in
/// seconds: 5 for a `submit` that does not wait (a waiting one sees a refusal in its stream), none
/// with `--no-intake-check`.
pub fn intake_wait(wait: bool, skip: bool) -> Option<u32> {
    (!wait && !skip).then_some(5)
}

/// `submit` (and `run` = `submit --wait`). A `submit` without `--wait` detaches unless
/// `no_detach`; `quiet` and `json` keep stderr free of the hint block.
pub async fn submit(
    layout: &Layout,
    args: OrderArgs,
    wait: bool,
    json: bool,
    no_detach: bool,
    quiet: bool,
) -> Result<i32, String> {
    let identity = identity(args.label.as_deref(), args.note.as_deref())?;
    let client = hub(layout).await?;
    let detach = effective_detach(args.detach, no_detach, wait) && !args.dry_run;
    let label = identity.label.clone();
    let profile = args.profile.clone();
    let req = SubmitRequest {
        identity,
        profile: args.profile,
        platform: args.platform,
        timeout_s: args.timeout,
        mem_mb: args.mem,
        cpu: args.cpu,
        args: args.args,
        zones: args.zones.or(args.max_zone.map(lr_core::Zone::up_to)),
        detach,
        wait,
        intake_wait_s: intake_wait(wait, args.no_intake_check),
        dry_run: args.dry_run,
        repo_only: args.repo_only,
    };
    let mut stdout = super::slow::stdout();
    let mut placed: Option<String> = None;
    let code = submit_on(client, req, json, &cli_redactor(layout), &mut |text| {
        let _ = stdout.write_all(text.as_bytes());
        let _ = stdout.flush();
        if !wait {
            placed = Some(text.trim().to_string());
        }
    })
    .await?;
    if code == 0 && detach && !wait && !json && !quiet {
        if let Some(job) = placed {
            let _ = write!(
                super::slow::stderr(),
                "{}",
                detach_hint(&JobId(job), profile.as_deref(), &label)
            );
        }
    }
    Ok(code)
}

/// Places `req` through the open CLI channel `client`. Without `wait` it says `done` on the
/// same channel right after the JobId comes, so the hub never waits for this process, and
/// hands the JobId line to `out`; with `wait` it hands over the job's output instead.
pub async fn submit_on(
    client: IpcClient,
    req: SubmitRequest,
    json: bool,
    redactor: &Arc<Redactor>,
    out: &mut dyn FnMut(&str),
) -> Result<i32, String> {
    let wait = req.wait;
    let dry_run = req.dry_run.then(|| req.identity.clone());
    let req = CliRequest::Submit(req);
    let job = match client.call::<_, CliReply>(&req).await? {
        CliReply::Submitted { job, .. } if dry_run.is_some() => {
            let actor = dry_run.unwrap_or_else(|| unreachable!("checked by the guard"));
            let cancel = CliRequest::Cancel(lr_proto::CancelRequest {
                actor,
                target: lr_proto::CancelTarget::Job(job.clone()),
                force: true,
                reason: Some("--dry-run reached a hub that does not know it".into()),
            });
            let _ = client.send(&cancel).await;
            client.close().await;
            return Err(format!(
                "the hub does not know --dry-run (it is older than this binary) and queued {job}; the order is being cancelled: restart the hub from this binary (localrunner upgrade) and repeat the dry run"
            ));
        }
        CliReply::Submitted { job, warnings } => {
            print_warnings(&warnings, &mut super::slow::stderr());
            job
        }
        CliReply::DryRun {
            spec,
            verdict,
            runners,
            warnings,
        } => {
            let spec = super::dry_run::masked(&spec, redactor);
            let text = match json {
                true => format!(
                    "{}\n",
                    super::dry_run::document(&spec, &verdict, &runners, &warnings, redactor)
                ),
                false => {
                    let lines =
                        super::dry_run::lines(&spec, &verdict, &runners, &warnings, redactor);
                    format!("{}\n", lines.join("\n"))
                }
            };
            out(&text);
            client.close().await;
            return Ok(super::dry_run::exit_code(&verdict));
        }
        CliReply::Rejected { code, detail } => {
            eprintln!("rejected ({code}): {detail}");
            return Ok(1);
        }
        other => return Err(unexpected(&other)),
    };
    if !wait {
        client.send(&CliRequest::Done { job: job.clone() }).await?;
        if json {
            out(&format!("{}\n", serde_json::json!({ "job": job })));
        } else {
            out(&format!("{job}\n"));
        }
        client.close().await;
        return Ok(0);
    }
    eprintln!("job {job}");
    follow(&client, &job, redactor, out, &mut |note| {
        eprintln!("{note}")
    })
    .await
    .or_else(|e| {
        eprintln!("error: {e}");
        Ok(EXIT_WAIT_FAILED)
    })
}

/// Follows `job` on `client` until it ends; when the connection drops, asks the hub again for
/// up to [`RECONNECT_WITHIN`] and resumes waiting for the same order. With `timeout` the wait
/// stops as [`Ended::TimedOut`] when it runs out.
async fn follow_resuming(
    layout: &Layout,
    client: IpcClient,
    job: &JobId,
    redactor: &Arc<Redactor>,
    out: &mut dyn FnMut(&str),
    timeout: Option<std::time::Duration>,
) -> Result<Ended, String> {
    let run = async {
        let mut client = client;
        loop {
            let ended = follow_to_end(&client, job, redactor, out).await?;
            let Ended::Lost { why } = &ended else {
                return Ok(ended);
            };
            eprintln!("job {job}: the connection to the hub is lost ({why}); asking again");
            let back = super::up_cmd::poll_until(
                || async {
                    let c = hub(layout).await.ok()?;
                    c.send(&CliRequest::Wait { job: job.clone() }).await.ok()?;
                    Some(c)
                },
                |c: &Option<IpcClient>| c.is_some(),
                RECONNECT_WITHIN,
            )
            .await;
            match back {
                Some(c) => client = c,
                None => return Ok(ended),
            }
        }
    };
    match timeout {
        Some(limit) => tokio::time::timeout(limit, run)
            .await
            .unwrap_or(Ok(Ended::TimedOut)),
        None => run.await,
    }
}

/// `wait <job> [--json] [--full] [--timeout T]`: the status line, the last [`WAIT_TAIL_LINES`]
/// lines of the log and, when lines were left out, a hint on reading all of it; `full` streams
/// the whole log instead. With `--json` the output goes to stderr and stdout gets one line,
/// [`ended_json_at`]. A lost hub is waited for and, when it does not return, ends the wait with
/// [`EXIT_LOST`]; `--timeout` ends it with [`EXIT_TIMED_OUT`]; the order is not touched.
pub async fn wait(
    layout: &Layout,
    job: &str,
    json: bool,
    full: bool,
    timeout: Option<std::time::Duration>,
) -> Result<i32, String> {
    let job = JobId(job.to_string());
    let client = hub(layout).await?;
    client.send(&CliRequest::Wait { job: job.clone() }).await?;
    let redactor = cli_redactor(layout);
    let place = Arc::new(std::sync::Mutex::new(Place::default()));
    let mut stderr = super::slow::stderr();
    let mut tail = Tail::new(WAIT_TAIL_LINES);
    let pulse = Arc::new(super::wait_events::Pulse::default());
    let watch = {
        let watching =
            super::wait_events::watch(layout, job.clone(), json, place.clone(), pulse.clone());
        let beating = async {
            super::wait_events::heartbeat(&pulse, json).await;
        };
        async move {
            tokio::select! {
                () = watching => {}
                () = beating => {}
            }
        }
    };
    let got = std::cell::Cell::new(false);
    let ended = if full && !json {
        let mut stdout = super::slow::stdout();
        let mut sink = super::wait_events::voiced(&pulse, |text: &str| {
            got.set(true);
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
        });
        tokio::select! {
            e = follow_resuming(layout, client, &job, &redactor, &mut sink, timeout) => e,
            () = watch => unreachable!("the watch never ends"),
        }
    } else if full {
        let mut sink = super::wait_events::voiced(&pulse, |text: &str| {
            got.set(true);
            let _ = stderr.write_all(text.as_bytes());
        });
        tokio::select! {
            e = follow_resuming(layout, client, &job, &redactor, &mut sink, timeout) => e,
            () = watch => unreachable!("the watch never ends"),
        }
    } else {
        let mut sink = |text: &str| {
            got.set(true);
            tail.push(text)
        };
        tokio::select! {
            e = follow_resuming(layout, client, &job, &redactor, &mut sink, timeout) => e,
            () = watch => unreachable!("the watch never ends"),
        }
    };
    if !got.get() && !matches!(ended, Ok(Ended::Lost { .. } | Ended::TimedOut)) {
        replay_stored_log(layout, &job, &redactor, full, json, &mut tail).await;
    }
    if !full {
        let (body, hint) = tail.finish(&job);
        match json {
            true => {
                let _ = stderr.write_all(body.as_bytes());
            }
            false => {
                let mut stdout = super::slow::stdout();
                let _ = stdout.write_all(body.as_bytes());
                let _ = stdout.flush();
            }
        }
        if let Some(hint) = hint {
            let _ = stderr.write_all(hint.as_bytes());
        }
    }
    let place = place.lock().map(|p| p.clone()).unwrap_or_default();
    let (ended, place) = match ended {
        Ok(ended) => {
            let place = placed(layout, &job, &ended, place).await;
            (ended, place)
        }
        Err(e) => {
            let (ended, place) = from_history(layout, &job, e).await?;
            eprintln!("{}", history_notice(&job));
            (ended, place)
        }
    };
    if let Some(notice) = ended.stop_notice(&job) {
        eprintln!("{notice}");
    } else if let Some(line) = place.line(&job) {
        eprintln!("{line}");
    }
    if let Some(line) = cpu_note(&job, &ended) {
        eprintln!("{line}");
    }
    if matches!(
        &ended,
        Ended::Exit {
            reason: Some(lr_proto::ReasonCode::ResourceExceeded),
            ..
        }
    ) {
        if let Ok(client) = hub(layout).await {
            if let Some(line) = super::read_cmd::exceeded_note(&client, &job).await {
                eprintln!("job {job}: {line}");
            }
            client.close().await;
        }
    }
    if json {
        println!("{}", ended_json_at(&job, &ended, &place));
    }
    Ok(match json {
        true => ended.json_code(),
        false => ended.process_code(),
    })
}

/// The log of an order the hub answered without streaming it (it had finished before `wait`
/// asked): read from the brokers' storage and handed to `tail`, or printed whole with `full`.
async fn replay_stored_log(
    layout: &Layout,
    job: &JobId,
    redactor: &Arc<Redactor>,
    full: bool,
    json: bool,
    tail: &mut Tail,
) {
    let mut sink = |text: &str| {
        if !full {
            tail.push(text);
        } else if json {
            let _ = super::slow::stderr().write_all(text.as_bytes());
        } else {
            let mut stdout = super::slow::stdout();
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
        }
    };
    let _ = stored_log(layout, job, redactor, &mut sink).await;
}

/// The whole stored log of `job` from the first broker that has it, redacted, handed to `out`.
pub async fn stored_log(
    layout: &Layout,
    job: &JobId,
    redactor: &Arc<Redactor>,
    out: &mut dyn FnMut(&str),
) -> Result<String, String> {
    let client = hub(layout).await?;
    let q = super::log_cmd::LogQuery {
        job: job.clone(),
        step: None,
        tail: None,
        follow: false,
    };
    let found = super::log_cmd::find_log(&client, None, &q, redactor, out).await;
    client.close().await;
    found.map(|f| f.broker)
}

async fn own_jobs(
    layout: &Layout,
    label: &str,
    active: bool,
) -> Result<Vec<lr_proto::JobSummary>, String> {
    let client = hub(layout).await?;
    let req = CliRequest::Jobs {
        label: label.to_string(),
        active,
    };
    let jobs = match client.call::<_, CliReply>(&req).await? {
        CliReply::Jobs { jobs } => jobs,
        other => return Err(unexpected(&other)),
    };
    client.close().await;
    Ok(jobs)
}

/// The jobs `wait` follows: the given ids (each must be a job of `label` when it is given),
/// else the active jobs of `label`, else its last job. Each comes with its profile when the
/// label made it known.
pub fn wait_targets(
    ids: &[String],
    label: Option<&str>,
    active: &[lr_proto::JobSummary],
    recent: &[lr_proto::JobSummary],
) -> Result<Vec<(JobId, Option<String>)>, String> {
    let pair = |j: &lr_proto::JobSummary| (j.job.clone(), j.profile.clone());
    let label_text = label.unwrap_or_default();
    if ids.is_empty() {
        return match active.last().or(recent.last()) {
            None => Err(format!("no jobs of label {label_text}")),
            Some(_) if !active.is_empty() => Ok(active.iter().map(pair).collect()),
            Some(last) => Ok(vec![pair(last)]),
        };
    }
    ids.iter()
        .map(|id| match label {
            None => Ok((JobId(id.clone()), None)),
            Some(l) => active
                .iter()
                .chain(recent)
                .find(|j| j.job.0 == *id)
                .map(pair)
                .ok_or_else(|| format!("job {id} is not a job of label {l} known to the hub")),
        })
        .collect()
}

/// The line `wait` prints on stderr after the result of a job that was at its CPU quota for a
/// noticeable time.
pub fn cpu_note(job: &JobId, ended: &Ended) -> Option<String> {
    let Ended::Exit {
        cpu_held: Some(held),
        ..
    } = ended
    else {
        return None;
    };
    Some(format!(
        "job {job}: {}; raise cpu in the profile or lower the parallelism",
        held.note()
    ))
}

/// One result line of `wait` over several jobs: job, profile (`-` when unknown), state.
pub fn wait_line(job: &JobId, profile: Option<&str>, ended: &Ended) -> String {
    let state = match ended {
        Ended::Exit { state, .. } => format!("{state:?}"),
        Ended::Rejected => "Rejected".to_string(),
        Ended::Lost { .. } => "ConnectionLost".to_string(),
        Ended::TimedOut => "TimedOut".to_string(),
    };
    format!("{job} {} {state}", profile.unwrap_or("-"))
}

/// The line and the exit code of one job of a `wait` over several jobs. A job whose wait failed
/// (the hub dropped it, the job is unknown) is reported as such with code [`EXIT_WAIT_FAILED`]
/// and does not stop the wait for the others.
pub fn wait_result(
    job: &JobId,
    profile: Option<&str>,
    ended: Result<Ended, String>,
    json: bool,
) -> (String, i32) {
    wait_result_at(job, profile, ended, &Place::default(), json)
}

/// [`wait_result`] with where the order ran, for the JSON line.
pub fn wait_result_at(
    job: &JobId,
    profile: Option<&str>,
    ended: Result<Ended, String>,
    place: &Place,
    json: bool,
) -> (String, i32) {
    match (ended, json) {
        (Ok(e), true) => (ended_json_at(job, &e, place).to_string(), e.json_code()),
        (Ok(e), false) => (wait_line(job, profile, &e), e.process_code()),
        (Err(why), true) => (
            serde_json::json!({ "job": job, "state": null, "exit_code": null, "reason": null, "error": why })
                .to_string(),
            EXIT_WAIT_FAILED,
        ),
        (Err(why), false) => (
            format!("{job} {} Error: {why}", profile.unwrap_or("-")),
            EXIT_WAIT_FAILED,
        ),
    }
}

/// The exit code of a `wait` over several jobs after one more of them: `so_far` of the jobs
/// before it, `job_code` of this one. It is the first non-zero code, except that with `json` a
/// wait that did not see the end ([`EXIT_LOST`], [`EXIT_TIMED_OUT`], [`EXIT_WAIT_FAILED`])
/// replaces the 1 of a job that did not pass.
pub fn combined_code(so_far: i32, job_code: i32, json: bool) -> i32 {
    match (so_far, job_code) {
        (0, _) => job_code,
        (1, EXIT_LOST | EXIT_TIMED_OUT | EXIT_WAIT_FAILED) if json => job_code,
        _ => so_far,
    }
}

/// `wait [jobs...] [--as LABEL] [--json]`. One job: [`wait`] (its output, its exit code).
/// Several: waits for all of them at once and prints a line per job when it ends, without the
/// log (`log <job>` has it; `full` changes nothing there); the code is [`combined_code`] of all.
pub async fn wait_jobs(
    layout: &Layout,
    ids: Vec<String>,
    label: Option<String>,
    json: bool,
    full: bool,
    broker: Option<String>,
    timeout: Option<std::time::Duration>,
) -> Result<i32, String> {
    if let Some(b) = broker.as_deref() {
        let client = hub(layout).await?;
        let (names, problems) = super::view::reachable(&client, Some(b)).await?;
        client.close().await;
        if names.is_empty() {
            return Err(problems.join("; "));
        }
    }
    let (active, recent) = match &label {
        Some(l) => (
            own_jobs(layout, l, true).await?,
            own_jobs(layout, l, false).await?,
        ),
        None => (Vec::new(), Vec::new()),
    };
    let targets = wait_targets(&ids, label.as_deref(), &active, &recent)?;
    if let [(job, _)] = targets.as_slice() {
        return wait(layout, &job.0, json, full, timeout).await;
    }
    let redactor = cli_redactor(layout);
    let local = tokio::task::LocalSet::new();
    let pulse = Arc::new(super::wait_events::Pulse::default());
    let tracked: Vec<JobId> = targets.iter().map(|(j, _)| j.clone()).collect();
    let mut clients = Vec::new();
    for (job, profile) in targets {
        clients.push((hub(layout).await?, job, profile));
    }
    local
        .run_until(async move {
            let background = async {
                tokio::select! {
                    () = super::wait_events::track(layout, tracked, pulse.clone()) => {}
                    () = super::wait_events::heartbeat(&pulse, json) => {}
                }
            };
            let main = async {
                let mut set = tokio::task::JoinSet::new();
                for (client, job, profile) in clients {
                    let redactor = redactor.clone();
                    set.spawn_local(async move {
                        let ended = match client.send(&CliRequest::Wait { job: job.clone() }).await
                        {
                            Ok(()) => {
                                let mut sink = |_: &str| {};
                                let run =
                                    follow_to_end_with(&client, &job, &redactor, &mut sink, false);
                                match timeout {
                                    Some(limit) => tokio::time::timeout(limit, run)
                                        .await
                                        .unwrap_or(Ok(Ended::TimedOut)),
                                    None => run.await,
                                }
                            }
                            Err(e) => Err(e),
                        };
                        (job, profile, ended)
                    });
                }
                let mut code = 0;
                while let Some(done) = set.join_next().await {
                    let (job, profile, ended) = done.map_err(|e| e.to_string())?;
                    let (ended, place) = match ended {
                        Ok(e) => {
                            let place = placed(layout, &job, &e, Place::default()).await;
                            (Ok(e), place)
                        }
                        Err(why) => match from_history(layout, &job, why).await {
                            Ok((e, place)) => (Ok(e), place),
                            Err(why) => (Err(why), Place::default()),
                        },
                    };
                    let note = ended.as_ref().ok().and_then(|e| cpu_note(&job, e));
                    let (line, job_code) =
                        wait_result_at(&job, profile.as_deref(), ended, &place, json);
                    println!("{line}");
                    if let Some(note) = note {
                        eprintln!("{note}");
                    }
                    pulse.spoke();
                    code = combined_code(code, job_code, json);
                }
                Ok(code)
            };
            tokio::select! {
                result = main => result,
                () = background => unreachable!("the heartbeat never ends"),
            }
        })
        .await
}

#[derive(serde::Deserialize)]
struct HandleLabel {
    label: String,
    submitted_at: u64,
}

const HANDLE_MAX_BYTES: u64 = 64 * 1024;

fn read_handle(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > HANDLE_MAX_BYTES {
        return None;
    }
    let mut text = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(HANDLE_MAX_BYTES + 1)
        .read_to_end(&mut text)
        .ok()?;
    (text.len() as u64 <= HANDLE_MAX_BYTES).then_some(text)
}

/// The label of the handle in `<dir>/temp/runner/` with the latest submission time: the
/// default of `jobs --mine` without `--as` (spec 7.3). Only regular files of at most 64 KiB
/// count; links and other kinds of files are skipped.
pub fn label_from_last_handle(dir: &Path) -> Result<String, String> {
    let runner = dir.join("temp").join("runner");
    let missing = || {
        format!(
            "no --as and no handle in {} to take the label from; pass --as LABEL",
            runner.display()
        )
    };
    let entries = std::fs::read_dir(&runner).map_err(|_| missing())?;
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let h: HandleLabel = serde_json::from_slice(&read_handle(&p)?).ok()?;
            Some((h.submitted_at, p, h.label))
        })
        .max()
        .map(|(_, _, label)| label)
        .ok_or_else(missing)
}

/// `jobs --mine [--active]`; without `label`, the label of the last handle in the current
/// directory.
pub async fn jobs(
    layout: &Layout,
    label: Option<String>,
    active: bool,
    json: bool,
) -> Result<i32, String> {
    let label = match label {
        Some(l) => l,
        None => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            label_from_last_handle(&cwd)?
        }
    };
    let client = hub(layout).await?;
    let req = CliRequest::Jobs { label, active };
    let jobs = match client.call::<_, CliReply>(&req).await? {
        CliReply::Jobs { jobs } => jobs,
        other => return Err(unexpected(&other)),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&jobs).map_err(|e| e.to_string())?
        );
    } else {
        for j in &jobs {
            println!("{}", mine_line(j));
        }
    }
    Ok(0)
}

/// One line of `jobs --mine`: job, state, profile, the runner that took it (`broker:runner`),
/// then project, source and label together (spec 7.2), then the start and the end time; an
/// unknown value is `-`.
pub fn mine_line(j: &lr_proto::JobSummary) -> String {
    let mut line = format!(
        "{}\t{:?}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        j.job,
        j.state,
        j.profile.as_deref().unwrap_or("-"),
        j.runner.as_deref().unwrap_or("-"),
        j.project.as_deref().unwrap_or("-"),
        super::view::source_name(j.source),
        j.label.as_deref().unwrap_or("-"),
        super::history_cmd::when(j.started_at),
        super::history_cmd::when(j.finished_at)
    );
    if j.peak_mem_mb.is_some() || j.peak_disk_mb.is_some() {
        let mb = |v: Option<u64>| v.map_or("-".to_string(), |v| v.to_string());
        line.push_str(&format!(
            "\tpeak mem {} MB, disk {} MB",
            mb(j.peak_mem_mb),
            mb(j.peak_disk_mb)
        ));
    }
    line
}

/// The label `cancel <job> --force` acts under when no `--as` is given: a forced cancel of one
/// named job does not depend on the label of the caller.
const FORCE_ACTOR: &str = "force";

/// `cancel` as the command line runs it (see [`cancel_asked`]).
pub async fn cancel_cli(
    layout: &Layout,
    job: Option<String>,
    label: Option<String>,
    mine: bool,
    force: bool,
    reason: Option<String>,
    yes: bool,
) -> Result<i32, String> {
    let label = match label {
        Some(label) => label,
        None if force && !mine && job.is_some() => FORCE_ACTOR.to_string(),
        None if !mine && job.as_deref() == Some(MEASUREMENT_JOB) => FORCE_ACTOR.to_string(),
        None => return Err(missing_label_error(layout, job.as_deref()).await),
    };
    let label = label.as_str();
    let mut stdio = Stdio::new();
    let mut console = stdio.console();
    cancel_asked(layout, job, label, mine, force, reason, yes, &mut console).await
}

/// What `status` found out about the job named by `cancel` without `--as`.
#[derive(Debug, Clone, Copy)]
pub enum LabelLookup<'a> {
    /// No job was named, or the hub could not be asked.
    Unasked,
    /// No broker of the hub knows the job.
    Unknown,
    /// The record the brokers show to this user; its label may be hidden from them.
    Known(Option<&'a lr_proto::JobDetail>),
}

/// The error of `cancel` without `--as`: names the label of the job when `status` would show it
/// to the same user.
async fn missing_label_error(layout: &Layout, job: Option<&str>) -> String {
    let Some(job) = job else {
        return missing_label_text(None, LabelLookup::Unasked);
    };
    let Ok(client) = hub(layout).await else {
        return missing_label_text(Some(job), LabelLookup::Unasked);
    };
    let found = super::view::find_job(&client, &JobId(job.to_string()), None, None).await;
    client.close().await;
    match &found {
        Ok((_, _, detail)) => missing_label_text(Some(job), LabelLookup::Known(detail.as_ref())),
        Err(_) => missing_label_text(Some(job), LabelLookup::Unknown),
    }
}

/// The text of the `cancel` error when `--as` is missing; the label of `job` is named only
/// when the broker shows it to this user.
pub fn missing_label_text(job: Option<&str>, lookup: LabelLookup<'_>) -> String {
    let base = "cancel: --as <LABEL> is required";
    let (Some(job), LabelLookup::Known(_) | LabelLookup::Unknown) = (job, lookup) else {
        return base.to_string();
    };
    match lookup {
        LabelLookup::Known(detail) => match detail.and_then(|d| d.summary.label.as_deref()) {
            Some(label) => format!(
                "{base}; the label of {job} is {label}: run `localrunner cancel {job} --as {label}`, or add --force to cancel it without --as"
            ),
            None => format!(
                "{base}; the label of {job} is not shown to you (use --force to cancel it without --as)"
            ),
        },
        _ => format!("{base}; job {job} is not known to the brokers of this hub, so its label is unknown"),
    }
}

/// [`cancel`] that, for `--mine` (it can cancel several jobs), first asks (`yes` answers); a
/// refusal or a "no" ends with code 1 before the hub is reached. One named job never asks.
#[allow(clippy::too_many_arguments)]
pub async fn cancel_asked(
    layout: &Layout,
    job: Option<String>,
    label: &str,
    mine: bool,
    force: bool,
    reason: Option<String>,
    yes: bool,
    console: &mut Console<'_>,
) -> Result<i32, String> {
    if mine
        && !proceed(
            "cancel --mine cancels all your active jobs",
            &format!("cancel all active jobs of label {label}?"),
            Strength::Destructive,
            yes,
            console,
        )?
    {
        return Ok(1);
    }
    cancel(layout, job, label, mine, force, reason).await
}

/// `cancel <job>` or `cancel --mine`.
pub async fn cancel(
    layout: &Layout,
    job: Option<String>,
    label: &str,
    mine: bool,
    force: bool,
    reason: Option<String>,
) -> Result<i32, String> {
    let target = match (job, mine) {
        (Some(j), false) => CancelTarget::Job(JobId(j)),
        (None, true) => CancelTarget::Mine,
        _ => return Err("name one job or give --mine".into()),
    };
    let actor = identity(Some(label), None)?;
    let client = hub(layout).await?;
    if target == CancelTarget::Job(JobId(MEASUREMENT_JOB.into())) {
        if !super::runner_speed_cmd::cancel_on(&client).await? {
            return Err(super::runner_speed_cmd::NO_MEASUREMENT.into());
        }
        println!("{MEASUREMENT_JOB}");
        return Ok(0);
    }
    let req = CliRequest::Cancel(CancelRequest {
        actor,
        target,
        force,
        reason,
    });
    match client.call::<_, CliReply>(&req).await? {
        CliReply::Cancelled { jobs } => {
            for j in jobs {
                println!("{j}");
            }
            Ok(0)
        }
        other => Err(unexpected(&other)),
    }
}
